//! Wiring for the environment editor.
//!
//! An environment has three layers, and the editor shows one at a time:
//! `current` (what requests interpolate), `initial` (what a reset restores),
//! and `secret` (values that live in the credential store, never on disk).
//!
//! The only non-obvious rule is the secret layer: the document stores only the
//! key, never the plaintext. The editor therefore renders an empty value field
//! for a secret row (its input is masked); what the user types is written to
//! the OS credential store and kept for this session in `AppState`'s draft
//! map, so the plaintext never reaches a Slint property, a screenshot, a log,
//! or the workspace JSON. Retyping a value replaces it.
//!
//! The manager is a modal (`env-editor-open`): `env-editing-index` selects the
//! environment shown on the right, which starts at the active one and can be
//! pointed at any row of the left-hand list.

use std::cell::RefCell;
use std::rc::Rc;

use apiclient_core::model::KeyValue;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::state::AppState;
use crate::ui::{MainWindow, ParamRow};

/// Which layer the editor shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Current,
    Initial,
    Secret,
}

impl Layer {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Initial,
            2 => Self::Secret,
            _ => Self::Current,
        }
    }
}

/// The rows of one layer, as the view shows them.
pub fn rows_of(app: &AppState, layer: Layer) -> Vec<ParamRow> {
    let Some(environment) = app.active_environment() else {
        return Vec::new();
    };
    let rows = match layer {
        Layer::Current => &environment.current,
        Layer::Initial => &environment.initial,
        Layer::Secret => &environment.secret,
    };
    rows.iter()
        .map(|row| ParamRow {
            key: row.key.as_str().into(),
            // A secret's plaintext is not in the model; the field stays blank.
            value: if layer == Layer::Secret {
                "".into()
            } else {
                row.value.as_str().into()
            },
            enabled: row.enabled,
        })
        .collect()
}

/// The environment the manager is currently editing (falls back to the
/// active environment when the editing index is stale or unset).
fn editing_index(window: &MainWindow, app: &AppState) -> Option<usize> {
    let index = window.get_env_editing_index();
    if index >= 0 && (index as usize) < app.environments.len() {
        Some(index as usize)
    } else {
        app.active_env
            .filter(|index| *index < app.environments.len())
    }
}

/// The rows of one layer of an arbitrary environment (used by the manager,
/// which can show an environment other than the active one).
pub fn rows_of_environment(app: &AppState, index: Option<usize>, layer: Layer) -> Vec<ParamRow> {
    let Some(environment) = index.and_then(|index| app.environments.get(index)) else {
        return Vec::new();
    };
    let rows = match layer {
        Layer::Current => &environment.current,
        Layer::Initial => &environment.initial,
        Layer::Secret => &environment.secret,
    };
    rows.iter()
        .map(|row| ParamRow {
            key: row.key.as_str().into(),
            value: if layer == Layer::Secret {
                "".into()
            } else {
                row.value.as_str().into()
            },
            enabled: row.enabled,
        })
        .collect()
}

/// Repaints the manager from the environment it is editing.
pub fn refresh(window: &MainWindow, app: &AppState) {
    let layer = Layer::from_index(window.get_env_layer());
    let index = editing_index(window, app);
    let rows = rows_of_environment(app, index, layer);
    window.set_env_rows(ModelRc::new(VecModel::from(rows)));
    if let Some(index) = index {
        window.set_env_editing_index(index as i32);
        if let Some(environment) = app.environments.get(index) {
            window.set_env_editing_name(environment.name.as_str().into());
            window.set_env_current_count(environment.current.len() as i32);
            window.set_env_initial_count(environment.initial.len() as i32);
            window.set_env_secret_count(environment.secret.len() as i32);
        }
    } else {
        window.set_env_editing_index(-1);
        window.set_env_editing_name("".into());
        window.set_env_current_count(0);
        window.set_env_initial_count(0);
        window.set_env_secret_count(0);
    }
    let _ = window.get_env_note();
}

