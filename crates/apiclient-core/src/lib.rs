#![forbid(unsafe_code)]

//! UI-independent services for Qingsun (青隼).
//!
//! Concrete models, HTTP, scripting, and storage are implemented by later tasks.

pub mod assertion;
pub mod http;
pub mod logging;
pub mod model;
pub mod runner;
pub mod script;
pub mod storage;
pub mod variable;
