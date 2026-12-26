//! Request-side model: key/value rows, bodies, authentication and requests.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::assertion::Assertion;

fn enabled_by_default() -> bool {
    true
}

/// One editable row of a key/value list (params, headers, variables, cookies).
///
/// `enabled` defaults to `true` and `secret` to `false`, so a hand-written file
/// that omits them does not silently disable a row or mark it sensitive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    /// Whether this row takes part in the request.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Whether the value is sensitive and belongs in the credential store.
    #[serde(default)]
    pub secret: bool,
}

impl KeyValue {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            enabled: true,
            secret: false,
        }
    }
}

/// How a request body is encoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BodyMode {
    #[default]
    None,
    Raw,
    FormData,
    UrlEncoded,
    Binary,
}

/// A request body. Only the field matching [`Body::mode`] is authoritative;
/// the others are retained so that switching modes back and forth is lossless.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Body {
    pub mode: BodyMode,
    pub raw: String,
    pub form: Vec<KeyValue>,
    /// `application/x-www-form-urlencoded` rows.
    pub url_encoded: Vec<KeyValue>,
    /// Multipart rows: text fields and file parts.
    pub multipart: Vec<MultipartPart>,
    /// Payload path for [`BodyMode::Binary`].
    pub file_path: Option<PathBuf>,
}

/// One multipart/form-data part. A part carries either `value` or `file_path`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultipartPart {
    pub name: String,
    pub value: Option<String>,
    pub file_path: Option<PathBuf>,
    pub mime: Option<String>,
}

impl MultipartPart {
    /// `true` when this part uploads a file rather than a text field.
    pub fn is_file(&self) -> bool {
        self.file_path.is_some()
    }
}

/// A reference to a credential held by the credential store.
///
/// Only the logical name is persisted — never the secret itself. The wire form
/// is a plain JSON string.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretRef(String);

impl SecretRef {
    pub fn new(reference: impl Into<String>) -> Self {
        Self(reference.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Display for SecretRef {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for SecretRef {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for SecretRef {
    fn from(reference: &str) -> Self {
        Self(reference.to_string())
    }
}

impl From<String> for SecretRef {
    fn from(reference: String) -> Self {
        Self(reference)
    }
}

/// Where an API-key credential is attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AuthLocation {
    Header,
    Query,
}

/// Per-request authentication. Request-level `auth` wins over inherited auth;
/// a script-set `Authorization` header wins over both.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Auth {
    #[default]
    None,
    Basic {
        username: String,
        password: SecretRef,
    },
    Bearer {
        token: SecretRef,
    },
    ApiKey {
        key: String,
        value: SecretRef,
        location: AuthLocation,
    },
    /// Use whatever the enclosing folder or collection configures.
    ///
    /// Distinct from [`Auth::None`], which means "send no credentials even
    /// though something above me is configured" — the case of a public
    /// endpoint inside an authenticated collection.
    #[serde(rename = "inherit")]
    Inherit,
}

/// A response captured for later reference.
///
/// Postman calls these "examples", and they solve a real problem: a request's
/// expected response is documentation, and re-running the request to remember
/// what it returned is exactly what the user was trying to avoid.
///
/// The body is stored truncated. A full 10 MB response kept as an example would
/// grow the collection file without bound, and an example is read by eye.
///
/// Sensitive response headers are masked. An example is documentation the user
/// may share, so it must not carry a live credential into the collection file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseExample {
    pub id: Uuid,
    pub name: String,
    pub status: u16,
    pub status_text: String,
    #[serde(default)]
    pub headers: Vec<KeyValue>,
    /// The body, already cut at [`EXAMPLE_BODY_LIMIT`] bytes by the caller.
    #[serde(default)]
    pub body_text: String,
    /// `true` when the stored body is shorter than the response was.
    #[serde(default)]
    pub truncated: bool,
    /// Unix milliseconds, matching how history timestamps are stored.
    pub saved_at_ms: u64,
}

/// How much of a response body an example keeps.
pub const EXAMPLE_BODY_LIMIT: usize = 64 * 1024;

impl ResponseExample {
    /// Captures `response`, cutting the body at [`EXAMPLE_BODY_LIMIT`].
    pub fn capture(
        name: impl Into<String>,
        response: &crate::model::Response,
        now_ms: u64,
    ) -> Self {
        Self::capture_redacted(name, response, now_ms, &crate::logging::Redactor::default())
    }

    pub fn capture_redacted(
        name: impl Into<String>,
        response: &crate::model::Response,
        now_ms: u64,
        redactor: &crate::logging::Redactor,
    ) -> Self {
        // Mask complete values before truncation to avoid saving a credential prefix.
        let text = redactor.redact_body(&response.body_text);
        let truncated = text.len() > EXAMPLE_BODY_LIMIT;
        // Cut on a character boundary: slicing a UTF-8 string by byte index
        // panics mid-character, and a Chinese response is exactly where that
        // would bite.
        let body_text = if truncated {
            let mut end = EXAMPLE_BODY_LIMIT;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].to_string()
        } else {
            text
        };

        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            status: response.status,
            status_text: redactor.redact_text(&response.status_text),
            // Sensitive headers are masked before they are kept. An example
            // lives in the collection document, which is plain JSON on disk, so
            // a verbatim `Set-Cookie` would write a live session token into a
            // file the user may later share or commit — the exact thing
            // `SecretRef` exists to prevent on the request side. The header name
            // stays, so the example still documents that a cookie was set.
            headers: redactor.redact_headers(&response.headers),
            body_text,
            truncated,
            saved_at_ms: now_ms,
        }
    }
}