/// Points the manager at the active environment and paints it (called when
/// the manager opens).
pub fn open(window: &MainWindow, app: &AppState) {
    let active = app
        .active_env
        .filter(|index| *index < app.environments.len());
    window.set_env_editing_index(active.map_or(-1, |index| index as i32));
    if let Some(environment) = active.and_then(|index| app.environments.get(index)) {
        window.set_env_editing_name(environment.name.as_str().into());
        window.set_environment(environment.name.as_str().into());
    }
    window.set_env_note("".into());
    window.set_confirm_pending("".into());
    refresh(window, app);
}

fn layer_mut(
    environment: &mut apiclient_core::model::Environment,
    layer: Layer,
) -> &mut Vec<KeyValue> {
    match layer {
        Layer::Current => &mut environment.current,
        Layer::Initial => &mut environment.initial,
        Layer::Secret => &mut environment.secret,
    }
}

/// Appends a blank row to `layer` of environment `index`.
pub fn add_row_to(app: &mut AppState, index: usize, layer: Layer) -> Result<(), String> {
    app.update_environment(index, |environment| {
        layer_mut(environment, layer).push(KeyValue::new("", ""));
    })
}

/// Appends a blank row to the layer the editor shows (active environment).
pub fn add_row(app: &mut AppState, layer: Layer) -> Result<(), String> {
    let Some(index) = app.active_env else {
        return Ok(());
    };
    add_row_to(app, index, layer)
}

/// Writes one edited row back into `layer` of environment `index`.
///
/// For the secret layer the value is routed to the credential store (and the
/// session draft) instead of the document, and a rename of the key moves the
/// stored credential to the new name so a send still finds it.
pub fn edit_row_at(
    app: &mut AppState,
    index: usize,
    layer: Layer,
    row: usize,
    key: String,
    value: String,
) -> Result<(), String> {
    let previous_key = app
        .environments
        .get(index)
        .and_then(|environment| layer_rows(environment, layer).get(row))
        .map(|slot| slot.key.clone())
        .unwrap_or_default();
    if layer == Layer::Secret {
        // Update the key first so a new name and a new value can arrive in the
        // same edit without losing either. The plaintext is never written to
        // the document: it goes to the credential store and the session draft.
        let Some(environment_id) = app
            .environments
            .get(index)
            .map(|environment| environment.id)
        else {
            return Ok(());
        };
        let renamed = previous_key != key && !previous_key.trim().is_empty();
        if renamed && key.trim().is_empty() {
            return Err("请输入新的密钥名称，或删除此行。".into());
        }
        if previous_key != key
            && app.environments[index]
                .secret
                .iter()
                .enumerate()
                .any(|(i, entry)| i != row && entry.key == key)
        {
            return Err("当前环境已有同名密钥。".into());
        }
        let old_reference = crate::state::environment_secret_key(environment_id, &previous_key);
        let preserved = if renamed && value.is_empty() {
            match app.secret_draft(environment_id, row) {
                Some(draft) => Some(draft),
                None => app
                    .secrets()
                    .get(&old_reference)
                    .map_err(|_| "原密钥不可读取，请重新填写。".to_string())?,
            }
        } else {
            None
        };
        app.update_environment(index, |environment| {
            if let Some(slot) = environment.secret.get_mut(row) {
                slot.key = key.clone();
            }
        })?;
        if !value.is_empty() {
            app.set_environment_secret(index, row, &value)?;
        } else if let Some(old) = preserved {
            app.set_environment_secret(index, row, &old)?;
        }
        if renamed {
            let _ = app.secrets().delete(&old_reference);
        }
        return Ok(());
    }
    app.update_environment(index, |environment| {
        if let Some(slot) = layer_mut(environment, layer).get_mut(row) {
            slot.key = key;
            slot.value = value;
        }
    })
}

fn layer_rows(environment: &apiclient_core::model::Environment, layer: Layer) -> &Vec<KeyValue> {
    match layer {
        Layer::Current => &environment.current,
        Layer::Initial => &environment.initial,
        Layer::Secret => &environment.secret,
    }
}

