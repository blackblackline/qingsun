//! Body mode mapping between the view and the core model.
//!
//! The view offers four modes — JSON, Text, Form, None — while the core model
//! distinguishes `Raw`, `FormData`, `UrlEncoded` and `Binary`. The two JSON-ish
//! modes (JSON and Text) share `BodyMode::Raw` in the core, so the difference
//! between them lives in the `Content-Type` header. This module owns that
//! mapping so the view, the model and the wire format cannot drift apart.

use apiclient_core::model::{BodyMode, KeyValue, Request};

/// The view's body mode, as an integer in the Slint property.
pub const MODE_JSON: i32 = 0;
pub const MODE_TEXT: i32 = 1;
pub const MODE_FORM: i32 = 2;
pub const MODE_NONE: i32 = 3;

/// The `Content-Type` a mode implies, when the user has not set one.
///
/// `None` means "no body", so no content type applies.
pub fn content_type_for(mode: i32) -> Option<&'static str> {
    match mode {
        MODE_JSON => Some("application/json"),
        MODE_TEXT => Some("text/plain; charset=utf-8"),
        MODE_FORM => Some("application/x-www-form-urlencoded"),
        _ => None,
    }
}

/// The view mode a stored body maps to.
///
/// JSON is recognised by its content type: a raw body with a JSON content
/// type is JSON, a raw body with anything else is plain text. That is the only
/// way to tell the two apart, since the core model stores both as `Raw`.
pub fn mode_of(request: &Request) -> i32 {
    let Some(body) = &request.body else {
        return MODE_NONE;
    };
    match body.mode {
        BodyMode::None => MODE_NONE,
        BodyMode::FormData | BodyMode::UrlEncoded => MODE_FORM,
        BodyMode::Binary => MODE_TEXT,
        BodyMode::Raw => {
            if request
                .headers
                .iter()
                .any(|header| header.key.eq_ignore_ascii_case("content-type"))
                && request.headers.iter().any(|header| {
                    header.key.eq_ignore_ascii_case("content-type")
                        && header.value.to_ascii_lowercase().contains("json")
                })
            {
                MODE_JSON
            } else {
                MODE_TEXT
            }
        }
    }
}

/// The text the editor shows for a stored body.
///
/// Form bodies show the text the user typed, not the re-rendered rows: the
/// two differ in separator (`a=1&b=2` versus one pair per line), and
/// re-rendering on every load would rewrite what the user typed under them.
pub fn text_of(request: &Request) -> String {
    let Some(body) = &request.body else {
        return String::new();
    };
    match body.mode {
        BodyMode::Raw => body.raw.clone(),
        BodyMode::UrlEncoded | BodyMode::FormData => {
            if body.raw.is_empty() {
                join_pairs(&body.url_encoded)
            } else {
                body.raw.clone()
            }
        }
        BodyMode::Binary => body
            .file_path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
        BodyMode::None => String::new(),
    }
}

