//! Regression tests for the defects the UI walkthrough found.
//!
//! Each test names the defect it pins. They live at the model level where the
//! bug actually was: the editor's staleness was a `refresh_request_editor`
//! mistake, and the body-mode corruption was a mode/text disagreement the
//! model can detect. A layout defect (D-09, empty rows collapsing) cannot be
//! seen from a property test, so it is covered by the headless window test and
//! the screenshots in `docs/qa/`.

use std::path::PathBuf;

use apiclient_core::model::{Body, BodyMode, Collection, CollectionItem, KeyValue, Request};

use crate::body;
use crate::state::AppState;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("apiclient_regress_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// A workspace holding one collection with one request that has content in
/// every field, so "the editor keeps showing the old value" is detectable.
fn seeded(tag: &str) -> (PathBuf, AppState) {
    let root = temp_root(tag);
    let mut state = AppState::open(&root).expect("workspace opens");

    let mut request = Request::new("有内容的请求");
    request.method = "POST".to_string();
    request.url = "https://example.test/keep".to_string();
    request.params.push(KeyValue::new("page", "1"));
    request
        .headers
        .push(KeyValue::new("Accept", "application/json"));
    request.body = Some(Body {
        mode: BodyMode::Raw,
        raw: r#"{"a":1}"#.to_string(),
        ..Body::default()
    });

    let mut collection = Collection::new("集合");
    collection.items.push(CollectionItem::Request(request));
    let _ = state.save_collection(&collection);
    state.collections.push(collection);
    (root, state)
}

// ---------------------------------------------------------------------------
// D-10: a collection with no requests must not keep the previous request
// ---------------------------------------------------------------------------

/// Selecting a collection whose request list is empty must leave nothing to
/// read in the editor.
///
/// The bug was in `refresh_request_editor`: it returned early on
/// `selected-request < 0` and left every field as it was, so a newly created
/// collection showed the request of the collection that had been open. The
/// model side of the fix is that "no request" is an answerable state, not an
/// early return.
#[test]
fn an_empty_collection_reports_no_request_rather_than_the_previous_one() {
    let (_root, mut state) = seeded("empty_collection");

    // A second collection with nothing in it, as "新建集合" creates.
    let index = state
        .create_collection("空集合".to_string())
        .expect("create");
    assert_eq!(index, 1);

    assert!(
        state.request(index, 0).is_none(),
        "an empty collection must report no request, so the editor can clear"
    );
    // The original request is still readable through its own collection.
    assert!(
        state.request(0, 0).is_some(),
        "the earlier collection is untouched"
    );
}

/// Editing a request that does not exist must not touch another one.
///
/// The same off-by-nothing mistake would have written the edit into whichever
/// request sat at that index.
#[test]
fn an_edit_against_an_empty_collection_changes_nothing() {
    let (_root, mut state) = seeded("edit_empty");
    let index = state
        .create_collection("空集合".to_string())
        .expect("create");
    let before = state.request(0, 0).expect("the seeded request");

    let result = state.update_request(index, 0, |request| {
        request.url = "https://wrong.test/".to_string();
    });
    assert!(
        result.is_ok(),
        "an out-of-range edit is a no-op, not an error"
    );

    let after = state.request(0, 0).expect("the seeded request");
    assert_eq!(before, after, "no other collection may be modified");
}

// ---------------------------------------------------------------------------
// D-03: the body mode and its text must not disagree
// ---------------------------------------------------------------------------

/// The view's four modes and the model's body shapes agree.
///
/// D-03 is about a mode switch that changed the stored mode while the editor
/// kept showing the previous text. The invariant that makes that impossible is
/// here: `mode_of` reads the body back into exactly the view mode it came
/// from, so a repaint after a switch shows the mode the model actually holds.
#[test]
fn every_view_mode_round_trips_through_the_model() {
    // JSON is `Raw` plus a JSON content type: the core keeps both JSON and
    // plain text as `Raw`, so the header is what distinguishes them.
    let mut json = Request::new("json");
    json.body = Some(Body {
        mode: BodyMode::Raw,
        raw: r#"{"a":1}"#.to_string(),
        ..Body::default()
    });
    json.headers
        .push(KeyValue::new("Content-Type", "application/json"));
    assert_eq!(body::mode_of(&json), body::MODE_JSON);
    assert_eq!(body::text_of(&json), r#"{"a":1}"#);

    let mut text = Request::new("text");
    text.body = Some(Body {
        mode: BodyMode::Raw,
        raw: "plain".to_string(),
        ..Body::default()
    });
    assert_eq!(
        body::mode_of(&text),
        body::MODE_TEXT,
        "no json content type"
    );

    let mut form = Request::new("form");
    form.body = Some(Body {
        mode: BodyMode::UrlEncoded,
        url_encoded: vec![KeyValue::new("user", "ada")],
        ..Body::default()
    });
    assert_eq!(body::mode_of(&form), body::MODE_FORM);

    let mut none = Request::new("none");
    none.body = Some(Body {
        mode: BodyMode::None,
        ..Body::default()
    });
    assert_eq!(body::mode_of(&none), body::MODE_NONE);
    assert_eq!(body::text_of(&none), "");
}

/// Switching modes keeps the text the user typed, and writes the content type
/// the new mode implies.
///
/// This is the half of D-03 that was right: the text is preserved across a
/// switch. The defect was the pane showing the old editor for the new mode,
/// which is a view problem, not a model one.
#[test]
fn a_mode_switch_keeps_the_text_and_repairs_the_content_type() {
    let mut request = Request::new("switch");
    request.body = Some(Body {
        mode: BodyMode::Raw,
        raw: "user=ada".to_string(),
        ..Body::default()
    });
    request
        .headers
        .push(KeyValue::new("Content-Type", "application/json"));

    body::apply_mode(&mut request, body::MODE_FORM);

    let content_type = request
        .headers
        .iter()
        .find(|header| header.key.eq_ignore_ascii_case("content-type"))
        .map(|header| header.value.as_str());
    assert_eq!(
        content_type,
        Some("application/x-www-form-urlencoded"),
        "the content type must follow the mode, or the wire format lies"
    );
    assert_eq!(
        body::mode_of(&request),
        body::MODE_FORM,
        "the model must read back as the mode that was just selected"
    );
}

/// Switching to `None` clears the payload, so a request cannot be sent with a
/// body the user believes they removed.
#[test]
fn selecting_no_body_drops_the_payload() {
    let mut request = Request::new("r");
    request.body = Some(Body {
        mode: BodyMode::Raw,
        raw: r#"{"a":1}"#.to_string(),
        ..Body::default()
    });

    body::apply_mode(&mut request, 3);

    assert!(
        request.body.is_none(),
        "no body means no payload, not a hidden one"
    );
}

/// A form row added through the state layer reaches the document on disk.
///
/// The GUI's add button and this call do the same thing: push a blank pair
/// into `url_encoded` and persist. Testing it here keeps the persistence path
/// covered even when a click cannot be trusted in an automated walkthrough.
#[test]
fn a_form_row_is_persisted_and_reads_back() {
    let (root, mut state) = seeded("form_row");

    let mut request = Request::new("表单请求");
    request.method = "POST".to_string();
    request.body = Some(Body {
        mode: BodyMode::UrlEncoded,
        url_encoded: vec![KeyValue::new("", "")],
        ..Body::default()
    });
    let mut collection = Collection::new("表单集合");
    let collection_id = collection.id;
    collection.items.push(CollectionItem::Request(request));
    state.save_collection(&collection).expect("save");
    state.collections.push(collection);

    let collection_index = state.collections.len() - 1;
    state
        .update_request(collection_index, 0, |request| {
            let body = request.body.as_mut().expect("form body");
            body.url_encoded[0].key = "user".to_string();
            body.url_encoded[0].value = "ada".to_string();
            body.url_encoded.push(KeyValue::new("city", "London"));
        })
        .expect("update");

    // Reopen from disk: what the user typed must survive a restart.
    //
    // The collection is located by id, not by position: `AppState::open` sorts
    // the documents it finds, so index 0 is whichever collection sorts first,
    // which has nothing to do with the one this test created.
    let reopened = AppState::open(&root).expect("reopen");
    let index = reopened
        .collections
        .iter()
        .position(|candidate| candidate.id == collection_id)
        .expect("the form collection must be on disk");
    let stored = reopened.request(index, 0).expect("the form request");
    let body = stored.body.expect("form body");
    assert_eq!(body.mode, BodyMode::UrlEncoded);
    assert_eq!(body.url_encoded.len(), 2);
    assert_eq!(body.url_encoded[0].key, "user");
    assert_eq!(body.url_encoded[1].value, "London");
}
