use super::*;
use rustterm::i18n::messages as i18n_key;
use std::borrow::Cow;

struct EditCommand {
    arguments: Vec<Vec<u8>>,
    key: Vec<u8>,
    expected: ExpectedReply,
    rejection: &'static str,
}

impl EditCommand {
    fn add_entry(key: Vec<u8>, arguments: Vec<Vec<u8>>) -> Self {
        Self {
            arguments,
            key,
            expected: ExpectedReply::Nonzero,
            rejection: i18n_key::REDIS_ENTRY_ALREADY_EXISTS,
        }
    }

    fn replace_entry(
        script: &'static str,
        key: Vec<u8>,
        entry: Vec<u8>,
        original: &[u8],
        replacement: Vec<u8>,
    ) -> Self {
        Self {
            arguments: vec![
                b"EVAL".to_vec(),
                script.as_bytes().to_vec(),
                b"1".to_vec(),
                key.clone(),
                entry,
                original.to_vec(),
                replacement,
            ],
            key,
            expected: ExpectedReply::Nonzero,
            rejection: i18n_key::REDIS_THE_KEY_CHANGED_OR_EXPIRED_REFRESH_AND_TRY_AGAIN,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditSurface {
    Header,
    Value,
    Form,
}

impl EditAction {
    pub(super) fn surface(&self) -> EditSurface {
        match self {
            Self::Rename | Self::Ttl(_) => EditSurface::Header,
            Self::String | Self::Hash(Some(_)) | Self::List(Some(_)) | Self::ZSet(Some(_)) => {
                EditSurface::Value
            }
            Self::Create(_)
            | Self::Hash(None)
            | Self::List(None)
            | Self::Set
            | Self::ZSet(None)
            | Self::Stream => EditSurface::Form,
        }
    }

    /// Name, value and extra fields that hold Redis bytes (rather than numeric parameters).
    pub(super) fn text_fields(&self) -> [bool; 3] {
        [
            matches!(self, Self::Create(_) | Self::Rename),
            !matches!(self, Self::Rename | Self::Ttl(_) | Self::ZSet(Some(_))),
            matches!(
                self,
                Self::Create(DataKind::Hash | DataKind::Stream) | Self::Hash(None) | Self::Stream
            ),
        ]
    }
}

impl Editor {
    fn new(
        action: EditAction,
        initial: [&str; 3],
        window: &mut Window,
        cx: &mut Context<RedisView>,
    ) -> Result<Self, &'static str> {
        let fields = action.text_fields();
        let mut drafts = initial.map(Cow::Borrowed);
        let encoding = if initial
            .iter()
            .enumerate()
            .all(|(index, text)| !fields[index] || value::literal(text, index == 1))
        {
            value::EditEncoding::Text
        } else {
            let encoding = value::EditEncoding::Escaped;
            for (index, text) in initial.into_iter().enumerate() {
                if fields[index] {
                    drafts[index] = Cow::Owned(encoding.encode(text.as_bytes(), index == 1)?);
                }
            }
            encoding
        };
        let [name, value, extra] = [0, 1, 2].map(|index| {
            cx.new(|cx| {
                let mut input = TextInput::new(
                    [
                        i18n_key::REDIS_KEY,
                        i18n_key::CONNECTIONS_VALUE,
                        i18n_key::REDIS_FIELD_OR_SCORE,
                    ][index],
                    false,
                    cx,
                );
                input.set_compact(true, cx);
                input.set_literal(
                    index == 1 && fields[index] && encoding == value::EditEncoding::Text,
                    cx,
                );
                input.set_value(&drafts[index], cx);
                input
            })
        });
        let subscriptions = [&name, &value, &extra]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, source, event, cx| {
                    // A parked draft can still have a queued Submit from before a tab switch.
                    let Some(editor) = &this.doc.editor else {
                        return;
                    };
                    if source != editor.name && source != editor.value && source != editor.extra {
                        return;
                    }
                    match event {
                        InputEvent::Submit => this.save_editor(cx),
                        InputEvent::Rejected(message) => {
                            this.error = Some((*message).into());
                            cx.notify();
                        }
                        InputEvent::Changed => {
                            if matches!(editor.action, EditAction::Ttl(_)) {
                                cx.notify();
                            }
                        }
                    }
                })
            })
            .collect();
        let initial = match &action {
            EditAction::Create(_) | EditAction::Rename => &name,
            EditAction::ZSet(Some(_)) => &extra,
            _ => &value,
        };
        initial.read(cx).focus_handle().focus(window, cx);
        if action.surface() == EditSurface::Header {
            initial.update(cx, |input, cx| input.select_all(cx));
        }
        Ok(Self {
            action,
            encoding,
            name,
            value,
            extra,
            _subscriptions: subscriptions,
        })
    }
}

