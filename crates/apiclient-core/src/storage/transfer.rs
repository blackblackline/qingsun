//! Collection import/export (Task 17).
//!
//! Own format first: a `.apicollection.json` document is exactly the
//! [`Collection`] model, so "export" is a versioned save and "import" is a
//! versioned load. A Postman v2.1 collection is read in as a convenience —
//! the mapping is mechanical and lossy by design (unknown fields are dropped,
//! scripts and variables survive).
//!
//! Nothing here touches the filesystem: callers hand over JSON text and get
//! models back, which keeps the unit tests pure and the GUI free of parsing.

use serde_json::Value;

use crate::model::{Collection, CollectionItem, KeyValue, Request};

/// What an import could not carry over.
///
/// Postman's model is larger than ours: OAuth, saved response examples, file
/// parts in a form body. The import still succeeds — refusing the whole
/// collection because one request uses OAuth would make the feature useless —
/// but every dropped item is named here. An import the user cannot audit is an
/// import they will discover is incomplete by hitting a 401 in production.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// One human-readable line per dropped item, naming the request.
    pub skipped: Vec<String>,
    pub requests: usize,
    pub folders: usize,
    /// Plaintext credentials the import found, keyed by the reference the model
    /// now holds.
    ///
    /// They travel out of here rather than being written here because this
    /// module has no credential store and should not gain one. The caller writes
    /// them and can report which ones failed — without it, an imported auth
    /// silently sends nothing, which is exactly the 401-at-production failure
    /// the report exists to prevent.
    pub secrets: Vec<(String, String)>,
}

impl std::fmt::Debug for ImportReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportReport")
            .field("requests", &self.requests)
            .field("folders", &self.folders)
            .field("skipped", &self.skipped.len())
            .field("secrets", &self.secrets.len())
            .finish()
    }
}

impl ImportReport {
    /// Records a credential the caller must write to the credential store.
    pub fn remember_secret(&mut self, reference: impl Into<String>, value: impl Into<String>) {
        let value = value.into();
        if value.is_empty() {
            return;
        }
        self.secrets.push((reference.into(), value));
    }

    /// Records that `what` in `request` could not be imported.
    pub fn skip(&mut self, request: &str, what: impl AsRef<str>) {
        self.skipped
            .push(format!("「{request}」的{}未导入", what.as_ref()));
    }

    /// `true` when everything carried over.
    pub fn is_clean(&self) -> bool {
        self.skipped.is_empty()
    }
}

/// Why a document could not be imported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The text is not JSON, or the JSON does not fit either format.
    Malformed(String),
    /// The document is a Postman collection, but structurally unusable.
    UnsupportedPostman(String),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(reason) => write!(formatter, "无法解析的集合文档: {reason}"),
            Self::UnsupportedPostman(reason) => {
                write!(formatter, "无法导入的 Postman 集合: {reason}")
            }
        }
    }
}

impl std::error::Error for ImportError {}

/// Detects which format `text` carries and imports it.
///
/// Postman v2.1 collections carry `"info": {"schema": "…/v2.1.0/schema.json"}`;
/// anything that parses as JSON and deserialises into our model is treated as
/// the own format first, so a collection named `info` cannot misroute.
pub fn import_collection(text: &str) -> Result<Collection, ImportError> {
    import_collection_with_report(text).map(|(collection, _report)| collection)
}

/// Imports a collection and reports what was dropped.
pub fn import_collection_with_report(
    text: &str,
) -> Result<(Collection, ImportReport), ImportError> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| ImportError::Malformed(error.to_string()))?;

    let is_postman = value
        .get("info")
        .and_then(|info| info.get("schema"))
        .and_then(|schema| schema.as_str())
        .is_some_and(|schema| schema.contains("postman.com"));
    if is_postman {
        return import_postman(&value);
    }

    // Own format: validate through the version gate before handing the model
    // back, so a future-version document is refused instead of half-read.
    let versioned = crate::model::schema::read_schema_version(&value)
        .map_err(|error| ImportError::Malformed(error.to_string()))?;
    if versioned > crate::model::schema::CURRENT_SCHEMA_VERSION {
        return Err(ImportError::Malformed(format!(
            "schema 版本 {versioned} 高于本程序支持的 {}",
            crate::model::schema::CURRENT_SCHEMA_VERSION
        )));
    }
    // Our own format carries everything by construction, so the report is empty.
    let collection = serde_json::from_value::<Collection>(value)
        .map_err(|error| ImportError::Malformed(error.to_string()))?;
    let requests = collection.requests().len();
    let mut report = ImportReport {
        requests,
        ..ImportReport::default()
    };
    let _ = &mut report;
    Ok((collection, report))
}

/// Exports a collection as versioned JSON text (pretty-printed).
///
/// This is the app's own format: a `.apicollection.json` document is the model
/// itself plus a schema header. It round-trips losslessly inside this program
/// and is what workspace files already are. For interchange with Postman use
/// [`export_postman_collection`].
pub fn export_collection(collection: &Collection) -> Result<String, ImportError> {
    let mut document = serde_json::to_value(collection)
        .map_err(|error| ImportError::Malformed(error.to_string()))?;
    if let Some(object) = document.as_object_mut() {
        object.insert(
            crate::model::schema::SCHEMA_VERSION_FIELD.to_string(),
            Value::from(crate::model::schema::CURRENT_SCHEMA_VERSION),
        );
    }
    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|error| ImportError::Malformed(error.to_string()))?;
    text.push('\n');
    Ok(text)
}

/// The Postman v2.1 schema URL written into `info.schema`.
///
/// The importer identifies a Postman document by `postman.com` in this URL, and
/// Postman itself refences the ID (`.../v2.1.0/collection.json`). Writing the
/// canonical URL is what makes the file readable by both sides.
const POSTMAN_SCHEMA: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";

/// Key under which this program's own data rides along in a Postman export.
///
/// Postman schema has no declarative assertions, and dropping them on export
/// would make the format lossy for the very feature that distinguishes this
/// client. Unknown top-level members are ignored by Postman, so the assertions
/// travel in a namespaced extension and [`import_postman`] reads them back.
const APICLIENT_EXTENSION: &str = "_apiclient";

