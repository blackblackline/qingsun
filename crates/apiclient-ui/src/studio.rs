//! Bind the shared request editor to its selected saved variant and local draft.
use super::{refresh_request_editor, refresh_sidebar};
use apiclient_ui::{
    body,
    panels::response_pane,
    state::AppState,
    tabs::{TabState, model_of},
    ui::*,
};
use slint::{ComponentHandle, Model, SharedString};
use std::{cell::RefCell, rc::Rc};

type Reconcile = Rc<dyn Fn(&MainWindow, Option<(String, String)>)>;

pub(crate) fn active(w: &MainWindow) -> (usize, usize) {
    (
        w.get_selected_collection() as usize,
        w.get_selected_request() as usize,
    )
}

pub(crate) fn refresh(w: &MainWindow, app: &AppState) {
    let (c, r) = active(w);
    refresh_status(w, app);
    refresh_fields(w, app, c, r);
}
fn refresh_status(w: &MainWindow, app: &AppState) {
    let (c, r) = active(w);
    let info = app.scene_info(c, r);
    w.set_scene_index(info.active as i32);
    w.set_scene_name(info.label(info.active).into());
    w.set_scene_rename_name(
        info.names
            .get(info.active)
            .map_or("", String::as_str)
            .into(),
    );
    w.set_scenario_active(info.active != 0);
    let names: Vec<SharedString> = info
        .names
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let name = info.label(i);
            if info.drafts.get(i) == Some(&true) {
                format!("{name}  • 草稿").into()
            } else {
                name.into()
            }
        })
        .collect();
    w.set_scene_names(model_of(&names));
    w.set_has_draft(info.dirty);
    w.set_draft_note(info.warning.into());
    w.set_draft_changes(model_of(
        &info
            .changes
            .into_iter()
            .map(|e| DraftChange {
                key: e.field.into(),
                before: e.before.into(),
                after: e.after.into(),
            })
            .collect::<Vec<_>>(),
    ));
}

fn refresh_fields(w: &MainWindow, app: &AppState, c: usize, r: usize) {
    let fields = app
        .scene_fields(c, r)
        .into_iter()
        .map(|f| ScenarioField {
            key: f.key.into(),
            base: f.base.into(),
            saved: f.saved.into(),
            value: f.value.into(),
            source: f.source.into(),
            modified: f.modified,
            inherited: f.inherited,
        })
        .collect::<Vec<_>>();
    w.set_scenario_fields(model_of(&fields));
}

pub(crate) fn edited(w: &MainWindow, app: &AppState) {
    if w.get_has_response() || w.get_awaiting_response() {
        w.set_response_stale(true);
    }
    refresh(w, app);
}

pub(crate) fn notice(w: &MainWindow, msg: impl Into<SharedString>) {
    if w.get_dialog().is_empty() {
        w.set_dialog_text(msg.into());
        w.set_dialog_error("".into());
        w.set_dialog("notice".into());
    } else {
        w.set_dialog_error(msg.into());
    }
}

pub(crate) fn clear_response(w: &MainWindow) {
    response_pane::clear_response(w);
    w.set_response_origin("".into());
    w.set_send_details("".into());
    w.set_response_stale(false);
    w.set_awaiting_response(false);
}

// Keep a bounded number of past views in memory only. Response bodies and
// send-time inputs must never enter the scenario documents.
#[derive(Default)]
struct SceneViews(std::collections::VecDeque<TabState>);
impl SceneViews {
    fn switch(&mut self, w: &MainWindow, old: String, new: &str, deleted: bool) {
        if old == new {
            return;
        }
        let (c, r) = active(w);
        if !deleted && w.get_has_response() {
            let mut snapshot = TabState::capture_from(w, c, "", r, "");
            snapshot.scene_key = old;
            if self.0.len() >= 8 {
                self.0.pop_front();
            }
            self.0.push_back(snapshot);
        }
        clear_response(w);
        if let Some(pos) = self.0.iter().position(|v| v.scene_key == new)
            && let Some(saved) = self.0.remove(pos)
        {
            let tab = w.get_request_tab();
            saved.restore_into(w);
            w.set_request_tab(tab);
            // An inherited input or the active environment may have changed.
            w.set_response_stale(true);
        }
        w.set_run_panel_open(false);
    }
}

