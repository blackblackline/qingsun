//! The Qingsun (青隼) application library.
//!
//! The crate is split in two: this library holds the logic that does not need
//! a window (the send pipeline, the body/method mapping, the workspace state
//! and the collection runner), and the `apiclient` binary in `main.rs` wires
//! that logic to the Slint view.
//!
//! The split is what makes the send path testable: the end-to-end tests in
//! `tests/send_end_to_end.rs` drive a real request through this library and
//! assert on the bytes a mock server actually received.

pub mod assertion_editor;
pub mod assertions;
pub mod auth_rows;
pub mod body;
pub mod clipboard;
pub mod collection_runner;
pub mod highlight;
pub mod import_review;
pub mod panels;
pub mod runner;
pub mod scenarios;
pub mod state;
pub mod tabs;

/// Regression tests for defects found in the UI walkthrough. These live in the
/// library rather than in `tests/` because they drive `AppState` through the
/// same functions `main.rs` calls, and the module is only compiled for tests.
#[cfg(test)]
mod regression_tests;

/// The generated Slint types.
///
/// They live in the library rather than in the binary so that integration
/// tests can build the window and drive it without spawning the app. The
/// build script compiles `ui/main.slint` for the whole package, so both the
/// library and the binary see the same generated code.
pub mod ui {
    slint::include_modules!();
}