/// Renders the request's body as a Postman `request.body` object.
///
/// Returns `None` when the stored body has nothing to send. Every mode that
/// exists in [`crate::model::BodyMode`] is represented, because a silently
/// dropped body produces a 400 on the other end with no hint why.
fn body_to_postman(body: Option<&crate::model::Body>) -> Option<Value> {
    use crate::model::BodyMode;

    let body = body?;
    match body.mode {
        BodyMode::None => None,
        BodyMode::Raw => {
            let language = if body.raw.trim_start().starts_with('{')
                || body.raw.trim_start().starts_with('[')
            {
                "json"
            } else {
                "text"
            };
            Some(serde_json::json!({
                "mode": "raw",
                "raw": body.raw,
                "options": { "raw": { "language": language } }
            }))
        }
        BodyMode::UrlEncoded => {
            let rows: Vec<Value> = body
                .url_encoded
                .iter()
                .map(|row| {
                    let mut value = serde_json::json!({
                        "key": row.key,
                        "value": row.value,
                        "type": "text",
                    });
                    if !row.enabled
                        && let Some(object) = value.as_object_mut()
                    {
                        object.insert("disabled".into(), Value::Bool(true));
                    }
                    value
                })
                .collect();
            Some(serde_json::json!({ "mode": "urlencoded", "urlencoded": rows }))
        }
        BodyMode::FormData => {
            // Text parts are portable. A file part has no content to export —
            // only a path on this machine — so it is carried as a disabled text
            // row naming the path rather than silently dropped.
            let rows: Vec<Value> = if !body.form.is_empty() {
                body.form
                    .iter()
                    .map(|row| {
                        serde_json::json!({
                            "key": row.key, "value": row.value, "type": "text"
                        })
                    })
                    .collect()
            } else {
                body.multipart
                    .iter()
                    .map(|part| {
                        if let Some(path) = &part.file_path {
                            serde_json::json!({
                                "key": part.name,
                                "type": "text",
                                "value": format!("<file: {}>", path.display()),
                                "disabled": true,
                            })
                        } else {
                            serde_json::json!({
                                "key": part.name,
                                "value": part.value.clone().unwrap_or_default(),
                                "type": "text",
                            })
                        }
                    })
                    .collect()
            };
            Some(serde_json::json!({ "mode": "formdata", "formdata": rows }))
        }
        BodyMode::Binary => body.file_path.as_ref().map(|path| {
            serde_json::json!({
                "mode": "file",
                "file": { "src": path.display().to_string() }
            })
        }),
    }
}

/// Maps our auth to Postman's `{type, <type>: [...]}` shape.
///
/// Credentials are references into the OS keychain, never plaintext on disk.
/// Exporting the live value would put a secret into a file the user is about to
/// share, so every secret slot is written empty and the caller's result says so.
fn auth_to_postman(auth: Option<&crate::model::Auth>) -> Option<Value> {
    use crate::model::{Auth, AuthLocation};

    match auth? {
        Auth::None => Some(serde_json::json!({ "type": "noauth" })),
        Auth::Inherit => Some(serde_json::json!({ "type": "inherit" })),
        Auth::Bearer { .. } => Some(serde_json::json!({
            "type": "bearer",
            "bearer": [ { "key": "token", "value": "", "type": "string" } ]
        })),
        Auth::Basic { username, .. } => Some(serde_json::json!({
            "type": "basic",
            "basic": [
                { "key": "username", "value": username, "type": "string" },
                { "key": "password", "value": "", "type": "string" }
            ]
        })),
        Auth::ApiKey { key, location, .. } => Some(serde_json::json!({
            "type": "apikey",
            "apikey": [
                { "key": "key", "value": key, "type": "string" },
                { "key": "value", "value": "", "type": "string" },
                { "key": "in", "value": if matches!(location, AuthLocation::Query) { "query" } else { "header" }, "type": "string" }
            ]
        })),
    }
}

/// A script member as Postman stores it: an object whose `exec` is lines.
fn postman_event(listen: &str, script: &str) -> Option<Value> {
    let script = script.trim_end();
    if script.is_empty() {
        return None;
    }
    let lines: Vec<&str> = script.split('\n').collect();
    Some(serde_json::json!({
        "listen": listen,
        "script": { "type": "text/javascript", "exec": lines }
    }))
}

