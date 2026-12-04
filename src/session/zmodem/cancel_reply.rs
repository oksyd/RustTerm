/// lrzsz can answer a local abort with several CAN runs, each followed by
/// backspace padding. Ordinary terminal output resumes at the first other byte.
#[derive(Clone, Copy, Default)]
pub(super) enum CancelReply {
    #[default]
    Inactive,
    Cans(usize),
    Backspaces(usize),
}

impl CancelReply {
    pub(super) fn waiting() -> Self {
        Self::Cans(0)
    }

    pub(super) fn has_pending(&self) -> bool {
        matches!(self, Self::Cans(1..=4))
    }

    pub(super) fn flush(&mut self) -> Vec<u8> {
        match std::mem::take(self) {
            Self::Cans(n @ 1..=4) => vec![0x18; n],
            _ => Vec::new(),
        }
    }

    pub(super) fn feed(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        if matches!(self, Self::Inactive) {
            return bytes;
        }
        for (index, byte) in bytes.iter().enumerate() {
            *self = match (*self, byte) {
                (Self::Cans(n), 0x18) => Self::Cans(n.saturating_add(1)),
                (Self::Cans(n @ 5..), 0x08) => Self::Backspaces(n - 1),
                (Self::Backspaces(1), 0x08) => Self::Cans(0),
                (Self::Backspaces(n @ 2..), 0x08) => Self::Backspaces(n - 1),
                (Self::Backspaces(_), 0x18) => Self::Cans(1),
                _ => {
                    let mut terminal = self.flush();
                    terminal.extend_from_slice(&bytes[index..]);
                    return terminal;
                }
            };
        }
        Vec::new()
    }
}
