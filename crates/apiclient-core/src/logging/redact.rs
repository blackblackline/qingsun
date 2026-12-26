//! Secret redaction for log lines and request summaries.
//!
//! Two independent mechanisms, applied in this order:
//!
//! 1. **Structural masking** — the value of a sensitive header, and the value of
//!    a sensitive query or form parameter, is replaced with [`REDACTED`] while
//!    the surrounding text (other parameters, their order, quoting, path
//!    segments) is preserved verbatim.
//! 2. **Literal masking** — every non-empty credential value registered with
//!    [`Redactor::new`] is replaced wherever it appears. This is the backstop for
//!    a credential that escaped the structural rules: a template, a script
//!    error, a path segment, a body fragment logged by hand.
//!
//! Redaction is one-way and allocates. Call sites hand in borrowed values, so a
//! request that is about to be sent is never modified.

use crate::model::KeyValue;

/// The replacement written in place of a masked value.
pub const REDACTED: &str = "***";

/// Header names whose value is always a credential, matched case-insensitively.
///
/// `set-cookie` is here because a session cookie in a response header is exactly
/// as sensitive as the request cookie that carries it back.
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-access-token",
    "x-token",
    "proxy-authorization",
];

/// Query-string and form parameter names whose value is always a credential,
/// matched case-insensitively.
const SENSITIVE_PARAMETERS: &[&str] = &[
    "token",
    "key",
    "secret",
    "password",
    "access_token",
    "api_key",
    "apikey",
    "api-key",
    "accesskey",
    "accesstoken",
    "refresh_token",
    "refreshtoken",
    "id_token",
    "client_secret",
    "clientsecret",
    "sessionid",
    "session_id",
    "signature",
    "x-amz-signature",
    "x-goog-signature",
];

/// Holds the credential values of the current environment and applies the
/// masking rules to headers and free text.
///
/// `Debug` is implemented by hand: deriving it would print the registered
/// secrets into whatever log line formats the redactor, defeating the type.
#[derive(Clone, Default)]
pub struct Redactor {
    /// Registered credential values, longest first.
    ///
    /// Ordering matters: with `abc` and `abc123` both registered, replacing the
    /// shorter one first leaves `123` of the longer one behind — a partial leak
    /// that looks like a successful redaction.
    secrets: Vec<String>,
}

impl Redactor {
    /// A response may echo a cookie value or bearer token without its wrapper.
    /// Register those components while the exact credentials used are known.
    pub fn for_send<'a>(values: impl Iterator<Item = &'a String>) -> Self {
        let mut registered = Vec::new();
        for value in values {
            registered.push(value.clone());
            if let Some((scheme, token)) = value.split_once(' ')
                && (scheme.eq_ignore_ascii_case("Bearer") || scheme.eq_ignore_ascii_case("Basic"))
            {
                registered.push(token.trim().to_owned());
            }
            for field in value.split(';') {
                if let Some((_, literal)) = field.split_once('=') {
                    registered.push(literal.trim().to_owned());
                }
            }
        }
        Self::new(&registered)
    }

    /// Build a redactor from the credential values of the current environment.
    ///
    /// Empty and whitespace-only values are ignored: an unset credential is
    /// normally the empty string, and replacing that would insert [`REDACTED`]
    /// between every character of every log line instead of hiding anything.
    pub fn new(secret_values: &[String]) -> Self {
        let mut secrets: Vec<String> = secret_values
            .iter()
            .filter(|value| !value.trim().is_empty())
            .cloned()
            .collect();
        // Sort lexicographically first so that duplicates are adjacent and
        // `dedup` really removes them, then put the longest value first: with
        // `abc` and `abc123` both registered, replacing the shorter one first
        // would leave `123` of the longer one behind.
        secrets.sort();
        secrets.dedup();
        secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
        Self { secrets }
    }

    /// Mask sensitive parameter values and every registered credential literal
    /// in `input`, leaving the rest of the text untouched.
    pub fn redact_text(&self, input: &str) -> String {
        let mut text = mask_parameter_values(input);
        for secret in &self.secrets {
            if text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), REDACTED);
            }
        }
        text
    }

    /// Mask secrets before truncating a saved example. Decode JSON string
    /// escapes first so a returned credential cannot hide behind them.
    pub fn redact_body(&self, text: &str) -> String {
        use serde_json::Value;
        fn visit(value: &mut Value, redactor: &Redactor) -> bool {
            match value {
                Value::Object(map) => {
                    let mut changed = false;
                    for (name, item) in map.iter_mut() {
                        if Redactor::is_sensitive_field(name) && !item.is_null() {
                            *item = Value::String(REDACTED.into());
                            changed = true;
                        } else {
                            changed |= visit(item, redactor);
                        }
                    }
                    changed
                }
                Value::Array(items) => {
                    let mut changed = false;
                    for item in items {
                        changed |= visit(item, redactor);
                    }
                    changed
                }
                Value::String(s) if s.starts_with("Bearer ") || s.starts_with("Basic ") => {
                    *s = REDACTED.into();
                    true
                }
                Value::String(s) => {
                    let clean = redactor.redact_text(s);
                    if *s == clean {
                        return false;
                    }
                    *s = clean;
                    true
                }
                _ => false,
            }
        }
        if let Ok(mut value) = serde_json::from_str::<Value>(text) {
            return if visit(&mut value, self) {
                value.to_string()
            } else {
                text.to_owned()
            };
        }
        self.redact_text(text)
    }

    pub fn is_sensitive_field(name: &str) -> bool {
        Self::is_sensitive_header(name) || Self::is_sensitive_parameter(name.trim())
    }

    /// Return a copy of `headers` with sensitive values masked.
    ///
    /// Names, order and the `enabled` / `secret` flags are preserved: this list
    /// is rendered in the GUI and written back to the collection file, so masking
    /// must not disturb anything but the values it exists to hide.
    pub fn redact_headers(&self, headers: &[KeyValue]) -> Vec<KeyValue> {
        headers
            .iter()
            .map(|entry| {
                let mut masked = entry.clone();
                masked.value = if entry.secret || Self::is_sensitive_field(&entry.key) {
                    REDACTED.to_string()
                } else {
                    // An ordinary header can still carry a URL with a token
                    // (`Referer`) or a registered secret in a custom field, so it
                    // goes through the text rules rather than straight through.
                    self.redact_text(&entry.value)
                };
                masked
            })
            .collect()
    }

    /// `true` when a header of this name carries a credential.
    ///
    /// HTTP field names are case-insensitive, and a name read from a hand-edited
    /// collection file can carry surrounding whitespace; both are normalised.
    pub fn is_sensitive_header(name: &str) -> bool {
        let name = name.trim();
        SENSITIVE_HEADERS
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
    }

    /// `true` when a query or form parameter of this name carries a credential.
    ///
    /// Matching is exact after case folding, not substring: `monkey`, `keyword`
    /// and `turkeys` are ordinary parameters, and masking them would make the log
    /// useless without making it any safer.
    pub fn is_sensitive_parameter(name: &str) -> bool {
        SENSITIVE_PARAMETERS
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
    }
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.secrets.len();
        write!(formatter, "Redactor {{ {count} secret value(s) withheld }}")
    }
}

