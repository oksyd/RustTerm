use super::Target;
use crate::app::json_view::Document;
use gpui::SharedString;
use rustterm::elasticsearch::{ElasticsearchError, Response, Result, format_json};
use serde_json::Value;
use std::fmt::{self, Write};
use std::sync::Arc;

const MAX_DISPLAY_ROWS: usize = 100_000;

/// The full response stays copyable on the list page. Individual hits need
/// formatting only after selection and release their raw value once indexed.
#[derive(Clone)]
pub(super) enum Source {
    Response(Arc<String>),
    Hit(Arc<Value>),
}

pub(super) enum Content {
    Unopened(Source),
    Ready {
        json: Arc<String>,
        view: Box<Document>,
        offset: gpui::Point<gpui::Pixels>,
    },
}

impl Source {
    pub fn index(self) -> Result<Content> {
        let json = match self {
            Source::Response(json) => json,
            Source::Hit(hit) => Arc::new(format_json(&hit)?),
        };
        let view = Document::new(&json, MAX_DISPLAY_ROWS).ok_or(ElasticsearchError::TooLarge)?;
        Ok(Content::Ready {
            json,
            view: Box::new(view),
            offset: Default::default(),
        })
    }
}

impl Content {
    pub fn view(&self) -> Option<&Document> {
        match self {
            Self::Ready { view, .. } => Some(view),
            Self::Unopened(_) => None,
        }
    }

    pub fn json(&self) -> Option<&str> {
        match self {
            Self::Ready { json, .. } | Self::Unopened(Source::Response(json)) => Some(json),
            Self::Unopened(Source::Hit(_)) => None,
        }
    }
}

pub(super) struct Hit {
    pub index: SharedString,
    pub id: SharedString,
    pub summary: SharedString,
    pub content: Content,
}

impl Hit {
    fn new(hit: Value) -> Self {
        let source = hit
            .get("_source")
            .or_else(|| hit.get("fields"))
            .unwrap_or(&hit);
        Self {
            index: excerpt(hit["_index"].as_str().unwrap_or_default()),
            id: excerpt(hit["_id"].as_str().unwrap_or_default()),
            summary: excerpt(source),
            content: Content::Unopened(Source::Hit(Arc::new(hit))),
        }
    }
}

fn excerpt(text: impl fmt::Display) -> SharedString {
    struct Excerpt {
        text: String,
        remaining: usize,
    }
    impl Write for Excerpt {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            for ch in text.chars() {
                if self.remaining == 0 {
                    return Err(fmt::Error);
                }
                self.text.push(ch);
                self.remaining -= 1;
            }
            Ok(())
        }
    }
    let mut excerpt = Excerpt {
        text: String::new(),
        remaining: 220,
    };
    if write!(excerpt, "{text}").is_err() {
        excerpt.text.push('…');
    }
    excerpt.text.into()
}

pub(super) struct PreparedResponse {
    pub id: uuid::Uuid,
    pub status: u16,
    pub milliseconds: u128,
    pub content: Content,
    pub hits: Option<Vec<Hit>>,
    pub total: Option<String>,
    pub timed_out: bool,
    pub failed_shards: u64,
}

impl PreparedResponse {
    pub fn new(response: Response, target: Target) -> Result<Self> {
        let mut json = response.json;
        let formatted = Arc::new(format_json(&json)?);
        let has_aggregations = json.get("aggregations").is_some();
        let search =
            target == Target::Search && response.status < 400 && json.get("error").is_none();
        let records = json
            .get_mut("hits")
            .and_then(|hits| hits.get_mut("hits"))
            .and_then(Value::as_array_mut)
            .filter(|rows| search && rows.iter().all(Value::is_object));
        let content = if records.is_some() && !has_aggregations {
            if !Document::fits(&formatted, MAX_DISPLAY_ROWS) {
                return Err(ElasticsearchError::TooLarge);
            }
            Content::Unopened(Source::Response(formatted))
        } else {
            Source::Response(formatted).index()?
        };
        let hits = records.map(|rows| rows.drain(..).map(Hit::new).collect());
        Ok(Self {
            id: uuid::Uuid::new_v4(),
            status: response.status,
            milliseconds: response.elapsed.as_millis(),
            content,
            hits,
            total: format_total(&json["hits"]["total"]),
            timed_out: json["timed_out"].as_bool().unwrap_or(false),
            failed_shards: json["_shards"]["failed"].as_u64().unwrap_or_default(),
        })
    }
}

