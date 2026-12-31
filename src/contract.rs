//! The driver contract with the keeper: one JSON request on standard input, one JSON answer on
//! standard output. The field names are the keeper's; fields this driver has no use for are
//! passed over, so a keeper that learns a new one still talks to an old driver.

use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;

/// Reads a field that is absent or `null` as its default.
fn lenient<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Request {
    #[serde(deserialize_with = "lenient")]
    pub source: String,
    #[serde(deserialize_with = "lenient")]
    pub shape: String,
    #[serde(deserialize_with = "lenient")]
    pub max_bytes: i64,
    #[serde(deserialize_with = "lenient")]
    pub render_wait_ms: i64,
    #[serde(deserialize_with = "lenient")]
    pub wait_selector: String,
    #[serde(deserialize_with = "lenient")]
    pub capture: String,
    #[serde(deserialize_with = "lenient")]
    pub tools: Vec<String>,
    #[serde(deserialize_with = "lenient")]
    pub parsers: Vec<String>,
    #[serde(deserialize_with = "lenient")]
    pub browser_path: String,
    #[serde(deserialize_with = "lenient")]
    pub keep_raw: bool,
    #[serde(deserialize_with = "lenient")]
    pub driver: String,
    #[serde(deserialize_with = "lenient")]
    pub reader: String,
    #[serde(deserialize_with = "lenient")]
    pub precheck: bool,
    #[serde(deserialize_with = "lenient")]
    pub headers: BTreeMap<String, String>,
    #[serde(deserialize_with = "lenient")]
    pub redirect_hosts: Vec<String>,
}

fn as_base64<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// One file of the answer. `path` is a flat name of letters, digits, dot, dash and underscore.
#[derive(Debug, Serialize)]
pub struct File {
    pub path: String,
    #[serde(serialize_with = "as_base64")]
    pub content: Vec<u8>,
    pub mime_type: String,
}

fn zero<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Debug, Default, Serialize)]
pub struct Response {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<File>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub final_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub content_type: String,
    /// What the page calls itself. It is not in the text of the page.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "zero")]
    pub raw_bytes: usize,
    #[serde(skip_serializing_if = "zero")]
    pub reader_truncated: bool,
    /// On a failure: `failed_retryable`, `failed_permanent` or `failed_config`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    /// The HTTP status of the document the browser ended on, when it saw one.
    #[serde(skip_serializing_if = "zero")]
    pub status: u16,
    /// On a failure: a word of the keeper's reason vocabulary.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(skip_serializing_if = "zero")]
    pub retry_after_s: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

pub const RETRYABLE: &str = "failed_retryable";
pub const PERMANENT: &str = "failed_permanent";
pub const CONFIG: &str = "failed_config";

impl Response {
    /// A failure with its class and reason.
    pub fn failed(outcome: &str, reason: &str, error: impl Into<String>) -> Response {
        Response {
            outcome: outcome.into(),
            reason: reason.into(),
            error: error.into(),
            ..Response::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_read_as_the_keeper_writes_it() {
        let raw = r#"{"source":"https://example.org/a","shape":"page","max_bytes":4096,"render_wait_ms":1500,"capture":"package",
                      "tools":null,"keep_raw":true,"driver":"browser","host_interval_ms":250,"a_field_of_a_later_keeper":{"x":1}}"#;
        let req: Request = serde_json::from_str(raw).unwrap();
        assert_eq!(
            (
                req.source.as_str(),
                req.shape.as_str(),
                req.max_bytes,
                req.render_wait_ms
            ),
            ("https://example.org/a", "page", 4096, 1500)
        );
        assert!(req.keep_raw && req.tools.is_empty() && req.headers.is_empty() && !req.precheck);
        let empty: Request = serde_json::from_str("{}").unwrap();
        assert!(empty.source.is_empty() && empty.max_bytes == 0);
    }

    #[test]
    fn an_answer_carries_file_content_as_base64_and_leaves_out_what_is_empty() {
        let ok = Response {
            files: vec![File {
                path: "index".into(),
                content: b"hi \xe2\x9c\x93\n".to_vec(),
                mime_type: "text/plain".into(),
            }],
            final_url: "https://example.org/a".into(),
            title: "A title".into(),
            status: 200,
            ..Response::default()
        };
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"files":[{"path":"index","content":"aGkg4pyTCg==","mime_type":"text/plain"}],"final_url":"https://example.org/a","title":"A title","status":200}"#
        );
        let failed = Response {
            status: 403,
            ..Response::failed(PERMANENT, "forbidden", "refused")
        };
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"outcome":"failed_permanent","status":403,"reason":"forbidden","error":"refused"}"#
        );
    }
}
