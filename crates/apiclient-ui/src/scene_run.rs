//! Run the saved versions of one endpoint. Each scene starts with the same
//! environment and project variables, and never consumes another scene's edits.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use apiclient_core::assertion::RunSummary;
use apiclient_core::http::CancellationToken;
use apiclient_core::model::{Collection, Folder, folder_chain_for};
use apiclient_ui::runner::{self, Engines, SendJob};
use apiclient_ui::state::AppState;
use apiclient_ui::ui::{MainWindow, RunRow};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

struct Batch {
    jobs: Vec<SendJob>,
    secrets: HashMap<String, String>,
}

/// Capture the selection, inherited scripts and credentials before handing
/// work to the background thread. Sibling requests never enter the batch.
fn capture(app: &AppState, collection: usize, request: usize) -> Option<Batch> {
    let project = app.collections.get(collection)?;
    let requests = app.saved_scenarios(collection, request);
    let endpoint = requests.first()?.id;
    let scopes = app.scopes_for(Some(project));
    let secrets = app.snapshot_for_requests(collection, &requests.iter().collect::<Vec<_>>());
    let folders: Vec<Folder> = folder_chain_for(project, endpoint)
        .into_iter()
        .map(|folder| Folder {
            id: folder.id,
            name: folder.name.clone(),
            auth: folder.auth.clone(),
            pre_request_script: folder.pre_request_script.clone(),
            post_response_script: folder.post_response_script.clone(),
            items: Vec::new(),
        })
        .collect();
    let parent = Collection {
        id: project.id,
        name: project.name.clone(),
        auth: project.auth.clone(),
        variables: project.variables.clone(),
        pre_request_script: project.pre_request_script.clone(),
        post_response_script: project.post_response_script.clone(),
        items: Vec::new(),
    };
    let jobs = requests
        .into_iter()
        .map(|request| SendJob {
            request,
            collection_script: parent.pre_request_script.clone(),
            collection: Some(parent.clone()),
            folders: folders.clone(),
            scopes: scopes.clone(),
            cancel: CancellationToken::new(),
        })
        .collect();
    Some(Batch { jobs, secrets })
}

fn detail(summary: &RunSummary) -> String {
    if let Some(error) = &summary.script_error {
        return error.clone();
    }
    let Some(response) = &summary.http else {
        return "未收到响应".into();
    };
    let http = format!("HTTP {} · {} ms", response.status, response.elapsed_ms);
    let (passed, failed) = summary.counts();
    if passed + failed == 0 {
        http
    } else {
        format!("{http} · {passed}/{} 断言通过", passed + failed)
    }
}

fn append_result(window: &MainWindow, row: RunRow, done: usize, total: usize) {
    if row.passed {
        window.set_run_passed(window.get_run_passed() + 1);
    } else {
        window.set_run_failed(window.get_run_failed() + 1);
    }
    // The model is created on the UI thread when the batch starts.
    let model = window.get_run_rows();
    if let Some(rows) = model.as_any().downcast_ref::<VecModel<RunRow>>() {
        rows.push(row);
    }
    if done == total {
        window.set_run_in_progress(false);
        window.set_run_progress("".into());
    } else {
        window.set_run_progress(format!("已运行 {done}/{total}").into());
    }
}

fn run(batch: Batch, engines: &Engines, weak: slint::Weak<MainWindow>) {
    let total = batch.jobs.len();
    for (index, job) in batch.jobs.into_iter().enumerate() {
        let done = index + 1;
        let name = format!("{done}. {}", job.request.name);
        // Deliberately discard all scope changes after this one scene.
        let summary = runner::execute(engines, job, &|key| {
            batch.secrets.get(key.as_str()).cloned()
        });
        let passed = summary.passed();
        let detail = detail(&summary);
        let target = weak.clone();
        if slint::invoke_from_event_loop(move || {
            if let Some(window) = target.upgrade() {
                let row = RunRow {
                    name: name.into(),
                    passed,
                    detail: detail.into(),
                };
                append_result(&window, row, done, total);
            }
        })
        .is_err()
        {
            break;
        }
    }
}

