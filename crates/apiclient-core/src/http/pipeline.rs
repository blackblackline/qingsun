//! The pre-flight pipeline: [`Request`] model -> [`PreparedRequest`].
//!
//! The order of operations in [`prepare_request_with_secrets`] is the single
//! most important invariant of the project:
//!
//! ```text
//! assemble -> pre-request script chain (collection -> folder -> request)
//!          -> auth injection -> URL/params normalisation
//!          -> one interpolation pass -> PreparedRequest
//! ```
//!
//! Two consequences are load-bearing:
//!
//! 1. Interpolation runs **after** every pre-request script and **exactly once**,
//!    so a variable a script just wrote is substituted in this very exchange.
//!    Because the scripts mutate one working copy of the request state, each
//!    layer's edits are visible to the next layer immediately.
//! 2. Auth is injected **before** interpolation, so a script that set
//!    `Authorization` keeps it (see [`crate::http::auth::apply_auth`]) and the
//!    interpolation pass never runs over a secret twice.

use std::path::Path;
use std::time::Duration;

use crate::http::auth::{SecretLookup, apply_auth};
use crate::http::client::{HttpError, PreparedRequest};
use crate::model::auth_resolve::resolve_auth;
use crate::model::{Auth, Body, BodyMode, Collection, Folder, KeyValue, Request, SecretRef};
use crate::variable::{Scope, ScopeStack, interpolate};

/// Per-request timeout used unless a script sets one.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Mutable view of the request handed to pre-request scripts.
///
/// Scripts edit this in place: `method`, `url`, `headers`, `params`, `body`,
/// `timeout` and the low-precedence-to-high [`ScopeStack`]. The pipeline reads
/// it back afterwards, which is exactly why a variable written by a script is
/// available to the interpolation pass that follows the whole chain.
#[derive(Clone, Debug)]
pub struct RequestRunnerState {
    /// HTTP method; sent as-is after upper-casing at build time.
    pub method: String,
    /// Still a template — `{{...}}` is resolved once, at the very end.
    pub url: String,
    pub headers: Vec<KeyValue>,
    /// Query rows; merged with the URL's own inline query at build time.
    pub params: Vec<KeyValue>,
    pub timeout: Duration,
    /// Variable scopes. Scripts write here; interpolation reads from here.
    pub scopes: ScopeStack,
    /// Credentials for this run, already resolved across the scope chain.
    auth: Auth,
    body: Option<Vec<u8>>,
    body_is_text: bool,
}

impl RequestRunnerState {
    /// Seeds a blank state from a request model.
    fn assemble(request: &Request, scopes: &ScopeStack) -> Self {
        let (body, body_is_text) = body_bytes(request.body.as_ref());
        Self {
            method: request.method.clone(),
            url: request.url.clone(),
            headers: request
                .headers
                .iter()
                .filter(|row| row.enabled)
                .cloned()
                .collect(),
            params: request
                .params
                .iter()
                .filter(|row| row.enabled)
                .cloned()
                .collect(),
            timeout: DEFAULT_TIMEOUT,
            scopes: scopes.clone(),
            // Unresolved here: `assemble` sees one request, not the tree it
            // sits in. `prepare_request_with_scope` overwrites this with the
            // chain-aware answer before the exchange.
            auth: request.auth.clone().unwrap_or_default(),
            body,
            body_is_text,
        }
    }

    /// Sets a header, replacing an existing row of the same case-insensitive name.
    pub fn set_header(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if let Some(existing) = self
            .headers
            .iter_mut()
            .find(|row| row.enabled && row.key.eq_ignore_ascii_case(&key))
        {
            existing.value = value;
            return;
        }
        self.headers.push(KeyValue::new(key, value));
    }

    /// Sets a query parameter, replacing an existing row of the same name.
    pub fn set_param(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if let Some(existing) = self
            .params
            .iter_mut()
            .find(|row| row.enabled && row.key == key)
        {
            existing.value = value;
            return;
        }
        self.params.push(KeyValue::new(key, value));
    }

    /// Removes every header row with this name (case-insensitive).
    pub fn remove_header(&mut self, key: &str) {
        self.headers
            .retain(|row| !row.key.eq_ignore_ascii_case(key));
    }

