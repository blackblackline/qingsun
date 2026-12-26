//! Typed request differences. Metadata and examples belong to the endpoint
//! and deliberately have no representation in a patch.

use std::collections::BTreeSet;

use apiclient_core::logging::Redactor;
use apiclient_core::model::{Assertion, Auth, Body, BodyMode, KeyValue, Request};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::Change;

pub(super) type Object = Map<String, Value>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Edit {
    Method(String),
    Url(String),
    Params(Vec<KeyValue>),
    Headers(Vec<KeyValue>),
    Param(String, Option<KeyValue>),
    Header(String, Option<KeyValue>),
    Body(Option<Body>),
    // A missing field and an explicit JSON null must round-trip separately.
    Set(String, Value),
    Remove(String),
    Auth(Option<Auth>),
    PreRequest(Option<String>),
    PostResponse(Option<String>),
    Assertions(Vec<Assertion>),
}

pub(super) fn object(request: &Request) -> Option<Object> {
    let body = request.body.as_ref()?;
    if body.mode != BodyMode::Raw {
        return None;
    }
    serde_json::from_str(&body.raw).ok()
}

pub(super) fn replace_object(request: &mut Request, fields: Object) {
    if let Some(body) = &mut request.body {
        body.raw = serde_json::to_string_pretty(&fields).expect("JSON values are serializable");
    }
}

pub(super) fn keys<'a>(objects: &[&'a Object]) -> BTreeSet<&'a String> {
    objects.iter().flat_map(|object| object.keys()).collect()
}

fn row_changes(a: &[KeyValue], b: &[KeyValue], headers: bool, out: &mut Vec<Edit>) {
    if a == b {
        return;
    }
    // Repeated keys and explicit reordering are significant HTTP inputs.
    // In those cases the whole ordered list is the unit of inheritance.
    let old: BTreeSet<_> = a.iter().map(|row| &row.key).collect();
    let new: BTreeSet<_> = b.iter().map(|row| &row.key).collect();
    let merged = a
        .iter()
        .filter(|row| new.contains(&row.key))
        .chain(b.iter().filter(|row| !old.contains(&row.key)));
    if old.len() != a.len()
        || new.len() != b.len()
        || !merged.map(|row| &row.key).eq(b.iter().map(|row| &row.key))
    {
        out.push(if headers {
            Edit::Headers(b.to_vec())
        } else {
            Edit::Params(b.to_vec())
        });
        return;
    }
    for row in a
        .iter()
        .filter(|row| !new.contains(&row.key))
        .chain(b.iter())
    {
        let previous = a.iter().find(|r| r.key == row.key);
        let next = b.iter().find(|r| r.key == row.key);
        if previous != next {
            out.push(if headers {
                Edit::Header(row.key.clone(), next.cloned())
            } else {
                Edit::Param(row.key.clone(), next.cloned())
            });
        }
    }
}

/// Drafts preserve the exact raw text while typing, including partial JSON.
/// Only a saved scenario and the comparison view split JSON into fields.
pub(super) fn diff(a: &Request, b: &Request, split_json: bool) -> Vec<Edit> {
    let mut out = Vec::new();
    if a.method != b.method {
        out.push(Edit::Method(b.method.clone()));
    }
    if a.url != b.url {
        out.push(Edit::Url(b.url.clone()));
    }
    row_changes(&a.params, &b.params, false, &mut out);
    row_changes(&a.headers, &b.headers, true, &mut out);
    if a.body != b.body {
        if split_json && let (Some(before), Some(after)) = (object(a), object(b)) {
            for key in keys(&[&before, &after]) {
                if before.get(key) != after.get(key) {
                    out.push(match after.get(key) {
                        Some(value) => Edit::Set(key.clone(), value.clone()),
                        None => Edit::Remove(key.clone()),
                    });
                }
            }
        } else {
            out.push(Edit::Body(b.body.clone()));
        }
    }
    if a.auth != b.auth {
        out.push(Edit::Auth(b.auth.clone()));
    }
    if a.pre_request_script != b.pre_request_script {
        out.push(Edit::PreRequest(b.pre_request_script.clone()));
    }
    if a.post_response_script != b.post_response_script {
        out.push(Edit::PostResponse(b.post_response_script.clone()));
    }
    if a.assertions != b.assertions {
        out.push(Edit::Assertions(b.assertions.clone()));
    }
    out
}