/// Writes one edited row back into the layer the editor shows (active
/// environment), kept for callers that predate the manager.
pub fn edit_row(
    app: &mut AppState,
    layer: Layer,
    row: usize,
    key: String,
    value: String,
) -> Result<(), String> {
    let Some(index) = app.active_env else {
        return Ok(());
    };
    edit_row_at(app, index, layer, row, key, value)
}

/// Flips the enabled flag of one row of environment `index`.
pub fn toggle_row_at(
    app: &mut AppState,
    index: usize,
    layer: Layer,
    row: usize,
) -> Result<(), String> {
    app.update_environment(index, |environment| {
        if let Some(slot) = layer_mut(environment, layer).get_mut(row) {
            slot.enabled = !slot.enabled;
        }
    })
}

/// Flips the enabled flag of one row (active environment).
pub fn toggle_row(app: &mut AppState, layer: Layer, row: usize) -> Result<(), String> {
    let Some(index) = app.active_env else {
        return Ok(());
    };
    toggle_row_at(app, index, layer, row)
}

/// Removes one row from `layer` of environment `index`; removing a secret row
/// also forgets its stored credential.
pub fn remove_row_at(
    app: &mut AppState,
    index: usize,
    layer: Layer,
    row: usize,
) -> Result<(), String> {
    let removed = {
        let Some(environment) = app.environments.get(index) else {
            return Ok(());
        };
        if row >= layer_rows(environment, layer).len() {
            return Ok(());
        }
        Some((
            environment.id,
            layer_rows(environment, layer)[row].key.clone(),
        ))
    };
    app.update_environment(index, |environment| {
        let rows = layer_mut(environment, layer);
        if row < rows.len() {
            rows.remove(row);
        }
    })?;
    if let (Layer::Secret, Some((environment_id, key))) = (layer, removed) {
        app.forget_environment_secret(environment_id, row, &key);
    }
    Ok(())
}

/// Renames environment `index` to `name` (trimmed); refuses blank or duplicate.
pub fn rename_environment(app: &mut AppState, index: usize, name: &str) -> Result<(), String> {
    app.rename_environment(index, name)
}

/// Repaints the environment picker and the sidebar.
///
/// Passed in rather than reached for, because the picker lives in `main.rs` and
/// moving it here would drag half the shell along.
pub type EnvListRefresh = Rc<dyn Fn(&MainWindow, &AppState)>;

