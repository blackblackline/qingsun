//! Http response and script-test result model.

use serde::{Deserialize, Serialize};

use super::assertion::TypedValue;
use super::request::KeyValue;

/// A captured HTTP response.
///
/// `body` is kept alongside `body_text` because non-textual payloads must stay
/// byte-exact for binary preview and export, while scripts need a decoded string.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    pub status: u16,
    /// Canonical reason phrase, surfaced as `pm.response.status`.
    pub status_text: String,
    pub headers: Vec<KeyValue>,
    pub body: Vec<u8>,
    /// Body decoded with the response charset.
    pub body_text: String,
    /// Cookie snapshot for this exchange.
    pub cookies: Vec<KeyValue>,
    /// `true` when the body was cut at the size ceiling.
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub size_bytes: u64,
}

impl Default for Response {
    fn default() -> Self {
        Self {
            status: 200,
            status_text: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
            body_text: String::new(),
            cookies: Vec::new(),
            truncated: false,
            elapsed_ms: 0,
            size_bytes: 0,
        }
    }
}

/// Which half of the request lifecycle produced a test result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScriptPhase {
    PreRequest,
    PostResponse,
}

/// Whether a result came from a script assertion or a declarative assertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TestSource {
    Script,
    Declarative,
}

/// One assertion outcome.
///
/// `actual` / `expected` are [`TypedValue`], not plain JSON, so that
/// `.to.be.NaN` and `.to.be.undefined` remain expressible.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub name: String,
    pub phase: ScriptPhase,
    pub passed: bool,
    pub error: Option<String>,
    pub actual: Option<TypedValue>,
    pub expected: Option<TypedValue>,
    pub source: TestSource,
}

impl TestResult {
    /// A passing script assertion with no comparison values.
    pub fn passed(name: impl Into<String>, phase: ScriptPhase, source: TestSource) -> Self {
        Self {
            name: name.into(),
            phase,
            passed: true,
            error: None,
            actual: None,
            expected: None,
            source,
        }
    }

    /// A failing assertion carrying a human-readable reason.
    pub fn failed(
        name: impl Into<String>,
        phase: ScriptPhase,
        source: TestSource,
        error: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            phase,
            passed: false,
            error: Some(error.into()),
            actual: None,
            expected: None,
            source,
        }
    }
}