impl RedisView {
    pub(super) fn set_editor_read_only(&self, read_only: bool, cx: &mut Context<Self>) {
        if let Some(editor) = &self.doc.editor {
            for input in [&editor.name, &editor.value, &editor.extra] {
                input.update(cx, |input, cx| input.set_read_only(read_only, cx));
            }
        }
    }

    pub(super) fn create_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_browse() {
            let draft = Editor::new(
                EditAction::Create(DataKind::String),
                ["", "", "field"],
                window,
                cx,
            );
            self.open_editor(draft, cx);
        }
    }

    pub(super) fn rename_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.doc.details.key.editable
            && self.available(cx)
            && let Some(key) = self.doc.selected_key.as_deref()
            && let Ok(name) = std::str::from_utf8(key)
        {
            let draft = Editor::new(EditAction::Rename, [name, "", ""], window, cx);
            self.open_editor(draft, cx);
        }
    }

    pub(super) fn edit_ttl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.available(cx)
            && let Some(info) = &self.doc.info
            && info.ttl_ms >= -1
        {
            let seconds = value::ttl_seconds(self.remaining_ttl_ms(info));
            if seconds == 0 {
                self.refresh_value(cx);
                return;
            }
            let draft = Editor::new(
                EditAction::Ttl(seconds),
                ["", &seconds.to_string(), ""],
                window,
                cx,
            );
            self.open_editor(draft, cx);
        }
    }

    pub(super) fn edit_value(&mut self, append: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.available(cx)
            && let Some((action, fields)) = self.value_draft(append)
        {
            let draft = Editor::new(action, fields, window, cx);
            self.open_editor(draft, cx);
            if !append && let (_, Some(position)) = self.entry_navigation() {
                self.doc
                    .row_scroll
                    .scroll_to_item(position, ScrollStrategy::Center);
            }
        }
    }

    fn value_draft(&self, append: bool) -> Option<(EditAction, [&str; 3])> {
        let data = &self.doc.info.as_ref()?.data;
        if append {
            let (action, extra) = match data {
                KeyData::Hash(_) => (EditAction::Hash(None), "field"),
                KeyData::List(_) => (EditAction::List(None), ""),
                KeyData::Set(_) => (EditAction::Set, ""),
                KeyData::ZSet(_) => (EditAction::ZSet(None), "0"),
                KeyData::Stream(_) => (EditAction::Stream, "field"),
                _ => return None,
            };
            return Some((action, ["", "", extra]));
        }
        if let KeyData::String(bytes) = data {
            if !self.doc.details.string.editable {
                return None;
            }
            return Some((
                EditAction::String,
                ["", std::str::from_utf8(bytes).ok()?, ""],
            ));
        }
        let row = self.doc.selected_row?;
        if !self.doc.details.entry(Some(row)).editable {
            return None;
        }
        match data {
            KeyData::Hash(rows) => {
                let entry = rows.get(row)?;
                let text = std::str::from_utf8(&entry.1).ok()?;
                Some((EditAction::Hash(Some(entry.clone())), ["", text, ""]))
            }
            KeyData::List(rows) => {
                let value = rows.get(row)?;
                let text = std::str::from_utf8(value).ok()?;
                let index = self.doc.detail_page.offset.checked_add(row as u64)?;
                Some((
                    EditAction::List(Some((index, value.clone()))),
                    ["", text, ""],
                ))
            }
            KeyData::ZSet(rows) => {
                let entry = rows.get(row)?;
                let score = std::str::from_utf8(&entry.1).ok()?;
                Some((EditAction::ZSet(Some(entry.clone())), ["", "", score]))
            }
            _ => None,
        }
    }

    fn open_editor(&mut self, draft: Result<Editor, &'static str>, cx: &mut Context<Self>) {
        match draft {
            Ok(editor) => {
                self.begin_edit(&editor.action, cx);
                self.doc.editor = Some(editor);
                self.reveal_tab();
                self.error = None;
            }
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }

    pub(super) fn cancel_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_none() {
            let creating = self
                .doc
                .editor
                .take()
                .is_some_and(|e| matches!(e.action, EditAction::Create(_)));
            if creating {
                self.dismiss_creation(cx);
            }
            self.error = None;
            self.focus.focus(window, cx);
            if self.doc.stale {
                self.load_document(false, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn set_edit_encoding(
        &mut self,
        encoding: value::EditEncoding,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let Some(editor) = &mut self.doc.editor else {
            return;
        };
        if editor.encoding == encoding {
            return;
        }
        let fields = editor.action.text_fields();
        let inputs = [&editor.name, &editor.value, &editor.extra];
        let result: Result<Vec<_>, _> = inputs
            .iter()
            .enumerate()
            .map(|(index, input)| {
                if fields[index] {
                    let bytes = editor.encoding.parse(input.read(cx).value())?;
                    encoding.encode(&bytes, index == 1).map(Some)
                } else {
                    Ok(None)
                }
            })
            .collect();
        let drafts = match result {
            Ok(drafts) => drafts,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        for (index, (input, draft)) in inputs.into_iter().zip(drafts).enumerate() {
            if let Some(draft) = draft {
                input.update(cx, |input, cx| {
                    input.set_literal(index == 1 && encoding == value::EditEncoding::Text, cx);
                    input.set_value(draft, cx);
                });
            }
        }
        editor.encoding = encoding;
        self.error = None;
        cx.notify();
    }

    pub(super) fn set_edit_kind(&mut self, kind: DataKind, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(editor) = &mut self.doc.editor else {
            return;
        };
        let EditAction::Create(previous) = editor.action else {
            return;
        };
        if previous == kind {
            return;
        }
        let previous_field = matches!(previous, DataKind::Hash | DataKind::Stream);
        let next_field = matches!(kind, DataKind::Hash | DataKind::Stream);
        if previous_field != next_field || (previous == DataKind::ZSet) != (kind == DataKind::ZSet)
        {
            let extra = if kind == DataKind::ZSet {
                "0".to_owned()
            } else if next_field {
                if editor.encoding == value::EditEncoding::Text {
                    "field".into()
                } else {
                    "\"field\"".into()
                }
            } else {
                String::new()
            };
            editor
                .extra
                .update(cx, |input, cx| input.set_value(extra, cx));
        }
        editor.action = EditAction::Create(kind);
        cx.notify();
    }

    // Existing value edits compare the original bytes on the server. A
    // metadata change or an append has no such baseline after invalidation.
    pub(super) fn review_required(&self) -> bool {
        self.doc.editor.as_ref().is_some_and(|editor| {
            (self.doc.stale
                || self
                    .doc
                    .info
                    .as_ref()
                    .is_some_and(|info| self.remaining_ttl_ms(info) == 0))
                && matches!(
                    editor.action,
                    EditAction::Rename
                        | EditAction::Ttl(_)
                        | EditAction::Set
                        | EditAction::Stream
                        | EditAction::Hash(None)
                        | EditAction::ZSet(None)
                        | EditAction::List(None)
                )
        })
    }

    pub(super) fn review_key(&mut self, cx: &mut Context<Self>) {
        if !self.can_browse() || !self.review_required() || self.input_composing(cx) {
            return;
        }
        let (Some(client), Some(key)) = (self.client.clone(), self.doc.selected_key.clone()) else {
            return;
        };
        let page = self.doc.detail_page.clone();
        let database = self.database;
        self.start(
            i18n_key::REDIS_READING_VALUE,
            async move {
                client
                    .inspect(database, &key, page)
                    .await
                    .map(Completion::Review)
            },
            cx,
        );
    }

    pub(super) fn finish_review(&mut self, info: KeyInfo) {
        if !self.review_required() {
            return;
        }
        let Some(key) = self.doc.selected_key.clone() else {
            return;
        };
        if self
            .doc
            .info
            .as_ref()
            .is_none_or(|prior| prior.kind != info.kind)
        {
            self.error = Some(i18n_key::REDIS_DRAFT_KEY_CHANGED.into());
            return;
        }
        if let Some(EditAction::Ttl(initial)) =
            self.doc.editor.as_mut().map(|editor| &mut editor.action)
        {
            *initial = value::ttl_seconds(info.ttl_ms);
        }
        self.update_detail(
            key,
            info,
            self.doc.detail_page.clone(),
            self.doc.detail_history.clone(),
        );
    }

    pub(super) fn save_blocker(&self, cx: &App) -> Option<&'static str> {
        self.request_blocker()
            .or(self
                .review_required()
                .then_some(i18n_key::REDIS_REVIEW_DRAFT))
            .or_else(|| {
                let editor = self.doc.editor.as_ref()?;
                if let Some(reason) = [&editor.name, &editor.value, &editor.extra]
                    .into_iter()
                    .find_map(|field| field.read(cx).submission_blocker())
                {
                    return Some(reason);
                }
                let EditAction::Ttl(initial) = editor.action else {
                    return None;
                };
                // PEXPIRE uses a new relative deadline even for the same numeric value.
                (editor.value.read(cx).value().parse::<i64>().ok() == Some(initial))
                    .then_some(i18n_key::SETTINGS_NO_CHANGES)
            })
    }

    pub(super) fn save_editor(&mut self, cx: &mut Context<Self>) {
        if self.save_blocker(cx).is_some() || self.window_state.is_locked() {
            return;
        }
        let result = self.editor_command(cx);
        match result {
            Ok(command) => self.mutate(
                command.arguments,
                Some(command.key),
                command.expected,
                command.rejection,
                cx,
            ),
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    fn editor_command(&self, cx: &App) -> Result<EditCommand, &'static str> {
        let editor = self
            .doc
            .editor
            .as_ref()
            .ok_or(i18n_key::REDIS_NO_VALUE_IS_BEING_EDITED)?;
        let text = editor.value.read(cx).value();
        let extra = editor.extra.read(cx).value();
        let current = || {
            self.doc
                .selected_key
                .clone()
                .ok_or(i18n_key::REDIS_SELECT_A_KEY_FIRST)
        };
        let normal = i18n_key::REDIS_THE_KEY_CHANGED_OR_EXPIRED_REFRESH_AND_TRY_AGAIN;
        let mut expected = ExpectedReply::Any;
        let mut rejection = normal;
        let (args, key) = match &editor.action {
            EditAction::Create(kind) => {
                let key = editor.encoding.parse(editor.name.read(cx).value())?;
                let data = editor.encoding.parse(text)?;
                let (command, values) = match kind {
                    DataKind::String => (b"SET".to_vec(), vec![data]),
                    DataKind::Hash => (b"HSET".to_vec(), vec![editor.encoding.parse(extra)?, data]),
                    DataKind::List => (b"RPUSH".to_vec(), vec![data]),
                    DataKind::Set => (b"SADD".to_vec(), vec![data]),
                    DataKind::ZSet => (b"ZADD".to_vec(), vec![score(extra)?, data]),
                    DataKind::Stream => (
                        b"XADD".to_vec(),
                        vec![b"*".to_vec(), editor.encoding.parse(extra)?, data],
                    ),
                };
                // Creation is atomic and refuses to change an existing key. Keep
                // the script constant; all user bytes remain separate arguments.
                let args = if matches!(kind, DataKind::String) {
                    expected = ExpectedReply::Present;
                    vec![command, key.clone(), values[0].clone(), b"NX".to_vec()]
                } else {
                    let mut args = vec![
                        b"EVAL".to_vec(),
                        rustterm::redis::CREATE_SCRIPT.as_bytes().to_vec(),
                        b"1".to_vec(),
                        key.clone(),
                        command,
                    ];
                    args.extend(values);
                    expected = ExpectedReply::Nonzero;
                    args
                };
                rejection = i18n_key::REDIS_THAT_KEY_ALREADY_EXISTS_CHOOSE_A_DIFFERENT_NAME;
                (args, key)
            }
            EditAction::Rename => {
                let key = editor.encoding.parse(editor.name.read(cx).value())?;
                expected = ExpectedReply::Nonzero;
                rejection = i18n_key::REDIS_THAT_KEY_ALREADY_EXISTS_CHOOSE_A_DIFFERENT_NAME;
                (vec![b"RENAMENX".to_vec(), current()?, key.clone()], key)
            }
            EditAction::Ttl(_) => {
                let key = current()?;
                let seconds = text
                    .parse::<i64>()
                    .map_err(|_| i18n_key::REDIS_TTL_MUST_BE_A_POSITIVE_NUMBER_OF_SECONDS_OR_1)?;
                let args = if seconds == -1 {
                    vec![b"PERSIST".to_vec(), key.clone()]
                } else if seconds > 0 {
                    let ms = seconds
                        .checked_mul(1000)
                        .ok_or(i18n_key::REDIS_TTL_IS_TOO_LARGE)?;
                    expected = ExpectedReply::Nonzero;
                    vec![
                        b"PEXPIRE".to_vec(),
                        key.clone(),
                        ms.to_string().into_bytes(),
                    ]
                } else {
                    return Err(i18n_key::REDIS_TTL_MUST_BE_A_POSITIVE_NUMBER_OF_SECONDS_OR_1);
                };
                (args, key)
            }
            EditAction::String => {
                let key = current()?;
                let Some(KeyInfo {
                    data: KeyData::String(original),
                    ..
                }) = &self.doc.info
                else {
                    return Err(normal);
                };
                expected = ExpectedReply::Nonzero;
                (
                    vec![
                        b"EVAL".to_vec(),
                        rustterm::redis::SAVE_STRING_SCRIPT.as_bytes().to_vec(),
                        b"1".to_vec(),
                        key.clone(),
                        original.clone(),
                        editor.encoding.parse(text)?,
                    ],
                    key,
                )
            }
            EditAction::Hash(Some((field, original))) => {
                return Ok(EditCommand::replace_entry(
                    rustterm::redis::SAVE_HASH_SCRIPT,
                    current()?,
                    field.clone(),
                    original,
                    editor.encoding.parse(text)?,
                ));
            }
            EditAction::Hash(None) => {
                let key = current()?;
                let args = vec![
                    b"HSETNX".to_vec(),
                    key.clone(),
                    editor.encoding.parse(extra)?,
                    editor.encoding.parse(text)?,
                ];
                return Ok(EditCommand::add_entry(key, args));
            }
            EditAction::List(Some((index, original))) => {
                return Ok(EditCommand::replace_entry(
                    rustterm::redis::SAVE_LIST_SCRIPT,
                    current()?,
                    index.to_string().into_bytes(),
                    original,
                    editor.encoding.parse(text)?,
                ));
            }
            EditAction::List(None) => {
                let key = current()?;
                (
                    vec![b"RPUSH".to_vec(), key.clone(), editor.encoding.parse(text)?],
                    key,
                )
            }
            EditAction::Set => {
                let key = current()?;
                let args = vec![b"SADD".to_vec(), key.clone(), editor.encoding.parse(text)?];
                return Ok(EditCommand::add_entry(key, args));
            }
            EditAction::ZSet(Some((member, original))) => {
                return Ok(EditCommand::replace_entry(
                    rustterm::redis::SAVE_ZSET_SCRIPT,
                    current()?,
                    member.clone(),
                    original,
                    score(extra)?,
                ));
            }
            EditAction::ZSet(None) => {
                let key = current()?;
                let args = vec![
                    b"ZADD".to_vec(),
                    key.clone(),
                    b"NX".to_vec(),
                    score(extra)?,
                    editor.encoding.parse(text)?,
                ];
                return Ok(EditCommand::add_entry(key, args));
            }
            EditAction::Stream => {
                let key = current()?;
                (
                    vec![
                        b"XADD".to_vec(),
                        key.clone(),
                        b"*".to_vec(),
                        editor.encoding.parse(extra)?,
                        editor.encoding.parse(text)?,
                    ],
                    key,
                )
            }
        };
        Ok(EditCommand {
            arguments: args,
            key,
            expected,
            rejection,
        })
    }

    pub(super) fn delete_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.available(cx) {
            return;
        }
        let Some(key) = self.doc.selected_key.clone() else {
            return;
        };
        self.confirm_delete(
            vec![b"DEL".to_vec(), key],
            None,
            i18n_key::REDIS_DELETE_THIS_REDIS_KEY,
            window,
            cx,
        );
    }

    pub(super) fn delete_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.available(cx) {
            return;
        }
        let (Some(info), Some(key), Some(row)) = (
            &self.doc.info,
            self.doc.selected_key.clone(),
            self.doc.selected_row,
        ) else {
            return;
        };
        let operation = match &info.data {
            KeyData::Hash(rows) => rows
                .get(row)
                .map(|(field, _)| (b"HDEL".as_slice(), field.clone())),
            KeyData::Set(rows) => rows
                .get(row)
                .map(|member| (b"SREM".as_slice(), member.clone())),
            KeyData::ZSet(rows) => rows
                .get(row)
                .map(|(member, _)| (b"ZREM".as_slice(), member.clone())),
            KeyData::Stream(rows) => rows
                .get(row)
                .map(|entry| (b"XDEL".as_slice(), entry.id.clone())),
            _ => None,
        };
        if let Some((command, member)) = operation {
            self.confirm_delete(
                vec![command.to_vec(), key.clone(), member],
                Some(key),
                i18n_key::REDIS_DELETE_THIS_REDIS_ENTRY,
                window,
                cx,
            );
        }
    }

    fn confirm_delete(
        &mut self,
        args: Vec<Vec<u8>>,
        key: Option<Vec<u8>>,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        self.native_pending = true;
        let generation = self.generation;
        let answer = window.prompt(
            PromptLevel::Warning,
            tr(title),
            Some(tr(i18n_key::REDIS_THIS_CHANGE_CANNOT_BE_UNDONE)),
            &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_DELETE)],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let confirmed = answer.await == Ok(1);
            let _ = this.update(cx, |this, cx| {
                let confirmed = confirmed && permit.is_valid();
                drop(permit);
                this.native_pending = false;
                if confirmed && generation == this.generation && !this.closed {
                    this.mutate(args, key, ExpectedReply::Any, "", cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn copy_value(&mut self, cx: &mut Context<Self>) {
        if self.window_state.is_locked() {
            return;
        }
        let Some(info) = &self.doc.info else { return };
        let bytes = match &info.data {
            KeyData::String(bytes) => Some(bytes.as_slice()),
            KeyData::Hash(rows) => self
                .doc
                .selected_row
                .and_then(|row| rows.get(row))
                .map(|(_, value)| value.as_slice()),
            KeyData::List(rows) | KeyData::Set(rows) => self
                .doc
                .selected_row
                .and_then(|row| rows.get(row))
                .map(Vec::as_slice),
            KeyData::ZSet(rows) => self
                .doc
                .selected_row
                .and_then(|row| rows.get(row))
                .map(|(member, _)| member.as_slice()),
            _ => None,
        };
        if let Some(bytes) = bytes {
            if let Ok(text) = std::str::from_utf8(bytes) {
                crate::app::clipboard::write(cx, ClipboardItem::new_string(text.to_owned()));
                let message = if value::partial_string(info, &self.doc.detail_page) {
                    i18n_key::REDIS_PAGE_COPIED
                } else {
                    i18n_key::REDIS_VALUE_COPIED
                };
                self.show_success(message, cx);
            } else {
                self.error = Some(i18n_key::REDIS_BINARY_VALUES_CANNOT_BE_COPIED_AS_TEXT.into());
            }
        }
        cx.notify();
    }
}

fn score(text: &str) -> Result<Vec<u8>, &'static str> {
    let score = text
        .parse::<f64>()
        .map_err(|_| i18n_key::REDIS_ENTER_A_FINITE_NUMERIC_SCORE)?;
    if !score.is_finite() {
        return Err(i18n_key::REDIS_ENTER_A_FINITE_NUMERIC_SCORE);
    }
    Ok(text.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::super::tests::redis_pane;
    use super::*;

    #[gpui::test]
    fn adding_an_entry_never_overwrites_a_duplicate_or_drops_the_draft(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            for (kind, data, expected) in [
                (
                    KeyType::Hash,
                    KeyData::Hash(vec![(b"field".to_vec(), vec![])]),
                    vec!["HSETNX", "k", "field", "new"],
                ),
                (
                    KeyType::ZSet,
                    KeyData::ZSet(vec![(b"new".to_vec(), b"4".to_vec())]),
                    vec!["ZADD", "k", "NX", "0", "new"],
                ),
                (
                    KeyType::Set,
                    KeyData::Set(vec![b"new".to_vec()]),
                    vec!["SADD", "k", "new"],
                ),
            ] {
                view.update_detail(
                    b"k".to_vec(),
                    KeyInfo {
                        kind,
                        data,
                        ttl_ms: -1,
                        length: 1,
                        next: None,
                    },
                    PageRequest::default(),
                    vec![],
                );
                view.edit_value(true, window, cx);
                let input = view.doc.editor.as_ref().unwrap().value.clone();
                input.update(cx, |input, cx| input.set_value("new", cx));
                let command = view.editor_command(cx).unwrap();
                assert_eq!(
                    command.arguments,
                    expected.into_iter().map(str::as_bytes).collect::<Vec<_>>()
                );
                assert!(matches!(command.expected, ExpectedReply::Nonzero));
                view.complete(
                    Completion::Mutation {
                        key: Some(command.key),
                        accepted: false,
                        rejection: command.rejection,
                    },
                    cx,
                );
                assert!(view.error.is_some());
                assert_eq!(
                    view.doc.editor.as_ref().unwrap().value.read(cx).value(),
                    "new"
                );
                view.cancel_editor(window, cx);
            }
        });
    }

    #[gpui::test]
    fn empty_hash_value_is_compared_and_a_conflict_keeps_the_draft(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            let key = b"hash\0key".to_vec();
            let field = vec![0xff, 0];
            view.update_detail(
                key.clone(),
                KeyInfo {
                    kind: KeyType::Hash,
                    ttl_ms: -1,
                    length: 1,
                    data: KeyData::Hash(vec![(field.clone(), vec![])]),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.doc.selected_row = Some(0);
            view.edit_value(false, window, cx);
            let input = view.doc.editor.as_ref().unwrap().value.clone();
            input.update(cx, |input, cx| input.set_value("updated", cx));
            let command = view.editor_command(cx).unwrap();
            assert_eq!(command.arguments[0], b"EVAL");
            assert_eq!(
                &command.arguments[2..],
                &[b"1".to_vec(), key, field, vec![], b"updated".to_vec()]
            );
            assert!(matches!(command.expected, ExpectedReply::Nonzero));
            view.complete(
                Completion::Mutation {
                    key: Some(command.key),
                    accepted: false,
                    rejection: command.rejection,
                },
                cx,
            );
            assert!(view.error.is_some());
            assert_eq!(
                view.doc.editor.as_ref().unwrap().value.read(cx).value(),
                "updated"
            );
        });
    }

    #[gpui::test]
    fn editing_targets_only_the_selected_entry_and_preserves_binary_identity(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.update_detail(
                b"scores".to_vec(),
                KeyInfo {
                    kind: KeyType::ZSet,
                    ttl_ms: 999,
                    length: 1,
                    data: KeyData::ZSet(vec![(vec![0xff], b"42".to_vec())]),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );

            view.edit_value(false, window, cx);
            assert!(view.doc.editor.is_none());
            view.doc.selected_row = Some(0);
            view.edit_value(false, window, cx);
            let draft = view.doc.editor.as_ref().unwrap();
            assert_eq!(draft.extra.read(cx).value(), "42");
            draft.extra.update(cx, |field, cx| field.set_value("3", cx));
            let command = view.editor_command(cx).unwrap();
            assert_eq!(command.arguments[0], b"EVAL");
            assert_eq!(
                &command.arguments[2..],
                &[
                    b"1".to_vec(),
                    b"scores".to_vec(),
                    vec![0xff],
                    b"42".to_vec(),
                    b"3".to_vec(),
                ]
            );
            assert!(matches!(command.expected, ExpectedReply::Nonzero));
            view.cancel_editor(window, cx);
            view.edit_ttl(window, cx);
            let draft = view.doc.editor.as_ref().unwrap();
            assert_eq!(draft.value.read(cx).value(), "1");
            assert_eq!(view.save_blocker(cx), Some(i18n_key::SETTINGS_NO_CHANGES));
            draft.value.update(cx, |input, cx| input.set_value("2", cx));
            assert_eq!(view.save_blocker(cx), None);
            let command = view.editor_command(cx).unwrap();
            assert_eq!(
                command.arguments,
                [b"PEXPIRE".to_vec(), b"scores".to_vec(), b"2000".to_vec()]
            );
        });
    }

    #[gpui::test]
    fn reconnect_keeps_the_editor_filter_database_and_unsubmitted_command(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        let launch = RedisLaunch {
            config: RedisConfig {
                host: "127.0.0.1".into(),
                port: 0,
                ..Default::default()
            },
            secret: None,
            sentinel_secret: None,
            ssh: None,
        };
        view.update_in(cx, |view, window, cx| {
            view.restore_position(
                &rustterm::config::PanePosition {
                    database: Some(7),
                    key_pattern: Some("demo:*".into()),
                    ..Default::default()
                },
                cx,
            );
            view.console
                .input
                .update(cx, |input, cx| input.set_value("GET demo:key", cx));
            let draft = Editor::new(
                EditAction::Create(DataKind::String),
                ["demo:key", "draft", ""],
                window,
                cx,
            );
            view.open_editor(draft, cx);
            view.disconnect(cx);
            view.reconnect("Cache".into(), launch, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.database, 7);
            assert_eq!(view.database_input.read(cx).value(), "7");
            assert_eq!(view.lookup.input.read(cx).value(), "demo:*");
            assert_eq!(view.console.input.read(cx).value(), "GET demo:key");
            assert!(view.console.history.is_empty());
            let editor = view.doc.editor.as_ref().expect("retain unsaved changes");
            assert_eq!(editor.name.read(cx).value(), "demo:key");
            assert_eq!(editor.value.read(cx).value(), "draft");
            assert!(!editor.value.read(cx).is_read_only());
        });
    }

    fn draft_key(view: &mut RedisView, window: &mut Window, cx: &mut Context<RedisView>) {
        view.state = ConnectionState::Connected;
        view.update_detail(
            b"item".to_vec(),
            KeyInfo {
                kind: KeyType::String,
                ttl_ms: -1,
                length: 3,
                data: KeyData::String(b"old".to_vec()),
                next: None,
            },
            PageRequest::default(),
            vec![],
        );
        view.edit_ttl(window, cx);
        view.doc
            .editor
            .as_ref()
            .unwrap()
            .value
            .update(cx, |input, cx| input.set_value("120", cx));
        view.tabs.invalidate(&mut view.doc, |_| true);
    }

    #[gpui::test]
    fn escaping_a_report_filter_and_closing_the_dock_preserves_key_edits(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(gpui::px(950.), gpui::px(650.)));
        view.update_in(cx, |view, window, cx| {
            view.set_layout_size((950., 650.), cx);
            draft_key(view, window, cx);
            view.select_section(operations::Section::Server, window, cx);
            view.open_search(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("used_memory");
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            let editor = view
                .doc
                .editor
                .as_ref()
                .expect("Esc in report must not cancel edits");
            assert_eq!(editor.value.read(cx).value(), "120");
            assert!(!view.tool_visible());
        });
    }

    #[gpui::test]
    fn ttl_review_compares_the_draft_with_the_new_deadline(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        let (client, _server) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, window, cx| {
            draft_key(view, window, cx);
            view.client = Some(client);
            let mut changed = view.doc.info.clone().unwrap();
            changed.ttl_ms = 120_000;
            view.finish_review(changed);
            let input = view.doc.editor.as_ref().unwrap().value.clone();
            assert_eq!(input.read(cx).value(), "120");
            assert_eq!(view.save_blocker(cx), Some(i18n_key::SETTINGS_NO_CHANGES));
            input.update(cx, |input, cx| input.set_value("-1", cx));
            assert_eq!(view.save_blocker(cx), None);
            assert_eq!(view.editor_command(cx).unwrap().arguments[0], b"PERSIST");
        });
    }

    #[gpui::test]
    fn rejected_ttl_paste_cannot_save_the_previous_deadline(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        let (client, _server) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, window, cx| {
            window.activate_window();
            draft_key(view, window, cx);
            view.client = Some(client);
            view.finish_review(view.doc.info.clone().unwrap());
            assert!(view.save_blocker(cx).is_none());
        });
        cx.run_until_parked();
        crate::app::text_input::paste_oversized_text(cx);
        view.update_in(cx, |view, _, cx| {
            assert!(view.error.is_some());
            view.save_editor(cx);
            assert!(view.busy.is_none(), "sent the old TTL");
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("90");
        view.read_with(cx, |view, cx| assert!(view.save_blocker(cx).is_none()));
    }

    #[gpui::test]
    fn invalidated_key_metadata_must_be_reviewed_before_save(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        let (client, _server) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, window, cx| {
            draft_key(view, window, cx);
            view.client = Some(client);
            view.save_editor(cx);
            assert!(view.busy.is_none(), "TTL would overwrite the new key");
            assert!(
                view.error.is_none(),
                "the visible review reminder must not be repeated as an error"
            );
            assert_eq!(
                view.doc.editor.as_ref().unwrap().value.read(cx).value(),
                "120"
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("redis-review-key").is_some());
    }

    #[gpui::test]
    fn dismissing_an_invalidated_key_edit_fetches_the_current_value(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        let (client, _server) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, window, cx| {
            draft_key(view, window, cx);
            view.client = Some(client);
            view.cancel_editor(window, cx);
            assert_eq!(view.pending_key(), Some(b"item".as_slice()));
            view.disconnect(cx);
        });
    }
}
