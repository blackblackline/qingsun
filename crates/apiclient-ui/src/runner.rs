//! One complete request run: prepare → send → scripts → assertions.
//!
//! This is the GUI-side composition of core Tasks 6, 7 and 11. Core owns every
//! rule — script ordering, the single interpolation pass, the two-track merge —
//! so this module's only jobs are:
//!
//! 1. **before** the async runtime starts: run the pre-request script chain
//!    synchronously (QuickJS is synchronous anyway) and apply its edits to the
//!    run's scope stack;
//! 2. **inside** the runtime: build the prepared request (auth + one
//!    interpolation pass), send it, run the post-response script, evaluate the
//!    declarative assertions;
//! 3. translate the [`RunSummary`] for the view.
//!
//! The hook → engine split is deliberate: `PreRequestHook` is a synchronous
//! closure, and calling `block_on` inside a runtime worker would panic. Running
//! the chain before `block_on` avoids the nesting entirely while producing the
//! same observable order core documents.

use std::sync::Arc;

use apiclient_core::assertion::{RunSummary, evaluate};
use apiclient_core::http::{
    CancellationToken, HttpEngine, PreparedRequest, prepare_request_with_secrets,
};
use apiclient_core::model::{
    Auth, BodyMode, Collection, Folder, Request, ScriptPhase, SecretRef, resolve_auth,
};
use apiclient_core::script::{ScopeSnapshot, ScriptEngine, ScriptInput, ScriptOutput};
use apiclient_core::variable::{Scope, ScopeStack};

/// The engines a run needs.
///
/// Both are cheap handles; one instance serves the process, and every script
/// execution still creates its own isolated QuickJS runtime inside core.
#[derive(Clone)]
pub struct Engines {
    pub http: Arc<HttpEngine>,
    pub scripts: Arc<ScriptEngine>,
}

impl Engines {
    /// Engines built from application settings.
    ///
    /// A settings change that touches the transport needs a restart, because
    /// this runs once at startup — see `Settings::needs_restart`.
    pub fn with_settings(settings: &apiclient_core::model::Settings) -> Result<Self, String> {
        Ok(Self {
            http: Arc::new(HttpEngine::with_settings(settings).map_err(|e| e.to_string())?),
            scripts: Arc::new(ScriptEngine::new()),
        })
    }

    /// Engines with the documented defaults.
    pub fn with_defaults() -> Result<Self, String> {
        Ok(Self {
            http: Arc::new(HttpEngine::with_defaults().map_err(|e| e.to_string())?),
            scripts: Arc::new(ScriptEngine::new()),
        })
    }
}

/// Everything one send needs, captured from the UI thread before the worker
/// starts. The worker never touches the UI or the shared `AppState`.
pub struct SendJob {
    pub request: Request,
    pub collection_script: Option<String>,
    /// The collection the request belongs to, so `inherit` can be resolved.
    ///
    /// `None` when the caller has no tree in hand (a bare request); the
    /// request's own auth setting is then the only one that applies.
    pub collection: Option<Collection>,
    /// The folder chain from outermost to innermost, for the same reason.
    pub folders: Vec<Folder>,
    pub scopes: ScopeStack,
    pub cancel: CancellationToken,
}

/// How the run resolves credential references (from the active environment).
pub type SecretResolver<'a> = &'a dyn Fn(&SecretRef) -> Option<String>;

