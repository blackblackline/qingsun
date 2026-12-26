//! Declarative assertion engine and the two-track run merge.
//!
//! This module evaluates assertions without a script engine: an [`Assertion`]
//! names a target ([`crate::model::AssertionTarget`]), an operator and an
//! expected value, and evaluation is a pure comparison against a
//! [`crate::model::Response`]. Script-produced and declarative results meet in
//! [`RunSummary`], which owns the single pass/fail rule for a run.

pub mod eval;
pub mod merge;
pub mod path;

pub use eval::{deep_eq, evaluate, evaluate_one};
pub use merge::RunSummary;
pub use path::resolve_body_path;