pub(crate) fn wire(window: &MainWindow, app: Rc<RefCell<AppState>>, engines: Arc<Engines>) {
    let weak = window.as_weak();
    window.on_run_scenes(move || {
        let Some(window) = weak.upgrade() else { return };
        if window.get_run_in_progress() {
            window.set_response_collapsed(false);
            window.set_run_panel_open(true);
            return;
        }
        let (Ok(collection), Ok(request)) = (
            usize::try_from(window.get_selected_collection()),
            usize::try_from(window.get_selected_request()),
        ) else {
            return;
        };
        if app
            .borrow()
            .saved_request(collection, request)
            .is_some_and(|req| req.pending_import().is_some())
        {
            window.invoke_import_review_requested();
            return;
        }
        let Some(batch) = capture(&app.borrow(), collection, request) else {
            return;
        };
        let total = batch.jobs.len();
        window.set_run_rows(ModelRc::new(VecModel::<RunRow>::default()));
        window.set_run_passed(0);
        window.set_run_failed(0);
        window.set_run_progress(format!("已运行 0/{total}").into());
        window.set_run_in_progress(true);
        window.set_response_collapsed(false);
        window.set_run_panel_open(true);
        let target = weak.clone();
        let engines = engines.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("run-scenes".into())
            .spawn(move || run(batch, &engines, target))
        {
            let row = RunRow {
                name: "无法启动场景运行".into(),
                passed: false,
                detail: error.to_string().into(),
            };
            append_result(&window, row, 1, 1);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::model::{Auth, KeyValue, Request};
    use apiclient_core::variable::Scope;

    #[test]
    fn batch_contains_saved_versions_only_with_independent_scopes_and_parents() {
        let root = std::env::temp_dir().join(format!("apiclient-batch-{}", uuid::Uuid::new_v4()));
        let mut app = AppState::open(&root).unwrap();
        let mut project = Collection::new("商城");
        project.pre_request_script = Some("console.log('project')".into());
        project.variables.push(KeyValue::new("id", "original"));
        project.items.push(Request::new("其他接口").into());
        let mut folder = Folder::new("订单");
        folder.post_response_script = Some("console.log('folder')".into());
        folder.auth = Some(Auth::None);
        let mut request = Request::new("查询订单");
        request.url = "http://localhost/orders".into();
        let endpoint = request.id;
        request.auth = Some(Auth::Inherit);
        request.params.push(KeyValue::new("count", "1"));
        folder.items.push(request.into());
        project.items.push(folder.into());
        app.collections.push(project);
        app.enable_scenarios();
        app.update_request(0, 1, |r| r.params[0].value = "12".into())
            .unwrap();
        app.create_scene(0, 1, "库存不足").unwrap();
        app.update_request(0, 1, |r| r.params[0].value = "20".into())
            .unwrap();

        let mut batch = capture(&app, 0, 1).unwrap();
        assert_eq!(batch.jobs.len(), 2);
        assert_eq!(batch.jobs[0].request.params[0].value, "1");
        assert_eq!(batch.jobs[1].request.params[0].value, "12");
        assert_eq!(batch.jobs[1].request.name, "库存不足");
        for job in &batch.jobs {
            assert_eq!(job.request.id, endpoint);
            assert!(job.collection_script.is_some());
            assert_eq!(job.folders.len(), 1);
            assert!(job.folders[0].post_response_script.is_some());
            assert_eq!(job.folders[0].auth, Some(Auth::None));
            assert_eq!(job.request.auth, Some(Auth::Inherit));
        }
        batch.jobs[0].scopes.set(Scope::Collection, "id", "changed");
        assert_eq!(batch.jobs[1].scopes.get("id"), Some("original"));
        assert!(capture(&app, 0, 2).is_none());
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }
}
