//! Script templates and the user's own fragments.
//!
//! Two surfaces share this one module because they read the same two sources:
//!
//! * the **模板** picker above the script editor offers the built-in templates
//!   for the phase on screen plus the user's custom fragments for that same
//!   phase;
//! * the **脚本片段** section of the settings panel creates, edits and deletes
//!   those custom fragments, which persist in `settings.json`.
//!
//! Picking appends to the end of the script. The editor is a `TextEdit`, which
//! exposes no way to read the caret back (only to set a selection), so the
//! picker cannot insert at the cursor; appending is the one placement that is
//! honest about that. An empty editor receives exactly the template.

use std::cell::RefCell;
use std::rc::Rc;

use apiclient_core::script::{ScriptTemplate, TEMPLATES, TemplatePhase, templates_for};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::state::AppState;
use crate::ui::{MainWindow, ScriptTemplateRow};

/// Key prefix for a custom fragment in the picker. Template keys never contain
/// a colon, so a key unambiguously names one source or the other.
const SNIPPET_PREFIX: &str = "snippet:";

fn phase_of(window: &MainWindow) -> TemplatePhase {
    if window.get_script_tab() == 0 {
        TemplatePhase::PreRequest
    } else {
        TemplatePhase::PostResponse
    }
}

fn phase_label(code: &str) -> &'static str {
    if code == "pre" {
        "发送前"
    } else {
        "收到响应后"
    }
}

/// The first non-empty line of a fragment, clipped for a one-line hint.
fn first_line(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let clipped: String = line.chars().take(48).collect();
    if line.chars().count() > 48 {
        format!("{clipped}…")
    } else {
        clipped
    }
}

/// The rows the picker shows for `phase`: built-ins first, then the user's
/// fragments written for that same phase. A 发送前 fragment never appears in
/// the 收到响应后 list, and vice versa.
pub fn picker_rows(app: &AppState, phase: TemplatePhase) -> Vec<ScriptTemplateRow> {
    let mut rows: Vec<ScriptTemplateRow> = templates_for(phase)
        .map(|template: &ScriptTemplate| ScriptTemplateRow {
            name: template.name.into(),
            hint: template.description.into(),
            key: template.key.into(),
            origin: 0,
        })
        .collect();
    let code = phase_code(phase);
    for snippet in app.script_snippets() {
        if snippet.phase != code {
            continue;
        }
        rows.push(ScriptTemplateRow {
            name: snippet.name.as_str().into(),
            hint: first_line(&snippet.body).into(),
            key: format!("{SNIPPET_PREFIX}{}", snippet.id).into(),
            origin: 1,
        });
    }
    rows
}

fn phase_code(phase: TemplatePhase) -> &'static str {
    phase.code()
}

/// Appends `addition` to `existing` so two fragments never run together on one
/// line. An empty (or whitespace-only) script receives just the addition.
pub fn append_script(existing: &str, addition: &str) -> String {
    let addition = addition.trim_end();
    if existing.trim().is_empty() {
        return format!("{addition}\n");
    }
    let mut out = existing.trim_end().to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    // A blank line keeps each fragment visually separate, the way a script
    // with more than one test reads.
    out.push('\n');
    out.push_str(addition);
    out.push('\n');
    out
}

/// Repaints the settings panel's saved-fragment list.
pub fn refresh_snippets(window: &MainWindow, app: &AppState) {
    let rows: Vec<ScriptTemplateRow> = app
        .script_snippets()
        .into_iter()
        .map(|snippet| ScriptTemplateRow {
            name: snippet.name.as_str().into(),
            hint: phase_label(&snippet.phase).into(),
            key: snippet.id.as_str().into(),
            origin: 1,
        })
        .collect();
    window.set_snippet_rows(ModelRc::new(VecModel::from(rows)));
}

fn mark_snippet_clean(window: &MainWindow) {
    window.set_snippet_saved_name(window.get_snippet_name());
    window.set_snippet_saved_body(window.get_snippet_body());
    window.set_snippet_saved_phase(window.get_snippet_phase());
}

/// Only saving or explicitly discarding may replace an unfinished form.
fn protect_snippet_draft(window: &MainWindow) -> bool {
    if !window.get_snippet_dirty() {
        return false;
    }
    window.set_snippet_pending_delete("".into());
    set_snippet_note(window, "当前片段尚未保存，请先保存或放弃修改。", true);
    true
}

/// Clears the settings form back to "write a new fragment".
pub fn reset_snippet_draft(window: &MainWindow) {
    window.set_snippet_editing_id("".into());
    window.set_snippet_name("".into());
    window.set_snippet_phase(1);
    window.set_snippet_body("".into());
    window.set_snippet_pending_delete("".into());
    window.set_snippet_note("".into());
    window.set_snippet_note_error(false);
    mark_snippet_clean(window);
}