/// Runs one request to completion, blocking the calling thread, and returns
/// both the summary and the scope stack **as the scripts left it**.
///
/// The returned stack is what a collection runner threads into the next
/// request: pre- and post-response scripts may write variables that later
/// requests interpolate, which is the documented cross-request flow.
///
/// Three strictly separated phases, so no tokio runtime is ever nested:
///
/// 1. **sync** — the pre-request script chain (each script gets a throwaway
///    runtime that dies before the next line runs);
/// 2. **async** — the HTTP exchange, inside one current-thread runtime;
/// 3. **sync** — the post-response script and the declarative assertions,
///    after that runtime is dropped.
pub fn execute_with_state(
    engines: &Engines,
    job: SendJob,
    secrets: SecretResolver<'_>,
) -> (RunSummary, ScopeStack) {
    let mut scopes = job.scopes.clone();
    let mut summary = RunSummary::default();
    if job.request.pending_import().is_some() {
        summary.script_error = Some("导入待核对，未发送。请打开接口并点击「核对导入」。".into());
        return (summary, scopes);
    }
    run_script_chain(
        engines,
        &job,
        ScriptPhase::PreRequest,
        &mut scopes,
        &mut summary,
    );
    if summary.script_error.is_some() {
        return (summary, scopes);
    }

    // The HTTP runtime must be gone before post-response scripts start.
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建运行时: {error}"))
        .and_then(|runtime| runtime.block_on(send(engines, &job, &scopes, secrets)));
    match outcome {
        Ok(response) => {
            summary.http = Some(response);
            run_script_chain(
                engines,
                &job,
                ScriptPhase::PostResponse,
                &mut scopes,
                &mut summary,
            );
            if let Some(response) = &summary.http {
                summary.declarative_results = evaluate(&job.request.assertions, response);
            }
        }
        Err(error) => summary.script_error = Some(error),
    }
    (summary, scopes)
}

/// Single-send entry point: discards the returned scope stack.
pub fn execute(engines: &Engines, job: SendJob, secrets: SecretResolver<'_>) -> RunSummary {
    execute_with_state(engines, job, secrets).0
}

/// Both phases run from the project through outer and inner folders to
/// the request. Each script sees the variables left by the previous one.
/// The HTTP pipeline receives no script hook, so no layer is executed twice.
fn run_script_chain(
    engines: &Engines,
    job: &SendJob,
    phase: ScriptPhase,
    scopes: &mut ScopeStack,
    summary: &mut RunSummary,
) {
    let project = job.collection.as_ref();
    let (parent, request) = match phase {
        ScriptPhase::PreRequest => (
            job.collection_script
                .as_deref()
                .or_else(|| project?.pre_request_script.as_deref()),
            job.request.pre_request_script.as_deref(),
        ),
        ScriptPhase::PostResponse => (
            project.and_then(|c| c.post_response_script.as_deref()),
            job.request.post_response_script.as_deref(),
        ),
    };
    let folders = job.folders.iter().filter_map(|folder| match phase {
        ScriptPhase::PreRequest => folder.pre_request_script.as_deref(),
        ScriptPhase::PostResponse => folder.post_response_script.as_deref(),
    });
    for source in parent.into_iter().chain(folders).chain(request) {
        if source.trim().is_empty() {
            continue;
        }
        let response = summary.http.as_ref().map(response_snapshot);
        match run_script(engines, source, phase, scopes, response, &job.cancel) {
            Ok(output) => {
                apply_output(scopes, &output.vars);
                summary.console.extend(output.console);
                summary.script_results.extend(output.tests);
            }
            Err(error) => {
                summary.script_error = Some(match phase {
                    ScriptPhase::PreRequest => format!("pre-request script failed: {error}"),
                    ScriptPhase::PostResponse => error,
                });
                break;
            }
        }
    }
}

/// Executes one script synchronously and returns its envelope.
///
/// MUST only run where no tokio runtime is active: the throwaway
/// current-thread runtime here would otherwise nest inside the caller's
/// runtime and panic ("Cannot start a runtime from within a runtime").
fn run_script(
    engines: &Engines,
    source: &str,
    phase: ScriptPhase,
    scopes: &ScopeStack,
    response: Option<serde_json::Value>,
    cancel: &CancellationToken,
) -> Result<ScriptOutput, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建脚本运行时: {error}"))?;

    let mut input = ScriptInput::new(phase, scopes.snapshot());
    input.response = response;
    // The request may also be cancelled while this phase is running.
    if cancel.is_cancelled() {
        return Err("已取消".to_string());
    }
    runtime
        .block_on(engines.scripts.execute(source, input, cancel.clone()))
        .map_err(|error| error.to_string())
}

