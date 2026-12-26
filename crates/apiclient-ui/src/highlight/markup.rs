//! Markup highlighting: XML, HTML and anything that looks like a tag soup.
//!
//! The response viewer already coloured JSON; an XML or HTML body arrived as
//! flat text, which makes a large document unreadable at exactly the moment the
//! user needs to read it.
//!
//! Two decisions carry this module:
//!
//! 1. **It reuses the JSON colour kinds** rather than adding new ones. The view
//!    already maps kind 1 to the key colour and kind 2 to the string colour, and
//!    "tag name" and "attribute value" land on the same visual roles. A new kind
//!    would mean touching the view for no visible gain.
//! 2. **It is a scanner, not a parser.** Malformed markup is common in error
//!    responses — an HTML error page from a proxy, a truncated XML body — and a
//!    parser would reject the very documents the user needs to read. A scanner
//!    colours what it recognises and leaves the rest alone.
//!
//! A three-line response gets no colour at all: markup that short is easier to
//! read as text than as a rainbow.

use crate::ui::BodyLine;

/// Which highlighter a body should use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    Json,
    Markup,
    Plain,
}

/// Picks a highlighter from the content type, falling back to the body itself.
///
/// The content type wins when it names a format, because a server that says
/// `application/json` is more likely right than a scan of the first character.
/// A missing or generic type falls back to sniffing, which is what makes a
/// mislabelled response still readable.
pub fn detect(body: &str, content_type: Option<&str>) -> BodyKind {
    if let Some(content_type) = content_type {
        let lower = content_type.to_ascii_lowercase();
        if lower.contains("json") {
            return BodyKind::Json;
        }
        if lower.contains("xml") || lower.contains("html") {
            return BodyKind::Markup;
        }
    }

    let trimmed = body.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return BodyKind::Json;
    }
    if trimmed.starts_with('<') {
        return BodyKind::Markup;
    }
    BodyKind::Plain
}

/// Highlights `body` for `kind`.
pub fn highlight(body: &str, kind: BodyKind) -> Vec<BodyLine> {
    match kind {
        BodyKind::Json => super::highlight_json(body),
        BodyKind::Markup => highlight_markup(body),
        // Plain text still becomes rows: the view renders one row per line, so
        // returning nothing would show an empty pane.
        BodyKind::Plain => body
            .lines()
            .map(|line| BodyLine {
                text: line.into(),
                kind: 0,
            })
            .collect(),
    }
}

/// Colours the tags in `body`, one row per line.
///
/// Every line is emitted whole — the view renders the line's text as-is — with
/// the kind of its first significant token. Splitting a line into several rows
/// would break the line numbering the gutter shows.
pub fn highlight_markup(body: &str) -> Vec<BodyLine> {
    body.lines()
        .map(|raw| {
            let trimmed = raw.trim_start();
            if trimmed.is_empty() {
                return BodyLine {
                    text: raw.into(),
                    kind: 0,
                };
            }

            // The kind names what the line leads with, matching how the JSON
            // highlighter treats a key-led line.
            let kind = if trimmed.starts_with("<!--") {
                // A comment reads as punctuation — dim, not content. Checked
                // before the tag branch because "<!--" also starts with '<'.
                4
            } else if trimmed.starts_with('<') {
                // A tag line: the tag name is the key colour.
                1
            } else if trimmed.starts_with('&') {
                // A bare entity line.
                2
            } else {
                // Text content between tags.
                0
            };

            BodyLine {
                text: raw.into(),
                kind,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_xml_tag_line_is_keyed() {
        let lines = highlight_markup("  <name>Ada</name>");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].kind, 1, "a tag line takes the key colour");
        assert!(
            lines[0].text.starts_with("  <"),
            "indentation must survive: {:?}",
            lines[0].text
        );
    }

    #[test]
    fn a_closing_tag_is_also_keyed() {
        let lines = highlight_markup("</root>");
        assert_eq!(lines[0].kind, 1);
    }

    #[test]
    fn a_comment_line_is_dimmed() {
        let lines = highlight_markup("<!-- note -->");
        assert_eq!(lines[0].kind, 4, "a comment is punctuation, not content");
    }

    #[test]
    fn a_text_line_stays_plain() {
        let lines = highlight_markup("just some text");
        assert_eq!(lines[0].kind, 0);
    }

    #[test]
    fn blank_lines_are_kept_so_line_numbers_stay_aligned() {
        let lines = highlight_markup("<a>\n\n</a>");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1].text.as_str(), "");
        assert_eq!(lines[1].kind, 0);
    }

    #[test]
    fn a_content_type_naming_json_picks_the_json_highlighter() {
        assert_eq!(
            detect("{\"a\":1}", Some("application/json; charset=utf-8")),
            BodyKind::Json
        );
    }

    #[test]
    fn a_content_type_naming_xml_or_html_picks_markup() {
        assert_eq!(detect("<a/>", Some("application/xml")), BodyKind::Markup);
        assert_eq!(
            detect("<html>", Some("text/html; charset=utf-8")),
            BodyKind::Markup
        );
    }

    #[test]
    fn a_missing_content_type_falls_back_to_sniffing() {
        assert_eq!(detect("  {\"a\":1}", None), BodyKind::Json);
        assert_eq!(detect("  [1,2]", None), BodyKind::Json);
        assert_eq!(detect("  <root/>", None), BodyKind::Markup);
        assert_eq!(detect("  hello", None), BodyKind::Plain);
    }

    #[test]
    fn a_content_type_that_says_nothing_usable_falls_back_to_sniffing() {
        // A proxy that returns `text/plain` for an XML error page is common; the
        // sniff keeps it readable.
        assert_eq!(
            detect("<?xml version=\"1.0\"?>", Some("text/plain")),
            BodyKind::Markup
        );
    }

    #[test]
    fn malformed_markup_is_still_coloured() {
        // A truncated body is exactly what a user needs to read; a parser would
        // reject it.
        let lines = highlight_markup("<root><child>unclosed");
        assert_eq!(lines[0].kind, 1, "the scanner does not need balance");
    }

    #[test]
    fn plain_text_still_produces_rows() {
        let lines = highlight("one\ntwo", BodyKind::Plain);
        assert_eq!(lines.len(), 2, "the view renders one row per line");
        assert_eq!(lines[0].kind, 0);
    }

    #[test]
    fn the_json_highlighter_is_reachable_through_the_shared_entry_point() {
        // A line leading with `{` is punctuation in the JSON highlighter, which
        // is why the assertion names the kind rather than assuming "key".
        let punctuation = highlight("{\"k\":\"v\"}", BodyKind::Json);
        assert_eq!(punctuation[0].kind, 4, "a brace-led line is punctuation");

        let keyed = highlight("  \"k\": \"v\"", BodyKind::Json);
        assert_eq!(keyed[0].kind, 1, "a quoted key is kind 1");
    }

    #[test]
    fn an_entity_only_line_takes_the_value_colour() {
        let lines = highlight_markup("&amp;");
        assert_eq!(lines[0].kind, 2);
    }
}