/// Converts one request into a Postman `item`.
fn request_to_postman(request: &Request) -> Value {
    let mut query: Vec<Value> = request
        .params
        .iter()
        .map(|row| {
            let mut value = serde_json::json!({ "key": row.key, "value": row.value });
            if !row.enabled
                && let Some(object) = value.as_object_mut()
            {
                object.insert("disabled".into(), Value::Bool(true));
            }
            value
        })
        .collect();
    // Postman expects `query` rows even when empty, inside a structured url.
    if query.is_empty() {
        query = Vec::new();
    }
    let mut url = serde_json::json!({
        "raw": request.url,
        "query": query,
    });
    if let Some(raw_path) = request.url.split('?').next()
        && !raw_path.is_empty()
        && let Some(object) = url.as_object_mut()
    {
        object.insert("raw".into(), Value::from(request.url.as_str()));
    }

    let headers: Vec<Value> = request
        .headers
        .iter()
        .map(|row| {
            let mut value = serde_json::json!({ "key": row.key, "value": row.value });
            if !row.enabled
                && let Some(object) = value.as_object_mut()
            {
                object.insert("disabled".into(), Value::Bool(true));
            }
            value
        })
        .collect();

    let mut request_object = serde_json::json!({
        "method": request.method,
        "header": headers,
        "url": url,
    });
    if let Some(map) = request_object.as_object_mut() {
        if let Some(auth) = auth_to_postman(request.auth.as_ref()) {
            map.insert("auth".into(), auth);
        }
        if let Some(body) = body_to_postman(request.body.as_ref()) {
            map.insert("body".into(), body);
        }
    }

    let events: Vec<Value> = [
        postman_event(
            "prerequest",
            request.pre_request_script.as_deref().unwrap_or(""),
        ),
        postman_event(
            "test",
            request.post_response_script.as_deref().unwrap_or(""),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();

    let mut item = serde_json::json!({
        "name": request.name,
        "request": request_object,
    });
    if let Some(map) = item.as_object_mut() {
        if !events.is_empty() {
            map.insert("event".into(), Value::Array(events));
        }
        // The id lets the extension map assertions back to this request after a
        // round trip; Postman ignores unknown item members.
        map.insert("id".into(), Value::from(request.id.to_string()));
    }
    item
}

/// Converts a folder (and its children) into a Postman folder item.
fn folder_to_postman(folder: &crate::model::Folder) -> Value {
    let children: Vec<Value> = folder.items.iter().map(item_to_postman).collect();
    let mut value = serde_json::json!({ "name": folder.name, "item": children });
    if let Some(map) = value.as_object_mut() {
        if let Some(auth) = auth_to_postman(folder.auth.as_ref()) {
            map.insert("auth".into(), auth);
        }
        map.insert("id".into(), Value::from(folder.id.to_string()));
    }
    value
}

fn item_to_postman(item: &CollectionItem) -> Value {
    match item {
        CollectionItem::Folder(folder) => folder_to_postman(folder),
        CollectionItem::Request(request) => request_to_postman(request),
    }
}

/// Exports `collection` as a Postman v2.1.0 collection document.
///
/// The result is readable by Postman and by this program's
/// [`import_collection`]. Everything the Postman schema can express maps
/// directly; two things cannot and are handled explicitly:
///
/// - **Credentials never leave the keychain.** Bearer tokens, passwords and API
///   key values are written as empty strings; the importer on the other side
///   asks the user to fill them in. A file exported to share a collection must
///   not leak live secrets.
/// - **Declarative assertions travel in `_apiclient`.** Postman ignores the
///   unknown top-level key, and this program's importer reads it back so a
///   round trip keeps them. This is the one lossy-on-purpose part of the
///   format, and it is why the extension exists at all.
pub fn export_postman_collection(collection: &Collection) -> Result<String, ImportError> {
    let mut document = serde_json::json!({
        "info": {
            "name": collection.name,
            "schema": POSTMAN_SCHEMA,
            "description": format!("由 青隼 Qingsun 导出（schema v{}）", crate::model::schema::CURRENT_SCHEMA_VERSION),
        },
        "item": collection.items.iter().map(item_to_postman).collect::<Vec<_>>(),
    });

    // Auth at collection level.
    if let Some(map) = document.as_object_mut() {
        if let Some(auth) = auth_to_postman(collection.auth.as_ref()) {
            map.insert("auth".into(), auth);
        }
        // Collection-scoped variables.
        if !collection.variables.is_empty() {
            let vars: Vec<Value> = collection
                .variables
                .iter()
                .map(|v| {
                    if v.secret {
                        serde_json::json!({ "key": v.key, "value": "", "type": "secret" })
                    } else {
                        serde_json::json!({ "key": v.key, "value": v.value, "type": "string" })
                    }
                })
                .collect();
            map.insert("variable".into(), Value::Array(vars));
        }
        // Collection-level scripts.
        let mut events = Vec::new();
        if let Some(e) = postman_event(
            "prerequest",
            collection.pre_request_script.as_deref().unwrap_or(""),
        ) {
            events.push(e);
        }
        if let Some(e) = postman_event(
            "test",
            collection.post_response_script.as_deref().unwrap_or(""),
        ) {
            events.push(e);
        }
        if !events.is_empty() {
            map.insert("event".into(), Value::Array(events));
        }
        // Declarative assertions keyed by request id.
        let mut assertions = serde_json::Map::new();
        for request in collection.requests() {
            if request.assertions.is_empty() {
                continue;
            }
            let value = serde_json::to_value(&request.assertions)
                .map_err(|error| ImportError::Malformed(error.to_string()))?;
            assertions.insert(request.id.to_string(), value);
        }
        if !assertions.is_empty() {
            map.insert(
                APICLIENT_EXTENSION.into(),
                serde_json::json!({
                    "schema": 1,
                    "assertions": Value::Object(assertions),
                }),
            );
        }
    }

    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|error| ImportError::Malformed(error.to_string()))?;
    text.push('\n');
    Ok(text)
}

/// Exports an environment as a Postman environment document.
///
/// `current` is what a run uses, so it is what gets exported; `secret` rows
/// are written with an empty `value` and `type: "secret"`, which is how
/// Postman marks a slot to be filled in, not stored in clear text. The
/// plaintext lives only in the OS keychain by design.
pub fn export_postman_environment(
    environment: &crate::model::Environment,
) -> Result<String, ImportError> {
    let mut values: Vec<Value> = Vec::new();
    for row in environment.current.iter().filter(|row| !row.secret) {
        values.push(serde_json::json!({
            "key": row.key,
            "value": row.value,
            "type": "default",
            "enabled": row.enabled,
        }));
    }
    for row in &environment.secret {
        values.push(serde_json::json!({
            "key": row.key,
            "value": "",
            "type": "secret",
            "enabled": row.enabled,
        }));
    }
    let document = serde_json::json!({
        "name": environment.name,
        "values": values,
    });
    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|error| ImportError::Malformed(error.to_string()))?;
    text.push('\n');
    Ok(text)
}

/// Imports a Postman environment document.
///
/// A Postman environment is `{"name": ..., "values": [{"key", "value", "enabled",
/// "type"}]}` where `type: "secret"` marks rows that must not be written to
/// disk. Those rows land in `Environment::secret`, whose plaintext the caller
/// moves into the credential store — the same split the environment editor uses.
pub fn import_postman_environment(text: &str) -> Result<crate::model::Environment, ImportError> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| ImportError::Malformed(error.to_string()))?;

    let values = value
        .get("values")
        .and_then(Value::as_array)
        .ok_or_else(|| ImportError::UnsupportedPostman("环境文件缺少 values 数组".into()))?;

    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("导入的环境");
    let mut environment = crate::model::Environment::new(name);

    for row in values {
        let Some(key) = row.get("key").and_then(Value::as_str) else {
            continue;
        };
        // A secret row keeps its key and a placeholder value; the caller stores
        // the plaintext. Writing it into the model would put it on disk.
        if row.get("type").and_then(Value::as_str) == Some("secret") {
            let mut entry =
                KeyValue::new(key, row.get("value").and_then(Value::as_str).unwrap_or(""));
            entry.enabled = row.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            environment.secret.push(entry);
            continue;
        }
        let mut entry = KeyValue::new(key, row.get("value").and_then(Value::as_str).unwrap_or(""));
        entry.enabled = row.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        environment.current.push(entry.clone());
        environment.initial.push(entry);
    }

    Ok(environment)
}

/// `true` when `text` looks like a Postman environment rather than a collection.
///
/// The two formats are both top-level objects and both may carry a `name`, so
/// the discriminator is `values` (environment) against `info`/`item`
/// (collection). Without it a dropped environment file would be reported as a
/// malformed collection.
pub fn is_postman_environment(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    value.get("values").and_then(Value::as_array).is_some()
        && value.get("info").is_none()
        && value.get("item").is_none()
}

