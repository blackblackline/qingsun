//! File selection, drag and drop and paste share a read-only preview and
//! explicit confirmation. The workspace is touched only on confirmation.

#[path = "import_picker.rs"]
mod import_picker;
#[path = "import_preview.rs"]
mod import_preview;

use crate::ui::ImportRow;
use import_preview::{Kind, Preview};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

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
    let trimmed = normalize(text);
    if trimmed.is_empty() {
        return ImportOutcome::failed("没有可导入的内容");
    }

    // A curl command is the one format that is not JSON.
    if trimmed.starts_with("curl") {
        return match parse_curl(trimmed) {
            Ok(parsed) => {
                let mut request = parsed.request;
                let name = app.unique_collection_name(import_preview::curl_name(&request.method));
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
                        .map(|flag| {
                            format!(
                                "未识别的参数 {}",
                                flag.split('=').next().unwrap_or_default()
                            )
                        })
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

/// The file picker and drop target share one immutable snapshot of each input.
/// The import step never reopens a file that changed after the user reviewed it.
struct Candidate {
    path: Option<PathBuf>,
    text: String,
    preview: Result<Preview, String>,
}

impl Candidate {
    fn new(path: Option<PathBuf>, source: Result<String, String>) -> Self {
        match source {
            Ok(text) => {
                let preview = import_preview::inspect(normalize(&text));
                Self {
                    path,
                    text,
                    preview,
                }
            }
            Err(message) => Self {
                path,
                text: String::new(),
                preview: Err(message),
            },
        }
    }

    fn label(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "粘贴内容".into())
    }

    fn file(path: PathBuf) -> Self {
        let content = if path.is_file() {
            std::fs::read_to_string(&path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::InvalidData {
                    "无法读取文本，请选择 UTF-8 编码的文件。".to_owned()
                } else {
                    "无法读取文件，请检查文件是否存在及读取权限。".to_owned()
                }
            })
        } else {
            Err("无法读取文件，请选择单个文件或多选文件，不能导入目录。".into())
        };
        Self::new(Some(path), content)
    }
}

fn normalize(text: &str) -> &str {
    text.trim().trim_start_matches('\u{feff}').trim()
}

fn preview_rows(app: &AppState, candidates: &[Candidate]) -> Vec<ImportRow> {
    let mut ids: std::collections::HashSet<_> = app.collections.iter().map(|p| p.id).collect();
    let mut projects = std::collections::HashSet::new();
    let mut envs = std::collections::HashSet::new();
    candidates
        .iter()
        .map(|candidate| {
            let label = candidate.label();
            let preview = match &candidate.preview {
                Ok(preview) => preview,
                Err(reason) => {
                    return ImportRow {
                        title: label.into(),
                        warning: reason.as_str().into(),
                        ..Default::default()
                    };
                }
            };
            if preview.native_id.is_some_and(|id| !ids.insert(id)) {
                return ImportRow {
                    title: label.into(),
                    warning: "青隼项目已存在或重复选择，将跳过此项以保留原项目和草稿。".into(),
                    ..Default::default()
                };
            }
            let (kind, reserved) = match preview.kind {
                Kind::Environment => ("环境", &mut envs),
                Kind::Collection => ("项目", &mut projects),
                Kind::Curl => ("cURL", &mut projects),
            };
            let name = app.available_import_name(
                &preview.name,
                preview.kind == Kind::Environment,
                reserved,
            );
            let mut warning = preview.warning.clone();
            if name != preview.name {
                warning = format!("存在同名项，将另存为「{name}」。{warning}");
            }
            reserved.insert(name.clone());
            ImportRow {
                title: format!("{kind}  ·  {name}").into(),
                details: if candidate.path.is_some() {
                    format!("{}  ·  {label}", preview.details).into()
                } else {
                    preview.details.as_str().into()
                },
                warning: warning.into(),
                valid: true,
            }
        })
        .collect()
}

fn commit(app: &mut AppState, items: &[Candidate]) -> ImportOutcome {
    let mut summary = Vec::new();
    let mut skipped = Vec::new();
    let mut first = None;
    for (item, row) in items.iter().zip(preview_rows(app, items)) {
        let label = item.label();
        if !row.valid {
            skipped.push(format!("{label}　{}", row.warning));
            continue;
        }
        let envs = app.environments.len();
        let outcome = import_text(app, &item.text);
        if outcome.collection.is_some() || app.environments.len() > envs {
            first = first.or(outcome.collection);
            summary.push(if item.path.is_some() {
                format!("{label}　{}", outcome.summary)
            } else {
                outcome.summary
            });
        } else {
            skipped.push(format!("{label}　{}", outcome.summary));
        }
        skipped.extend(
            outcome
                .skipped
                .into_iter()
                .map(|line| format!("{label}　{line}")),
        );
    }
    let count = summary.len();
    if items.len() > 1 {
        summary.insert(
            0,
            format!("已导入 {} 个文件，{} 个未导入", count, items.len() - count),
        );
    } else if summary.is_empty() {
        summary.push("没有导入任何内容".into());
    }
    ImportOutcome {
        summary: summary.join("\n"),
        skipped,
        collection: first,
    }
}

/// For non-interactive callers which have already confirmed their inputs.
pub fn import_files(app: &mut AppState, paths: &[String]) -> ImportOutcome {
    let entries: Vec<_> = paths
        .iter()
        .map(|path| Candidate::file(path.into()))
        .collect();
    commit(app, &entries)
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

/// Keep file selection and pasted text separate when switching tabs. The
/// candidate text is dropped on cancel or after committing the active tab.
#[derive(Default)]
struct Session {
    files: Vec<Candidate>,
    paste: Vec<Candidate>,
    // Workers and delayed drop events only keep weak references to this dialog.
    generation: Arc<()>,
}

impl Session {
    fn active(&self, window: &MainWindow) -> &[Candidate] {
        if window.get_import_via_text() {
            &self.paste
        } else {
            &self.files
        }
    }

    fn render(&self, window: &MainWindow, app: &AppState) {
        let rows = preview_rows(app, self.active(window));
        window.set_import_ready(rows.iter().filter(|row| row.valid).count() as i32);
        window.set_import_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
    }

    fn clear(&mut self, window: &MainWindow) {
        self.generation = Arc::default();
        self.files.clear();
        self.paste.clear();
        window.set_import_dialog_open(false);
        window.set_import_text("".into());
        window.set_import_via_text(false);
        window.set_import_hover(false);
        window.set_import_busy(false);
        window.set_import_error("".into());
        window.set_import_ready(0);
        window.set_import_rows(Default::default());
    }
}

type SharedSession = Rc<RefCell<Session>>;

fn queue_files(
    window: &MainWindow,
    state: &SharedSession,
    app: &Rc<RefCell<AppState>>,
    paths: Vec<PathBuf>,
) {
    if !window.get_import_dialog_open()
        || window.get_import_via_text()
        || paths.is_empty()
        || window.get_import_busy()
    {
        return;
    }
    let generation = Arc::downgrade(&state.borrow().generation);
    let active = generation.clone();
    let mut seen: std::collections::HashSet<_> = state
        .borrow()
        .files
        .iter()
        .filter_map(|v| v.path.clone())
        .collect();
    let paths: Vec<_> = paths
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .collect();
    if paths.is_empty() {
        window.set_import_error("文件已在列表中。".into());
        return;
    }
    window.set_import_error("".into());
    window.set_import_busy(true);
    let (tx, rx) = tokio::sync::oneshot::channel();
    // Only files and pure parsers run on the worker. The UI owns all workspace
    // and credential writes, and ignores a result from a dismissed dialog.
    let worker = std::thread::Builder::new()
        .name("import-preview".into())
        .spawn(move || {
            let mut files = Vec::new();
            for path in paths {
                if tx.is_closed() || active.strong_count() == 0 {
                    return;
                }
                files.push(Candidate::file(path));
            }
            let _ = tx.send(files);
        });
    let weak = window.as_weak();
    let state = state.clone();
    let app = app.clone();
    if worker.is_err()
        || slint::spawn_local(async move {
            let result = rx.await;
            let Some(window) = weak.upgrade() else { return };
            let mut draft = state.borrow_mut();
            if generation.strong_count() == 0 || !window.get_import_dialog_open() {
                return;
            }
            window.set_import_busy(false);
            match result {
                Ok(files) => draft.files.extend(files),
                Err(_) => window.set_import_error("预览文件失败，请重新选择。".into()),
            }
            draft.render(&window, &app.borrow());
        })
        .is_err()
    {
        window.set_import_busy(false);
        window.set_import_error("无法启动文件读取，请重新选择。".into());
    }
}

#[cfg(windows)]
fn enable_drop(window: &MainWindow, state: &SharedSession, app: &Rc<RefCell<AppState>>) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    let weak = window.as_weak();
    let state = state.clone();
    let app = app.clone();
    let timer = slint::Timer::default();
    let batch = Rc::new(RefCell::new(Vec::new()));
    let mut generation = std::sync::Weak::new();
    window.window().on_winit_window_event(move |_, event| {
        if !matches!(
            event,
            WindowEvent::HoveredFile(_)
                | WindowEvent::HoveredFileCancelled
                | WindowEvent::DroppedFile(_)
        ) {
            return EventResult::Propagate;
        }
        let Some(window) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        if !window.get_import_dialog_open()
            || window.get_import_via_text()
            || window.get_import_busy()
        {
            return EventResult::Propagate;
        }
        match event {
            WindowEvent::HoveredFile(_) => window.set_import_hover(true),
            WindowEvent::HoveredFileCancelled => window.set_import_hover(false),
            WindowEvent::DroppedFile(path) => {
                window.set_import_hover(false);
                let current = Arc::downgrade(&state.borrow().generation);
                if !generation.ptr_eq(&current) {
                    batch.borrow_mut().clear();
                    generation = current.clone();
                }
                batch.borrow_mut().push(path.clone());
                // winit emits one event per file without an end-of-batch event.
                let batch = batch.clone();
                let state = state.clone();
                let app = app.clone();
                let weak = weak.clone();
                timer.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_millis(70),
                    move || {
                        let paths = std::mem::take(&mut *batch.borrow_mut());
                        if current.strong_count() > 0
                            && let Some(window) = weak.upgrade()
                        {
                            queue_files(&window, &state, &app, paths);
                        }
                    },
                );
            }
            _ => unreachable!(),
        }
        EventResult::PreventDefault
    });
}

