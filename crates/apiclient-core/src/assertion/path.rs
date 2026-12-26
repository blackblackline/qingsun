//! Path resolution for declarative assertions.
//!
//! The supported syntax is deliberately small — dot segments (`users.0.email`),
//! bracket indices (`users[0].email`) and a synthetic `length` segment that
//! reports the length of an array or string. Anything else resolves to `None`
//! rather than being silently ignored, so a typo in a saved assertion shows up
//! as a missing value instead of a passing test.

use serde_json::{Number, Value};

/// One step of a parsed path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    /// An object key, or a numeric index when applied to an array.
    Key(String),
    /// An explicit `[n]` index.
    Index(usize),
}

const LENGTH: &str = "length";

/// Resolve `path` inside `body`; `None` means the path does not exist.
///
/// An empty path or `"."` addresses the whole document. Intermediate values are
/// cloned while walking, which keeps the borrow checker happy for deeply nested
/// paths at the cost of copying each visited node (bodies are small enough that
/// the clarity is worth it).
pub fn resolve_body_path(body: &Value, path: &str) -> Option<Value> {
    let path = path.trim();
    if path.is_empty() || path == "." {
        return Some(body.clone());
    }

    let segments = parse(path)?;
    let mut current = body.clone();
    for segment in &segments {
        current = step(&current, segment)?;
    }
    Some(current)
}

/// Apply one parsed segment to `node`.
fn step(node: &Value, segment: &Segment) -> Option<Value> {
    match segment {
        Segment::Index(index) => node.as_array()?.get(*index).cloned(),
        Segment::Key(key) => match node {
            Value::Object(map) => map.get(key).cloned(),
            Value::Array(items) => {
                if key.as_str() == LENGTH {
                    return Some(Value::Number(Number::from(items.len() as u64)));
                }
                let index: usize = key.parse().ok()?;
                items.get(index).cloned()
            }
            Value::String(text) => {
                if key.as_str() == LENGTH {
                    return Some(Value::Number(Number::from(text.chars().count() as u64)));
                }
                None
            }
            _ => None,
        },
    }
}

/// Split a path into segments, rejecting malformed input.
fn parse(path: &str) -> Option<Vec<Segment>> {
    let mut segments = Vec::new();
    for part in path.split('.') {
        if part.is_empty() {
            return None;
        }
        parse_part(part, &mut segments)?;
    }

    if segments.is_empty() {
        None
    } else {
        Some(segments)
    }
}

/// Parse one dot-delimited part, which may carry bracket indices (`users[0][1]`).
fn parse_part(part: &str, out: &mut Vec<Segment>) -> Option<()> {
    let mut rest = part;

    if !rest.starts_with('[') {
        let key_end = rest.find('[').unwrap_or(rest.len());
        let key = &rest[..key_end];
        if key.is_empty() {
            return None;
        }
        out.push(Segment::Key(key.to_owned()));
        rest = &rest[key_end..];
    }

    while !rest.is_empty() {
        let inner = rest.strip_prefix('[')?;
        let close = inner.find(']')?;
        let index: usize = inner[..close].trim().parse().ok()?;
        out.push(Segment::Index(index));
        rest = &inner[close + 1..];
    }

    Some(())
}