// ---------------------------------------------------------------------------
// Parameter scanning
// ---------------------------------------------------------------------------

/// Bytes that may continue a parameter name.
///
/// Kept deliberately narrow: a run of these is the whole name, and only a name
/// equal to one of [`SENSITIVE_PARAMETERS`] is masked.
fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
}

/// Bytes that end a parameter value.
///
/// A query value ends at `&` or `#`. A value logged inside prose, a JSON
/// fragment or a script error also ends at whitespace, a quote or a closing
/// bracket. A credential that legitimately contains one of these is expected to
/// be percent-encoded, and registered literals cover the rest.
fn is_value_terminator(byte: u8) -> bool {
    if byte.is_ascii_whitespace() {
        return true;
    }
    matches!(
        byte,
        b'&' | b'#' | b',' | b';' | b'<' | b'>' | b'"' | b'\'' | b'\\' | b')' | b']' | b'}'
    )
}

/// Byte spans of the values that must be replaced, in ascending order and
/// non-overlapping.
///
/// Every byte of `name` and of every terminator is ASCII, so each returned
/// boundary falls on a `char` boundary and the caller can slice with it.
fn parameter_value_spans(input: &str) -> Vec<(usize, usize)> {
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut cursor = 0;

    while cursor < bytes.len() {
        if bytes[cursor] != b'=' {
            cursor += 1;
            continue;
        }

        // Walk left over the parameter name, so `monkey` is not read as `key`.
        let mut name_start = cursor;
        while name_start > 0 && is_name_byte(bytes[name_start - 1]) {
            name_start -= 1;
        }
        let name = &input[name_start..cursor];
        if !Redactor::is_sensitive_parameter(name) {
            cursor += 1;
            continue;
        }

        let value_start = cursor + 1;
        if value_start >= bytes.len() {
            // A trailing `?token=` with nothing after it: there is nothing to
            // hide, and replacing the empty tail would corrupt the line.
            break;
        }

        // A quoted value keeps its quotes, so a logged JSON fragment stays
        // readable while its content disappears.
        let first = bytes[value_start];
        if first == b'"' || first == b'\'' {
            let quoted = &input[value_start + 1..];
            let close = quoted
                .find(first as char)
                .map(|offset| value_start + 1 + offset);
            let mask_end = match close {
                Some(close) => close,
                None => {
                    // An unterminated quote is what a truncated log line looks
                    // like. Masking to the end of the token is the safe read:
                    // falling back to "not a quoted value" would leak the rest.
                    let mut end = value_start + 1;
                    while end < bytes.len()
                        && !bytes[end].is_ascii_whitespace()
                        && bytes[end] != b'&'
                    {
                        end += 1;
                    }
                    end
                }
            };
            if mask_end > value_start + 1 {
                spans.push((value_start + 1, mask_end));
            }
            // Past the closing quote when there is one, otherwise at the token
            // end, which is a terminator the outer loop still has to inspect.
            cursor = match close {
                Some(close) => close + 1,
                None => mask_end.max(value_start + 1),
            };
            continue;
        }

        let mut value_end = value_start;
        while value_end < bytes.len() && !is_value_terminator(bytes[value_end]) {
            value_end += 1;
        }
        if value_end > value_start {
            spans.push((value_start, value_end));
        }
        cursor = value_end.max(value_start + 1);
    }

    spans
}

fn mask_parameter_values(input: &str) -> String {
    let spans = parameter_value_spans(input);
    if spans.is_empty() {
        return input.to_string();
    }

    let mut output = String::with_capacity(input.len() + spans.len() * REDACTED.len());
    let mut copied = 0;
    for (start, end) in spans {
        if start < copied || end > input.len() {
            // Defensive only: spans are produced in order and inside the text.
            continue;
        }
        output.push_str(&input[copied..start]);
        output.push_str(REDACTED);
        copied = end;
    }
    output.push_str(&input[copied..]);
    output
}
