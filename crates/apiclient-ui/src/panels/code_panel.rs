//! The "代码" overlay: renders the current request as cURL, Python,
//! JavaScript or Go and copies it to the clipboard.
//!
//! The generators already lived in `panels/snippet.rs`; what was missing was
//! any path from a click to them. This module owns that path: it reads the
//! editor's *model* request (not the last response), hands it to
//! `snippet::generate`, and writes the result back into the overlay.
//!
//! Copying uses `clipboard::copy_to_clipboard`, the crate's one Win32 clipboard
//! call. A failure is reported through `code_copied=false` so the button never
//! claims success when another process is holding the clipboard.

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::panels::snippet::{self, Language};
use crate::state::AppState;
use crate::ui::MainWindow;

/// Maps the overlay's integer language index to a `Language`.
pub fn language_from_index(index: i32) -> Language {
    match index {
        1 => Language::Python,
        2 => Language::JavaScript,
        3 => Language::Go,
        _ => Language::Curl,
    }
}

/// The snippet for the request currently selected in the editor, or a note
/// explaining why there is nothing to render.
fn current_snippet(window: &MainWindow, app: &AppState, language: Language) -> String {
    let request = app.request(
        window.get_selected_collection().max(0) as usize,
        window.get_selected_request().max(0) as usize,
    );
    match request {
        Some(request) if window.get_selected_request() >= 0 => {
            snippet::generate(&request, language)
        }
        _ => "// 当前没有选中接口，先在侧栏选择一个接口。".to_string(),
    }
}

/// Connects the code overlay callbacks.
pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>) {
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_code_opened(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let language = language_from_index(index);
            let text = current_snippet(&window, &app.borrow(), language);
            window.set_code_language(index);
            window.set_code_text(text.into());
            window.set_code_copied(false);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_code_language_changed(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let language = language_from_index(index);
            let text = current_snippet(&window, &app.borrow(), language);
            window.set_code_language(index);
            window.set_code_text(text.into());
            window.set_code_copied(false);
        });
    }
    {
        let weak = window.as_weak();
        window.on_code_closed(move || {
            if let Some(window) = weak.upgrade() {
                window.set_snippet_open(false);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_code_copy_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            let text = window.get_code_text().to_string();
            match crate::clipboard::copy_to_clipboard(&text) {
                Ok(()) => window.set_code_copied(true),
                Err(error) => {
                    eprintln!("[clipboard] {error}");
                    window.set_code_copied(false);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_picker_index_maps_to_a_language_and_back() {
        // The view lists ["cURL", "Python", "JavaScript", "Go"]; the index must
        // round-trip so a click on "Go" cannot silently produce cURL.
        for (index, language) in Language::all().into_iter().enumerate() {
            assert_eq!(language_from_index(index as i32), language);
        }
        assert_eq!(
            language_from_index(99),
            Language::Curl,
            "unknown index falls back to cURL"
        );
    }
}
