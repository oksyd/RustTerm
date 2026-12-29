use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalLink {
    Url(String),
    RemotePath(String),
}

/// Only the two logical lines crossing the viewport can need extra text.
/// An overlong continuation invalidates that line, never a shorter prefix.
#[derive(Clone, Debug, Default)]
pub(super) struct LinkEdges {
    prefix: Option<String>,
    suffix: Option<String>,
}

impl Terminal {
    pub(super) fn link_edges(&self, lines: &[VisualLine]) -> LinkEdges {
        let (Some(first), Some(last)) = (lines.first(), lines.last()) else {
            return LinkEdges::default();
        };
        if self.is_alternate() || self.term.mode().intersects(TermMode::MOUSE_MODE) {
            return LinkEdges::default();
        }
        let top = first.source_line;
        let prefix = self
            .wrapped_line_start(top, highlight::MAX_LINE_BYTES)
            .and_then(|start| self.link_fragment(start, top - 1));
        let suffix = if last.wrapped && last.source_line < self.term.grid().bottommost_line() {
            self.link_fragment(last.source_line + 1, self.term.grid().bottommost_line())
        } else {
            None
        };
        LinkEdges { prefix, suffix }
    }

    fn link_fragment(&self, start: Line, end: Line) -> Option<String> {
        let mut text = String::new();
        for row in start.0..=end.0 {
            let line = Line(row);
            let part = self.row_text(line, 0..usize::from(self.size.columns));
            if text.len() + part.len() > highlight::MAX_LINE_BYTES {
                return None;
            }
            text.push_str(&part);
            if !self.row_wraps(line) {
                break;
            }
        }
        Some(text)
    }
}

impl Snapshot {
    pub fn link_at(&self, column: usize, row: usize) -> Option<TerminalLink> {
        if self.alternate_screen || self.mouse_reporting {
            return None;
        }
        let clicked = self.lines.get(row)?.cells.get(column)?;
        if clicked.hidden {
            return None;
        }
        let (text, hit) = self.link_line(column, row)?;
        if let Some(url) = highlight::web_url_at(&text, hit) {
            return Some(TerminalLink::Url(url.to_owned()));
        }
        let path = path_at(&text, hit)?;
        if !path.contains('/')
            || path.contains("://")
            || path.len() > 4096
            || path.chars().any(char::is_control)
        {
            return None;
        }
        if path.starts_with('/') {
            return Some(TerminalLink::RemotePath(path.to_owned()));
        }
        let cwd = self
            .command_blocks
            .iter()
            .find(|b| b.rows.contains(&row))?
            .details
            .cwd
            .as_deref()?;
        if !cwd.starts_with('/') || path.starts_with('~') {
            return None;
        }
        Some(TerminalLink::RemotePath(format!(
            "{}/{path}",
            cwd.trim_end_matches('/')
        )))
    }

    fn link_line(&self, column: usize, row: usize) -> Option<(String, usize)> {
        let mut first = row;
        while first > 0
            && self.lines[first - 1].wrapped
            && self.lines[first - 1].source_line.0 + 1 == self.lines[first].source_line.0
        {
            first -= 1;
        }
        let mut last = row;
        while last + 1 < self.lines.len()
            && self.lines[last].wrapped
            && self.lines[last].source_line.0 + 1 == self.lines[last + 1].source_line.0
        {
            last += 1;
        }
        let mut text = if first == 0 {
            self.link_edges.prefix.clone()?
        } else {
            String::new()
        };
        let mut hit = None;
        let mut previous = text.len();
        for (index, line) in self.lines.iter().enumerate().take(last + 1).skip(first) {
            for (col, cell) in line.cells.iter().enumerate() {
                if cell.width != 0 {
                    previous = text.len();
                }
                if index == row && col == column {
                    hit = Some(previous);
                }
                if cell.width != 0 {
                    text.push_str(if cell.hidden { " " } else { &cell.text });
                }
                if text.len() > highlight::MAX_LINE_BYTES {
                    return None;
                }
            }
        }
        if self.lines[last].wrapped {
            // Never join across a folded block.
            if last + 1 != self.lines.len() {
                return None;
            }
            let suffix = self.link_edges.suffix.as_deref()?;
            if text.len() + suffix.len() > highlight::MAX_LINE_BYTES {
                return None;
            }
            text.push_str(suffix);
        }
        Some((text, hit?))
    }
}