/// Renders key/value rows as `key=value` lines.
fn join_pairs(rows: &[KeyValue]) -> String {
    rows.iter()
        .map(|row| format!("{}={}", row.key, row.value))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses form text into rows.
///
/// Two separators are accepted, because both are natural to type: `&` (the
/// URL-encoded style) and newlines (one pair per line). A line without `=` is
/// a key with an empty value, which is how a half-typed row survives the
/// round trip instead of vanishing. Blank segments are skipped.
pub fn parse_pairs(text: &str) -> Vec<KeyValue> {
    text.split(['\n', '&'])
        .map(|segment| segment.trim())
        .filter(|segment| !segment.is_empty())
        .map(|segment| match segment.split_once('=') {
            Some((key, value)) => KeyValue::new(key.trim(), value.trim()),
            None => KeyValue::new(segment, ""),
        })
        .collect()
}

/// Writes the editor's text into the request, according to `mode`.
///
/// This is the single place where body text becomes model state: the earlier
/// implementation dropped Form-mode text entirely, so a form body never left
/// the browser. It also sets the content type, because a body without one is
/// rejected or misparsed by most servers.
pub fn apply_text(request: &mut Request, mode: i32, text: &str) {
    match mode {
        MODE_NONE => {
            request.body = None;
            remove_content_type(request);
        }
        MODE_FORM => {
            let body = apiclient_core::model::Body {
                mode: BodyMode::UrlEncoded,
                // The raw text is kept so switching back to Text does not lose
                // it, and so the editor shows what the user typed.
                raw: text.to_string(),
                url_encoded: parse_pairs(text),
                ..apiclient_core::model::Body::default()
            };
            request.body = Some(body);
            set_content_type(request, content_type_for(MODE_FORM));
        }
        MODE_JSON | MODE_TEXT => {
            let body = apiclient_core::model::Body {
                mode: BodyMode::Raw,
                raw: text.to_string(),
                ..apiclient_core::model::Body::default()
            };
            request.body = Some(body);
            set_content_type(request, content_type_for(mode));
        }
        _ => {}
    }
}

/// Switches the body mode, keeping whatever data already exists.
///
/// The rule differs by direction, and getting it wrong is defect D-03:
///
/// * **into Form** — keep the rows the model already holds. Re-parsing the
///   raw text would turn a JSON document into a single field named
///   `{"hello":"world"}`, which is not a form and not what the user typed.
///   Text that is not already form data is dropped, so the pane starts empty
///   rather than full of nonsense.
/// * **out of Form** — a form body has no raw text of its own, so the rows are
///   rendered back into `a=1&b=2` and that becomes the text.
pub fn apply_mode(request: &mut Request, mode: i32) {
    if mode == MODE_FORM {
        // Rows already held by the model win: switching Form → Text → Form
        // must not lose them. Text that was never form data is parsed only
        // when it looks like pairs (`a=1`), never when it looks like JSON or
        // free text — that is the D-03 trap in the other direction.
        let rows = match request.body.as_ref() {
            Some(body) if matches!(body.mode, BodyMode::UrlEncoded | BodyMode::FormData) => {
                body.url_encoded.clone()
            }
            Some(body) if body.mode == BodyMode::Raw => {
                let text = body.raw.trim();
                if text.is_empty() || !text.contains('=') {
                    Vec::new()
                } else {
                    parse_pairs(text)
                }
            }
            _ => Vec::new(),
        };
        request.body = Some(apiclient_core::model::Body {
            mode: BodyMode::UrlEncoded,
            raw: String::new(),
            url_encoded: rows,
            ..apiclient_core::model::Body::default()
        });
        set_content_type(request, content_type_for(MODE_FORM));
        return;
    }

    // Leaving a form body: render its rows so the text editor has something.
    if request
        .body
        .as_ref()
        .is_some_and(|body| matches!(body.mode, BodyMode::UrlEncoded | BodyMode::FormData))
    {
        let text = request
            .body
            .as_ref()
            .map(|body| {
                body.url_encoded
                    .iter()
                    .filter(|row| row.enabled)
                    .map(|row| format!("{}={}", row.key, row.value))
                    .collect::<Vec<_>>()
                    .join("&")
            })
            .unwrap_or_default();
        apply_text(request, mode, &text);
        return;
    }

    let text = text_of(request);
    apply_text(request, mode, &text);
}

/// Sets (or replaces) the `Content-Type` header.
fn set_content_type(request: &mut Request, content_type: Option<&str>) {
    let Some(content_type) = content_type else {
        remove_content_type(request);
        return;
    };
    match request
        .headers
        .iter_mut()
        .find(|header| header.key.eq_ignore_ascii_case("content-type"))
    {
        Some(header) => {
            header.value = content_type.to_string();
            header.enabled = true;
        }
        None => request
            .headers
            .push(KeyValue::new("Content-Type", content_type)),
    }
}

/// Drops the `Content-Type` header — used when the body is removed.
fn remove_content_type(request: &mut Request) {
    request
        .headers
        .retain(|header| !header.key.eq_ignore_ascii_case("content-type"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::model::Body;

    fn request_with_body(body: Option<Body>) -> Request {
        let mut request = Request::new("r");
        request.body = body;
        request
    }

    #[test]
    fn a_json_raw_body_is_recognised_by_its_content_type() {
        let mut request = request_with_body(Some(Body {
            mode: BodyMode::Raw,
            raw: "{\"a\": 1}".into(),
            ..Body::default()
        }));
        assert_eq!(
            mode_of(&request),
            MODE_TEXT,
            "no content type means plain text"
        );
        request
            .headers
            .push(KeyValue::new("Content-Type", "application/json"));
        assert_eq!(mode_of(&request), MODE_JSON);
    }

    #[test]
    fn a_form_body_maps_to_the_form_mode() {
        let body = Body {
            mode: BodyMode::UrlEncoded,
            url_encoded: vec![KeyValue::new("a", "1")],
            ..Body::default()
        };
        let request = request_with_body(Some(body));
        assert_eq!(mode_of(&request), MODE_FORM);
        assert_eq!(text_of(&request), "a=1");
    }

    #[test]
    fn form_text_is_parsed_into_pairs_not_dropped() {
        let mut request = Request::new("r");
        apply_text(&mut request, MODE_FORM, "user=ada&city=London");
        let body = request.body.as_ref().unwrap();
        assert_eq!(body.mode, BodyMode::UrlEncoded);
        assert_eq!(body.url_encoded.len(), 2);
        assert_eq!(body.url_encoded[0].key, "user");
        assert_eq!(body.url_encoded[0].value, "ada");
        assert_eq!(body.url_encoded[1].key, "city");
        assert_eq!(body.url_encoded[1].value, "London");
    }

    #[test]
    fn a_line_without_an_equals_sign_stays_a_key() {
        let rows = parse_pairs("name=\nlonely");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "name");
        assert_eq!(rows[0].value, "");
        assert_eq!(rows[1].key, "lonely");
        assert_eq!(rows[1].value, "");
    }

    #[test]
    fn json_text_sets_the_json_content_type() {
        let mut request = Request::new("r");
        apply_text(&mut request, MODE_JSON, "{\"a\": 1}");
        let header = request
            .headers
            .iter()
            .find(|header| header.key.eq_ignore_ascii_case("content-type"))
            .expect("content type must be set");
        assert_eq!(header.value, "application/json");
    }

    /// Switching to Form must not turn the old text into a form field.
    ///
    /// This is defect D-03. The previous behaviour re-parsed the raw body as
    /// pairs, so a JSON document became a single field named
    /// `{"hello":"world"}` and went out form-encoded. A JSON body has no form
    /// rows, so the form pane starts empty instead.
    #[test]
    fn switching_to_form_drops_json_text_instead_of_mangling_it() {
        let mut request = Request::new("r");
        apply_text(&mut request, MODE_JSON, "{\"hello\":\"world\"}");

        apply_mode(&mut request, MODE_FORM);

        assert_eq!(mode_of(&request), MODE_FORM);
        let body = request.body.as_ref().expect("a form body exists");
        assert!(
            body.url_encoded
                .iter()
                .all(|row| row.key != "{\"hello\":\"world\"}"),
            "the JSON document must not become a field name: {:?}",
            body.url_encoded
        );
        assert!(
            body.url_encoded.is_empty(),
            "a JSON body has no form rows: {:?}",
            body.url_encoded
        );
    }

    /// Form rows survive a trip out to JSON and back.
    #[test]
    fn form_rows_survive_a_round_trip_through_the_text_editor() {
        let mut request = Request::new("r");
        apply_text(&mut request, MODE_FORM, "");
        let body = request.body.as_mut().expect("form body");
        body.url_encoded = vec![
            KeyValue::new("user", "ada"),
            KeyValue::new("city", "London"),
        ];

        apply_mode(&mut request, MODE_TEXT);
        assert_eq!(text_of(&request), "user=ada&city=London");

        apply_mode(&mut request, MODE_FORM);
        let body = request.body.as_ref().expect("form body");
        assert_eq!(body.url_encoded.len(), 2);
        assert_eq!(body.url_encoded[0].key, "user");
        assert_eq!(body.url_encoded[1].value, "London");
    }

    #[test]
    fn the_none_mode_removes_the_body_and_the_content_type() {
        let mut request = Request::new("r");
        apply_text(&mut request, MODE_JSON, "{\"a\": 1}");
        apply_mode(&mut request, MODE_NONE);
        assert!(request.body.is_none());
        assert!(
            !request
                .headers
                .iter()
                .any(|header| header.key.eq_ignore_ascii_case("content-type")),
            "the content type must go with the body"
        );
    }

    #[test]
    fn switching_to_json_replaces_a_stale_content_type() {
        let mut request = Request::new("r");
        request
            .headers
            .push(KeyValue::new("content-type", "text/plain"));
        apply_text(&mut request, MODE_JSON, "{}");
        let content_types: Vec<&str> = request
            .headers
            .iter()
            .filter(|header| header.key.eq_ignore_ascii_case("content-type"))
            .map(|header| header.value.as_str())
            .collect();
        assert_eq!(content_types, vec!["application/json"]);
    }
}
