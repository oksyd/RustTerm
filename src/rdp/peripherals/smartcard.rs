//! One PC/SC resource manager per opted-in connection. Native handles never
//! enter the protocol stream. Reader waits are polled so Cancel can overtake them.
use rustrdp::{
    DriveCompletion, DriveRequest,
    smartcard::{
        self, Action, AtrMask, Call, Card, Completion, ReaderEvent, ReaderState, Status, TOO_SMALL,
        UNSUPPORTED, Value,
    },
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod pcsc;
#[cfg(windows)]
#[path = "smartcard/windows.rs"]
mod pcsc;
#[cfg(test)]
mod tests;

#[cfg(target_os = "linux")]
type Native = std::ffi::c_long;
#[cfg(windows)]
type Native = usize;
type CardResult<T> = Result<T, u32>;
const CANCELLED: u32 = 0x80100002;
const INVALID_HANDLE: u32 = 0x80100003;
const INVALID_PARAMETER: u32 = 0x80100004;
const NO_MEMORY: u32 = 0x80100006;
const TIMEOUT: u32 = 0x8010000a;
const PROTOCOL_MISMATCH: u32 = 0x8010000f;
const INVALID_ATR: u32 = 0x80100015;
const INVALID_VALUE: u32 = 0x80100011;

pub(super) trait Backend {
    fn establish(&self, scope: u32) -> CardResult<Native>;
    fn release(&self, context: Native) -> CardResult<()>;
    fn validate(&self, _: Native) -> CardResult<()> {
        Err(UNSUPPORTED)
    }
    fn list(&self, _: Native, _: bool, _: &[String]) -> CardResult<Vec<String>> {
        Err(UNSUPPORTED)
    }
    fn changes(&self, context: Native, readers: &[ReaderState]) -> CardResult<Vec<ReaderEvent>>;
    fn connect(
        &self,
        context: Native,
        reader: &str,
        share: u32,
        protocols: u32,
    ) -> CardResult<(Native, u32)>;
    fn reconnect(&self, _: Native, _: u32, _: u32, _: u32) -> CardResult<u32> {
        Err(UNSUPPORTED)
    }
    fn disposition(&self, card: Native, action: Action, disposition: u32) -> CardResult<()>;
    fn status(&self, _: Native) -> CardResult<Status> {
        Err(UNSUPPORTED)
    }
    fn transmit(&self, _: Native, _: u32, _: &[u8], _: usize) -> CardResult<Vec<u8>> {
        Err(UNSUPPORTED)
    }
    fn attribute(&self, _: Native, _: u32) -> CardResult<Vec<u8>> {
        Err(UNSUPPORTED)
    }
    fn set_attribute(&self, _: Native, _: u32, _: &[u8]) -> CardResult<()> {
        Err(UNSUPPORTED)
    }
    fn control(&self, _: Native, _: u32, _: &[u8], _: usize) -> CardResult<Vec<u8>> {
        Err(UNSUPPORTED)
    }
}

struct Connected {
    context: u32,
    native: Native,
    transmissions: u32,
}

struct Wait {
    response: Completion,
    context: u32,
    readers: Vec<ReaderState>,
    until: Option<Instant>,
}

type CacheKey = ([u8; 16], String);
pub(super) struct SmartCard<B: Backend = pcsc::Api> {
    api: B,
    generation: Option<u64>,
    next: u32,
    contexts: BTreeMap<u32, Native>,
    cards: BTreeMap<u32, Connected>,
    waits: Vec<Wait>,
    cancelled: Vec<DriveCompletion>,
    cache: BTreeMap<CacheKey, (u32, Vec<u8>)>,
}

impl SmartCard {
    pub(super) fn new() -> Option<Self> {
        Some(Self::with_api(pcsc::Api::load()?))
    }
}

impl<B: Backend> Drop for SmartCard<B> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<B: Backend> SmartCard<B> {
    fn with_api(api: B) -> Self {
        Self {
            api,
            generation: None,
            next: 0,
            contexts: BTreeMap::new(),
            cards: BTreeMap::new(),
            waits: Vec::new(),
            cancelled: Vec::new(),
            cache: BTreeMap::new(),
        }
    }

    fn clear(&mut self) {
        for (_, card) in std::mem::take(&mut self.cards) {
            let _ = self.api.disposition(card.native, Action::Disconnect, 0);
        }
        for (_, context) in std::mem::take(&mut self.contexts) {
            let _ = self.api.release(context);
        }
        for wait in self.waits.drain(..) {
            self.cancelled.push(wait.response.complete(Err(CANCELLED)));
        }
        self.cache.clear();
    }

    fn context(&self, id: u32) -> CardResult<Native> {
        self.contexts.get(&id).copied().ok_or(INVALID_HANDLE)
    }

    fn card(&self, key: Card) -> CardResult<&Connected> {
        self.cards
            .get(&key.id)
            .filter(|c| c.context == key.context)
            .ok_or(INVALID_HANDLE)
    }

    fn identifier(&mut self) -> CardResult<u32> {
        self.next = self.next.checked_add(1).ok_or(NO_MEMORY)?;
        Ok(self.next)
    }

    pub(super) fn handle(&mut self, request: &DriveRequest) -> Option<DriveCompletion> {
        let Ok((call, response)) = smartcard::decode(request) else {
            return Some(DriveCompletion {
                generation: request.generation,
                device_id: request.device_id,
                completion_id: request.completion_id,
                status: 0xc000000d,
                data: vec![0; 4],
            });
        };
        if self
            .generation
            .replace(request.generation)
            .is_some_and(|old| old != request.generation)
        {
            self.clear();
        }
        if let Call::Changes {
            context,
            timeout,
            readers,
            masks,
        } = call
        {
            let changes = self.changes(context, &readers, &masks);
            if matches!(changes, Err(TIMEOUT)) && timeout != 0 {
                if self.waits.len() >= 16 {
                    return Some(response.complete(Err(NO_MEMORY)));
                }
                let until = (timeout != u32::MAX)
                    .then(|| Instant::now() + Duration::from_millis(u64::from(timeout)));
                self.waits.push(Wait {
                    context,
                    response,
                    readers,
                    until,
                });
                return None;
            }
            return Some(response.complete(changes));
        }
        Some(response.complete(self.execute(call)))
    }

    pub(super) fn poll(&mut self) -> Vec<DriveCompletion> {
        let mut out = std::mem::take(&mut self.cancelled);
        for wait in std::mem::take(&mut self.waits) {
            let result = self.changes(wait.context, &wait.readers, &[]);
            if matches!(result, Err(TIMEOUT)) && wait.until.is_none_or(|end| Instant::now() < end) {
                self.waits.push(wait);
            } else {
                out.push(wait.response.complete(result));
            }
        }
        out
    }

    fn changes(
        &self,
        context: u32,
        readers: &[ReaderState],
        masks: &[AtrMask],
    ) -> CardResult<Value> {
        let mut states = self.api.changes(self.context(context)?, readers)?;
        for state in &mut states {
            if masks.iter().any(|m| {
                m.value.len() == state.atr.len()
                    && !m.value.is_empty()
                    && m.value
                        .iter()
                        .zip(&state.atr)
                        .zip(&m.mask)
                        .all(|((&expected, &actual), &mask)| (expected ^ actual) & mask == 0)
            }) {
                state.event |= 0x40; // SCARD_STATE_ATRMATCH
            }
        }
        Ok(Value::Changes(states))
    }

    fn cancel(&mut self, context: u32) {
        for wait in self.waits.extract_if(.., |w| w.context == context) {
            self.cancelled.push(wait.response.complete(Err(CANCELLED)));
        }
    }

    fn execute(&mut self, call: Call) -> CardResult<Value> {
        match call {
            Call::AccessStarted => {
                let service = self.api.establish(0)?;
                self.api.release(service)?;
            }
            Call::Establish(scope) => {
                if self.contexts.len() >= 32 {
                    return Err(NO_MEMORY);
                }
                let id = self.identifier()?;
                self.contexts.insert(id, self.api.establish(scope)?);
                return Ok(Value::Context(id));
            }
            Call::Release(id) => {
                let context = self.context(id)?;
                self.cancel(id);
                self.cards.retain(|_, card| {
                    if card.context != id {
                        return true;
                    }
                    let _ = self.api.disposition(card.native, Action::Disconnect, 0);
                    false
                });
                self.api.release(context)?;
                self.contexts.remove(&id);
            }
            Call::Validate(id) => self.api.validate(self.context(id)?)?,
            Call::Cancel(id) => {
                self.context(id)?;
                self.cancel(id);
            }
            Call::List {
                context,
                groups,
                filter,
            } => {
                return self
                    .api
                    .list(self.context(context)?, groups, &filter)
                    .map(Value::Names);
            }
            Call::Connect {
                context,
                reader,
                share,
                protocols,
            } => {
                if self.cards.len() >= 64 {
                    return Err(NO_MEMORY);
                }
                let id = self.identifier()?;
                let (native, protocol) =
                    self.api
                        .connect(self.context(context)?, &reader, share, protocols)?;
                self.cards.insert(
                    id,
                    Connected {
                        context,
                        native,
                        transmissions: 0,
                    },
                );
                return Ok(Value::Connected(Card { context, id }, protocol));
            }
            Call::Reconnect {
                card,
                share,
                protocols,
                initialization,
            } => {
                return self
                    .api
                    .reconnect(self.card(card)?.native, share, protocols, initialization)
                    .map(Value::Number);
            }
            Call::Disposition {
                card,
                action,
                disposition,
            } => {
                self.api
                    .disposition(self.card(card)?.native, action, disposition)?;
                if action == Action::Disconnect {
                    self.cards.remove(&card.id);
                }
            }
            Call::Status(card) => {
                return self.api.status(self.card(card)?.native).map(Value::Status);
            }
            Call::Count(card) => return Ok(Value::Number(self.card(card)?.transmissions)),
            Call::Transmit {
                card,
                protocol,
                data,
                capacity,
            } => {
                if !matches!(protocol, 1 | 2) {
                    return Err(PROTOCOL_MISMATCH);
                }
                if data.is_empty() {
                    return Err(INVALID_PARAMETER);
                }
                if capacity < 2 {
                    return Err(TOO_SMALL);
                }
                let response =
                    self.api
                        .transmit(self.card(card)?.native, protocol, &data, capacity)?;
                if let Some(connection) = self.cards.get_mut(&card.id) {
                    connection.transmissions = connection.transmissions.wrapping_add(1);
                }
                return Ok(Value::Bytes(response));
            }
            Call::GetAttribute { card, id } => {
                return self
                    .api
                    .attribute(self.card(card)?.native, id)
                    .map(Value::Bytes);
            }
            Call::SetAttribute { card, id, data } => {
                self.api.set_attribute(self.card(card)?.native, id, &data)?
            }
            Call::Control {
                card,
                code,
                data,
                capacity,
            } => {
                // Only FILE_DEVICE_SMARTCARD, METHOD_BUFFERED, FILE_ANY_ACCESS.
                if code & 0xffff_c003 != 0x0031_0000 {
                    return Err(UNSUPPORTED);
                }
                return self
                    .api
                    .control(self.card(card)?.native, code, &data, capacity)
                    .map(Value::Bytes);
            }
            Call::ReadCache {
                context,
                id,
                name,
                freshness,
            } => {
                self.context(context)?;
                let (stored, data) = self.cache.get(&(id, name)).ok_or(0x80100070u32)?;
                if *stored < freshness {
                    return Err(0x80100071);
                }
                return Ok(Value::Bytes(data.clone()));
            }
            Call::WriteCache {
                context,
                id,
                name,
                freshness,
                data,
            } => {
                self.context(context)?;
                let key = (id, name);
                if self.cache.len() >= 64 && !self.cache.contains_key(&key) {
                    return Err(NO_MEMORY);
                }
                self.cache.insert(key, (freshness, data));
            }
            Call::Changes { .. } | Call::Unsupported => return Err(UNSUPPORTED),
        }
        Ok(Value::Success)
    }
}