/// Applies a script's variable edits onto the run's scope stack.
///
/// Every layer is restored, not merged: the snapshot is the full post-script
/// state of each layer, so a key the script removed disappears from the run's
/// stack too — exactly what core's live mirror documents.
fn apply_output(scopes: &mut ScopeStack, vars: &ScopeSnapshot) {
    for scope in Scope::ALL {
        scopes.restore_layer(scope, vars);
    }
}

/// Phase 2: send only. The runtime dies before phase 3 starts, so the
/// post-response script never runs inside an active tokio context.
async fn send(
    engines: &Engines,
    job: &SendJob,
    scopes: &ScopeStack,
    secrets: SecretResolver<'_>,
) -> Result<apiclient_core::model::Response, String> {
    let prepared = prepare_send(job, scopes, secrets)?;
    engines
        .http
        .send(prepared, job.cancel.clone())
        .await
        .map_err(|error| error.to_string())
}

const CREDENTIAL_REQUIRED: &str = "凭据不可用，已阻止发送。请在当前电脑和账户下重新填写。";

/// Resolve only protected placeholders used by this send. The temporary
/// transport scopes never reach scripts or subsequent requests in a batch.
/// Basic credentials and form rows need substitution before byte encoding.
fn bind_protected(
    text: &mut String,
    wire: &mut ScopeStack,
    secrets: SecretResolver<'_>,
    before_encoding: bool,
) -> Result<(), String> {
    let mut rest = text.as_str();
    let mut encoded_input = String::new();
    while let Some(start) = rest.find("{{") {
        let Some((name, after)) = rest[start + 2..].split_once("}}") else {
            break;
        };
        let key = name.trim();
        let reference = wire.environment_secret(key).or_else(|| {
            if apiclient_core::storage::protected::is_slot(key) {
                return Some(key);
            }
            let (id, _) = key.strip_prefix("env:")?.split_once('/')?;
            uuid::Uuid::parse_str(id).ok().map(|_| key)
        });
        if let Some(reference) = reference {
            let value = secrets(&SecretRef::new(reference))
                .filter(|v| !v.trim().is_empty())
                .ok_or(CREDENTIAL_REQUIRED)?;
            if before_encoding {
                encoded_input.push_str(&rest[..start]);
                encoded_input.push_str(&value);
            } else {
                wire.set(Scope::Environment, key, value);
            }
        } else if before_encoding {
            encoded_input.push_str(&rest[..rest.len() - after.len()]);
        }
        rest = after;
    }
    if before_encoding && !encoded_input.is_empty() {
        encoded_input.push_str(rest);
        *text = encoded_input;
    }
    Ok(())
}

