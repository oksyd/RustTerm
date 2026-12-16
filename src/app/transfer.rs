//! Read-only transfer summaries. The protocol views own their jobs and controls.
use crate::app::{file_transfer::format_bytes, ui::Icon};
use rustterm::config::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Sftp,
    Zmodem { run: Uuid, id: u64 },
    RdpReceive(u64),
    RdpSend(u64),
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sftp => "SFTP",
            Self::Zmodem { .. } => "ZMODEM",
            Self::RdpReceive(_) | Self::RdpSend(_) => "RDP",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Sftp => Icon::Folder,
            Self::Zmodem { .. } => Icon::Terminal,
            Self::RdpReceive(_) => Icon::Download,
            Self::RdpSend(_) => Icon::Upload,
        }
    }
}

pub(super) struct Activity {
    pub source: Source,
    pub count: usize,
    pub failed: usize,
    pub detail: String,
    pub metric: Option<String>,
}

pub(super) fn progress(bytes: u64, total: Option<u64>) -> String {
    match total.filter(|total| *total > 0) {
        Some(total) => format!("{}%", percent(bytes, total)),
        None => format_bytes(bytes),
    }
}

pub(super) fn percent(bytes: u64, total: u64) -> u8 {
    (u128::from(bytes.min(total)) * 100 / u128::from(total.max(1))) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_totals_show_bytes_without_inventing_a_percentage() {
        assert_eq!(progress(1024, None), "1.0 KiB");
        assert_eq!(progress(1024, Some(0)), "1.0 KiB");
        assert_eq!(progress(3 << 30, Some(7 << 30)), "42%");
        assert_eq!(progress(u64::MAX, Some(u64::MAX - 1)), "100%");
    }
}
