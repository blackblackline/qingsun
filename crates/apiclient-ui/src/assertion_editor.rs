//! Wiring for the declarative assertion editor.
//!
//! The editor's contract is deliberately narrow: the view reports what the
//! user typed, and this module decides what the model should become. Every
//! edit goes through the same path —
//!
//! 1. read the row's current text out of the view;
//! 2. turn it into an [`Assertion`] with [`assertions::assertion_from_row`];
//! 3. if that fails, write the reason back into the row and stop — the stored
//!    assertion is left exactly as it was;
//! 4. if it succeeds, persist the request and repaint the editor.
//!
//! Step 3 is the important one. A rejected edit must not half-apply: a user
//! who typed a broken path must still have their last good assertion, with
//! the error shown next to the field that caused it.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::assertions::{self, AssertionRow};
use crate::state::AppState;
use crate::ui::{AssertionRowItem, MainWindow};

/// The shared state of the editor: the errors of the rows the model refused.
#[derive(Default)]
struct EditorState {
    /// `(row index, reason)` for every row the last edit rejected.
    errors: Vec<(usize, String)>,
}

/// The position of `value` in `list`, or `-1` when the list does not offer it.
///
/// A `ComboBox` speaks indices, so every row carries the position of its own
/// selection. Doing the search here rather than in the view keeps the
/// vocabulary in one place: the model owns the list, so it can answer.
fn position(list: &[&str], value: &str) -> i32 {
    list.iter()
        .position(|candidate| *candidate == value)
        .map(|index| index as i32)
        .unwrap_or(-1)
}

/// The rows the editor shows, as Slint sees them.
fn to_items(rows: &[AssertionRow], errors: &[(usize, String)]) -> Vec<AssertionRowItem> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let error = errors
                .iter()
                .find(|(at, _)| *at == index)
                .map(|(_, message)| message.clone())
                .unwrap_or_default();
            AssertionRowItem {
                id: row.id.clone().into(),
                target: row.target.clone().into(),
                path: row.path.clone().into(),
                operator: row.operator.clone().into(),
                expected: row.expected.clone().into(),
                enabled: row.enabled,
                error: error.into(),
                target_index: position(assertions::TARGETS.as_slice(), &row.target),
                operator_index: position(assertions::OPERATORS.as_slice(), &row.operator),
            }
        })
        .collect()
}

/// Reads the rows the view currently holds back into the model's shape.
fn from_items(items: &ModelRc<AssertionRowItem>) -> Vec<AssertionRow> {
    let mut rows = Vec::new();
    for index in 0..items.row_count() {
        let Some(item) = items.row_data(index) else {
            continue;
        };
        rows.push(AssertionRow {
            id: item.id.to_string(),
            target: item.target.to_string(),
            path: item.path.to_string(),
            operator: item.operator.to_string(),
            expected: item.expected.to_string(),
            enabled: item.enabled,
        });
    }
    rows
}

/// The collection and request the window currently points at.
fn selection(window: &MainWindow) -> (usize, i32) {
    (
        window.get_selected_collection() as usize,
        window.get_selected_request(),
    )
}

thread_local! {
    /// The errors of the most recent rejected edit.
    ///
    /// A thread-local rather than a parameter because [`refresh`] is called
    /// from the request-editor repaint, which has no access to the editor's
    /// state object. The editor is single-threaded by construction — it only
    /// ever runs on the UI thread.
    static ERRORS: RefCell<Vec<(usize, String)>> = const { RefCell::new(Vec::new()) };
}

/// Repaints the assertion editor for the request the window currently shows.
///
/// Called by the request-editor repaint, so selecting a request, switching a
/// tab and loading the workspace all funnel through one place.
pub fn refresh(window: &MainWindow, app: &AppState) {
    let errors = ERRORS.with(|errors| errors.borrow().clone());
    repaint_rows(window, app, &errors);
}

/// Repaints the editor from the model, keeping the errors that belong to the
/// rows it is showing.
fn repaint(window: &MainWindow, app: &AppState, state: &EditorState) {
    repaint_rows(window, app, &state.errors);
}

/// The one render path: model plus errors in, rows out.
fn repaint_rows(window: &MainWindow, app: &AppState, errors: &[(usize, String)]) {
    let (collection, request) = selection(window);
    let Some(stored) = app.request(collection, request.max(0) as usize) else {
        window.set_assertion_rows(ModelRc::new(VecModel::<AssertionRowItem>::default()));
        return;
    };
    if request < 0 {
        window.set_assertion_rows(ModelRc::new(VecModel::<AssertionRowItem>::default()));
        return;
    }
    let rows = assertions::rows_from(&stored.assertions);
    let items = to_items(&rows, errors);
    window.set_assertion_rows(ModelRc::new(VecModel::from(items)));
}