fn set_snippet_note(window: &MainWindow, text: impl Into<slint::SharedString>, error: bool) {
    window.set_snippet_note(text.into());
    window.set_snippet_note_error(error);
}

/// Connects the picker and the settings fragment editor to the window.
pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>) {
    // ---- the picker above the script editor ----
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_template_menu_opened(move || {
            let Some(window) = weak.upgrade() else { return };
            let phase = phase_of(&window);
            let rows = picker_rows(&app.borrow(), phase);
            window.set_template_rows(ModelRc::new(VecModel::from(rows)));
            window.set_template_note("".into());
            window.set_template_menu_open(true);
        });
    }
    {
        let weak = window.as_weak();
        window.on_template_menu_closed(move || {
            let Some(window) = weak.upgrade() else { return };
            window.set_template_menu_open(false);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_template_chosen(move |key| {
            let Some(window) = weak.upgrade() else { return };
            let key = key.to_string();
            let phase = phase_of(&window);
            let wanted = phase_code(phase);

            // Resolve the key against the sources for the phase on screen: a
            // stale row from the other phase must not insert.
            let resolved: Option<(String, String)> =
                if let Some(id) = key.strip_prefix(SNIPPET_PREFIX) {
                    app.borrow()
                        .script_snippets()
                        .into_iter()
                        .find(|snippet| snippet.id == id && snippet.phase == wanted)
                        .map(|snippet| (snippet.name, snippet.body))
                } else {
                    TEMPLATES
                        .iter()
                        .find(|template| template.key == key && template.phase == phase)
                        .map(|template| (template.name.to_string(), template.body.to_string()))
                };

            let Some((name, body)) = resolved else {
                window.set_template_menu_open(false);
                window.set_template_note("该模板已不存在，请重新打开列表".into());
                return;
            };

            let request = window.get_selected_request();
            let collection = window.get_selected_collection() as usize;
            if request < 0 {
                window.set_template_menu_open(false);
                window.set_template_note("请先选择一个请求".into());
                return;
            }
            let existing = if phase == TemplatePhase::PreRequest {
                window.get_pre_request_script().to_string()
            } else {
                window.get_post_response_script().to_string()
            };
            let combined = append_script(&existing, &body);
            let stored = combined.clone();
            let result = app
                .borrow_mut()
                .update_request(collection, request as usize, |request| {
                    if phase == TemplatePhase::PreRequest {
                        request.pre_request_script = Some(stored);
                    } else {
                        request.post_response_script = Some(stored);
                    }
                });
            match result {
                Ok(()) => {
                    if phase == TemplatePhase::PreRequest {
                        window.set_pre_request_script(combined.into());
                    } else {
                        window.set_post_response_script(combined.into());
                    }
                    window.set_template_note(format!("已插入「{name}」到脚本末尾").into());
                }
                Err(error) => {
                    window.set_template_note(format!("插入失败：{error}").into());
                }
            }
            window.set_template_menu_open(false);
        });
    }

    // ---- the settings panel's fragment editor ----
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_snippet_save_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            let name = window.get_snippet_name().trim().to_string();
            let body = window.get_snippet_body().to_string();
            let phase = if window.get_snippet_phase() == 0 {
                "pre"
            } else {
                "post"
            };
            let editing = window.get_snippet_editing_id().to_string();

            let result = if editing.is_empty() {
                app.borrow()
                    .add_script_snippet(name.clone(), phase.to_string(), body)
                    .map(|snippet| (snippet.id, "已添加到「我的片段」".to_string()))
            } else {
                app.borrow()
                    .update_script_snippet(&editing, name.clone(), phase.to_string(), body)
                    .map(|()| (editing.clone(), "已保存".to_string()))
            };

            match result {
                Ok((id, note)) => {
                    refresh_snippets(&window, &app.borrow());
                    window.set_snippet_editing_id(id.into());
                    window.set_snippet_name(name.into());
                    window.set_snippet_phase(if phase == "pre" { 0 } else { 1 });
                    window.set_snippet_pending_delete("".into());
                    mark_snippet_clean(&window);
                    set_snippet_note(&window, note, false);
                }
                Err(error) => set_snippet_note(&window, error, true),
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_snippet_new_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            if protect_snippet_draft(&window) {
                return;
            }
            reset_snippet_draft(&window);
            refresh_snippets(&window, &app.borrow());
            // 发送前 is the first script most people write; the reset default
            // suits a fresh form, and 新建 opens on the pre-request slot.
            window.set_snippet_phase(0);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_snippet_cancel_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            reset_snippet_draft(&window);
            refresh_snippets(&window, &app.borrow());
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_snippet_edit_requested(move |id| {
            let Some(window) = weak.upgrade() else { return };
            if protect_snippet_draft(&window) {
                return;
            }
            let id = id.to_string();
            let found = app
                .borrow()
                .script_snippets()
                .into_iter()
                .find(|snippet| snippet.id == id);
            match found {
                Some(snippet) => {
                    window.set_snippet_editing_id(snippet.id.as_str().into());
                    window.set_snippet_name(snippet.name.as_str().into());
                    window.set_snippet_phase(if snippet.phase == "pre" { 0 } else { 1 });
                    window.set_snippet_body(snippet.body.as_str().into());
                    window.set_snippet_pending_delete("".into());
                    mark_snippet_clean(&window);
                    set_snippet_note(&window, "", false);
                }
                None => {
                    refresh_snippets(&window, &app.borrow());
                    set_snippet_note(&window, "该片段已不存在", true);
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_snippet_delete_requested(move |id| {
            let Some(window) = weak.upgrade() else { return };
            if window.get_snippet_editing_id() == id && protect_snippet_draft(&window) {
                return;
            }
            let id = id.to_string();
            // The row must still name a saved fragment before the first click
            // even arms the confirmation: a stale row reports why instead of
            // waiting for a second click that could never succeed.
            let exists = app
                .borrow()
                .script_snippets()
                .iter()
                .any(|snippet| snippet.id == id);
            if !exists {
                window.set_snippet_pending_delete("".into());
                refresh_snippets(&window, &app.borrow());
                set_snippet_note(&window, "该片段已不存在", true);
                return;
            }
            // Two clicks, same as the environment editor: a stray press must
            // not destroy a fragment the user wrote.
            if window.get_snippet_pending_delete().as_str() != id {
                window.set_snippet_pending_delete(id.into());
                set_snippet_note(&window, "再次点击删除将移除这个片段", false);
                return;
            }
            match app.borrow().delete_script_snippet(&id) {
                Ok(()) => {
                    if window.get_snippet_editing_id().as_str() == id {
                        reset_snippet_draft(&window);
                    } else {
                        window.set_snippet_pending_delete("".into());
                    }
                    refresh_snippets(&window, &app.borrow());
                    set_snippet_note(&window, "已删除片段", false);
                }
                Err(error) => {
                    window.set_snippet_pending_delete("".into());
                    refresh_snippets(&window, &app.borrow());
                    set_snippet_note(&window, error, true);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_script_receives_exactly_the_template() {
        let body = "pm.environment.set('a', 'b');\n";
        assert_eq!(append_script("", body), body);
        assert_eq!(append_script("   \n", body), body);
    }

    #[test]
    fn appending_keeps_existing_code_and_separates_with_a_blank_line() {
        let existing = "var a = 1;\npm.test('a', function () { pm.expect(a).to.eql(1); });";
        let joined = append_script(existing, "console.log('next');\n");
        assert_eq!(
            joined,
            "var a = 1;\npm.test('a', function () { pm.expect(a).to.eql(1); });\n\nconsole.log('next');\n"
        );
    }

    #[test]
    fn appending_twice_keeps_the_first_fragment_intact() {
        let once = append_script("", "console.log(1);\n");
        let twice = append_script(&once, "console.log(2);\n");
        assert_eq!(twice, "console.log(1);\n\nconsole.log(2);\n");
    }

    #[test]
    fn picker_rows_filter_fragments_by_phase_and_mark_their_origin() {
        let root =
            std::env::temp_dir().join(format!("apiclient_templates_rows_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let state = AppState::open(&root).expect("temp workspace");
        state
            .add_script_snippet("前".into(), "pre".into(), "console.log('pre');".into())
            .expect("pre");
        state
            .add_script_snippet("后".into(), "post".into(), "console.log('post');".into())
            .expect("post");

        let pre = picker_rows(&state, TemplatePhase::PreRequest);
        let post = picker_rows(&state, TemplatePhase::PostResponse);
        assert!(
            pre.iter().all(|row| row.origin == 0 || row.name == "前"),
            "only the pre fragment joins the pre list: {pre:?}"
        );
        assert!(post.iter().all(|row| row.origin == 0 || row.name == "后"));
        assert_eq!(
            pre.iter().filter(|row| row.origin == 0).count(),
            apiclient_core::script::templates_for(TemplatePhase::PreRequest).count(),
            "every built-in pre template is listed"
        );
        assert!(
            pre.iter()
                .any(|row| row.name == "前" && row.key.to_string().starts_with(SNIPPET_PREFIX))
        );
        assert!(!pre.iter().any(|row| row.name == "后"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_hint_is_the_first_code_line_clipped() {
        assert_eq!(
            first_line("\n\n  pm.test('x', fn);  \nmore"),
            "pm.test('x', fn);"
        );
        assert_eq!(first_line("   "), "");
        let long = format!("console.log('{}');", "x".repeat(80));
        let hint = first_line(&long);
        assert_eq!(hint.chars().count(), 49, "48 characters plus the ellipsis");
        assert!(hint.ends_with('…'));
    }
}
