//! Wiring for the bulk-edit overlay.
//!
//! The overlay collects a pasted block of `Key: Value` lines and replaces one
//! table with the parsed rows. Replacement rather than append: the user pastes
//! a complete set, and appending to what is already there is how a table ends
//! up with the same header twice.
//!
//! Errors are not possible here — every line becomes a row, even one without a
//! colon — so the overlay's only outcome is "rows replaced" or "cancelled".

use std::cell::RefCell;
use std::rc::Rc;

use apiclient_core::model::KeyValue;
use slint::ComponentHandle;

use crate::panels::bulk_edit::parse_bulk;
use crate::state::AppState;
use crate::ui::MainWindow;

/// Which table the overlay writes into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Params,
    Headers,
}

impl Target {
    pub fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Params,
            _ => Self::Headers,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Params => 0,
            Self::Headers => 1,
        }
    }
}

/// Opens the overlay for `target`, seeding it with the rows already there.
///
/// Seeding matters: opening an empty box over a populated table reads as "you
/// have nothing", and closing it would then look like the paste deleted rows.
pub fn open(window: &MainWindow, app: &AppState, target: Target) {
    let (collection, request) = (
        window.get_selected_collection() as usize,
        window.get_selected_request(),
    );
    let rows: Vec<KeyValue> = if request < 0 {
        Vec::new()
    } else {
        app.request(collection, request as usize)
            .map(|stored| match target {
                Target::Params => stored.params,
                Target::Headers => stored.headers,
            })
            .unwrap_or_default()
    };

    let text = rows
        .iter()
        .map(|row| format!("{}: {}", row.key, row.value))
        .collect::<Vec<_>>()
        .join("\n");

    window.set_bulk_target(target.to_index());
    window.set_bulk_text(text.as_str().into());
    window.set_bulk_open(true);
}

/// Replaces the target table with the rows parsed from `text`.
pub fn apply(window: &MainWindow, app: &Rc<RefCell<AppState>>, text: &str) {
    let target = Target::from_index(window.get_bulk_target());
    let rows = parse_bulk(text);

    let (collection, request) = (
        window.get_selected_collection() as usize,
        window.get_selected_request(),
    );
    if request < 0 {
        return;
    }
    let _ = app
        .borrow_mut()
        .update_request(collection, request as usize, |stored| match target {
            Target::Params => stored.params = rows.clone(),
            Target::Headers => stored.headers = rows.clone(),
        });
}

/// Repaints the request editor after the table changed.
///
/// Passed in rather than called directly: the editor lives in the binary and
/// this module in the library, and reaching upward would invert the dependency
/// for one call.
pub type EditorRefresh = Rc<dyn Fn(&MainWindow, &AppState)>;

/// Connects the overlay's callbacks.
pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>, refresh: EditorRefresh) {
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_bulk_opened(move |target| {
            let Some(window) = weak.upgrade() else { return };
            open(&window, &app.borrow(), Target::from_index(target));
        });
    }
    {
        let weak = window.as_weak();
        window.on_bulk_text_edited(move |text| {
            let Some(window) = weak.upgrade() else { return };
            window.set_bulk_text(text);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_bulk_applied(move || {
            let Some(window) = weak.upgrade() else { return };
            let text = window.get_bulk_text().to_string();
            apply(&window, &app, &text);
            window.set_bulk_open(false);
            // The table is rebuilt from the model, so the two cannot disagree
            // about what the paste produced.
            refresh(&window, &app.borrow());
        });
    }
    {
        let weak = window.as_weak();
        window.on_bulk_cancelled(move || {
            let Some(window) = weak.upgrade() else { return };
            window.set_bulk_open(false);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_index_round_trips() {
        assert_eq!(Target::from_index(0), Target::Params);
        assert_eq!(Target::from_index(1), Target::Headers);
        assert_eq!(
            Target::from_index(99),
            Target::Headers,
            "out of range is headers"
        );
        assert_eq!(Target::Params.to_index(), 0);
        assert_eq!(Target::Headers.to_index(), 1);
    }
}
