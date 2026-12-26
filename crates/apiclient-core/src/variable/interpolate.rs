//! `{{...}}` interpolation against a [`ScopeStack`].
//!
//! Only the double-brace syntax is recognised. Anything that cannot be resolved
//! is kept **verbatim** in the output: a request must never silently lose text
//! because a variable was missing.

use crate::variable::builtin::resolve_dynamic;
use crate::variable::scope::ScopeStack;

/// Outcome of one interpolation pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InterpolationResult {
    /// The rendered text, with unresolved placeholders left untouched.
    pub text: String,
    /// Names that were not found in any scope, still wrapped in `{{ }}`.
    pub unresolved: Vec<String>,
    /// `$`-prefixed names missing from the dynamic registry, still wrapped.
    pub unknown_dynamic: Vec<String>,
}

impl InterpolationResult {
    /// `true` when every placeholder resolved.
    pub fn is_fully_resolved(&self) -> bool {
        self.unresolved.is_empty() && self.unknown_dynamic.is_empty()
    }
}

/// Replaces every resolvable `{{name}}` in `input`.
///
/// * `{{$guid}}` and friends go through [`resolve_dynamic`].
/// * `{{name}}` is looked up through the five scope layers.
/// * Unresolved placeholders, and any `{{` without a closing `}}`, survive as
///   literal text so the caller can report them without corrupting the request.
pub fn interpolate(input: &str, scopes: &ScopeStack) -> InterpolationResult {
    let mut out = String::with_capacity(input.len());
    let mut unresolved = Vec::new();
    let mut unknown_dynamic = Vec::new();
    let mut rest = input;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            // Unterminated placeholder: keep the remaining text as-is.
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let name = after_open[..end].trim();
        let close = start + 2 + end + 2;
        let literal = &rest[start..close];

        if name.is_empty() {
            // `{{}}` is not a placeholder; leave it alone.
            out.push_str(literal);
        } else if name.starts_with('$') {
            match resolve_dynamic(name) {
                Ok(dynamic) => out.push_str(&dynamic.value),
                Err(_) => {
                    out.push_str(literal);
                    unknown_dynamic.push(name.to_string());
                }
            }
        } else {
            match scopes.get(name) {
                Some(value) => out.push_str(value),
                None => {
                    out.push_str(literal);
                    unresolved.push(name.to_string());
                }
            }
        }

        rest = &rest[close..];
    }

    out.push_str(rest);

    InterpolationResult {
        text: out,
        unresolved,
        unknown_dynamic,
    }
}