pub(super) fn overrides(base: &Request, working: &Request) -> Vec<Edit> {
    let mut edits = diff(base, working, true);
    // A scenario owns its expectations, even when it starts with the same
    // assertions as the default request.
    if base.assertions == working.assertions {
        edits.push(Edit::Assertions(working.assertions.clone()));
    }
    edits
}

fn patch_row(rows: &mut Vec<KeyValue>, key: &str, next: &Option<KeyValue>) {
    let position = rows.iter().position(|row| row.key == key);
    match (position, next) {
        (Some(i), Some(row)) => rows[i] = row.clone(),
        (Some(i), None) => {
            rows.remove(i);
        }
        (None, Some(row)) => rows.push(row.clone()),
        (None, None) => {}
    }
}

pub(super) fn apply(mut result: Request, patch: &[Edit]) -> Request {
    let mut fields = None;
    for edit in patch {
        match edit {
            Edit::Method(v) => result.method.clone_from(v),
            Edit::Url(v) => result.url.clone_from(v),
            Edit::Params(v) => result.params.clone_from(v),
            Edit::Headers(v) => result.headers.clone_from(v),
            Edit::Param(key, next) => patch_row(&mut result.params, key, next),
            Edit::Header(key, next) => patch_row(&mut result.headers, key, next),
            Edit::Body(v) => result.body.clone_from(v),
            Edit::Set(key, v) => {
                fields
                    .get_or_insert_with(|| object(&result).unwrap_or_default())
                    .insert(key.clone(), v.clone());
            }
            Edit::Remove(key) => {
                fields
                    .get_or_insert_with(|| object(&result).unwrap_or_default())
                    .remove(key);
            }
            Edit::Auth(v) => result.auth.clone_from(v),
            Edit::PreRequest(v) => result.pre_request_script.clone_from(v),
            Edit::PostResponse(v) => result.post_response_script.clone_from(v),
            Edit::Assertions(v) => result.assertions.clone_from(v),
        }
    }
    if let Some(fields) = fields {
        replace_object(&mut result, fields);
    }
    result
}

fn sensitive_key(key: &str) -> bool {
    Redactor::is_sensitive_header(key)
        || Redactor::is_sensitive_parameter(key)
        || matches!(
            key.to_ascii_lowercase().as_str(),
            "apikey"
                | "accesskey"
                | "accesstoken"
                | "refreshtoken"
                | "refresh_token"
                | "client_secret"
                | "clientsecret"
        )
}

fn literal(value: &str) -> bool {
    let text = value
        .trim()
        .trim_start_matches("Bearer ")
        .trim_start_matches("Basic ");
    if text.is_empty() {
        return false;
    }
    // Only a single placeholder is safe. A literal may be sandwiched
    // between two references or appended to a malformed placeholder.
    match text.strip_prefix("{{").and_then(|v| v.strip_suffix("}}")) {
        Some(key) => key.trim().is_empty() || key.contains(['{', '}']),
        None => true,
    }
}

#[test]
fn a_literal_between_two_placeholders_is_still_sensitive() {
    assert!(!literal("Bearer {{token}}"));
    assert!(literal("{{prefix}}secret{{suffix}}"));
    assert!(literal("{{token}}-fragment"));
}

fn sensitive_json(key: &str, value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| sensitive_json(k, v)),
        Value::Array(list) => list.iter().any(|v| sensitive_json(key, v)),
        Value::String(text) => sensitive_key(key) && literal(text),
        Value::Null => false,
        _ => sensitive_key(key),
    }
}

fn sensitive_row(row: &KeyValue) -> bool {
    (row.secret || sensitive_key(&row.key)) && literal(&row.value)
}

fn sensitive_pairs(text: &str) -> bool {
    text.split(['?', '&', '\n']).any(|pair| {
        pair.split_once('=')
            .is_some_and(|(key, value)| sensitive_key(key.trim()) && literal(value))
    })
}

