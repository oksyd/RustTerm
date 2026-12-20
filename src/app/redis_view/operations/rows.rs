use super::Section;
use crate::app::ui::metrics;
use gpui::{ScrollStrategy, SharedString, UniformListScrollHandle, point, px};
use rustterm::redis::{PubSubMessage, RedisValue, display_bytes};
use std::collections::VecDeque;

const PREVIEW_BYTES: usize = 4096;

#[derive(Debug, PartialEq)]
pub(super) enum Row {
    Group(SharedString),
    Metric(SharedString, SharedString),
    Query {
        id: SharedString,
        timestamp: SharedString,
        time: SharedString,
        duration: SharedString,
        command: SharedString,
    },
    Invalid,
}

pub(super) fn operation_rows(section: Section, value: RedisValue) -> Vec<Row> {
    match (section, value) {
        (Section::Server, RedisValue::Bytes(bytes)) => String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|line| !line.is_empty())
            .take(2048)
            .map(|line| {
                if let Some(group) = line.strip_prefix("# ") {
                    Row::Group(group.to_owned().into())
                } else if let Some((name, value)) = line.split_once(':') {
                    Row::Metric(name.to_owned().into(), value.to_owned().into())
                } else {
                    Row::Invalid
                }
            })
            .collect(),
        (Section::SlowLog, RedisValue::Array(entries)) => entries
            .iter()
            .take(100)
            .map(|entry| slow_query(entry).unwrap_or(Row::Invalid))
            .collect(),
        _ => vec![Row::Invalid],
    }
}

fn slow_query(entry: &RedisValue) -> Option<Row> {
    use RedisValue::{Array, Bytes, Integer};
    let Array(fields) = entry else { return None };
    let [
        Integer(id),
        Integer(seconds),
        Integer(micros),
        Array(args),
        ..,
    ] = fields.as_slice()
    else {
        return None;
    };
    let time = chrono::DateTime::from_timestamp(*seconds, 0)?.with_timezone(&chrono::Local);
    let mut command = String::new();
    for arg in args {
        let Bytes(bytes) = arg else { return None };
        if !command.is_empty() {
            command.push(' ');
        }
        let text = message_preview(bytes);
        if text.is_empty() || text.contains(['"', '\'', '\\']) || text.contains(char::is_whitespace)
        {
            command.push('"');
            command.push_str(&text.replace('"', "\\\""));
            command.push('"');
        } else {
            command.push_str(&text);
        }
        if command.len() > PREVIEW_BYTES {
            command.truncate(command.floor_char_boundary(PREVIEW_BYTES));
            command.push('…');
            break;
        }
    }
    Some(Row::Query {
        id: format!("#{id}").into(),
        timestamp: time.format("%Y-%m-%d %H:%M:%S").to_string().into(),
        time: time.format("%H:%M:%S").to_string().into(),
        duration: format!("{micros} µs").into(),
        command: command.into(),
    })
}

#[derive(Default)]
pub(super) struct Messages {
    pub(super) rows: VecDeque<(SharedString, SharedString)>,
    pub(super) scroll: UniformListScrollHandle,
    bytes: usize,
}

impl Messages {
    pub(super) fn push(&mut self, message: PubSubMessage) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        let follow = self.rows.is_empty() || handle.max_offset().height + offset.y <= px(1.);
        let channel = display_bytes(&message.channel);
        let payload = message_preview(&message.payload);
        self.bytes += channel.len() + payload.len();
        self.rows.push_back((channel.into(), payload.into()));
        let before = self.rows.len();
        while self.rows.len() > 500 || self.bytes > 128 * 1024 {
            let Some((channel, payload)) = self.rows.pop_front() else {
                break;
            };
            self.bytes -= channel.len() + payload.len();
        }
        if follow {
            self.scroll
                .scroll_to_item(self.rows.len().saturating_sub(1), ScrollStrategy::Bottom);
        } else if before > self.rows.len() {
            let removed = px(metrics::ROW) * (before - self.rows.len());
            handle.set_offset(point(offset.x, (offset.y + removed).min(px(0.))));
        }
    }
}

fn message_preview(bytes: &[u8]) -> String {
    let end = std::str::from_utf8(bytes).map_or(bytes.len().min(PREVIEW_BYTES), |text| {
        text.floor_char_boundary(PREVIEW_BYTES)
    });
    let mut preview = display_bytes(&bytes[..end]);
    if end < bytes.len() {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_status_preserves_colons_in_addresses_and_paths() {
        let rows = operation_rows(
            Section::Server,
            RedisValue::Bytes(b"# Replication\r\nmaster_host:2001:db8::1\r\n\r\n# Server\r\nconfig_file:C:/Redis/server.conf\r\n".to_vec()),
        );
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[1],
            Row::Metric("master_host".into(), "2001:db8::1".into())
        );
        assert_eq!(
            rows[3],
            Row::Metric("config_file".into(), "C:/Redis/server.conf".into())
        );
    }

    #[test]
    fn slow_queries_keep_distinct_arguments_on_one_line() {
        use RedisValue::{Array, Bytes, Integer};
        let rows = operation_rows(
            Section::SlowLog,
            Array(vec![Array(vec![
                Integer(81),
                Integer(1700000000),
                Integer(12001),
                Array(vec![
                    Bytes(b"SET".to_vec()),
                    Bytes(b"a b".to_vec()),
                    Bytes(b"1\n2".to_vec()),
                ]),
            ])]),
        );
        assert_eq!(rows.len(), 1);
        let Row::Query {
            command, duration, ..
        } = &rows[0]
        else {
            panic!("expected a query");
        };
        assert_eq!(command, r#"SET "a b" "1\n2""#);
        assert_eq!(duration, "12001 µs");
    }

    #[test]
    fn recent_messages_bound_retention_and_keep_complete_unicode() {
        let mut messages = Messages::default();
        for n in 0..510 {
            messages.push(PubSubMessage {
                channel: n.to_string().into_bytes(),
                payload: b"event".to_vec(),
            });
        }
        assert_eq!(messages.rows.len(), 500);
        assert_eq!(messages.rows[0].0, "10");
        for n in 0..40 {
            messages.push(PubSubMessage {
                channel: n.to_string().into_bytes(),
                payload: "数".repeat(2000).into_bytes(),
            });
        }
        assert!(messages.rows.len() < 32);
        assert_eq!(messages.rows.back().unwrap().0, "39");
        assert!(messages.rows.iter().all(|(_, body)| body.ends_with("数…")));
    }
}
