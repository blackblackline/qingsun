//! The import entry points: a paste box and a drop target.
//!
//! Both feed the same function. The paste box exists because a `curl` command
//! or a Postman document usually arrives as text in a chat window, and the drop
//! target exists because sometimes it arrives as a file.
//!
//! Slint's `DropArea` delivers `DataTransfer.file_paths()` from the operating
//! system, so a file drop needs no dialog and no new dependency. The paths are
//! read here rather than in the view: the view has no filesystem access.
//!
//! Every import reports what it could not carry over. The report is not a log
//! line — it is shown in the panel, because an import the user cannot audit is
//! one they discover is incomplete by hitting a 401 in production.

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::panels::curl::parse_curl;
use crate::state::AppState;
use crate::ui::MainWindow;

/// What one import produced, in the shape the panel shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportOutcome {
    /// The first line: what was imported, or why nothing was.
    pub summary: String,
    /// One line per dropped item.
    pub skipped: Vec<String>,
    /// The collection index that was created, if any.
    pub collection: Option<usize>,
}

impl ImportOutcome {
    fn failed(reason: impl Into<String>) -> Self {
        Self {
            summary: reason.into(),
            ..Self::default()
        }
    }
}

/// Classifies `text` and imports it.
///
/// The three formats are distinguished by structure, not by file extension: a
/// pasted block has no name, and a dropped file's name is not evidence about
/// its contents.
pub fn import_text(app: &mut AppState, text: &str) -> ImportOutcome {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ImportOutcome::failed("没有可导入的内容");
    }

    // A curl command is the one format that is not JSON.
    if trimmed.starts_with("curl") {
        return match parse_curl(trimmed) {
            Ok(parsed) => {
                let mut request = parsed.request;
                let name = format!("cURL 导入 {}", request.method);
                let pending = !parsed.unsupported.is_empty();
                if pending
                    && let Err(error) = crate::import_review::hold(
                        app,
                        &mut request,
                        "含未支持的 cURL 参数".into(),
                        trimmed,
                    )
                {
                    return ImportOutcome::failed(error);
                }
                // All generated credential ids belong to this new request.
                // No collection is published until all writes have succeeded.
                let mut project = apiclient_core::model::Collection::new(name);
                project
                    .items
                    .push(apiclient_core::model::CollectionItem::Request(request));
                let rollback = || {
                    crate::import_review::rollback(app, &project);
                    for (key, _) in &parsed.credentials {
                        let _ = app.secrets().delete(key);
                    }
                };
                for (key, value) in &parsed.credentials {
                    if app.secrets().set(key, value).is_err() {
                        rollback();
                        return ImportOutcome::failed("凭据无法安全保存，已取消 cURL 导入");
                    }
                }
                if let Err(error) = app.save_collection(&project) {
                    rollback();
                    return ImportOutcome::failed(error);
                }
                let index = app.collections.len();
                app.collections.push(project);
                ImportOutcome {
                    summary: if pending {
                        "已导入 1 个请求，待核对，完成前无法发送".into()
                    } else {
                        "已导入 1 个请求".into()
                    },
                    skipped: parsed
                        .unsupported
                        .into_iter()
                        .map(|flag| format!("未识别的参数 {flag}"))
                        .collect(),
                    collection: Some(index),
                }
            }
            Err(error) => ImportOutcome::failed(error.to_string()),
        };
    }

    if apiclient_core::storage::is_postman_environment(trimmed) {
        return match app.import_environment_with_report(trimmed) {
            Ok((index, warnings)) => {
                let name = app
                    .environments
                    .get(index)
                    .map(|environment| environment.name.clone())
                    .unwrap_or_default();
                let mut summary = format!("已导入环境「{name}」");
                for warning in warnings {
                    summary.push_str("\n提醒　");
                    summary.push_str(&warning);
                }
                ImportOutcome {
                    summary,
                    ..ImportOutcome::default()
                }
            }
            Err(error) => ImportOutcome::failed(error),
        };
    }

    match app.import_collection_text(trimmed) {
        Ok((index, report)) => {
            let name = app
                .collections
                .get(index)
                .map(|collection| collection.name.clone())
                .unwrap_or_default();
            ImportOutcome {
                summary: format!(
                    "已导入「{name}」：{} 个请求，{} 个文件夹",
                    report.requests, report.folders
                ),
                skipped: report.skipped,
                collection: Some(index),
            }
        }
        Err(error) => ImportOutcome::failed(error),
    }
}