fn unquoted_path(token: &str) -> &str {
    fn strip_number(path: &str) -> Option<&str> {
        let (prefix, number) = path.rsplit_once(':')?;
        (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then_some(prefix)
    }

    // Stack traces wrap locations in brackets. A closing bracket on its own
    // can be part of the filename, as in /srv/app/f(x).
    let mut path = token;
    while let Some((open, rest)) = path.split_at_checked(1) {
        let close = match open {
            "(" => ')',
            "[" => ']',
            "{" => '}',
            "<" => '>',
            _ => break,
        };
        path = rest.strip_suffix(close).unwrap_or(rest);
    }
    // A diagnostic can end in :line or :line:column, optionally followed by a colon.
    let Some(base) = strip_number(path.strip_suffix(':').unwrap_or(path)) else {
        return path;
    };
    strip_number(base).unwrap_or(base)
}

fn path_at(text: &str, hit: usize) -> Option<&str> {
    let mut start = 0;
    let mut quote = None;
    for (index, ch) in text.char_indices() {
        if quote.is_none() {
            // A log field or option can introduce a path. Once inside the
            // path, quotes and '=' are literal filename characters.
            let starts_value = match ch {
                '\'' | '"' => index == start || text[..index].ends_with(['=', ':', '{', '[', ',']),
                '=' => text[index + 1..].starts_with('/'),
                _ => false,
            };
            if starts_value && !text[start..index].contains('/') {
                quote = (ch != '=').then_some(ch);
                start = index + 1;
                continue;
            }
        }
        if quote == Some(ch) || (quote.is_none() && ch.is_whitespace()) {
            if (start..index).contains(&hit) {
                let token = &text[start..index];
                return Some(if quote.is_some() {
                    token
                } else {
                    unquoted_path(token)
                });
            }
            quote = None;
            start = index + ch.len_utf8();
        }
    }
    (quote.is_none() && start <= hit && hit < text.len()).then(|| unquoted_path(&text[start..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_continuation_never_turns_into_a_shorter_link() {
        let mut term = Terminal::new(100, 3, 300);
        let body = "x".repeat(highlight::MAX_LINE_BYTES + 512);
        term.feed(format!("https://example.org/ok\r\n\r\nhttps://example.org/{body}").as_bytes());
        term.scroll(300);
        let snapshot = term.snapshot();
        assert!(snapshot.lines[2].wrapped);
        assert_eq!(snapshot.link_at(3, 2), None);
        assert_eq!(
            snapshot.link_at(3, 0),
            Some(TerminalLink::Url("https://example.org/ok".into()))
        );
    }

    #[test]
    fn wrapped_targets_resolve_across_both_viewport_edges() {
        for (text, expected) in [
            (
                "https://example.org/logs/latest",
                TerminalLink::Url("https://example.org/logs/latest".into()),
            ),
            (
                "/srv/project/logs/current.log:42:8",
                TerminalLink::RemotePath("/srv/project/logs/current.log".into()),
            ),
        ] {
            let mut term = Terminal::new(20, 3, 100);
            term.set_highlight(false);
            term.feed(format!("first\r\nsecond\r\n{text}\r\nlast").as_bytes());
            term.scroll(2);
            let upper = term.snapshot();
            assert!(upper.lines[2].wrapped);
            assert_eq!(upper.link_at(3, 2).as_ref(), Some(&expected), "{text}");
            term.scroll_to_bottom();
            term.feed(b"\r\nnext");
            assert_eq!(
                term.snapshot().link_at(2, 0).as_ref(),
                Some(&expected),
                "{text}"
            );
        }
    }

    #[test]
    fn structured_web_links_hit_only_the_url_in_logs_json_and_markdown() {
        let mut terminal = Terminal::new(96, 8, 20);
        let cases = [
            ("url=", "https://example.com/v1?q=one&v=2", " next"),
            (r#"{"link":""#, "https://example.org/docs", r#"","id":1}"#),
            ("[Docs](", "https://example.org/f(x)", ")."),
            ("(", "http://[::1]:8080/help", ")!"),
        ];
        for (prefix, url, suffix) in cases {
            terminal.feed(format!("{prefix}{url}{suffix}\r\n").as_bytes());
        }
        for enabled in [true, false] {
            terminal.set_highlight(enabled);
            let snapshot = terminal.snapshot();
            for (row, (prefix, url, suffix)) in cases.into_iter().enumerate() {
                let span = prefix.len()..prefix.len() + url.len();
                for column in 0..span.end + suffix.len() {
                    let inside = span.contains(&column);
                    assert_eq!(
                        snapshot.lines[row].cells[column].underline,
                        enabled && inside
                    );
                    assert_eq!(
                        snapshot.link_at(column, row),
                        inside.then(|| TerminalLink::Url(url.into())),
                        "row {row}, column {column}, highlighting {enabled}"
                    );
                }
            }
        }
    }

    #[test]
    fn structured_paths_target_only_the_value_in_logs_and_commands() {
        let mut terminal = Terminal::new(96, 8, 20);
        let cases = [
            (r#"{"file":""#, "/srv/app logs/current.log", r#"","id":1}"#),
            ("--config=", "/etc/my-app/config.yaml", " --debug"),
            ("LOG_PATH='", "/srv/app logs/worker:2", "'"),
            ("", "/srv/files/name=/part.txt", ""),
            ("", "/srv/files/name='draft'.txt", ""),
        ];
        for (prefix, path, suffix) in cases {
            terminal.feed(format!("{prefix}{path}{suffix}\r\n").as_bytes());
        }
        for enabled in [true, false] {
            terminal.set_highlight(enabled);
            let snapshot = terminal.snapshot();
            for (row, (prefix, path, suffix)) in cases.into_iter().enumerate() {
                let span = prefix.len()..prefix.len() + path.len();
                for column in 0..span.end + suffix.len() {
                    assert_eq!(
                        snapshot.link_at(column, row),
                        span.contains(&column)
                            .then(|| TerminalLink::RemotePath(path.into())),
                        "row {row}, column {column}, highlighting {enabled}"
                    );
                }
            }
        }
    }

    #[test]
    fn diagnostic_locations_are_not_part_of_the_path_but_quoted_numbers_are() {
        for (line, expected) in [
            ("/srv/src/main.rs:10:4: error: failed", "/srv/src/main.rs"),
            ("/srv/log.txt:8: match", "/srv/log.txt"),
            ("/srv/log.txt:8", "/srv/log.txt"),
            ("(/srv/app/index.js:42:8)", "/srv/app/index.js"),
            ("[/srv/app/main.c:45]", "/srv/app/main.c"),
            ("(/srv/app/f(x):42:8)", "/srv/app/f(x)"),
            ("/srv/app/f(x)", "/srv/app/f(x)"),
            ("'/srv/app/index.js:42)'", "/srv/app/index.js:42)"),
            ("/srv/project:", "/srv/project:"),
            ("'/srv/app logs:2026'", "/srv/app logs:2026"),
            (r#""/srv/app:10:4""#, "/srv/app:10:4"),
        ] {
            let mut term = Terminal::new(64, 2, 10);
            term.feed(line.as_bytes());
            assert_eq!(
                term.snapshot().link_at(4, 0),
                Some(TerminalLink::RemotePath(expected.into())),
                "{line}"
            );
        }
    }

    #[test]
    fn links_preserve_balanced_url_punctuation_and_literal_path_names() {
        let mut terminal = Terminal::new(100, 8, 100);
        terminal.feed(b"(https://example.com/f(x)).\r\nhttp://[::1]\r\n'/tmp/trailing.'\r\n");
        let snapshot = terminal.snapshot();
        assert_eq!(
            snapshot.link_at(3, 0),
            Some(TerminalLink::Url("https://example.com/f(x)".into()))
        );
        assert_eq!(
            snapshot.link_at(3, 1),
            Some(TerminalLink::Url("http://[::1]".into()))
        );
        assert_eq!(
            snapshot.link_at(3, 2),
            Some(TerminalLink::RemotePath("/tmp/trailing.".into()))
        );
    }

    #[test]
    fn links_resolve_wrapped_unicode_and_command_directory_without_guessing() {
        let mut terminal = Terminal::new(30, 12, 100);
        terminal.feed("\x1b]7;file://host/project\x07\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07中文 https://example.com/abcdefghijk\r\n./src/main.rs:12:4\r\n\x1b]7;file://host/elsewhere\x07\x1b]133;D;0\x07".as_bytes());
        let snapshot = terminal.snapshot();
        assert_eq!(
            snapshot.link_at(8, 1),
            Some(TerminalLink::Url("https://example.com/abcdefghijk".into()))
        );
        assert_eq!(snapshot.link_at(2, 2), snapshot.link_at(8, 1));
        assert_eq!(
            snapshot.link_at(5, 3),
            Some(TerminalLink::RemotePath("/project/./src/main.rs".into()))
        );
        let mut plain = Terminal::new(80, 8, 100);
        plain.feed(b"src/main.rs\r\n/tmp/log.txt\r\nhttps://example.com/x).\r\n'./a b.txt'\r\n");
        let plain = plain.snapshot();
        assert_eq!(plain.link_at(2, 0), None);
        assert_eq!(
            plain.link_at(2, 1),
            Some(TerminalLink::RemotePath("/tmp/log.txt".into()))
        );
        assert_eq!(
            plain.link_at(2, 2),
            Some(TerminalLink::Url("https://example.com/x".into()))
        );
        assert_eq!(plain.link_at(6, 3), None);
    }
}