    /// Reads a header value, matching the name case-insensitively.
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|row| row.enabled && row.key.eq_ignore_ascii_case(key))
            .map(|row| row.value.as_str())
    }

    /// Reads a query parameter value.
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|row| row.enabled && row.key == key)
            .map(|row| row.value.as_str())
    }

    /// Writes a variable into one scope layer.
    pub fn set_variable(&mut self, scope: Scope, key: impl Into<String>, value: impl Into<String>) {
        self.scopes.set(scope, key, value);
    }

    /// Replaces the body with text that will be interpolated once.
    pub fn set_body_text(&mut self, text: impl Into<String>) {
        self.body = Some(text.into().into_bytes());
        self.body_is_text = true;
    }

    /// Replaces the body with bytes that are sent verbatim (never interpolated).
    pub fn set_body_bytes(&mut self, bytes: Vec<u8>) {
        self.body = Some(bytes);
        self.body_is_text = false;
    }

    /// The outgoing body bytes, if the request has one.
    pub fn body(&self) -> Option<&[u8]> {
        self.body.as_deref()
    }

    /// Replaces the whole header list (used by scripts that rebuild it).
    pub fn set_headers(&mut self, headers: Vec<KeyValue>) {
        self.headers = headers;
    }

    /// Replaces the whole query list.
    pub fn set_params(&mut self, params: Vec<KeyValue>) {
        self.params = params;
    }

    /// Replaces the request URL template.
    pub fn set_url(&mut self, url: impl Into<String>) {
        self.url = url.into();
    }

    /// Replaces the HTTP method.
    pub fn set_method(&mut self, method: impl Into<String>) {
        self.method = method.into();
    }

    /// Sets the per-request deadline; only the pipeline reads it.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// `true` when the body is text that will still be interpolated.
    pub fn body_is_text(&self) -> bool {
        self.body_is_text
    }
}

/// The pre-request script hook.
///
/// The boxed closure is the boundary between this crate and the JS runtime: it
/// receives the mutable state, applies the script's side effects, and returns
/// `Err` to abort the exchange before anything is sent.
/// The pre-request hook the pipeline calls; boxed so a caller can supply a
/// closure over the script engine without the pipeline knowing about QuickJS.
pub type PreRequestHook = Box<dyn Fn(&mut RequestRunnerState) -> Result<(), String> + Send + Sync>;

pub struct ScriptRunner {
    pub run_pre_request: PreRequestHook,
}

impl std::fmt::Debug for ScriptRunner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ScriptRunner { run_pre_request: <closure> }")
    }
}

/// Builds the outgoing request with credentials resolved across the scope chain.
///
/// This is the entry point callers with a collection in hand should use: it
/// walks folder → collection so an `inherit` request sends the credentials the
/// user configured above it. The script-chain parameters stay separate because
/// a caller may run a collection whose folder scripts differ from the folder
/// the request is stored in.
pub fn prepare_request_with_scope(
    request: &Request,
    collection: &Collection,
    folders: &[&Folder],
    scopes: &ScopeStack,
    script_runner: Option<&ScriptRunner>,
    secrets: SecretLookup<'_>,
) -> Result<PreparedRequest, HttpError> {
    let auth = resolve_auth(request, folders, collection);
    let collection_scripts = [collection.pre_request_script.as_deref()];
    let folder_scripts: Vec<Option<&str>> = folders
        .iter()
        .map(|folder| folder.pre_request_script.as_deref())
        .collect();
    prepare_request_inner(
        request,
        &collection_scripts,
        &folder_scripts,
        scopes,
        script_runner,
        secrets,
        auth,
    )
}

/// Builds the outgoing request without credential resolution.
///
/// Auth that references a secret therefore attaches nothing; callers that own a
/// credential store use [`prepare_request_with_secrets`] instead.
pub fn prepare_request(
    request: &Request,
    collection_scripts: &[Option<&str>],
    folder_scripts: &[Option<&str>],
    scopes: &ScopeStack,
    script_runner: Option<&ScriptRunner>,
) -> Result<PreparedRequest, HttpError> {
    prepare_request_with_secrets(
        request,
        collection_scripts,
        folder_scripts,
        scopes,
        script_runner,
        &no_secrets,
    )
}

/// A credential lookup that resolves nothing, for callers with no secret store.
fn no_secrets(_reference: &SecretRef) -> Option<String> {
    None
}

