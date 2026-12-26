//! Variable scopes, `{{...}}` interpolation, and dynamic variables.

pub mod builtin;
pub mod interpolate;
pub mod scope;

pub use builtin::{DynamicError, DynamicValue, resolve_dynamic};
pub use interpolate::{InterpolationResult, interpolate};
pub use scope::{Scope, ScopeStack};