/// Imports every file in `paths`, joining their reports.
///
/// Not reachable from the view: Slint's `DataTransfer` is opaque from `.slint`,
/// so a `DropArea` cannot hand paths to a callback. Kept because it is the
/// function a file dialog would call, and because two of its behaviours —
/// naming an unreadable file, continuing after one — are worth having tested
/// before that entry point exists.
///
/// A file that cannot be read is reported by name rather than aborting the
/// batch: dropping five files and getting nothing because the third was binary
/// would be a frustrating way to learn that.
pub fn import_files(app: &mut AppState, paths: &[String]) -> ImportOutcome {
    let mut summary_lines = Vec::new();
    let mut skipped = Vec::new();
    let mut first_collection = None;

    for path in paths {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let outcome = import_text(app, &text);
                if first_collection.is_none() {
                    first_collection = outcome.collection;
                }
                summary_lines.push(outcome.summary);
                skipped.extend(outcome.skipped);
            }
            Err(error) => {
                let name = std::path::Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone());
                skipped.push(format!("{name}：无法读取（{error}）"));
            }
        }
    }

    // Every file failed to read: the reasons are the whole answer, so they go
    // in the summary line too rather than being listed under an empty heading.
    if summary_lines.is_empty() {
        if skipped.is_empty() {
            return ImportOutcome::failed("没有可导入的文件");
        }
        return ImportOutcome {
            summary: format!("{} 个文件都无法导入", skipped.len()),
            skipped,
            collection: None,
        };
    }

    ImportOutcome {
        summary: summary_lines.join("；"),
        skipped,
        collection: first_collection,
    }
}

/// Paints an outcome into the panel the view shows.
pub fn paint(window: &MainWindow, outcome: &ImportOutcome) {
    window.set_import_summary(outcome.summary.as_str().into());
    let lines: Vec<slint::SharedString> = outcome
        .skipped
        .iter()
        .map(|line| slint::SharedString::from(line.as_str()))
        .collect();
    window.set_import_skipped(slint::ModelRc::new(slint::VecModel::from(lines)));
    window.set_import_open(true);
}

/// Connects the paste box and the drop target.
///
/// `refresh` repaints the sidebar and the request editor after an import, since
/// the import may have created a collection the sidebar has never drawn.
pub type ImportRefresh = Rc<dyn Fn(&MainWindow, &AppState, Option<usize>)>;

pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>, refresh: ImportRefresh) {
    {
        let weak = window.as_weak();
        let app = app.clone();
        let refresh = refresh.clone();
        window.on_import_text_submitted(move |text| {
            let Some(window) = weak.upgrade() else { return };
            let outcome = import_text(&mut app.borrow_mut(), &text);
            paint(&window, &outcome);
            // The owner captures the outgoing tab before changing the selection.
            refresh(&window, &app.borrow(), outcome.collection);
        });
    }
    {
        let weak = window.as_weak();
        window.on_import_paste_opened(move || {
            let Some(window) = weak.upgrade() else { return };
            // Start blank: a stale paste from last time would look like it was
            // already imported.
            window.set_import_text("".into());
            window.set_import_paste_open(true);
        });
    }
    {
        let weak = window.as_weak();
        window.on_import_closed(move || {
            let Some(window) = weak.upgrade() else { return };
            window.set_import_open(false);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("apiclient_import_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn app(tag: &str) -> AppState {
        AppState::open(&temp_root(tag)).expect("open")
    }

    fn collection_json() -> String {
        r#"{
          "info": {
            "name": "导入的集合",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
          },
          "item": [
            { "name": "请求", "request": { "method": "GET", "url": { "raw": "https://x.test" } } }
          ]
        }"#
        .to_string()
    }

    #[test]
    fn a_postman_collection_is_imported_and_reported() {
        let mut app = app("collection");
        let outcome = import_text(&mut app, &collection_json());

        assert!(outcome.summary.contains("已导入"), "{}", outcome.summary);
        assert!(outcome.summary.contains("1 个请求"), "{}", outcome.summary);
        assert_eq!(outcome.collection, Some(0));
        assert!(outcome.skipped.is_empty());
    }

    #[test]
    fn a_curl_command_becomes_a_request() {
        let mut app = app("curl");
        let outcome = import_text(&mut app, "curl -X POST https://api.test/x -d 'a=1'");

        assert!(
            outcome.summary.contains("已导入 1 个请求"),
            "{}",
            outcome.summary
        );
        let collection = outcome.collection.expect("a collection");
        let request = app.request(collection, 0).expect("the request");
        assert_eq!(request.method, "POST");
        assert_eq!(request.url, "https://api.test/x");
    }

    #[test]
    #[cfg(windows)]
    fn curl_credentials_survive_reopening_without_entering_the_project_document() {
        let root = temp_root("curl_secret");
        let mut app = AppState::open(&root).unwrap();
        // Unique per-run values make it impossible for a stale credential to
        // satisfy this round-trip assertion.
        let [password, cookie, api_key, query] =
            std::array::from_fn(|_| uuid::Uuid::new_v4().to_string());
        let auth = format!("ada:{password}");
        let header = format!("X-Api-Key: {api_key}");
        let command = format!(
            "curl -u {auth} -b 'id={cookie}' -H '{header}' 'https://example.invalid/?token={query}'"
        );
        let outcome = import_text(&mut app, &command);
        assert_eq!(outcome.collection, Some(0), "{}", outcome.summary);
        drop(app);
        let reopened = AppState::open(&root).unwrap();
        let request = reopened.request(0, 0).unwrap();
        let values = reopened.snapshot_for_requests(0, &[&request]);
        let project = std::fs::read_dir(root.join("collections"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = std::fs::read_to_string(project).unwrap();
        for marker in [password, cookie, api_key, query] {
            assert!(!text.contains(&marker));
            assert!(values.values().any(|value| value.contains(&marker)));
        }
    }

    #[test]
    fn an_unsupported_curl_flag_is_reported() {
        let mut app = app("curl_flag");
        let outcome = import_text(&mut app, "curl --trace-ascii out.txt https://api.test/x");

        assert!(
            outcome.skipped.iter().any(|line| line.contains("trace")),
            "a dropped flag must be shown: {:?}",
            outcome.skipped
        );
    }

    #[test]
    fn an_environment_document_is_told_apart_from_a_collection() {
        let mut app = app("environment");
        let text = r#"{ "name": "导入环境", "values": [ {"key": "base", "value": "http://x"} ] }"#;
        let outcome = import_text(&mut app, text);

        assert!(
            outcome.summary.contains("已导入环境"),
            "{}",
            outcome.summary
        );
        assert_eq!(
            outcome.collection, None,
            "an environment creates no collection"
        );
        assert_eq!(app.environments.len(), 1);
    }

    #[test]
    fn a_temporary_secret_is_reported_without_echoing_it() {
        let mut app = app("environment_secret_warning");
        let text =
            r#"{ "name":"开发", "values":[{"key":" ", "type":"secret", "value":"hidden-value"}] }"#;
        let outcome = import_text(&mut app, text);
        assert!(outcome.summary.contains("已导入环境「开发」"));
        assert!(outcome.summary.contains("密钥缺少名称"));
        assert!(!outcome.summary.contains("hidden-value"));
        assert!(outcome.skipped.is_empty());
        let id = app.environments[0].id;
        assert_eq!(app.secret_draft(id, 0).as_deref(), Some("hidden-value"));
        assert!(
            !app.environment_document(id)
                .unwrap()
                .contains("hidden-value")
        );
    }

    #[test]
    fn an_empty_paste_reports_instead_of_importing_nothing() {
        let mut app = app("empty");
        let outcome = import_text(&mut app, "   \n  ");
        assert!(outcome.summary.contains("没有可导入的内容"));
        assert!(app.collections.is_empty());
    }

    #[test]
    fn malformed_text_reports_instead_of_panicking() {
        let mut app = app("malformed");
        let outcome = import_text(&mut app, "{ not json");
        assert!(!outcome.summary.is_empty());
        assert!(app.collections.is_empty());
    }

    #[test]
    fn a_missing_file_is_named_rather_than_aborting_the_batch() {
        let mut app = app("files");
        let outcome = import_files(&mut app, &["/definitely/not/a/real/file.json".to_string()]);

        assert!(
            outcome.skipped.iter().any(|line| line.contains("无法读取")),
            "the unreadable file must be named: {:?}",
            outcome.skipped
        );
    }

    #[test]
    fn importing_a_file_by_path_works() {
        let root = temp_root("file_path");
        let mut app = AppState::open(&root).expect("open");
        let path = root.join("collection.json");
        std::fs::write(&path, collection_json()).expect("write");

        let outcome = import_files(&mut app, &[path.to_string_lossy().to_string()]);

        assert!(outcome.summary.contains("已导入"), "{}", outcome.summary);
        assert_eq!(app.collections.len(), 1);
    }
}