/// Builds the outgoing request, resolving credentials through `secrets`.
///
/// `collection_scripts` and `folder_scripts` run outermost-first, then the
/// request's own script. Blank scripts are skipped, and a missing
/// [`ScriptRunner`] skips the chain entirely rather than failing.
pub fn prepare_request_with_secrets(
    request: &Request,
    collection_scripts: &[Option<&str>],
    folder_scripts: &[Option<&str>],
    scopes: &ScopeStack,
    script_runner: Option<&ScriptRunner>,
    secrets: SecretLookup<'_>,
) -> Result<PreparedRequest, HttpError> {
    // No collection/folder in hand, so the request's own setting is all there
    // is to go on. Callers that can see the tree use
    // `prepare_request_with_scope`, which resolves `inherit`.
    let auth = request.auth.clone().unwrap_or_default();
    prepare_request_inner(
        request,
        collection_scripts,
        folder_scripts,
        scopes,
        script_runner,
        secrets,
        auth,
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_request_inner(
    request: &Request,
    collection_scripts: &[Option<&str>],
    folder_scripts: &[Option<&str>],
    scopes: &ScopeStack,
    script_runner: Option<&ScriptRunner>,
    secrets: SecretLookup<'_>,
    auth: Auth,
) -> Result<PreparedRequest, HttpError> {
    let mut state = RequestRunnerState::assemble(request, scopes);
    state.auth = auth;

    let own_script = request.pre_request_script.as_deref();
    let chain = collection_scripts
        .iter()
        .copied()
        .chain(folder_scripts.iter().copied())
        .chain(std::iter::once(own_script));
    for script in chain {
        let Some(script) = script else { continue };
        if script.trim().is_empty() {
            continue;
        }
        let Some(runner) = script_runner else {
            continue;
        };
        // One shared mutable state: each layer's edits are already in effect
        // for the next layer and for everything below.
        (runner.run_pre_request)(&mut state).map_err(|message| {
            HttpError::Connect(format!("pre-request script failed: {message}"))
        })?;
    }

    // `state.auth` is already resolved: whoever built the state walked the
    // folder/collection chain (see `resolve_auth`), so `Auth::Inherit` cannot
    // reach this point. Reading `request.auth` here instead would ignore the
    // chain and silently drop credentials from inherited requests.
    if !matches!(state.auth, Auth::None) {
        let auth = state.auth.clone();
        apply_auth(&mut state.headers, &mut state.params, &auth, secrets);
    }

    // Normalise the URL: inline query first, then `params` on top of it.
    let merged_url = merge_url(&state.url, &state.params);

    // Everything is read out of the state exactly once, so the interpolation
    // pass below cannot accidentally run against a half-updated request.
    let RequestRunnerState {
        method,
        headers: header_rows,
        body,
        body_is_text,
        timeout,
        scopes: request_scopes,
        ..
    } = state;

    // The single interpolation pass.
    let url = interpolate_once(&merged_url, &request_scopes);
    let headers = header_rows
        .iter()
        .filter(|row| row.enabled)
        .map(|row| {
            (
                interpolate_once(&row.key, &request_scopes),
                interpolate_once(&row.value, &request_scopes),
            )
        })
        .collect();

    let body = match body {
        Some(bytes) if body_is_text => match String::from_utf8(bytes) {
            Ok(text) => Some(interpolate_once(&text, &request_scopes).into_bytes()),
            Err(error) => Some(error.into_bytes()),
        },
        other => other,
    };

    let method = method.trim().to_ascii_uppercase();
    if method.is_empty() {
        return Err(HttpError::InvalidUrl("empty request method".to_string()));
    }

    // Surface a bad URL before any connection is attempted.
    let parsed =
        url::Url::parse(&url).map_err(|error| HttpError::InvalidUrl(format!("{error}: {url}")))?;

    Ok(PreparedRequest {
        method,
        url: parsed.to_string(),
        headers,
        body,
        timeout,
    })
}

/// One interpolation pass over one string; unresolved placeholders stay literal.
fn interpolate_once(input: &str, scopes: &ScopeStack) -> String {
    if !input.contains("{{") {
        return input.to_string();
    }
    interpolate(input, scopes).text
}

/// Merges a URL's inline query with `params`, `params` winning on equal keys.
///
/// Inline pairs keep their exact original text unless a parameter of the same
/// (percent-decoded) name overrides them, so an untouched URL is not re-encoded.
fn merge_url(template: &str, params: &[KeyValue]) -> String {
    let (before_fragment, fragment) = match template.find('#') {
        Some(index) => (&template[..index], &template[index..]),
        None => (template, ""),
    };
    let (base, inline_query) = match before_fragment.find('?') {
        Some(index) => (
            &before_fragment[..index],
            Some(&before_fragment[index + 1..]),
        ),
        None => (before_fragment, None),
    };

    let mut pairs = inline_query.map(parse_query).unwrap_or_default();
    for param in params.iter().filter(|row| row.enabled) {
        let decoded = percent_decode(&param.key);
        match pairs.iter_mut().find(|pair| pair.key == decoded) {
            Some(pair) => {
                pair.value = param.value.clone();
                // The pair is rewritten, so the original text no longer applies.
                pair.raw = None;
            }
            None => pairs.push(QueryPair {
                key: decoded,
                key_raw: param.key.clone(),
                value: param.value.clone(),
                raw: None,
            }),
        }
    }

    let mut out = String::from(base);
    if !pairs.is_empty() {
        out.push('?');
        for (index, pair) in pairs.iter().enumerate() {
            if index > 0 {
                out.push('&');
            }
            match &pair.raw {
                Some(raw) => out.push_str(raw),
                None => {
                    // Emitted verbatim, never percent-encoded: values may still
                    // hold `{{...}}` templates for the interpolation pass below.
                    out.push_str(&pair.key_raw);
                    out.push('=');
                    out.push_str(&pair.value);
                }
            }
        }
    }
    out.push_str(fragment);
    out
}

/// One entry of a query string.
#[derive(Clone, Debug)]
struct QueryPair {
    /// Percent-decoded name, used for matching against `params`.
    key: String,
    /// The name exactly as the caller wrote it, used when the pair is rewritten.
    key_raw: String,
    value: String,
    /// The original text, kept so untouched pairs survive verbatim.
    raw: Option<String>,
}

/// Parses a raw query string, preserving each pair's original text.
fn parse_query(query: &str) -> Vec<QueryPair> {
    query
        .split('&')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let (raw_key, value) = match segment.find('=') {
                Some(index) => (&segment[..index], segment[index + 1..].to_string()),
                None => (segment, String::new()),
            };
            QueryPair {
                key: percent_decode(raw_key),
                key_raw: raw_key.to_string(),
                value,
                raw: Some(segment.to_string()),
            }
        })
        .collect()
}