fn sensitive_body(body: &Body) -> bool {
    if body.form.iter().chain(&body.url_encoded).any(sensitive_row)
        || body
            .multipart
            .iter()
            .any(|p| sensitive_key(&p.name) && p.value.as_deref().is_some_and(literal))
    {
        return true;
    }
    if let Ok(json) = serde_json::from_str::<Value>(&body.raw) {
        return sensitive_json("", &json);
    }
    // Incomplete JSON is a normal state of the raw editor. A partial password
    // must not reach a temporary workspace file before the closing quote.
    sensitive_pairs(&body.raw)
        || body
            .raw
            .split('"')
            .enumerate()
            .any(|(i, word)| i % 2 == 1 && sensitive_key(word))
}

pub(super) fn field_text(key: &str, value: Option<&Value>) -> String {
    match value {
        None => "—".into(),
        Some(v) if sensitive_json(key, v) => "••••".into(),
        Some(v) => v.to_string(),
    }
}

impl Edit {
    pub(super) fn sensitive(&self) -> bool {
        match self {
            Self::Url(text) => {
                sensitive_pairs(text)
                    || text.split_once("://").is_some_and(|(_, rest)| {
                        rest.split('/')
                            .next()
                            .is_some_and(|host| host.contains('@'))
                    })
            }
            Self::Param(_, Some(row)) | Self::Header(_, Some(row)) => sensitive_row(row),
            Self::Params(rows) | Self::Headers(rows) => rows.iter().any(sensitive_row),
            Self::Body(Some(body)) => sensitive_body(body),
            Self::Set(key, value) => sensitive_json(key, value),
            _ => false,
        }
    }

    pub(super) fn describe(
        &self,
        a: &Request,
        b: &Request,
        before: Option<&Object>,
        after: Option<&Object>,
    ) -> Change {
        let field = match self {
            Self::Method(_) => "方法".into(),
            Self::Url(_) => "地址".into(),
            Self::Params(_) => "查询参数".into(),
            Self::Headers(_) => "请求头".into(),
            Self::Param(k, _) => format!("参数 · {k}"),
            Self::Header(k, _) => format!("请求头 · {k}"),
            Self::Body(_) => "请求体".into(),
            Self::Set(k, _) | Self::Remove(k) => k.clone(),
            Self::Auth(_) => "鉴权".into(),
            Self::PreRequest(_) => "前置脚本".into(),
            Self::PostResponse(_) => "后置脚本".into(),
            Self::Assertions(_) => "断言".into(),
        };
        let display = |request: &Request, fields: Option<&Object>| -> String {
            match self {
                Self::Method(_) => request.method.clone(),
                Self::Url(_) if Self::Url(request.url.clone()).sensitive() => "••••".into(),
                Self::Url(_) => Redactor::default().redact_text(&request.url),
                Self::Params(_) => format!("{} 项", request.params.len()),
                Self::Headers(_) => format!("{} 项", request.headers.len()),
                Self::Param(k, _) | Self::Header(k, _) => {
                    let rows = if matches!(self, Self::Param(..)) {
                        &request.params
                    } else {
                        &request.headers
                    };
                    match rows.iter().find(|row| row.key == *k) {
                        Some(row) if sensitive_row(row) => "••••".into(),
                        Some(row) if row.enabled => row.value.clone(),
                        Some(row) => format!("已停用 · {}", row.value),
                        None => "—".into(),
                    }
                }
                Self::Body(_) => match &request.body {
                    Some(body) if sensitive_body(body) => "••••".into(),
                    Some(_) => crate::body::text_of(request),
                    None => "—".into(),
                },
                Self::Set(k, _) | Self::Remove(k) => field_text(k, fields.and_then(|o| o.get(k))),
                Self::Auth(_) => match &request.auth {
                    Some(Auth::Basic { .. }) => "Basic",
                    Some(Auth::Bearer { .. }) => "Bearer",
                    Some(Auth::ApiKey { .. }) => "API Key",
                    Some(Auth::None) => "无",
                    _ => "继承",
                }
                .into(),
                Self::PreRequest(_) => format!(
                    "{} 字符",
                    request
                        .pre_request_script
                        .as_deref()
                        .unwrap_or_default()
                        .chars()
                        .count()
                ),
                Self::PostResponse(_) => format!(
                    "{} 字符",
                    request
                        .post_response_script
                        .as_deref()
                        .unwrap_or_default()
                        .chars()
                        .count()
                ),
                Self::Assertions(_) => {
                    serde_json::to_string(&request.assertions).unwrap_or_default()
                }
            }
        };
        Change {
            field,
            before: display(a, before),
            after: display(b, after),
        }
    }
}