/// Applies one field edit.
///
/// The row's text goes through the validator, and the result is either stored
/// or refused with a reason that the row then shows.
fn apply_edit(
    window: &MainWindow,
    app: &Rc<RefCell<AppState>>,
    state: &Rc<RefCell<EditorState>>,
    index: i32,
    mutate: &dyn Fn(&mut AssertionRow),
) {
    if index < 0 {
        return;
    }
    let mut rows = from_items(&window.get_assertion_rows());
    let Some(row) = rows.get_mut(index as usize) else {
        return;
    };
    mutate(row);

    let parsed = assertions::assertion_from_row(row);
    {
        let mut errors = state.borrow_mut();
        errors.errors.retain(|(at, _)| *at != index as usize);
        if let Err(message) = &parsed {
            errors.errors.push((index as usize, message.clone()));
        }
    }

    if let Ok(assertion) = parsed {
        let (collection, request) = selection(window);
        if request < 0 {
            return;
        }
        let mut app = app.borrow_mut();
        let _ = app.update_request(collection, request as usize, |stored| {
            if let Some(slot) = stored.assertions.get_mut(index as usize) {
                *slot = assertion;
            }
        });
    }

    let app = app.borrow();
    repaint(window, &app, &state.borrow());
}

/// Appends a blank assertion to the open request.
fn add_assertion(
    window: &MainWindow,
    app: &Rc<RefCell<AppState>>,
    state: &Rc<RefCell<EditorState>>,
) {
    let (collection, request) = selection(window);
    if request < 0 {
        return;
    }
    {
        let mut app = app.borrow_mut();
        let _ = app.update_request(collection, request as usize, |stored| {
            stored.assertions.push(assertions::blank_assertion());
        });
    }
    let app = app.borrow();
    repaint(window, &app, &state.borrow());
}

/// Removes the assertion at `index` from the open request.
fn remove_assertion(
    window: &MainWindow,
    app: &Rc<RefCell<AppState>>,
    state: &Rc<RefCell<EditorState>>,
    index: i32,
) {
    let (collection, request) = selection(window);
    if request < 0 {
        return;
    }
    {
        let mut app = app.borrow_mut();
        let _ = app.update_request(collection, request as usize, |stored| {
            if (index as usize) < stored.assertions.len() {
                stored.assertions.remove(index as usize);
            }
        });
    }
    {
        let mut errors = state.borrow_mut();
        errors.errors.retain(|(at, _)| *at != index as usize);
    }
    let app = app.borrow();
    repaint(window, &app, &state.borrow());
}

/// Flips the enabled flag of the assertion at `index`.
fn toggle_assertion(
    window: &MainWindow,
    app: &Rc<RefCell<AppState>>,
    state: &Rc<RefCell<EditorState>>,
    index: i32,
) {
    let (collection, request) = selection(window);
    if request < 0 {
        return;
    }
    {
        let mut app = app.borrow_mut();
        let _ = app.update_request(collection, request as usize, |stored| {
            if let Some(slot) = stored.assertions.get_mut(index as usize) {
                slot.enabled = !slot.enabled;
            }
        });
    }
    let app = app.borrow();
    repaint(window, &app, &state.borrow());
}

/// Connects the assertion editor to the model.
pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>) {
    let state = Rc::new(RefCell::new(EditorState::default()));
    {
        let weak = window.as_weak();
        let app = app.clone();
        let state = state.clone();
        window.on_assertion_added(move || {
            let Some(window) = weak.upgrade() else { return };
            add_assertion(&window, &app, &state);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let state = state.clone();
        window.on_assertion_removed(move |index| {
            let Some(window) = weak.upgrade() else { return };
            remove_assertion(&window, &app, &state, index);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let state = state.clone();
        window.on_assertion_toggled(move |index| {
            let Some(window) = weak.upgrade() else { return };
            toggle_assertion(&window, &app, &state, index);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let state = state.clone();
        window.on_assertion_target_changed(move |index, value| {
            let Some(window) = weak.upgrade() else { return };
            let value = value.to_string();
            apply_edit(&window, &app, &state, index, &|row| {
                row.target = value.clone();
            });
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let state = state.clone();
        window.on_assertion_path_changed(move |index, value| {
            let Some(window) = weak.upgrade() else { return };
            let value = value.to_string();
            apply_edit(&window, &app, &state, index, &|row| {
                row.path = value.clone();
            });
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let state = state.clone();
        window.on_assertion_operator_changed(move |index, value| {
            let Some(window) = weak.upgrade() else { return };
            let value = value.to_string();
            apply_edit(&window, &app, &state, index, &|row| {
                row.operator = value.clone();
            });
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let state = state.clone();
        window.on_assertion_expected_changed(move |index, value| {
            let Some(window) = weak.upgrade() else { return };
            let value = value.to_string();
            apply_edit(&window, &app, &state, index, &|row| {
                row.expected = value.clone();
            });
        });
    }
}