fn format_total(total: &Value) -> Option<String> {
    if let Some(count) = total.as_u64() {
        return Some(count.to_string());
    }
    let count = total["value"].as_u64()?;
    match total["relation"].as_str()? {
        "gte" => Some(format!("≥{count}")),
        "eq" => Some(count.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn document_lists_do_not_index_json_until_opened() {
        let response = PreparedResponse::new(
            Response {
                status: 200,
                elapsed: std::time::Duration::ZERO,
                json: json!({"hits":{"hits":[{"_source":{"a":1}},{"fields":{"b":2}}]}}),
            },
            Target::Search,
        )
        .unwrap();
        let hits = response.hits.unwrap();
        assert_eq!(hits[0].summary.as_ref(), r#"{"a":1}"#);
        assert_eq!(hits[1].summary.as_ref(), r#"{"b":2}"#);
        assert!(hits.iter().all(|hit| hit.content.view().is_none()));
        assert!(response.content.view().is_none());
    }

    #[test]
    fn errors_and_mappings_always_open_as_complete_json() {
        for (target, status) in [(Target::Mapping, 200), (Target::Search, 400)] {
            let response = PreparedResponse::new(
                Response {
                    status,
                    elapsed: std::time::Duration::ZERO,
                    json: json!({"hits":{"hits":[{}]}}),
                },
                target,
            )
            .unwrap();
            assert!(response.content.view().is_some());
            assert!(response.hits.is_none());
        }
    }

    #[test]
    fn summaries_stop_the_writer_at_the_first_omitted_character() {
        struct LongText(std::cell::Cell<bool>);
        impl fmt::Display for LongText {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&"中😀".repeat(110))?;
                f.write_str("!")?;
                self.0.set(true);
                f.write_str("tail")
            }
        }
        let prefix = "中😀".repeat(110);
        let text = LongText(std::cell::Cell::new(false));
        assert_eq!(excerpt(&prefix).as_ref(), prefix);
        assert_eq!(excerpt(&text).as_ref(), format!("{prefix}…"));
        assert!(!text.0.get(), "summary consumed the rest of the document");
    }

    #[test]
    fn hit_totals_preserve_bounds_and_unknown_totals_are_not_zero() {
        assert_eq!(format_total(&json!(0)).unwrap(), "0");
        assert_eq!(
            format_total(&json!({"value":100,"relation":"eq"})).unwrap(),
            "100"
        );
        assert_eq!(
            format_total(&json!({"value":10000,"relation":"gte"})).unwrap(),
            "≥10000"
        );
        assert_eq!(format_total(&json!({"value":100,"relation":"other"})), None);
        assert_eq!(format_total(&Value::Null), None);
    }

    #[test]
    fn long_unicode_values_wrap_without_changing_copyable_json() {
        let value = serde_json::json!({"message":"中😀".repeat(3000)});
        let response = PreparedResponse::new(
            Response {
                status: 200,
                elapsed: std::time::Duration::ZERO,
                json: value.clone(),
            },
            Target::Search,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(response.content.json().unwrap()).unwrap(),
            value
        );
    }

    #[test]
    fn many_tiny_rows_have_a_bounded_display_cost() {
        assert!(Document::new(&"0\n".repeat(100_001), MAX_DISPLAY_ROWS).is_none());
        let response = PreparedResponse::new(
            Response {
                status: 200,
                elapsed: std::time::Duration::ZERO,
                json: json!({"hits":{"hits":[]},"data":vec![0;MAX_DISPLAY_ROWS]}),
            },
            Target::Search,
        );
        assert!(matches!(response, Err(ElasticsearchError::TooLarge)));
    }
}
