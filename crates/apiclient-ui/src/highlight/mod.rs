//! Turning a response body into the coloured lines the viewer renders.
//!
//! Slint rows are per-line, so the body is split here and each line is tagged
//! with the colour kind the view uses. A hand-written scanner rather than a
//! deserialise-and-re-serialise pass: the viewer must show the body exactly as
//! received, including whitespace and key order, which a JSON round trip would
//! normalise away.

pub mod markup;

pub use markup::{BodyKind, detect, highlight, highlight_markup};

use crate::ui::BodyLine;

pub fn highlight_json(body: &str) -> Vec<BodyLine> {
    let mut lines = Vec::new();

    for raw in body.lines() {
        let mut rest = raw;
        // Leading indentation is preserved as plain text.
        let indent_len = rest.len() - rest.trim_start().len();
        let indent = &rest[..indent_len];
        rest = &rest[indent_len..];

        if rest.is_empty() {
            lines.push(BodyLine {
                text: indent.into(),
                kind: 0,
            });
            continue;
        }

        // A line is emitted as: indent, then each token with its own colour.
        // Slint rows are per-line, so multiple tokens share one row through a
        // single string; the kind is that of the first significant token.
        let kind = if rest.starts_with('"') {
            // Key if a colon follows the closing quote, string otherwise.
            match rest.find('"').and_then(|_| rest[1..].find('"')) {
                Some(end) if rest[end + 2..].trim_start().starts_with(':') => 1,
                _ => 2,
            }
        } else if rest.starts_with(['}', ']', '{', '[', ',']) {
            4
        } else if rest.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
            3
        } else {
            0
        };

        lines.push(BodyLine {
            text: format!("{indent}{rest}").into(),
            kind,
        });
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_keys_and_strings_get_different_kinds() {
        let lines = highlight_json(r#"  "name": "Ada","#);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].kind, 1, "a quoted key must be kind 1");
    }

    #[test]
    fn a_bare_string_value_is_kind_two() {
        let lines = highlight_json(r#"  "Ada Lovelace""#);
        assert_eq!(lines[0].kind, 2);
    }

    #[test]
    fn punctuation_lines_are_kind_four() {
        let lines = highlight_json("}");
        assert_eq!(lines[0].kind, 4);
    }

    #[test]
    fn numbers_are_kind_three() {
        let lines = highlight_json(r#"  "page": 1,"#);
        // The key leads the line, so the line is keyed by the key.
        assert_eq!(lines[0].kind, 1);
        let numeric = highlight_json("    20");
        assert_eq!(numeric[0].kind, 3);
    }

    #[test]
    fn indentation_is_preserved_in_the_text() {
        let lines = highlight_json(r#"    "a": 1"#);
        assert!(
            lines[0].text.starts_with("    "),
            "leading spaces must survive: {:?}",
            lines[0].text
        );
    }

    #[test]
    fn blank_lines_are_kept_so_line_numbers_stay_aligned() {
        let lines = highlight_json("{\n\n}");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1].text.as_str(), "");
    }
}