/// Repaint once after a confirmed batch, selecting the first new collection.
pub type ImportRefresh = Rc<dyn Fn(&MainWindow, &AppState, Option<usize>)>;

pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>, refresh: ImportRefresh) {
    connect_with_picker(window, app, refresh, import_picker::choose);
}

fn connect_with_picker(
    window: &MainWindow,
    app: &Rc<RefCell<AppState>>,
    refresh: ImportRefresh,
    choose: impl Fn(&MainWindow) -> Result<Vec<PathBuf>, String> + 'static,
) {
    let session = SharedSession::default();
    #[cfg(windows)]
    enable_drop(window, &session, app);
    {
        let weak = window.as_weak();
        let state = session.clone();
        window.on_import_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            state.borrow_mut().clear(&window);
            window.set_import_dialog_open(true);
        });
    }
    {
        let weak = window.as_weak();
        let state = session.clone();
        let app = app.clone();
        window.on_import_pick(move || {
            let Some(window) = weak.upgrade() else { return };
            if !window.get_import_dialog_open()
                || window.get_import_busy()
                || window.get_import_via_text()
            {
                return;
            }
            match choose(&window) {
                Ok(files) => queue_files(&window, &state, &app, files),
                Err(error) => window.set_import_error(error.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = session.clone();
        let app = app.clone();
        window.on_import_mode(move |text| {
            let Some(window) = weak.upgrade() else { return };
            if window.get_import_busy() || window.get_import_via_text() == text {
                return;
            }
            window.set_import_via_text(text);
            window.set_import_error("".into());
            window.set_import_hover(false);
            state.borrow().render(&window, &app.borrow());
        });
    }
    {
        let weak = window.as_weak();
        let state = session.clone();
        let app = app.clone();
        window.on_import_text_submitted(move |text| {
            let Some(window) = weak.upgrade() else { return };
            if !window.get_import_dialog_open() || !window.get_import_via_text() {
                return;
            }
            if normalize(&text).is_empty() {
                window.set_import_error("请先粘贴要导入的内容。".into());
                return;
            }
            window.set_import_error("".into());
            let mut draft = state.borrow_mut();
            draft.paste = vec![Candidate::new(None, Ok(text.to_string()))];
            draft.render(&window, &app.borrow());
        });
    }
    {
        let weak = window.as_weak();
        let state = session.clone();
        let app = app.clone();
        window.on_import_remove(move |i| {
            let Some(window) = weak.upgrade() else { return };
            if window.get_import_busy() {
                return;
            }
            let mut draft = state.borrow_mut();
            if window.get_import_via_text() {
                draft.paste.clear()
            } else if (i as usize) < draft.files.len() {
                draft.files.remove(i as usize);
            }
            window.set_import_error("".into());
            draft.render(&window, &app.borrow());
        });
    }
    {
        let weak = window.as_weak();
        let state = session.clone();
        let app = app.clone();
        window.on_import_confirmed(move || {
            let Some(window) = weak.upgrade() else { return };
            if !window.get_import_dialog_open()
                || window.get_import_busy()
                || window.get_import_ready() == 0
            {
                return;
            }
            let outcome = commit(&mut app.borrow_mut(), state.borrow().active(&window));
            state.borrow_mut().clear(&window);
            paint(&window, &outcome);
            refresh(&window, &app.borrow(), outcome.collection);
        });
    }
    {
        let weak = window.as_weak();
        window.on_import_cancelled(move || {
            if let Some(window) = weak.upgrade() {
                session.borrow_mut().clear(&window);
            }
        });
    }
    let weak = window.as_weak();
    window.on_import_closed(move || {
        if let Some(window) = weak.upgrade() {
            window.set_import_open(false);
            window.set_import_summary("".into());
            window.set_import_skipped(Default::default());
        }
    });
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
    fn file_picker_previews_in_the_event_loop_and_only_commits_on_confirmation() {
        use slint::Model;
        use std::time::{Duration, Instant};
        i_slint_backend_testing::init_integration_test_with_system_time();
        let root = temp_root("picker_loop");
        let app = Rc::new(RefCell::new(AppState::open(&root).unwrap()));
        let window = MainWindow::new().unwrap();
        let file = root.join("集合 甲.json");
        std::fs::write(&file, collection_json()).unwrap();
        let selected = Rc::new(std::cell::Cell::new(None));
        let refreshed = selected.clone();
        let path = file.clone();
        connect_with_picker(
            &window,
            &app,
            Rc::new(move |_, _, index| refreshed.set(index)),
            move |_| {
                Ok(vec![
                    path.clone(),
                    path.clone(),
                    path.with_file_name("missing.json"),
                ])
            },
        );
        window.invoke_import_requested();
        window.invoke_import_pick();
        assert!(window.get_import_busy());
        window.invoke_import_cancelled();
        window.invoke_import_requested();
        window.invoke_import_pick();
        let weak = window.as_weak();
        let start = Instant::now();
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(10),
            move || {
                if !weak.unwrap().get_import_busy() || start.elapsed() > Duration::from_secs(6) {
                    slint::quit_event_loop().unwrap();
                }
            },
        );
        slint::run_event_loop_until_quit().unwrap();
        timer.stop();
        assert!(!window.get_import_busy());
        assert_eq!(window.get_import_rows().row_count(), 2);
        assert_eq!(window.get_import_ready(), 1);
        assert!(app.borrow().collections.is_empty());
        assert!(selected.get().is_none());
        window.invoke_import_mode(true);
        assert_eq!(window.get_import_rows().row_count(), 0);
        window.invoke_import_mode(false);
        assert_eq!(window.get_import_ready(), 1);
        std::fs::remove_file(&file).unwrap();
        window.invoke_import_confirmed();
        assert_eq!(selected.get(), Some(0));
        assert_eq!(app.borrow().collections.len(), 1);
        assert!(window.get_import_summary().contains("1 个未导入"));
        assert_eq!(window.get_import_skipped().row_count(), 1);
        assert!(!window.get_import_dialog_open());
        window.invoke_import_confirmed();
        assert_eq!(app.borrow().collections.len(), 1);
    }

    #[test]
    fn preview_is_read_only_and_confirmation_uses_the_reviewed_snapshot() {
        let root = temp_root("preview_batch");
        let mut app = AppState::open(&root).unwrap();
        let a = root.join("中文 路径.json");
        let b = root.join("同名.json");
        let env = root.join("开发环境.json");
        let broken = root.join("损坏.json");
        std::fs::write(&a, format!("\u{feff}{}", collection_json())).unwrap();
        std::fs::write(&b, collection_json()).unwrap();
        std::fs::write(&env,r#"{"name":"开发","_postman_variable_scope":"environment","values":[{"key":"host","value":"example.invalid","enabled":true}]}"#).unwrap();
        std::fs::write(&broken, "{malformed").unwrap();
        let batch: Vec<_> = [a.clone(), broken, b, env]
            .into_iter()
            .map(Candidate::file)
            .collect();
        let rows = preview_rows(&app, &batch);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].details.contains("中文 路径.json"));
        assert!(!rows[1].valid);
        assert!(rows[2].warning.contains("导入的集合 (导入)"));
        assert!(rows[3].details.contains("1 个环境变量"));
        assert!(app.collections.is_empty() && app.environments.is_empty());
        std::fs::write(a, "{not what the user reviewed").unwrap();
        let outcome = commit(&mut app, &batch);
        assert!(outcome.summary.contains("已导入 3 个文件，1 个未导入"));
        assert!(outcome.skipped.iter().any(|row| row.contains("损坏.json")));
        assert_eq!(outcome.collection, Some(0));
        assert_eq!(app.collections[0].name, "导入的集合");
        assert_eq!(app.collections[1].name, "导入的集合 (导入)");
        assert_eq!(app.environments.len(), 1);
        let again = preview_rows(&app, &batch[..1]);
        assert!(again[0].warning.contains("导入的集合 (导入 2)"));
    }

    #[test]
    fn native_duplicate_is_skipped_in_preview_and_at_commit() {
        let mut app = app("native_duplicate");
        let project = apiclient_core::model::Collection::new("已保存");
        let text = apiclient_core::storage::export_collection(&project).unwrap();
        let items =
            ["a.json", "b.json"].map(|path| Candidate::new(Some(path.into()), Ok(text.clone())));
        let rows = preview_rows(&app, &items);
        assert!(rows[0].valid);
        assert!(!rows[1].valid);
        let outcome = commit(&mut app, &items);
        assert_eq!(app.collections.len(), 1);
        assert_eq!(outcome.skipped.len(), 1);
        assert!(preview_rows(&app, &items).iter().all(|row| !row.valid));
    }

    #[test]
    fn removing_a_conflict_recalculates_the_suggested_names() {
        let app = app("batch_remove");
        let mut batch: Vec<_> = (0..2)
            .map(|_| Candidate::new(None, Ok(collection_json())))
            .collect();
        assert!(preview_rows(&app, &batch)[1].warning.contains("同名"));
        batch.remove(0);
        assert!(!preview_rows(&app, &batch)[0].warning.contains("同名"));
        assert!(app.collections.is_empty());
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