/// All send paths converge here, including inherited and scenario credentials.
/// The provider is read once per selected auth value, before transport starts.
fn prepare_send(
    job: &SendJob,
    scopes: &ScopeStack,
    secrets: SecretResolver<'_>,
) -> Result<PreparedRequest, String> {
    let mut request = job.request.clone();
    let mut wire = scopes.clone();
    let mut bind = |text: &mut String, encoded| bind_protected(text, &mut wire, secrets, encoded);
    bind(&mut request.url, false)?;
    for row in request
        .headers
        .iter_mut()
        .chain(&mut request.params)
        .filter(|r| r.enabled)
    {
        bind(&mut row.key, false)?;
        bind(&mut row.value, false)?;
    }
    if let Some(body) = request.body.as_mut() {
        match body.mode {
            BodyMode::Raw => {
                // Inline credentials in an imported JSON document protect the
                // whole raw body. Recover it before the ordinary template pass.
                if let Some(slot) = body
                    .raw
                    .strip_prefix("{{")
                    .and_then(|v| v.strip_suffix("}}"))
                    && apiclient_core::storage::protected::is_slot(slot)
                {
                    body.raw = secrets(&SecretRef::new(slot))
                        .filter(|v| !v.trim().is_empty())
                        .ok_or(CREDENTIAL_REQUIRED)?;
                }
                bind(&mut body.raw, false)?;
            }
            BodyMode::FormData | BodyMode::UrlEncoded => {
                let rows = if body.mode == BodyMode::FormData {
                    &mut body.form
                } else {
                    &mut body.url_encoded
                };
                for row in rows.iter_mut().filter(|r| r.enabled) {
                    bind(&mut row.key, true)?;
                    bind(&mut row.value, true)?;
                }
            }
            _ => {}
        }
    }

    let explicit = request.headers.iter().any(|r| {
        r.enabled && r.key.eq_ignore_ascii_case("Authorization") && !r.value.trim().is_empty()
    });
    let mut auth = if explicit {
        Auth::None
    } else if let Some(project) = &job.collection {
        resolve_auth(&request, &job.folders.iter().collect::<Vec<_>>(), project)
    } else {
        request.auth.clone().unwrap_or_default()
    };
    let reference = match &mut auth {
        Auth::Basic { username, password } => {
            bind(username, true)?;
            Some((password, true))
        }
        Auth::Bearer { token } => Some((token, false)),
        Auth::ApiKey { key, value, .. } => {
            if key.trim().is_empty() {
                return Err(CREDENTIAL_REQUIRED.into());
            }
            bind(key, false)?;
            Some((value, false))
        }
        Auth::Inherit | Auth::None => None,
    };
    let credential = if let Some((reference, encoded)) = reference {
        // Legacy name-derived imports can collide across projects.
        if reference.as_str().is_empty() || reference.as_str().starts_with("import-") {
            return Err(CREDENTIAL_REQUIRED.into());
        }
        let mut value = secrets(reference)
            .filter(|v| !v.trim().is_empty())
            .ok_or(CREDENTIAL_REQUIRED)?;
        bind(&mut value, encoded)?;
        Some(value)
    } else {
        None
    };
    request.auth = Some(auth);
    prepare_request_with_secrets(&request, &[], &[], &wire, None, &|_| credential.clone())
        .map_err(|error| error.to_string())
}

