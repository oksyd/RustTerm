use crate::app::json_view::Document;
use gpui::SharedString;
use rustterm::elasticsearch::{ElasticsearchError, Response, Result, format_json};
use serde_json::Value;

const MAX_DISPLAY_ROWS: usize = 100_000;

/// Shaping limits and folding only affect the view. Copy always uses the full JSON.
pub(super) struct Content {
    pub json: String,
    pub view: Document,
}

impl Content {
    fn new(value: &Value) -> Result<Self> {
        let json = format_json(value)?;
        let view = Document::new(&json, MAX_DISPLAY_ROWS).ok_or(ElasticsearchError::TooLarge)?;
        Ok(Self { json, view })
    }
}

pub(super) struct Hit {
    pub index: SharedString,
    pub id: SharedString,
    pub summary: SharedString,
    pub content: Content,
}

impl Hit {
    fn new(hit: &Value) -> Result<Self> {
        let source = hit
            .get("_source")
            .or_else(|| hit.get("fields"))
            .unwrap_or(hit);
        Ok(Self {
            index: excerpt(hit["_index"].as_str().unwrap_or_default()),
            id: excerpt(hit["_id"].as_str().unwrap_or_default()),
            summary: excerpt(&source.to_string()),
            content: Content::new(hit)?,
        })
    }
}

fn excerpt(text: &str) -> SharedString {
    let mut chars = text.chars();
    let mut value: String = chars.by_ref().take(220).collect();
    if chars.next().is_some() {
        value.push('…');
    }
    value.into()
}

pub(super) struct PreparedResponse {
    pub status: u16,
    pub milliseconds: u128,
    pub content: Content,
    pub hits: Option<Vec<Hit>>,
    pub total: Option<String>,
    pub timed_out: bool,
    pub failed_shards: u64,
    pub has_aggregations: bool,
}

impl PreparedResponse {
    pub fn new(response: Response) -> Result<Self> {
        let json = response.json;
        let content = Content::new(&json)?;
        let records = &json["hits"];
        let hits = records["hits"]
            .as_array()
            .filter(|rows| {
                response.status < 400
                    && json.get("error").is_none()
                    && rows.iter().all(Value::is_object)
            })
            .map(|rows| rows.iter().map(Hit::new).collect::<Result<Vec<_>>>())
            .transpose()?;
        Ok(Self {
            status: response.status,
            milliseconds: response.elapsed.as_millis(),
            content,
            hits,
            total: format_total(&records["total"]),
            timed_out: json["timed_out"].as_bool().unwrap_or(false),
            failed_shards: json["_shards"]["failed"].as_u64().unwrap_or_default(),
            has_aggregations: json.get("aggregations").is_some(),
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
        let response = PreparedResponse::new(Response {
            status: 200,
            elapsed: std::time::Duration::ZERO,
            json: value.clone(),
        })
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&response.content.json).unwrap(),
            value
        );
    }

    #[test]
    fn many_tiny_rows_have_a_bounded_display_cost() {
        assert!(Document::new(&"0\n".repeat(100_001), MAX_DISPLAY_ROWS).is_none());
    }
}