/// A single HTTP request.
///
/// `method` is a free-form string (never an enum) so that extension verbs such
/// as `PROPFIND` survive a round trip instead of being rejected.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub id: Uuid,
    pub name: String,
    pub method: String,
    /// May contain `{{variable}}` placeholders.
    pub url: String,
    pub params: Vec<KeyValue>,
    pub headers: Vec<KeyValue>,
    pub body: Option<Body>,
    pub auth: Option<Auth>,
    pub pre_request_script: Option<String>,
    pub post_response_script: Option<String>,
    /// Declarative assertions, edited through the GUI and evaluated without JS.
    pub assertions: Vec<Assertion>,
    /// Responses saved for reference; documentation rather than behaviour.
    #[serde(default)]
    pub examples: Vec<ResponseExample>,
    /// The original lives in a separate protected slot, never in this document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_review: Option<ImportReview>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReview {
    pub source_id: Uuid,
    pub reason: String,
    #[serde(default)]
    pub confirmed: bool,
}

impl Request {
    pub fn pending_import(&self) -> Option<&ImportReview> {
        self.import_review
            .as_ref()
            .filter(|review| !review.confirmed)
    }

    /// A blank `GET` request with a fresh id.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            method: "GET".to_string(),
            url: String::new(),
            params: Vec::new(),
            headers: Vec::new(),
            body: None,
            auth: None,
            pre_request_script: None,
            post_response_script: None,
            assertions: Vec::new(),
            examples: Vec::new(),
            import_review: None,
        }
    }

    /// `true` when any of the three script levels apply to this request itself.
    pub fn has_script(&self) -> bool {
        self.pre_request_script.is_some() || self.post_response_script.is_some()
    }
}

#[cfg(test)]
mod example_tests {
    use super::*;
    use crate::model::{KeyValue, Response};

    fn response_with(headers: Vec<KeyValue>) -> Response {
        Response {
            status: 200,
            status_text: "OK".to_string(),
            headers,
            ..Response::default()
        }
    }

    /// An example must not carry a live credential into the collection file.
    ///
    /// The finding that motivated this: `ResponseExample::capture` copied every
    /// response header verbatim, so a `Set-Cookie` became plaintext in
    /// `.apicollection.json` — the file a user may commit or share.
    #[test]
    fn a_sensitive_response_header_is_masked_in_an_example() {
        let response = response_with(vec![
            KeyValue::new("Set-Cookie", "session=SECRET123; HttpOnly"),
            KeyValue::new("Content-Type", "application/json"),
        ]);

        let example = ResponseExample::capture("成功", &response, 1);

        let cookie = example
            .headers
            .iter()
            .find(|header| header.key.eq_ignore_ascii_case("set-cookie"))
            .expect("the header itself is kept, so the example still documents it");
        assert_eq!(cookie.value, "***", "the value must be masked");

        let content_type = example
            .headers
            .iter()
            .find(|header| header.key.eq_ignore_ascii_case("content-type"))
            .expect("an ordinary header");
        assert_eq!(
            content_type.value, "application/json",
            "an ordinary header must pass through unchanged"
        );
    }

    #[test]
    fn example_hides_returned_json_tokens_and_custom_echoes_before_truncation() {
        let mut response = response_with(vec![KeyValue::new("X-Mirror", "opaque-value")]);
        response.body_text =
            r#"{"ok":true,"list":[{"access_token":"private-value","echo":"opaque-value"}]}"#.into();
        let redactor = crate::logging::Redactor::new(&["opaque-value".into()]);
        let example = ResponseExample::capture_redacted("demo", &response, 1, &redactor);
        let json = serde_json::to_string(&example).unwrap();
        assert!(!json.contains("opaque-value"));
        assert!(!json.contains("private-value"));
        assert!(example.body_text.contains("\"ok\":true"));
        assert!(response.body_text.contains("opaque-value"));
        response.body_text = format!("{}opaque-value", "x".repeat(EXAMPLE_BODY_LIMIT - 6));
        let example = ResponseExample::capture_redacted("long", &response, 1, &redactor);
        assert!(!example.body_text.contains("opaque"));
    }

    #[test]
    fn an_authorization_response_header_is_masked_too() {
        let response = response_with(vec![KeyValue::new("Authorization", "Bearer SECRET")]);
        let example = ResponseExample::capture("鉴权", &response, 1);
        assert_eq!(example.headers[0].value, "***");
    }

    #[test]
    fn the_serialised_example_contains_no_plaintext_cookie() {
        let response = response_with(vec![KeyValue::new("Set-Cookie", "session=SECRET123")]);
        let example = ResponseExample::capture("成功", &response, 1);

        let text = serde_json::to_string(&example).expect("serialise");
        assert!(
            !text.contains("SECRET123"),
            "the plaintext must not survive serialisation: {text}"
        );
    }
}