/// Connects the environment manager's callbacks.
///
/// This is the single registration site for the environment callbacks: the
/// old duplicate registrations in `main.rs` for `new-environment` and
/// `delete-environment` were removed so the manager's behaviour (creating
/// selects the new environment and keeps the modal open; deleting asks twice
/// and clears the pending confirmation when the target changes) lives here.
pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>, refresh_env_list: EnvListRefresh) {
    let repaint = {
        let window = window.as_weak();
        let app = app.clone();
        let refresh_env_list = refresh_env_list.clone();
        Rc::new(move || {
            let Some(window) = window.upgrade() else {
                return;
            };
            let borrowed = app.borrow();
            refresh_env_list(&window, &borrowed);
            refresh(&window, &borrowed);
        })
    };

    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_env_manager_opened(move || {
            let Some(window) = weak.upgrade() else { return };
            open(&window, &app.borrow());
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_env_layer_changed(move |index| {
            let Some(window) = weak.upgrade() else { return };
            window.set_env_layer(index);
            window.set_env_note("".into());
            refresh(&window, &app.borrow());
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_env_edited(move |row, key, value| {
            let Some(window) = weak.upgrade() else { return };
            let layer = Layer::from_index(window.get_env_layer());
            let mut borrowed = app.borrow_mut();
            let Some(index) = editing_index(&window, &borrowed) else {
                return;
            };
            let outcome = edit_row_at(
                &mut borrowed,
                index,
                layer,
                row as usize,
                key.to_string(),
                value.to_string(),
            );
            match outcome {
                Ok(()) => {
                    // The name field on the left list follows a secret key
                    // rename only when the key changes; nothing else to do.
                    if layer == Layer::Secret {
                        window.set_env_note("".into());
                    }
                }
                Err(error) => window.set_env_note(error.as_str().into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let repaint = repaint.clone();
        window.on_env_toggled(move |row| {
            let Some(window) = weak.upgrade() else { return };
            let layer = Layer::from_index(window.get_env_layer());
            let mut borrowed = app.borrow_mut();
            let Some(index) = editing_index(&window, &borrowed) else {
                return;
            };
            let _ = toggle_row_at(&mut borrowed, index, layer, row as usize);
            drop(borrowed);
            repaint();
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let repaint = repaint.clone();
        window.on_add_env_row(move || {
            let Some(window) = weak.upgrade() else { return };
            let layer = Layer::from_index(window.get_env_layer());
            let mut borrowed = app.borrow_mut();
            let Some(index) = editing_index(&window, &borrowed) else {
                return;
            };
            let _ = add_row_to(&mut borrowed, index, layer);
            drop(borrowed);
            repaint();
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let repaint = repaint.clone();
        window.on_env_row_removed(move |row| {
            let Some(window) = weak.upgrade() else { return };
            let layer = Layer::from_index(window.get_env_layer());
            let mut borrowed = app.borrow_mut();
            let Some(index) = editing_index(&window, &borrowed) else {
                return;
            };
            let _ = remove_row_at(&mut borrowed, index, layer, row as usize);
            drop(borrowed);
            repaint();
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let repaint = repaint.clone();
        window.on_env_selected(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut borrowed = app.borrow_mut();
            if index < 0 || index as usize >= borrowed.environments.len() {
                return;
            }
            let next = index as usize;
            window.set_env_editing_index(next as i32);
            if let Some(environment) = borrowed.environments.get(next) {
                window.set_env_editing_name(environment.name.as_str().into());
            }
            // Selecting a row also switches the active environment, so the
            // toolbar pill always names what is being edited.
            borrowed.active_env = Some(next);
            if let Some(environment) = borrowed.environments.get(next) {
                window.set_environment(environment.name.as_str().into());
            }
            if let Err(error) = borrowed.save_environments() {
                eprintln!("[state] {error}");
            }
            window.set_env_note("".into());
            window.set_confirm_pending("".into());
            drop(borrowed);
            repaint();
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let repaint = repaint.clone();
        window.on_env_renamed(move |name| {
            let Some(window) = weak.upgrade() else { return };
            let mut borrowed = app.borrow_mut();
            let Some(index) = editing_index(&window, &borrowed) else {
                return;
            };
            match rename_environment(&mut borrowed, index, name.as_str()) {
                Ok(()) => {
                    window.set_env_note("".into());
                    if let Some(environment) = borrowed.environments.get(index) {
                        window.set_env_editing_name(environment.name.as_str().into());
                        if borrowed.active_env == Some(index) {
                            window.set_environment(environment.name.as_str().into());
                        }
                    }
                }
                Err(error) => window.set_env_note(error.as_str().into()),
            }
            drop(borrowed);
            repaint();
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let repaint = repaint.clone();
        window.on_new_environment(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut borrowed = app.borrow_mut();
            // `add_environment` de-duplicates the name itself and persists.
            let name = format!("新环境 {}", borrowed.environments.len() + 1);
            match borrowed.add_environment(name) {
                Ok(index) => {
                    // Creating selects the new environment: leaving the editor
                    // on the previous one would make the click look ignored.
                    borrowed.active_env = Some(index);
                    window.set_env_editing_index(index as i32);
                    window.set_env_layer(0);
                    if let Some(environment) = borrowed.environments.get(index) {
                        window.set_env_editing_name(environment.name.as_str().into());
                        window.set_environment(environment.name.as_str().into());
                    }
                    window.set_env_note("".into());
                    drop(borrowed);
                    repaint();
                }
                Err(error) => window.set_env_note(error.as_str().into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let repaint = repaint.clone();
        window.on_delete_environment(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut borrowed = app.borrow_mut();
            let Some(index) = editing_index(&window, &borrowed) else {
                return;
            };
            // Two-step confirmation against the editing index: the first click
            // only arms it. Selecting another environment clears the arm (see
            // `env-selected`), so a confirmation cannot land on the wrong row.
            let id = format!("e{index}");
            let ready = if window.get_confirm_pending().as_str() == id {
                true
            } else {
                window.set_confirm_pending(id.as_str().into());
                false
            };
            if !ready {
                return;
            }
            window.set_confirm_pending("".into());
            match borrowed.delete_environment(index) {
                Ok(()) => {
                    let next = borrowed.active_env;
                    window.set_env_editing_index(next.map_or(-1, |index| index as i32));
                    if let Some(environment) =
                        next.and_then(|index| borrowed.environments.get(index))
                    {
                        window.set_env_editing_name(environment.name.as_str().into());
                        window.set_environment(environment.name.as_str().into());
                    } else {
                        window.set_env_editing_name("".into());
                        window.set_environment("".into());
                    }
                    window.set_env_note("".into());
                }
                Err(error) => window.set_env_note(error.as_str().into()),
            }
            drop(borrowed);
            repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::model::Environment;
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("apiclient_env_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn seeded(tag: &str) -> (PathBuf, AppState) {
        let root = temp_root(tag);
        let mut app = AppState::open(&root).expect("open");
        app.environments.push(Environment::new("测试"));
        app.active_env = Some(0);
        (root, app)
    }

    #[test]
    fn the_layer_index_round_trips() {
        assert_eq!(Layer::from_index(0), Layer::Current);
        assert_eq!(Layer::from_index(1), Layer::Initial);
        assert_eq!(Layer::from_index(2), Layer::Secret);
        assert_eq!(
            Layer::from_index(9),
            Layer::Current,
            "out of range is current"
        );
    }

    #[test]
    fn a_secret_row_is_rendered_with_an_empty_value() {
        let (_root, mut app) = seeded("secret_rows");
        let index = app.active_env.expect("active");
        app.update_environment(index, |environment| {
            environment.secret.push(KeyValue::new("token", "SECRET"));
        })
        .expect("update");

        let rows = rows_of(&app, Layer::Secret);
        assert_eq!(rows[0].key, "token", "the name is not secret");
        assert_eq!(
            rows[0].value, "",
            "the plaintext must never reach a Slint property"
        );
    }

    #[test]
    fn a_current_row_keeps_its_value() {
        let (_root, mut app) = seeded("current_rows");
        let index = app.active_env.expect("active");
        app.update_environment(index, |environment| {
            environment.current.push(KeyValue::new("host", "api.test"));
        })
        .expect("update");

        let rows = rows_of(&app, Layer::Current);
        assert_eq!(rows[0].value, "api.test");
    }

    #[test]
    fn adding_a_row_lands_in_the_shown_layer_only() {
        let (_root, mut app) = seeded("add_row");
        add_row(&mut app, Layer::Initial).expect("add");

        let environment = app.active_environment().expect("env");
        assert_eq!(environment.initial.len(), 1);
        assert_eq!(
            environment.current.len(),
            0,
            "adding to 初始值 must not touch 当前值"
        );
    }

    #[test]
    fn editing_a_row_writes_through_to_the_model() {
        let (_root, mut app) = seeded("edit_row");
        add_row(&mut app, Layer::Current).expect("add");
        edit_row(
            &mut app,
            Layer::Current,
            0,
            "host".into(),
            "api.test".into(),
        )
        .expect("edit");

        let environment = app.active_environment().expect("env");
        assert_eq!(environment.current[0].key, "host");
        assert_eq!(environment.current[0].value, "api.test");
    }

    #[test]
    fn toggling_a_row_flips_only_that_row() {
        let (_root, mut app) = seeded("toggle");
        add_row(&mut app, Layer::Current).expect("a");
        add_row(&mut app, Layer::Current).expect("b");
        toggle_row(&mut app, Layer::Current, 0).expect("toggle");

        let environment = app.active_environment().expect("env");
        assert!(!environment.current[0].enabled);
        assert!(environment.current[1].enabled);
    }

    #[test]
    fn no_active_environment_produces_no_rows() {
        let root = temp_root("no_active");
        let app = AppState::open(&root).expect("open");
        assert!(rows_of(&app, Layer::Current).is_empty());
    }

    #[test]
    fn a_secret_typed_into_a_row_is_stored_outside_the_document() {
        let (_root, mut app) = seeded("secret_typed");
        let index = app.active_env.expect("active");
        add_row(&mut app, Layer::Secret).expect("add");
        edit_row_at(
            &mut app,
            index,
            Layer::Secret,
            0,
            "api_token".into(),
            "TOP-SECRET-VALUE".into(),
        )
        .expect("edit secret");

        let environment = app.active_environment().expect("env");
        assert_eq!(environment.secret[0].key, "api_token");
        assert!(
            environment.secret[0].value.is_empty(),
            "the plaintext must stay out of the document model"
        );
        let document = app
            .environment_document(environment.id)
            .expect("the environment document was saved");
        assert!(
            !document.contains("TOP-SECRET-VALUE"),
            "the plaintext must never be written to the environment file"
        );
        let snapshot = app.snapshot_secrets();
        assert_eq!(
            snapshot.get("api_token").map(String::as_str),
            Some("TOP-SECRET-VALUE"),
            "the active environment resolves the typed secret for sends"
        );
        assert!(
            rows_of(&app, Layer::Secret)[0].value.is_empty(),
            "the view never receives the plaintext"
        );
    }

    #[test]
    #[cfg(windows)]
    fn renaming_a_reopened_secret_and_removing_a_row_keep_values_with_their_keys() {
        let (root, mut app) = seeded("secret_rename_reopen");
        for (i, name) in ["first", "second", "third"].into_iter().enumerate() {
            add_row(&mut app, Layer::Secret).unwrap();
            edit_row_at(
                &mut app,
                0,
                Layer::Secret,
                i,
                name.into(),
                format!("value-{i}"),
            )
            .unwrap();
        }
        remove_row_at(&mut app, 0, Layer::Secret, 0).unwrap();
        assert_eq!(app.snapshot_secrets()["third"], "value-2");
        drop(app);
        let mut reopened = AppState::open(&root).unwrap();
        edit_row_at(
            &mut reopened,
            0,
            Layer::Secret,
            0,
            "renamed".into(),
            String::new(),
        )
        .unwrap();
        drop(reopened);
        let app = AppState::open(&root).unwrap();
        assert_eq!(app.snapshot_secrets()["renamed"], "value-1");
        assert_eq!(app.snapshot_secrets()["third"], "value-2");
    }

    #[test]
    fn renaming_an_environment_refuses_blank_or_duplicate_names() {
        let (_root, mut app) = seeded("rename_env");
        app.add_environment("预发布".into()).expect("add");
        assert!(rename_environment(&mut app, 0, "  ").is_err());
        assert!(rename_environment(&mut app, 0, "预发布").is_err());
        rename_environment(&mut app, 0, "本地开发").expect("rename");
        assert_eq!(app.environments[0].name, "本地开发");
        assert_eq!(app.environments[1].name, "预发布");
    }

    #[test]
    fn removing_a_row_deletes_only_that_row_from_the_layer() {
        let (_root, mut app) = seeded("remove_row");
        let index = app.active_env.expect("active");
        add_row(&mut app, Layer::Current).expect("a");
        add_row(&mut app, Layer::Current).expect("b");
        edit_row_at(&mut app, index, Layer::Current, 0, "a".into(), "1".into()).expect("edit a");
        edit_row_at(&mut app, index, Layer::Current, 1, "b".into(), "2".into()).expect("edit b");
        remove_row_at(&mut app, index, Layer::Current, 0).expect("remove");
        let environment = app.active_environment().expect("env");
        assert_eq!(environment.current.len(), 1);
        assert_eq!(environment.current[0].key, "b");
    }
}
