//! Parsing a pasted block of `Key: Value` lines into table rows.
//!
//! Pasting a handful of headers one field at a time is the slowest part of
//! setting up a request — the values already exist, usually in a doc, a cURL
//! command, or another tool's output. This parses that block.
//!
//! Three decisions worth naming:
//!
//! 1. **A line with no colon is kept**, as a key with an empty value. Refusing
//!    it would silently drop a line the user can see, and the value is one
//!    keystroke away from being filled in.
//! 2. **Blank lines and `#` comments are skipped.** A pasted block usually has
//!    both, and turning them into empty rows would push real rows off screen.
//! 3. **Only the first colon splits.** `Accept: application/json; q=0.5` and
//!    `X-Url: https://a.test:8443/x` must survive intact, so the split is on
//!    the first colon only and the value keeps its own colons.

use apiclient_core::model::KeyValue;

/// Splits one pasted block into rows.
///
/// Idempotent with an empty input: a paste of nothing produces no rows rather
/// than one blank row.
pub fn parse_bulk(text: &str) -> Vec<KeyValue> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !line.starts_with('#'))
        .map(|line| match line.split_once(':') {
            Some((key, value)) => KeyValue::new(key.trim(), value.trim()),
            // No colon: keep the whole line as a key so nothing the user
            // pasted disappears.
            None => KeyValue::new(line, ""),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bulk_block_becomes_rows() {
        let rows = parse_bulk("Accept: application/json\n\n# 注释\nX-Trace: abc");

        assert_eq!(rows.len(), 2, "the blank line and the comment are skipped");
        assert_eq!(rows[0].key, "Accept");
        assert_eq!(rows[0].value, "application/json");
        assert_eq!(rows[1].key, "X-Trace");
        assert_eq!(rows[1].value, "abc");
    }

    #[test]
    fn a_line_without_a_colon_is_kept_as_a_key_with_no_value() {
        let rows = parse_bulk("Broken");

        assert_eq!(rows.len(), 1, "a visible line must not vanish");
        assert_eq!(rows[0].key, "Broken");
        assert_eq!(rows[0].value, "");
    }

    #[test]
    fn only_the_first_colon_splits() {
        let rows = parse_bulk("X-Url: https://a.test:8443/x");

        assert_eq!(rows[0].key, "X-Url");
        assert_eq!(
            rows[0].value, "https://a.test:8443/x",
            "a colon inside the value belongs to the value"
        );
    }

    #[test]
    fn a_semicolon_parameter_survives() {
        let rows = parse_bulk("Accept: text/html; q=0.9, application/json");

        assert_eq!(rows[0].value, "text/html; q=0.9, application/json");
    }

    #[test]
    fn surrounding_whitespace_is_trimmed_from_both_sides() {
        let rows = parse_bulk("   Accept   :   application/json   ");

        assert_eq!(rows[0].key, "Accept");
        assert_eq!(rows[0].value, "application/json");
    }

    #[test]
    fn an_empty_paste_produces_no_rows() {
        assert!(parse_bulk("").is_empty());
        assert!(parse_bulk("   \n\n  ").is_empty());
    }

    #[test]
    fn a_value_may_be_empty_and_stays_empty() {
        let rows = parse_bulk("X-Empty:");

        assert_eq!(rows[0].key, "X-Empty");
        assert_eq!(rows[0].value, "");
    }

    #[test]
    fn every_parsed_row_starts_enabled() {
        let rows = parse_bulk("A: 1\nB: 2");
        assert!(rows.iter().all(|row| row.enabled));
    }

    #[test]
    fn a_comment_line_inside_the_block_does_not_split_it() {
        let rows = parse_bulk("A: 1\n# 由 curl 复制\nB: 2");

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].key, "B");
    }
}
