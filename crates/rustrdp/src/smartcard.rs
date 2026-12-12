//! MS-RDPESC and MS-RPCE 2.2.6 NDR32 messages for RDPDR smart-card devices.
//! The host owns PC/SC resources and maps them to opaque per-session identifiers.
//! Card commands and responses can be sensitive and do not implement Debug.

mod decode;
mod encode;
#[cfg(test)]
mod tests;

use crate::{DriveCompletion, DriveRequest, Error, Result, wire::Reader};
pub use decode::decode;

/// Maximum input or output bytes in one smart-card transfer.
pub const MAX_TRANSFER: usize = 66_560;
/// SCARD_E_UNSUPPORTED_FEATURE.
pub const UNSUPPORTED: u32 = 0x8010_0022;
/// SCARD_E_INSUFFICIENT_BUFFER.
pub const TOO_SMALL: u32 = 0x8010_0008;

/// Session-local card handle and its owning context.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Card {
    /// Opaque context identifier in this RDPDR session.
    pub context: u32,
    /// Opaque card identifier within this session.
    pub id: u32,
}

/// Poll one reader, using the last state seen by the server.
pub struct ReaderState {
    /// Reader name.
    pub name: String,
    /// Reader state last observed by the server.
    pub current: u32,
}

/// One reader's state and answer to reset.
pub struct ReaderEvent {
    /// Reader state last observed by the server.
    pub current: u32,
    /// Updated reader state flags.
    pub event: u32,
    /// Card answer to reset, without fixed-size padding.
    pub atr: Vec<u8>,
}

/// Bit mask for identifying cards by their answer to reset.
pub struct AtrMask {
    /// Expected answer-to-reset bytes.
    pub value: Vec<u8>,
    /// Significant bits of each byte in the expected value.
    pub mask: Vec<u8>,
}

/// Returned by SCardStatus.
pub struct Status {
    /// Names of the readers associated with the card.
    pub names: Vec<String>,
    /// Current PC/SC card state.
    pub state: u32,
    /// Active protocol identifier.
    pub protocol: u32,
    /// Card answer to reset, without fixed-size padding.
    pub atr: Vec<u8>,
}

/// Disposition-bearing operations on a connected card.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Close the card connection.
    Disconnect,
    /// Enter a transaction.
    Begin,
    /// Finish a transaction.
    End,
}

/// Decoded server request. All pointer-bearing parameters are owned.
pub enum Call {
    /// Check whether the local resource manager is available.
    AccessStarted,
    /// Create a context in the specified resource manager scope.
    Establish(u32),
    /// Release a context and its cards.
    Release(u32),
    /// Check whether the context is valid.
    Validate(u32),
    /// Cancel outstanding reader waits for the specified context.
    Cancel(u32),
    /// Enumerate readers or reader groups.
    List {
        /// Opaque context identifier in this RDPDR session.
        context: u32,
        /// Whether to return groups instead of reader names.
        groups: bool,
        /// Requested reader groups. Empty selects all groups.
        filter: Vec<String>,
    },
    /// Watch for reader state changes or locate cards by ATR.
    Changes {
        /// Opaque context identifier in this RDPDR session.
        context: u32,
        /// Wait in milliseconds, with u32::MAX denoting an indefinite wait.
        timeout: u32,
        /// Readers and states to compare against.
        readers: Vec<ReaderState>,
        /// Optional filters for LocateCardsByATR.
        masks: Vec<AtrMask>,
    },
    /// Open a reader.
    Connect {
        /// Opaque context identifier in this RDPDR session.
        context: u32,
        /// Reader name chosen by the server.
        reader: String,
        /// PC/SC sharing mode.
        share: u32,
        /// Mask of acceptable card protocols.
        protocols: u32,
    },
    /// Renegotiate access and protocol on a card.
    Reconnect {
        /// Card handle and owning context.
        card: Card,
        /// PC/SC sharing mode.
        share: u32,
        /// Mask of acceptable card protocols.
        protocols: u32,
        /// Card initialization disposition.
        initialization: u32,
    },
    /// Disconnect or manage a transaction.
    Disposition {
        /// Card handle and owning context.
        card: Card,
        /// Requested transaction or disconnect operation.
        action: Action,
        /// What to do with the card after the operation.
        disposition: u32,
    },
    /// Read state, protocol, reader names and ATR.
    Status(Card),
    /// Send a card command and receive its response.
    Transmit {
        /// Card handle and owning context.
        card: Card,
        /// Active protocol identifier.
        protocol: u32,
        /// Uninterpreted input bytes.
        data: Vec<u8>,
        /// Upper bound on the result length in bytes.
        capacity: usize,
    },
    /// Query the number of successful transmissions.
    Count(Card),
    /// Read an attribute.
    GetAttribute {
        /// Card handle and owning context.
        card: Card,
        /// Registered attribute identifier.
        id: u32,
    },
    /// Write an attribute.
    SetAttribute {
        /// Card handle and owning context.
        card: Card,
        /// Registered attribute identifier.
        id: u32,
        /// Uninterpreted input bytes.
        data: Vec<u8>,
    },
    /// Send a reader-specific control request.
    Control {
        /// Card handle and owning context.
        card: Card,
        /// Reader control code.
        code: u32,
        /// Uninterpreted input bytes.
        data: Vec<u8>,
        /// Upper bound on the result length in bytes.
        capacity: usize,
    },
    /// Read a named entry for a card.
    ReadCache {
        /// Opaque context identifier in this RDPDR session.
        context: u32,
        /// Card UUID as supplied by the server.
        id: [u8; 16],
        /// Name of the cached value.
        name: String,
        /// Version of this cache entry.
        freshness: u32,
    },
    /// Store a named entry for a card.
    WriteCache {
        /// Opaque context identifier in this RDPDR session.
        context: u32,
        /// Card UUID as supplied by the server.
        id: [u8; 16],
        /// Name of the cached value.
        name: String,
        /// Version of this cache entry.
        freshness: u32,
        /// Uninterpreted input bytes.
        data: Vec<u8>,
    },
    /// Operation cannot be served by this implementation.
    Unsupported,
}

/// Successful return values from the platform. Errors are PC/SC status codes.
pub enum Value {
    /// Success without additional data.
    Success,
    /// New opaque context identifier.
    Context(u32),
    /// Reader or group names.
    Names(Vec<String>),
    /// Reader states returned by a watch or lookup.
    Changes(Vec<ReaderEvent>),
    /// New opaque card handle and active protocol.
    Connected(Card, u32),
    /// An active protocol identifier or transmit count.
    Number(u32),
    /// Current card status.
    Status(Status),
    /// An attribute or variable-length response.
    Bytes(Vec<u8>),
}

#[derive(Default)]
struct Buffer {
    query: bool,
    capacity: u32,
}

/// The metadata needed to complete one call, including a deferred status change.
pub struct Completion {
    envelope: DriveCompletion,
    limit: usize,
    code: u32,
    output: Buffer,
    atr_capacity: u32,
    recv_protocol: Option<u32>,
}