/// Decodes `%XX` escapes and `+` as a space.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high << 4) | low);
                        index += 3;
                    }
                    _ => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Turns the model body into bytes plus a "still a template" flag.
fn body_bytes(body: Option<&Body>) -> (Option<Vec<u8>>, bool) {
    let Some(body) = body else {
        return (None, false);
    };
    match body.mode {
        BodyMode::None => (None, false),
        BodyMode::Raw => (Some(body.raw.clone().into_bytes()), true),
        BodyMode::UrlEncoded => {
            let pairs = enabled_pairs(&body.url_encoded);
            (Some(encode_pairs(&pairs).into_bytes()), true)
        }
        BodyMode::FormData => {
            let pairs = enabled_pairs(&body.form);
            (Some(encode_pairs(&pairs).into_bytes()), true)
        }
        BodyMode::Binary => match body.file_path.as_deref() {
            Some(path) => read_binary(path),
            None => (None, false),
        },
    }
}

/// Reads a binary payload; a missing file leaves the body empty.
fn read_binary(path: &Path) -> (Option<Vec<u8>>, bool) {
    match std::fs::read(path) {
        Ok(bytes) => (Some(bytes), false),
        Err(_) => (None, false),
    }
}

fn enabled_pairs(rows: &[KeyValue]) -> Vec<(String, String)> {
    rows.iter()
        .filter(|row| row.enabled)
        .map(|row| (row.key.clone(), row.value.clone()))
        .collect()
}

/// Percent-encodes pairs as `application/x-www-form-urlencoded`.
pub fn encode_pairs(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (index, (key, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        percent_encode_into(&mut out, key, '+');
        out.push('=');
        percent_encode_into(&mut out, value, '+');
    }
    out
}

/// Percent-encodes one component, leaving the unreserved set untouched.
pub fn percent_encode_into(out: &mut String, input: &str, space_as: char) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push(space_as),
            _ => {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0F) as usize] as char);
            }
        }
    }
}