pub(crate) fn wire(
    window: &MainWindow,
    app: Rc<RefCell<AppState>>,
    reconcile: Reconcile,
    capture: Rc<dyn Fn(&MainWindow)>,
) {
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_layout_changed(move |focus| {
            let Some(w) = weak.upgrade() else { return };
            w.set_focus_layout(focus);
            w.set_fields_view(focus);
            let mut settings = app.borrow().settings();
            settings.focus_layout = focus;
            if let Err(e) = app.borrow().save_settings(&settings) {
                w.set_settings_note(format!("布局未能保存  {e}").into());
            }
        });
    }
    let views = Rc::new(RefCell::new(SceneViews::default()));
    {
        let weak = window.as_weak();
        let app = app.clone();
        let views = views.clone();
        window.on_scene_selected(move |i| {
            let Some(w) = weak.upgrade() else { return };
            let mut app = app.borrow_mut();
            let (c, r) = active(&w);
            let old = app.scene_key(c, r);
            if let Err(e) = app.select_scene(c, r, i as usize) {
                notice(&w, e);
                return;
            }
            views
                .borrow_mut()
                .switch(&w, old, &app.scene_key(c, r), false);
            refresh_request_editor(&w, &app);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let reconcile = reconcile.clone();
        window.on_scene_action(move |action, name| {
            let Some(w) = weak.upgrade() else { return };
            let mut app = app.borrow_mut();
            let (c, r) = active(&w);
            let info = app.scene_info(c, r);
            if info.key.is_empty() {
                return;
            }
            let result = match action.as_str() {
                "save" if !info.conflicts.is_empty() => Err(format!(
                    "请先保存或放弃以下场景的草稿\n{}",
                    info.conflicts.join("、")
                )),
                "save" if !info.affected.is_empty() => {
                    w.set_dialog_text(
                        format!(
                            "保存基础请求后，以下场景会继承本次修改\n{}",
                            info.affected.join("、")
                        )
                        .into(),
                    );
                    w.set_dialog_error("".into());
                    w.set_dialog("confirm".into());
                    return;
                }
                "save" | "confirm" => app.save_scene(c, r, action == "confirm"),
                "discard" => app.discard_scene(c, r),
                "create" => app.create_scene(c, r, name.as_str()),
                "rename" => app.rename_scene(c, r, info.active, name.as_str()),
                "delete" => app.delete_scene(c, r, info.active),
                "copy" => match app.save_as_request(c, r, name.as_str()) {
                    Ok(i) => {
                        let id = app.collections[c].id.to_string();
                        let rid = apiclient_core::model::all_requests(&app.collections[c])[i]
                            .id
                            .to_string();
                        drop(app);
                        w.set_dialog("".into());
                        w.set_sidebar_search("".into());
                        reconcile(&w, Some((id, rid)));
                        return;
                    }
                    Err(e) => Err(e),
                },
                _ => return,
            };
            if let Err(e) = result {
                notice(&w, e);
                return;
            }
            w.set_dialog("".into());
            views
                .borrow_mut()
                .switch(&w, info.key, &app.scene_key(c, r), action == "delete");
            if action == "discard" {
                w.set_response_stale(true);
            }
            refresh_request_editor(&w, &app);
            refresh_sidebar(&w, &app);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_scene_reverted(move |i| {
            let Some(w) = weak.upgrade() else { return };
            let mut app = app.borrow_mut();
            let (c, r) = active(&w);
            if let Err(e) = app.revert_change(c, r, i as usize) {
                notice(&w, e);
                return;
            }
            w.set_response_stale(true);
            refresh_request_editor(&w, &app);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_field_restored(move |i| {
            let Some(w) = weak.upgrade() else { return };
            let mut app = app.borrow_mut();
            let (c, r) = active(&w);
            let result = if w.get_scenario_active()
                && app
                    .scene_fields(c, r)
                    .get(i as usize)
                    .is_some_and(|f| !f.inherited)
            {
                app.restore_scene_field(c, r, i as usize)
            } else {
                app.remove_scene_field(c, r, i as usize)
            };
            if let Err(e) = result {
                notice(&w, e);
                return;
            }
            w.set_response_stale(true);
            refresh_request_editor(&w, &app);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_field_value_edited(move |i, value| {
            let Some(w) = weak.upgrade() else { return };
            let mut app = app.borrow_mut();
            let (c, r) = active(&w);
            if let Err(e) = app.update_scene_field(c, r, i as usize, value.as_str()) {
                notice(&w, e);
                return;
            }
            if let Some(request) = app.request(c, r) {
                w.set_request_body(body::text_of(&request).into());
            }
            w.set_response_stale(true);
            refresh_status(&w, &app);
            // Update just this row so the text caret survives intermediate JSON.
            let model = w.get_scenario_fields();
            if let Some(rows) = model
                .as_any()
                .downcast_ref::<slint::VecModel<ScenarioField>>()
                && let Some(mut row) = rows.row_data(i as usize)
                && let Some(field) = app.scene_fields(c, r).get(i as usize)
            {
                row.modified = field.modified;
                row.inherited = field.inherited;
                row.source = field.source.as_str().into();
                row.value = value;
                rows.set_row_data(i as usize, row);
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_draft_edited(move || {
            let Some(w) = weak.upgrade() else { return };
            edited(&w, &app.borrow());
        });
    }
    {
        let app = app.clone();
        window.on_target_location(move |project, folder| {
            super::navigation::target_location(&app.borrow(), project.as_str(), folder.as_str())
                .into()
        });
    }
    let weak = window.as_weak();
    window.on_create_named(move |kind, name| {
        let Some(w) = weak.upgrade() else { return };
        let name = name.trim().to_owned();
        if name.is_empty() {
            notice(&w, "名称不能为空");
            return;
        }
        capture(&w);
        let mut app = app.borrow_mut();
        let via_dialog = !w.get_dialog().is_empty();
        let c = if via_dialog && !w.get_creation_project().is_empty() {
            let Some(c) = app.collection_index_by_id(w.get_creation_project().as_str()) else {
                notice(&w, "项目已变更，请重新选择");
                return;
            };
            c
        } else {
            w.get_selected_collection() as usize
        };
        let parent_id = if via_dialog {
            w.get_creation_parent()
        } else {
            w.get_selected_folder_id()
        };
        let parent = uuid::Uuid::parse_str(parent_id.as_str()).ok();
        let name_for_tab = name.clone();
        let result = (|| -> Result<Option<(String, String)>, String> {
            if kind == "project" {
                let index = app.create_collection(name)?;
                w.set_selected_collection(index as i32);
                w.set_selected_request(-1);
                w.set_selected_folder_id("".into());
            } else {
                let c = if c < app.collections.len() {
                    c
                } else {
                    app.create_collection("新项目".into())?
                };
                if let Some(id) = parent
                    && super::navigation::folder_owner(&app, id) != Some(c)
                {
                    return Err("目标目录已变更，请重新选择".into());
                }
                if kind == "folder" {
                    let id = app.create_folder(c, parent, name)?;
                    if c as i32 != w.get_selected_collection() {
                        w.set_selected_request(-1);
                    }
                    w.set_selected_collection(c as i32);
                    w.set_selected_folder_id(id.to_string().into());
                } else {
                    let index = app.create_request_in_folder(c, parent, name)?;
                    let id = apiclient_core::model::all_requests(&app.collections[c])[index].id;
                    return Ok(Some((app.collections[c].id.to_string(), id.to_string())));
                }
            }
            Ok(None)
        })();
        match result {
            Err(e) => notice(&w, e),
            Ok(preferred) => {
                w.set_dialog("".into());
                w.set_sidebar_search("".into());
                w.set_project_collapsed(false);
                w.set_collapsed_folders(Default::default());
                if preferred.is_some() {
                    drop(app);
                    reconcile(&w, preferred);
                    if w.get_current_request_name() != name_for_tab {
                        w.set_tab_note("已创建接口，同时最多打开 5 个标签，请先关闭一个".into());
                    }
                    w.set_drawer_open(false);
                } else {
                    refresh_sidebar(&w, &app);
                    refresh_request_editor(&w, &app);
                }
            }
        }
    });
}
