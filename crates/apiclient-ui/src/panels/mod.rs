//! Wiring modules for the request-editing surface.
//!
//! Each module in here connects one panel's Slint callbacks to the model. They
//! are separate files rather than one because a wiring module that handles two
//! panels tends to grow a shared helper, and the helper is what makes the next
//! change touch both.
//!
//! The testable part of every panel lives outside this tree — `auth_rows`,
//! `assertions`, `body`, `highlight` — so the rules are covered by plain unit
//! tests and only the wiring needs a window.

pub mod auth_editor;
pub mod bulk_edit;
pub mod bulk_overlay;
pub mod code_panel;
pub mod confirm;
pub mod cookies_panel;
pub mod curl;
pub mod env_editor;
pub mod export_panel;
pub mod history_panel;
pub mod import_panel;
pub mod response_pane;
pub mod script_templates;
pub mod snippet;