/// The response fields a post-response script reads (`pm.response.*`).
fn response_snapshot(response: &apiclient_core::model::Response) -> serde_json::Value {
    serde_json::json!({
        "status": response.status,
        "statusText": response.status_text,
        "headers": response.headers.iter().map(|header| {
            serde_json::json!({"key": header.key, "value": header.value})
        }).collect::<Vec<_>>(),
        "bodyText": response.body_text,
        "truncated": response.truncated,
        "elapsedMs": response.elapsed_ms,
        "sizeBytes": response.size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::model::{AuthLocation, Body, KeyValue, Response};

    fn append(value: &str) -> Option<String> {
        Some(format!(
            r#"pm.variables.set("order", (pm.variables.get("order") || "") + "{value}");"#
        ))
    }

    #[test]
    fn pending_import_stops_before_scripts_or_transport() {
        let mut job = nested_job();
        job.request.import_review = Some(apiclient_core::model::request::ImportReview {
            source_id: uuid::Uuid::new_v4(),
            reason: "不支持的鉴权".into(),
            confirmed: false,
        });
        job.request.pre_request_script = Some("throw new Error('must never run');".into());
        let engines = Engines::with_defaults().unwrap();
        let summary = execute(&engines, job, &|_| panic!("must not resolve credentials"));
        assert!(summary.http.is_none());
        assert!(summary.script_error.unwrap().contains("待核对"));
    }

    fn nested_job() -> SendJob {
        let mut project = Collection::new("project");
        project.pre_request_script = append("A");
        project.post_response_script = append("1");
        let mut outer = Folder::new("outer");
        outer.pre_request_script = append("B");
        outer.post_response_script = append("2");
        let mut inner = Folder::new("inner");
        inner.pre_request_script = append("C");
        inner.post_response_script = append("3");
        let mut request = Request::new("request");
        request.pre_request_script = append("D");
        request.post_response_script = append("4");
        SendJob {
            request,
            collection_script: project.pre_request_script.clone(),
            collection: Some(project),
            folders: vec![outer, inner],
            scopes: ScopeStack::new(),
            cancel: CancellationToken::new(),
        }
    }

    #[test]
    fn missing_credentials_and_legacy_imports_stop_before_transport() {
        let mut job = nested_job();
        job.request.url = "https://example.invalid/".into();
        for auth in [
            Auth::Basic {
                username: "ada".into(),
                password: "password".into(),
            },
            Auth::Bearer {
                token: "token".into(),
            },
            Auth::ApiKey {
                key: "key".into(),
                value: "api".into(),
                location: AuthLocation::Header,
            },
            Auth::ApiKey {
                key: "key".into(),
                value: "api".into(),
                location: AuthLocation::Query,
            },
        ] {
            job.folders[1].auth = Some(auth);
            for missing in [None, Some(String::new())] {
                let error = prepare_send(&job, &job.scopes, &|_| missing.clone()).unwrap_err();
                assert!(error.contains("重新填写"));
            }
        }
        job.request.auth = Some(Auth::Bearer {
            token: "import-旧项目-bearer".into(),
        });
        assert!(prepare_send(&job, &job.scopes, &|_| Some("ambiguous".into())).is_err());
        job.request
            .headers
            .push(KeyValue::new("authorization", "Bearer manual"));
        let prepared =
            prepare_send(&job, &job.scopes, &|_| panic!("explicit header wins")).unwrap();
        assert_eq!(prepared.headers[0].1, "Bearer manual");
        job.request.headers[0].enabled = false;
        assert!(prepare_send(&job, &job.scopes, &|_| None).is_err());
        job.request.auth = Some(Auth::None);
        assert!(prepare_send(&job, &job.scopes, &|_| None).is_ok());
    }

    #[test]
    fn protected_variables_block_only_requests_that_reference_them() {
        let mut job = nested_job();
        let reference = format!("env:{}/api_token", uuid::Uuid::new_v4());
        job.scopes
            .declare_environment_secret("api_token", reference.clone());
        job.request.url = "https://example.invalid/{{ordinary}}".into();
        let prepared = prepare_send(&job, &job.scopes, &|_| None).unwrap();
        // Ordinary unresolved placeholders survive interpolation. URL parsing
        // then percent-encodes braces in the path as it does for any request.
        assert_eq!(prepared.url, "https://example.invalid/%7B%7Bordinary%7D%7D");
        job.scopes.set(Scope::Environment, "ordinary", "resolved");
        let prepared = prepare_send(&job, &job.scopes, &|_| None).unwrap();
        assert_eq!(prepared.url, "https://example.invalid/resolved");
        job.request
            .headers
            .push(KeyValue::new("Authorization", "Bearer {{ api_token }}"));
        assert!(prepare_send(&job, &job.scopes, &|_| None).is_err());
        let resolver = |key: &SecretRef| (key.as_str() == reference).then(|| "a&b".to_string());
        let prepared = prepare_send(&job, &job.scopes, &resolver).unwrap();
        assert_eq!(prepared.headers[0].1, "Bearer a&b");
        assert_eq!(job.scopes.get("api_token"), None);
        job.request.headers[0].enabled = false;
        assert!(prepare_send(&job, &job.scopes, &|_| None).is_ok());
        job.request.body = Some(Body {
            mode: BodyMode::FormData,
            form: vec![KeyValue::new("token", "{{api_token}}")],
            ..Body::default()
        });
        assert!(prepare_send(&job, &job.scopes, &|_| None).is_err());
        let prepared = prepare_send(&job, &job.scopes, &resolver).unwrap();
        assert_eq!(prepared.body.unwrap(), b"token=a%26b");
        job.request.body = None;
        job.request.url = format!("https://example.invalid/?key={{{{{reference}}}}}");
        assert!(prepare_send(&job, &job.scopes, &|_| None).is_err());
    }

    #[test]
    fn postman_inline_credentials_are_recovered_only_for_the_wire_request() {
        let text = r#"{
            "info":{"name":"demo","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
            "item":[{"name":"echo","request":{
                "url":{"raw":"https://example.invalid/?api_key=private-query&page=2"},
                "header":[{"key":"Authorization","value":"Bearer private-header"}],
                "body":{"mode":"raw","raw":"{\"password\":\"private-body\",\"region\":\"{{region}}\"}"}
            }}]
        }"#;
        let (project, report) =
            apiclient_core::storage::import_collection_with_report(text).unwrap();
        let document = serde_json::to_string(&project).unwrap();
        assert!(!document.contains("private-"));
        assert!(!format!("{report:?}").contains("private-"));
        let mut job = nested_job();
        job.request = project.requests()[0].clone();
        job.scopes.set(Scope::Environment, "region", "test");
        assert!(prepare_send(&job, &job.scopes, &|_| None).is_err());
        let lookup = |key: &SecretRef| {
            report
                .secrets
                .iter()
                .find(|(name, _)| name == key.as_str())
                .map(|(_, value)| value.clone())
        };
        let prepared = prepare_send(&job, &job.scopes, &lookup).unwrap();
        assert!(prepared.url.ends_with("?api_key=private-query&page=2"));
        assert_eq!(prepared.headers[0].1, "Bearer private-header");
        assert_eq!(
            prepared.body.unwrap(),
            br#"{"password":"private-body","region":"test"}"#
        );
        assert!(
            !serde_json::to_string(&job.request)
                .unwrap()
                .contains("private-")
        );
    }

    #[test]
    fn auth_templates_resolve_protected_values_before_basic_encoding() {
        let mut job = nested_job();
        job.request.url = "https://example.invalid/".into();
        job.scopes
            .declare_environment_secret("token", "env:test/token".into());
        job.request.auth = Some(Auth::Basic {
            username: "ada".into(),
            password: "credential".into(),
        });
        let resolver = |key: &SecretRef| match key.as_str() {
            "credential" => Some("{{token}}".into()),
            "env:test/token" => Some("token".into()),
            _ => None,
        };
        let prepared = prepare_send(&job, &job.scopes, &resolver).unwrap();
        assert_eq!(prepared.headers[0].1, "Basic YWRhOnRva2Vu");
        let missing = |key: &SecretRef| (key.as_str() == "credential").then(|| "{{token}}".into());
        assert!(prepare_send(&job, &job.scopes, &missing).is_err());
    }

    #[test]
    fn both_script_phases_run_each_layer_once_and_share_local_variables() {
        let engines = Engines::with_defaults().unwrap();
        let mut job = nested_job();
        job.folders[1].post_response_script.as_mut().unwrap().push_str(
            r#"pm.test("folder", function () { pm.expect(pm.response.json().ok).to.equal(true); });"#,
        );
        job.request.post_response_script.as_mut().unwrap().push_str(
            r#"pm.test("request", function () { pm.expect(pm.variables.get("order")).to.equal("ABCD1234"); });"#,
        );
        let mut scopes = job.scopes.clone();
        let mut summary = RunSummary::default();
        run_script_chain(
            &engines,
            &job,
            ScriptPhase::PreRequest,
            &mut scopes,
            &mut summary,
        );
        assert_eq!(scopes.get("order"), Some("ABCD"), "{summary:?}");
        summary.http = Some(Response {
            body_text: r#"{"ok":true}"#.into(),
            ..Response::default()
        });
        run_script_chain(
            &engines,
            &job,
            ScriptPhase::PostResponse,
            &mut scopes,
            &mut summary,
        );
        assert!(summary.passed(), "{summary:?}");
        assert_eq!(summary.counts(), (2, 0));
        assert_eq!(scopes.get("order"), Some("ABCD1234"));
    }

    #[test]
    fn folder_pre_request_errors_stop_before_child_scripts_or_transport() {
        let engines = Engines::with_defaults().unwrap();
        let mut job = nested_job();
        job.folders[0].pre_request_script = Some("throw new Error('stop here')".into());
        let (summary, scopes) = execute_with_state(&engines, job, &|_| None);
        assert!(summary.http.is_none());
        assert!(summary.script_error.unwrap().contains("stop here"));
        assert_eq!(scopes.get("order"), Some("A"));
    }
}
