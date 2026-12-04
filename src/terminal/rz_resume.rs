use super::Terminal;
use alacritty_terminal::{
    grid::Dimensions,
    index::Line,
    vte::{Params, Parser, Perform},
};

impl Terminal {
    /// Called after a validated upload invitation and all preceding text were rendered.
    pub(crate) fn mark_rz_upload(&mut self) {
        if self.pending_rz_line.is_none() && !self.is_alternate() && self.cursor_on_rz_notice() {
            self.pending_rz_line = Some(Box::default());
        }
    }

    fn cursor_on_rz_notice(&self) -> bool {
        const NOTICE: &str = "rz waiting to receive.";
        let cursor = &self.term.grid().cursor;
        let end = cursor.point.line;
        let columns = self.content_columns(end);
        let cursor_column = cursor.point.column.0 + usize::from(cursor.input_needs_wrap);
        // A trailing CR may return to column zero. An interior cursor belongs to the application.
        if cursor_column != 0 && cursor_column != columns {
            return false;
        }
        let Some(start) = self.wrapped_line_start(end, NOTICE.len() + 1) else {
            return false;
        };
        let length = (end.0 - start.0) as usize * self.term.columns() + columns;
        if self.row_wraps(end) || !(NOTICE.len()..=NOTICE.len() + 1).contains(&length) {
            return false;
        }
        let text: String = (start.0..=end.0)
            .map(Line)
            .map(|row| self.row_text(row, 0..self.content_columns(row), true))
            .collect();
        text.strip_prefix('l').unwrap_or(&text) == NOTICE
    }
}

/// Inspect only the first output after an unterminated lrzsz notice. Replay
/// whole VT sequences and UTF-8 characters through the actual terminal parser.
#[derive(Default)]
pub(super) struct RzResume {
    parser: Parser,
    pub(super) prefix: Vec<u8>,
    separator: Separator,
}

impl RzResume {
    pub(super) fn output(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let budget = super::MAX_STRING_BYTES - self.prefix.len();
        for byte in &bytes[..bytes.len().min(budget)] {
            self.parser
                .advance(&mut self.separator, std::slice::from_ref(byte));
            if let Some(separator) = self.separator.bytes {
                return Some([separator, &self.prefix, bytes].concat());
            }
        }
        if bytes.len() >= budget {
            return Some([self.prefix.as_slice(), bytes].concat());
        }
        self.prefix.extend_from_slice(bytes);
        None
    }
}

#[derive(Default)]
struct Separator {
    bytes: Option<&'static [u8]>,
    carriage_return: bool,
}

impl Perform for Separator {
    fn print(&mut self, _: char) {
        self.bytes = Some(b"\r\n");
    }

    fn execute(&mut self, byte: u8) {
        self.bytes = match byte {
            b'\r' => {
                self.carriage_return = true;
                None
            }
            b'\n' if self.carriage_return => Some(b""),
            b'\n' => Some(b"\r"),
            _ => Some(b""),
        };
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        let sgr = intermediates.is_empty() && action == 'm';
        let prompt_mode = intermediates == b"?"
            && matches!(action, 'h' | 'l')
            && params.iter().all(|param| matches!(param, [25] | [2004]));
        if ignore || !(sgr || prompt_mode) {
            self.bytes = Some(b"");
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
        if !matches!(
            params.first().copied(),
            Some(b"0" | b"2" | b"7" | b"133" | b"633")
        ) {
            self.bytes = Some(b"");
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _: bool, byte: u8) {
        if !intermediates.is_empty() || byte != b'\\' {
            self.bytes = Some(b"");
        }
    }

    fn hook(&mut self, _: &Params, _: &[u8], _: bool, _: char) {
        self.bytes = Some(b"");
    }
}

#[cfg(test)]
mod tests {
    use super::super::Terminal;

    fn after_notice() -> Terminal {
        let mut term = Terminal::new(44, 4, 10);
        term.feed(b"rz waiting to receive.");
        term.mark_rz_upload();
        term
    }

    #[test]
    fn rz_respects_formatted_line_endings_and_fragmented_unicode_prompts() {
        for prefix in [
            "\x1b[32m\r\n",
            "\x1b]133;A\x07\x1b[32m\n",
            "\x1b]0;title\x1b\\\r\n",
            "\x1b[?2004h\x1b[32m",
        ] {
            let mut term = after_notice();
            for byte in prefix.bytes().chain("终端".bytes()) {
                assert!(term.feed(&[byte]).is_empty());
            }
            let screen = term.snapshot();
            assert_eq!(screen.cursor.row, 1, "{prefix:?}");
            assert_eq!(screen.lines[1].cells[0].text, "终", "{prefix:?}");
            assert_eq!(screen.lines[1].cells[2].text, "端", "{prefix:?}");
        }
    }

    #[test]
    fn a_remote_crlf_is_replayed_verbatim_across_reads() {
        let mut resume = super::RzResume::default();
        assert!(resume.output(b"\x1b[0m\r").is_none());
        assert_eq!(
            resume.output(b"\n$").as_deref(),
            Some(b"\x1b[0m\r\n$".as_slice())
        );
    }

    #[test]
    fn remote_cursor_queries_and_positioning_get_the_original_grid() {
        let mut term = after_notice();
        assert_eq!(term.feed(b"\x1b[6n"), [b"\x1b[1;23R".to_vec()]);
        let mut term = after_notice();
        term.feed(b"\x1b[1;1HX");
        let screen = term.snapshot();
        assert_eq!(screen.cursor.row, 0);
        assert_eq!(screen.lines[0].cells[0].text, "X");
    }

    #[test]
    fn a_following_upload_and_disconnect_preserve_the_final_title() {
        let mut term = after_notice();
        term.feed(b"\x1b]2;upload complete\x07");
        term.mark_rz_upload();
        term.freeze();
        let screen = term.snapshot();
        assert_eq!(screen.title, "upload complete");
        assert_eq!(screen.cursor.row, 0);
    }

    #[test]
    fn an_excessive_formatting_prefix_restores_the_original_stream() {
        let mut term = after_notice();
        let sgr = b"\x1b[0m";
        term.feed(&sgr.repeat(super::super::MAX_STRING_BYTES / sgr.len()));
        term.feed(b"done");
        assert_eq!(term.snapshot().cursor.row, 0);
    }
}
