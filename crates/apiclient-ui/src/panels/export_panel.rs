//! The "导出" overlay: writes the current project or environment as Postman
//! JSON under `workspace/exports/` and reports where it landed.
//!
//! The export itself lives in `AppState::export_postman_*_to_file`; this module
//! is only the wiring between the overlay's buttons and that state, plus the
//! wording of the result. The wording is load-bearing: credentials are
//! deliberately never exported, and a user who is not told that will believe
//! the export is broken when their token arrives empty on the other side.

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::clipboard;
use crate::state::AppState;
use crate::ui::MainWindow;

/// The note shown with every successful export: Postman will ask for the
/// credential again, and this is why.
const CREDENTIAL_NOTE: &str =
    "凭据（令牌 / 密码 / API Key 值）不会写入导出文件，请在 Postman 中重新填写。";

/// Connects the export overlay's callbacks.
pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>) {
    {
        let weak = window.as_weak();
        window.on_export_opened(move || {
            let Some(window) = weak.upgrade() else { return };
            // Fresh open: clear the previous result so a stale path cannot be
            // mistaken for this export's output.
            window.set_export_summary("".into());
            window.set_export_note("".into());
            window.set_export_open(true);
        });
    }
    {
        let weak = window.as_weak();
        window.on_export_closed(move || {
            if let Some(window) = weak.upgrade() {
                window.set_export_open(false);
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_export_collection_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            let index = window.get_selected_collection().max(0) as usize;
            let outcome = app.borrow().export_postman_collection_to_file(index);
            report(&window, outcome);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_export_environment_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            let Some(index) = app.borrow().active_env else {
                window.set_export_summary("".into());
                window.set_export_note("没有可导出的环境：先在侧栏新建一个环境。".into());
                return;
            };
            let outcome = app.borrow().export_postman_environment_to_file(index);
            report(&window, outcome);
        });
    }
}

/// Shows the result of an export attempt: path and whether it reached the
/// clipboard, or the error text if it failed.
fn report(window: &MainWindow, outcome: Result<std::path::PathBuf, String>) {
    match outcome {
        Ok(path) => {
            let display = path.display().to_string();
            // Also copy the JSON to the clipboard: "paste it into Postman" is
            // the zero-file path most people use, and a failure there must not
            // turn a written file into a failure report.
            let copied = match std::fs::read_to_string(&path) {
                Ok(text) => clipboard::copy_to_clipboard(&text).is_ok(),
                Err(_) => false,
            };
            let summary = if copied {
                format!("已导出并复制到剪贴板：{display}")
            } else {
                format!("已导出到文件：{display}（未能复制到剪贴板）")
            };
            window.set_export_summary(summary.into());
            window.set_export_note(CREDENTIAL_NOTE.into());
        }
        Err(error) => {
            window.set_export_summary("".into());
            window.set_export_note(error.into());
        }
    }
}