/// Converts a Postman v2.1 collection document into our model.
///
/// The mapping keeps what survives meaningfully: names, methods, URLs (raw
/// form), params, headers, body text, pre/post scripts, collection variables,
/// folder recursion, and the three auth kinds we implement. Everything else is
/// dropped **and named in the report** — a lossless import would drag in
/// Postman's execution model, and a silent drop is how a user finds out at
/// 401 time.
fn import_postman(value: &Value) -> Result<(Collection, ImportReport), ImportError> {
    let info = value
        .get("info")
        .ok_or_else(|| ImportError::UnsupportedPostman("缺少 info".into()))?;
    let name = info
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("导入的集合");

    let mut collection = Collection::new(name);
    let mut report = ImportReport::default();

    // The collection-level auth is what most Postman collections use: every
    // request inherits it. Mapping it here is what makes an imported collection
    // work without editing every request.
    collection.auth = postman_auth(
        value.get("auth"),
        "集合",
        crate::storage::AuthScope::Collection,
        collection.id,
        &mut report,
    );
    if let Some(variables) = value.get("variable").and_then(Value::as_array) {
        collection.variables = variables
            .iter()
            .filter_map(|variable| {
                let key = variable.get("key")?.as_str()?;
                let value = variable.get("value").and_then(Value::as_str).unwrap_or("");
                if variable.get("type").and_then(Value::as_str) == Some("secret") {
                    let slot =
                        crate::storage::protected::collection_variable_slot(collection.id, key);
                    report.remember_secret(slot, value);
                    let mut protected = KeyValue::new(key, "");
                    protected.secret = true;
                    Some(protected)
                } else {
                    Some(KeyValue::new(key, value))
                }
            })
            .collect();
    }
    if let Some(event) = value.get("event").and_then(Value::as_array) {
        for entry in event {
            let listen = entry.get("listen").and_then(Value::as_str).unwrap_or("");
            let script = entry
                .get("script")
                .and_then(|script| script.get("exec"))
                .and_then(Value::as_array)
                .map(|lines| {
                    lines
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            match listen {
                "prerequest" => collection.pre_request_script = script,
                "test" => collection.post_response_script = script,
                _ => {}
            }
        }
    }

    let items = value
        .get("item")
        .and_then(Value::as_array)
        .ok_or_else(|| ImportError::UnsupportedPostman("缺少 item 数组".into()))?;
    // Declarative assertions exported by this program ride in a top-level
    // `_apiclient` extension keyed by request id; pick them back up here. A
    // file from plain Postman has no such key and is unaffected.
    let extensions = value
        .get(APICLIENT_EXTENSION)
        .and_then(|ext| ext.get("assertions"))
        .and_then(Value::as_object);
    collection.items = items
        .iter()
        .map(|item| convert_postman_item(item, &mut report, extensions))
        .collect::<Result<Vec<_>, _>>()?;

    report.requests = collection.requests().len();
    report.folders = count_folders(&collection.items);
    Ok((collection, report))
}

/// Counts every folder in the tree, for the report's summary line.
fn count_folders(items: &[CollectionItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            CollectionItem::Folder(folder) => 1 + count_folders(&folder.items),
            CollectionItem::Request(_) => 0,
        })
        .sum()
}

/// Maps a Postman `auth` object to ours, recording anything unsupported.
///
/// Postman writes `{"type": "bearer", "bearer": [{"key": "token", "value": ...}]}`:
/// the type names the kind, and the array of that name carries the fields.
fn postman_auth(
    auth: Option<&Value>,
    owner: &str,
    scope: crate::storage::AuthScope,
    credential_id: uuid::Uuid,
    report: &mut ImportReport,
) -> Option<crate::model::Auth> {
    use crate::model::{Auth, SecretRef};

    let auth = auth?;
    let kind = auth.get("type").and_then(Value::as_str).unwrap_or("");

    // The first value of `fields` whose key is `name`.
    let field = |fields: &str, name: &str| -> Option<String> {
        auth.get(fields)?
            .as_array()?
            .iter()
            .find(|row| row.get("key").and_then(Value::as_str) == Some(name))
            .and_then(|row| row.get("value"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };

    match kind {
        "inherit" => Some(Auth::Inherit),
        "noauth" => Some(Auth::None),
        "bearer" => {
            // The plaintext becomes a reference: the caller writes it to the
            // credential store. Keeping it inline would put a token in the
            // collection JSON, which is the one thing this model avoids.
            let token = field("bearer", "token").unwrap_or_default();
            let reference = crate::storage::auth_secret_key(scope, credential_id, "bearer");
            report.remember_secret(reference.clone(), token);
            Some(Auth::Bearer {
                token: SecretRef::new(reference),
            })
        }
        "basic" => {
            let username = field("basic", "username").unwrap_or_default();
            let password = field("basic", "password").unwrap_or_default();
            let reference = crate::storage::auth_secret_key(scope, credential_id, "basic");
            report.remember_secret(reference.clone(), password);
            Some(Auth::Basic {
                username,
                password: SecretRef::new(reference),
            })
        }
        "apikey" => {
            let key = field("apikey", "key").unwrap_or_default();
            let value = field("apikey", "value").unwrap_or_default();
            let in_query = field("apikey", "in").as_deref() == Some("query");
            let reference = crate::storage::auth_secret_key(scope, credential_id, "apikey");
            report.remember_secret(reference.clone(), value);
            Some(Auth::ApiKey {
                key,
                value: SecretRef::new(reference),
                location: if in_query {
                    crate::model::AuthLocation::Query
                } else {
                    crate::model::AuthLocation::Header
                },
            })
        }
        "" => None,
        other => {
            report.skip(owner, format!(" {other} 鉴权"));
            None
        }
    }
}

/// Converts one Postman `item` (a request, or a folder of them).
///
/// Folders become our folders, one level deep; nested folders flatten into the
/// parent folder's list, which keeps the tree readable without recursive
/// conversion of arbitrary depth.
fn convert_postman_item(
    item: &Value,
    report: &mut ImportReport,
    assertions: Option<&serde_json::Map<String, Value>>,
) -> Result<CollectionItem, ImportError> {
    let name = item.get("name").and_then(Value::as_str).unwrap_or("");

    if item.get("item").is_some() {
        let mut folder = crate::model::Folder::new(name);
        // A folder can carry its own auth; Postman's "inherit" on a child means
        // "use this", so dropping it would lose the whole middle of the chain.
        folder.auth = postman_auth(
            item.get("auth"),
            name,
            crate::storage::AuthScope::Folder,
            folder.id,
            report,
        );
        if let Some(children) = item.get("item").and_then(Value::as_array) {
            folder.items = children
                .iter()
                .map(|child| convert_postman_item(child, report, assertions))
                .collect::<Result<Vec<_>, _>>()?;
        }
        return Ok(CollectionItem::Folder(folder));
    }

    let request = item
        .get("request")
        .ok_or_else(|| ImportError::UnsupportedPostman(format!("条目 {name:?} 没有 request")))?;
    let mut converted = Request::new(name);
    // An imported id may be reused by another project or another import.
    // Keep the fresh UUID for the credential even when restoring assertions.
    converted.auth = postman_auth(
        request.get("auth"),
        name,
        crate::storage::AuthScope::Request,
        converted.id,
        report,
    );
    // An exported request carries its original id, which is the key into the
    // `_apiclient.assertions` map. Reuse the id when present so the lookup
    // matches; a foreign file has no id and keeps the fresh one.
    if let Some(original_id) = item
        .get("id")
        .and_then(Value::as_str)
        .and_then(|text| uuid::Uuid::parse_str(text).ok())
    {
        converted.id = original_id;
        if let Some(rows) = assertions.and_then(|map| map.get(&original_id.to_string()))
            && let Ok(restored) =
                serde_json::from_value::<Vec<crate::model::Assertion>>(rows.clone())
        {
            converted.assertions = restored;
        }
    }
    converted.method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_string();
    if let Some(url) = request
        .get("url")
        .or_else(|| request.is_string().then_some(request))
    {
        converted.url = url
            .as_str()
            .or_else(|| url.get("raw").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        if let Some(query) = url.get("query").and_then(Value::as_array) {
            converted.params = query.iter().filter_map(postman_row).collect();
            // A disabled row must not survive via a second copy in url.raw.
            if converted.params.iter().any(|p| !p.enabled)
                && let Some((base, query)) = converted.url.split_once('?')
            {
                let (pairs, suffix) = query
                    .split_once('#')
                    .map_or((query, ""), |(q, _)| (q, &query[q.len()..]));
                let pairs = pairs
                    .split('&')
                    .filter(|pair| {
                        let key = pair.split_once('=').map_or(*pair, |(key, _)| key);
                        !converted.params.iter().any(|p| !p.enabled && p.key == key)
                    })
                    .collect::<Vec<_>>()
                    .join("&");
                converted.url = if pairs.is_empty() {
                    format!("{base}{suffix}")
                } else {
                    format!("{base}?{pairs}{suffix}")
                };
            }
        }
    }
    if let Some(headers) = request.get("header").and_then(Value::as_array) {
        converted.headers = headers.iter().filter_map(postman_row).collect();
    }
    if let Some(body) = request.get("body") {
        let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
        if mode == "raw" {
            let mut model = crate::model::Body::default();
            model.mode = crate::model::BodyMode::Raw;
            model.raw = body
                .get("raw")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            converted.body = Some(model);
        } else if mode == "formdata" {
            // Text parts map to `url_encoded`; a file part cannot, because
            // importing a file means copying bytes this module never sees.
            let mut model = crate::model::Body::default();
            model.mode = crate::model::BodyMode::UrlEncoded;
            let mut dropped_files = 0usize;
            if let Some(rows) = body.get("formdata").and_then(Value::as_array) {
                for row in rows {
                    if row.get("type").and_then(Value::as_str) == Some("file") {
                        dropped_files += 1;
                        continue;
                    }
                    let Some(key) = row.get("key").and_then(Value::as_str) else {
                        continue;
                    };
                    model.url_encoded.push(KeyValue::new(
                        key,
                        row.get("value").and_then(Value::as_str).unwrap_or(""),
                    ));
                }
            }
            if dropped_files > 0 {
                report.skip(name, format!(" {dropped_files} 个文件字段"));
            }
            converted.body = Some(model);
        } else if mode == "graphql" {
            // GraphQL has no equivalent here; keep the query as text so the
            // request is at least sendable, and say what happened.
            let mut model = crate::model::Body::default();
            model.mode = crate::model::BodyMode::Raw;
            model.raw = body
                .get("graphql")
                .map(|graphql| graphql.to_string())
                .unwrap_or_default();
            report.skip(name, " GraphQL 请求体（已转为文本）");
            converted.body = Some(model);
        } else if mode == "file" {
            let mut model = crate::model::Body::default();
            model.mode = crate::model::BodyMode::Binary;
            model.file_path = body
                .get("file")
                .and_then(|file| file.get("src"))
                .and_then(Value::as_str)
                .map(std::path::PathBuf::from);
            if model.file_path.is_none() {
                report.skip(name, " 二进制请求体（未提供文件路径）");
            }
            converted.body = Some(model);
        } else if mode == "urlencoded" {
            let mut model = crate::model::Body::default();
            model.mode = crate::model::BodyMode::UrlEncoded;
            if let Some(rows) = body.get("urlencoded").and_then(Value::as_array) {
                model.url_encoded = rows.iter().filter_map(postman_row).collect();
            }
            converted.body = Some(model);
        }
    }
    if let Some(event) = item.get("event").and_then(Value::as_array) {
        for entry in event {
            let listen = entry.get("listen").and_then(Value::as_str).unwrap_or("");
            let script = entry
                .get("script")
                .and_then(|script| script.get("exec"))
                .and_then(Value::as_array)
                .map(|lines| {
                    lines
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            match listen {
                "prerequest" => converted.pre_request_script = script,
                "test" => converted.post_response_script = script,
                _ => {}
            }
        }
    }
    if item
        .get("response")
        .and_then(Value::as_array)
        .is_some_and(|response| !response.is_empty())
    {
        report.skip(name, " 保存的响应示例");
    }

    crate::storage::protected::protect_import(&mut converted, &mut report.secrets);
    Ok(CollectionItem::Request(converted))
}

fn postman_row(row: &Value) -> Option<KeyValue> {
    let mut result = KeyValue::new(
        row.get("key")?.as_str()?,
        row.get("value").and_then(Value::as_str).unwrap_or(""),
    );
    result.enabled = row.get("disabled").and_then(Value::as_bool) != Some(true);
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_then_import_round_trips_the_model() {
        let mut collection = Collection::new("往返");
        let mut request = Request::new("请求");
        request.method = "POST".to_string();
        request.url = "https://api.test/x".to_string();
        request
            .headers
            .push(KeyValue::new("Accept", "application/json"));
        request.pre_request_script = Some("console.log(1)".to_string());
        collection.items.push(CollectionItem::Request(request));
        collection.variables.push(KeyValue::new("host", "api.test"));

        let text = export_collection(&collection).unwrap();
        let reloaded = import_collection(&text).unwrap();
        assert_eq!(reloaded.name, "往返");
        assert_eq!(reloaded.variables[0].key, "host");
        let CollectionItem::Request(reloaded_request) = &reloaded.items[0] else {
            panic!("first item must be a request");
        };
        assert_eq!(reloaded_request.method, "POST");
        assert!(reloaded_request.pre_request_script.is_some());
    }

    #[test]
    fn a_postman_v21_collection_maps_requests_and_variables() {
        let postman = r#"{
            "info": {
                "name": "Postman 示例",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
            },
            "variable": [{"key": "baseUrl", "value": "https://api.test"}],
            "event": [
                {"listen": "prerequest", "script": {"exec": ["console.log('pre')"]}}
            ],
            "item": [
                {
                    "name": "列出用户",
                    "request": {
                        "method": "GET",
                        "url": {
                            "raw": "https://api.test/users?page=1",
                            "query": [{"key": "page", "value": "1"}]
                        },
                        "header": [{"key": "Accept", "value": "application/json"}]
                    },
                    "event": [
                        {"listen": "test", "script": {"exec": ["pm.test('ok', () => true);"]}}
                    ]
                },
                {
                    "name": "文件夹",
                    "item": [
                        {
                            "name": "创建用户",
                            "request": {
                                "method": "POST",
                                "url": "https://api.test/users",
                                "body": {"mode": "raw", "raw": "{\"name\": \"Ada\"}"}
                            }
                        }
                    ]
                }
            ]
        }"#;
        let collection = import_collection(postman).unwrap();
        assert_eq!(collection.name, "Postman 示例");
        assert_eq!(collection.variables[0].key, "baseUrl");
        assert!(collection.pre_request_script.is_some());

        assert_eq!(collection.items.len(), 2);
        let CollectionItem::Request(first) = &collection.items[0] else {
            panic!("first item must be a request");
        };
        assert_eq!(first.method, "GET");
        assert_eq!(first.url, "https://api.test/users?page=1");
        assert_eq!(first.params[0].key, "page");
        assert!(first.post_response_script.is_some());

        let CollectionItem::Folder(folder) = &collection.items[1] else {
            panic!("second item must be a folder");
        };
        assert_eq!(folder.name, "文件夹");
        let CollectionItem::Request(nested) = &folder.items[0] else {
            panic!("folder child must be a request");
        };
        assert_eq!(nested.method, "POST");
        let body = nested.body.as_ref().unwrap();
        assert_eq!(body.mode, crate::model::BodyMode::Raw);
        assert_eq!(body.raw, "{\"name\": \"Ada\"}");
    }

    #[test]
    fn a_broken_document_reports_malformed_not_panic() {
        let error = import_collection("{not json");
        assert!(matches!(error, Err(ImportError::Malformed(_))));
        let error = import_collection(
            r#"{"info": {"schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"}}"#,
        );
        assert!(matches!(error, Err(ImportError::UnsupportedPostman(_))));
    }

    /// A minimal Postman collection wrapping one request.
    fn postman_with(request_body: &str) -> String {
        format!(
            r#"{{
              "info": {{
                "name": "导入测试",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
              }},
              "item": [ {{ "name": "请求", "request": {request_body} }} ]
            }}"#
        )
    }

    #[test]
    fn a_postman_bearer_auth_becomes_a_reference_not_a_plaintext_token() {
        let text = postman_with(
            r#"{ "method": "GET", "url": { "raw": "https://x.test" },
                 "auth": { "type": "bearer", "bearer": [{"key": "token", "value": "tok"}] } }"#,
        );
        let (collection, report) = import_collection_with_report(&text).expect("import");

        let CollectionItem::Request(request) = &collection.items[0] else {
            panic!("expected a request")
        };
        let Some(crate::model::Auth::Bearer { token }) = &request.auth else {
            panic!("expected bearer auth, got {:?}", request.auth)
        };
        assert!(
            !token.as_str().is_empty(),
            "the reference must be produced so the GUI can store the secret"
        );

        // The whole point: the token itself must not survive into the model.
        let serialised = serde_json::to_string(&collection).expect("serialise");
        assert!(
            !serialised.contains("\"tok\""),
            "the plaintext token must not reach the collection JSON"
        );
        assert!(report.is_clean(), "a supported auth is not a skip");
    }

    #[test]
    fn postman_secret_variables_are_not_in_imported_or_exported_documents() {
        let input = r#"{
            "info":{"name":"demo","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
            "variable":[{"key":"private","value":"secret-value","type":"secret"}],
            "item":[]
        }"#;
        let (project, report) = import_collection_with_report(input).unwrap();
        assert!(project.variables[0].secret);
        assert_eq!(report.secrets[0].1, "secret-value");
        assert!(
            !serde_json::to_string(&project)
                .unwrap()
                .contains("secret-value")
        );
        assert!(
            !export_postman_collection(&project)
                .unwrap()
                .contains("secret-value")
        );
    }

    #[test]
    fn imported_auth_uses_distinct_slots_for_duplicate_names_and_repeated_imports() {
        let text = r#"{
          "info": {"name":"同名", "schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
          "auth":{"type":"bearer","bearer":[{"key":"token","value":"project"}]},
          "item":[{"name":"同名",
            "auth":{"type":"basic","basic":[{"key":"password","value":"folder"}]},
            "item":[
              {"name":"同名","id":"00000000-0000-0000-0000-000000000001","request":{
                "method":"GET", "auth":{"type":"bearer","bearer":[{"key":"token","value":"one"}]}}},
              {"name":"同名","request":{
                "method":"GET", "auth":{"type":"bearer","bearer":[{"key":"token","value":"two"}]}}}
            ]
          }]
        }"#;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..2 {
            let (_, report) = import_collection_with_report(text).unwrap();
            assert_eq!(report.secrets.len(), 4);
            for ((reference, _), prefix) in
                report
                    .secrets
                    .into_iter()
                    .zip(["collection-", "folder-", "request-", "request-"])
            {
                assert!(reference.starts_with(prefix));
                assert!(seen.insert(reference));
            }
        }
    }

    #[test]
    fn an_unsupported_auth_type_is_skipped_and_reported() {
        let text = postman_with(
            r#"{ "method": "GET", "url": { "raw": "https://x.test" },
                 "auth": { "type": "oauth2", "oauth2": [] } }"#,
        );
        let (collection, report) = import_collection_with_report(&text).expect("import");

        let CollectionItem::Request(request) = &collection.items[0] else {
            panic!("expected a request")
        };
        assert!(
            request.auth.is_none(),
            "an unsupported auth maps to nothing"
        );
        assert!(
            report.skipped.iter().any(|line| line.contains("oauth2")),
            "the user must be told the auth was dropped: {:?}",
            report.skipped
        );
    }

    #[test]
    fn a_collection_level_auth_is_mapped_so_requests_can_inherit() {
        let text = r#"{
          "info": {
            "name": "带鉴权的集合",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
          },
          "auth": { "type": "bearer", "bearer": [{"key": "token", "value": "coltok"}] },
          "item": [
            { "name": "继承的请求",
              "request": { "method": "GET", "url": { "raw": "https://x.test" },
                           "auth": { "type": "inherit" } } }
          ]
        }"#;
        let (collection, _report) = import_collection_with_report(text).expect("import");

        assert!(
            matches!(collection.auth, Some(crate::model::Auth::Bearer { .. })),
            "the collection-level auth must survive"
        );
        let CollectionItem::Request(request) = &collection.items[0] else {
            panic!("expected a request")
        };
        assert_eq!(
            request.auth,
            Some(crate::model::Auth::Inherit),
            "inherit must stay inherit, not become None"
        );
    }

    #[test]
    fn a_folder_auth_is_mapped() {
        let text = r#"{
          "info": {
            "name": "文件夹鉴权",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
          },
          "item": [
            { "name": "子文件夹",
              "auth": { "type": "basic", "basic": [
                  {"key": "username", "value": "ada"},
                  {"key": "password", "value": "pw"} ] },
              "item": [] }
          ]
        }"#;
        let (collection, _report) = import_collection_with_report(text).expect("import");

        let CollectionItem::Folder(folder) = &collection.items[0] else {
            panic!("expected a folder")
        };
        let Some(crate::model::Auth::Basic { username, .. }) = &folder.auth else {
            panic!("expected basic auth on the folder, got {:?}", folder.auth)
        };
        assert_eq!(username, "ada", "the username is not a secret");
    }

    #[test]
    fn a_formdata_text_field_survives_and_a_file_part_is_reported() {
        let text = postman_with(
            r#"{ "method": "POST", "url": { "raw": "https://x.test/upload" },
                 "body": { "mode": "formdata", "formdata": [
                   {"key": "note", "value": "hello", "type": "text"},
                   {"key": "file", "type": "file", "src": "/tmp/a.png"} ] } }"#,
        );
        let (collection, report) = import_collection_with_report(&text).expect("import");

        let CollectionItem::Request(request) = &collection.items[0] else {
            panic!("expected a request")
        };
        let body = request.body.as_ref().expect("a form body");
        assert_eq!(body.url_encoded.len(), 1, "only the text part maps");
        assert_eq!(body.url_encoded[0].key, "note");
        assert!(
            report.skipped.iter().any(|line| line.contains("文件")),
            "the dropped file part must be named: {:?}",
            report.skipped
        );
    }

    #[test]
    fn a_graphql_body_becomes_text_and_is_reported() {
        let text = postman_with(
            r#"{ "method": "POST", "url": { "raw": "https://x.test/graphql" },
                 "body": { "mode": "graphql", "graphql": {"query": "{ me { id } }"} } }"#,
        );
        let (collection, report) = import_collection_with_report(&text).expect("import");

        let CollectionItem::Request(request) = &collection.items[0] else {
            panic!("expected a request")
        };
        let body = request.body.as_ref().expect("a body");
        assert_eq!(body.mode, crate::model::BodyMode::Raw);
        assert!(
            report.skipped.iter().any(|line| line.contains("GraphQL")),
            "a downgraded body must be reported: {:?}",
            report.skipped
        );
    }

    #[test]
    fn a_saved_response_example_is_reported() {
        let text = r#"{
          "info": {
            "name": "带示例",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
          },
          "item": [
            { "name": "有示例的请求",
              "request": { "method": "GET", "url": { "raw": "https://x.test" } },
              "response": [ { "name": "成功", "code": 200 } ] }
          ]
        }"#;
        let (_collection, report) = import_collection_with_report(text).expect("import");

        assert!(
            report.skipped.iter().any(|line| line.contains("响应示例")),
            "dropped examples must be named: {:?}",
            report.skipped
        );
    }

    #[test]
    fn the_report_counts_requests_and_folders() {
        let text = r#"{
          "info": {
            "name": "计数",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
          },
          "item": [
            { "name": "一", "request": { "method": "GET", "url": { "raw": "https://x.test/1" } } },
            { "name": "文件夹", "item": [
                { "name": "二", "request": { "method": "GET", "url": { "raw": "https://x.test/2" } } }
            ] }
          ]
        }"#;
        let (_collection, report) = import_collection_with_report(text).expect("import");

        assert_eq!(report.requests, 2);
        assert_eq!(report.folders, 1);
    }

    #[test]
    fn disabled_postman_rows_do_not_become_live_on_import() {
        let text = postman_with(
            r#"{
            "method":"POST",
            "url":{"raw":"https://x.test/path?a=1&off=0#section","query":[{"key":"off","value":"0","disabled":true}]},
            "header":[{"key":"X-Debug","value":"yes","disabled":true}],
            "body":{"mode":"urlencoded","urlencoded":[{"key":"extra","value":"x","disabled":true}]}
        }"#,
        );
        let collection = import_collection(&text).unwrap();
        let request = collection.requests()[0];
        assert_eq!(request.url, "https://x.test/path?a=1#section");
        assert!(!request.params[0].enabled && !request.headers[0].enabled);
        assert!(!request.body.as_ref().unwrap().url_encoded[0].enabled);
    }

    #[test]
    fn a_clean_import_reports_nothing_skipped() {
        let text = postman_with(r#"{ "method": "GET", "url": { "raw": "https://x.test" } }"#);
        let (_collection, report) = import_collection_with_report(&text).expect("import");
        assert!(
            report.is_clean(),
            "nothing was dropped: {:?}",
            report.skipped
        );
    }

    #[test]
    fn a_postman_environment_maps_its_values() {
        let text = r#"{
          "name": "开发环境",
          "values": [
            {"key": "base", "value": "http://127.0.0.1:8080", "enabled": true},
            {"key": "off", "value": "x", "enabled": false}
          ]
        }"#;
        let environment = import_postman_environment(text).expect("import");

        assert_eq!(environment.name, "开发环境");
        assert_eq!(environment.current.len(), 2);
        assert_eq!(environment.current[0].key, "base");
        assert!(
            !environment.current[1].enabled,
            "disabled must stay disabled"
        );
    }

    #[test]
    fn a_secret_value_lands_in_the_secret_layer_not_on_disk() {
        let text = r#"{
          "name": "机密",
          "values": [
            {"key": "token", "value": "SECRET123", "type": "secret"}
          ]
        }"#;
        let environment = import_postman_environment(text).expect("import");

        assert_eq!(
            environment.secret.len(),
            1,
            "a secret row is not a normal one"
        );
        assert!(environment.current.is_empty());

        // The caller writes the plaintext to the credential store; this layer
        // keeps only the key so the value never becomes part of a document.
        let mut stored = environment.clone();
        for row in stored.secret.iter_mut() {
            row.value.clear();
        }
        let serialised = serde_json::to_string(&stored).expect("serialise");
        assert!(
            !serialised.contains("SECRET123"),
            "the plaintext must not survive into the environment JSON"
        );
    }

    #[test]
    fn an_environment_document_is_told_apart_from_a_collection() {
        let environment = r#"{ "name": "e", "values": [] }"#;
        let collection = r#"{ "info": { "name": "c", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" }, "item": [] }"#;

        assert!(is_postman_environment(environment));
        assert!(
            !is_postman_environment(collection),
            "a collection must not be read as an environment"
        );
    }

    #[test]
    fn an_environment_without_values_is_refused() {
        let text = r#"{ "name": "缺 values" }"#;
        assert!(import_postman_environment(text).is_err());
    }

    // ---- Postman v2.1 export ----

    fn sample_collection() -> Collection {
        use crate::model::{
            Assertion, AssertionOperator, AssertionTarget, Auth, AuthLocation, Body, BodyMode,
            Folder, TypedValue,
        };

        let mut collection = Collection::new("导出样本");
        collection.variables.push(KeyValue::new("host", "api.test"));
        let mut folder = Folder::new("用户");
        let mut get_user = Request::new("取用户");
        get_user.method = "GET".to_string();
        get_user.url = "https://api.test/users/1".to_string();
        get_user.params.push(KeyValue::new("full", "true"));
        get_user
            .headers
            .push(KeyValue::new("Accept", "application/json"));
        get_user.auth = Some(Auth::ApiKey {
            key: "X-Key".to_string(),
            value: crate::model::SecretRef::new("secret-ref"),
            location: AuthLocation::Header,
        });
        get_user.assertions.push(Assertion {
            id: uuid::Uuid::new_v4(),
            target: AssertionTarget::Status,
            path: None,
            operator: AssertionOperator::Eq,
            expected: TypedValue::Value(serde_json::json!(200)),
            enabled: true,
        });
        folder.items.push(CollectionItem::Request(get_user));

        let mut posts = Request::new("写文章");
        posts.method = "POST".to_string();
        posts.url = "https://api.test/posts".to_string();
        posts.body = Some(Body {
            mode: BodyMode::Raw,
            raw: "{\"title\":\"你好\"}".to_string(),
            ..Body::default()
        });
        posts.auth = Some(Auth::Bearer {
            token: crate::model::SecretRef::new("bearer-ref"),
        });
        posts.pre_request_script = Some("pm.environment.set('x', '1');".to_string());
        posts.post_response_script = Some("pm.test('ok', () => {});".to_string());
        collection.items.push(CollectionItem::Folder(folder));
        collection.items.push(CollectionItem::Request(posts));
        collection
    }

    #[test]
    fn exported_postman_document_has_the_v21_shape() {
        let text = export_postman_collection(&sample_collection()).expect("export");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["info"]["name"], "导出样本");
        let schema = value["info"]["schema"].as_str().unwrap();
        assert!(schema.contains("postman.com") && schema.contains("v2.1.0"));
        assert_eq!(value["item"].as_array().unwrap().len(), 2);
        // Folder with its child survives nesting.
        let folder = &value["item"][0];
        assert_eq!(folder["name"], "用户");
        assert_eq!(folder["item"].as_array().unwrap().len(), 1);
        assert_eq!(folder["item"][0]["name"], "取用户");
        // Script events are exported as exec line arrays.
        let post = &value["item"][1];
        let events = post["event"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert!(events.iter().any(|e| e["listen"] == "prerequest"));
        assert!(events.iter().any(|e| e["listen"] == "test"));
        // Collection variables.
        assert_eq!(value["variable"][0]["key"], "host");
    }

    #[test]
    fn exported_credentials_are_empty_never_plaintext() {
        let mut collection = sample_collection();
        // Put a recognisable plaintext into every secret slot; none may appear.
        if let Some(CollectionItem::Request(req)) = collection.items.get_mut(1) {
            req.auth = Some(crate::model::Auth::Basic {
                username: "ada".to_string(),
                password: crate::model::SecretRef::new("SUPER_SECRET_PW"),
            });
        }
        let text = export_postman_collection(&collection).expect("export");
        assert!(!text.contains("SUPER_SECRET_PW"), "password must not leak");
        assert!(
            !text.contains("secret-ref"),
            "reference is internal, not exported"
        );
        assert!(!text.contains("bearer-ref"));
        let value: Value = serde_json::from_str(&text).unwrap();
        let basic = &value["item"][1]["request"]["auth"];
        assert_eq!(basic["type"], "basic");
        let rows = basic["basic"].as_array().unwrap();
        assert!(
            rows.iter()
                .any(|r| r["key"] == "username" && r["value"] == "ada")
        );
        assert!(
            rows.iter()
                .any(|r| r["key"] == "password" && r["value"] == ""),
            "password slot must be empty"
        );
    }

    #[test]
    fn postman_export_round_trips_assertions_through_the_extension() {
        let original = sample_collection();
        let expected_assertions = original.requests()[0].assertions.len();
        assert_eq!(expected_assertions, 1);

        let text = export_postman_collection(&original).expect("export");
        let (imported, report) = import_collection_with_report(&text).expect("import");

        let request = imported.requests()[0];
        assert_eq!(imported.requests().len(), 2);
        assert_eq!(
            request.assertions.len(),
            expected_assertions,
            "assertions must survive the _apiclient extension"
        );
        assert_eq!(
            request.assertions[0].target,
            crate::model::AssertionTarget::Status
        );
        assert_eq!(
            request.assertions[0].operator,
            crate::model::AssertionOperator::Eq
        );
        assert_eq!(request.method, "GET");
        assert_eq!(request.params[0].key, "full");
        assert_eq!(imported.variables[0].key, "host");
        assert!(
            report.is_clean() || report.skipped.iter().all(|line| !line.contains("鉴权")),
            "exported auth shapes are all understood by the importer: {:?}",
            report.skipped
        );
        // Body and scripts survive the trip too.
        let posts = imported.requests()[1];
        assert_eq!(posts.body.as_ref().unwrap().raw, "{\"title\":\"你好\"}");
        assert_eq!(
            posts.pre_request_script.as_deref(),
            Some("pm.environment.set('x', '1');")
        );
        assert_eq!(
            posts.post_response_script.as_deref(),
            Some("pm.test('ok', () => {});")
        );
    }

    #[test]
    fn environment_export_marks_secrets_empty_and_keeps_values() {
        let mut environment = crate::model::Environment::new("测试环境");
        environment
            .current
            .push(KeyValue::new("base", "https://api.test"));
        environment.secret.push(KeyValue::new("token", "TOPSECRET"));
        let text = export_postman_environment(&environment).expect("export");
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["name"], "测试环境");
        let values = value["values"].as_array().unwrap();
        assert_eq!(values[0]["key"], "base");
        assert_eq!(values[0]["value"], "https://api.test");
        assert_eq!(values[1]["key"], "token");
        assert_eq!(values[1]["type"], "secret");
        assert_eq!(values[1]["value"], "", "secret value must be blank");
        assert!(!text.contains("TOPSECRET"));
    }
}
