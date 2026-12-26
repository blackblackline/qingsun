//! Task 2 conformance tests.
//!
//! These are written before the implementation (TDD red phase). They pin the
//! public model surface, the serde wire format used by workspace files, and the
//! behaviour of the schema-upgrade framework.

use apiclient_core::model::{
    Assertion, AssertionOperator, AssertionTarget, Auth, AuthLocation, Body, BodyMode,
    CURRENT_SCHEMA_VERSION, Collection, CollectionItem, Environment, Folder, KeyValue,
    MultipartPart, Request, Response, SchemaError, ScriptPhase, SecretRef, TestResult, TestSource,
    TypedValue, migrate, migrate_to_current, read_schema_version,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

fn key_value(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: value.to_string(),
        enabled: true,
        secret: false,
    }
}

fn sample_request() -> Request {
    Request {
        id: Uuid::new_v4(),
        name: "Create user".to_string(),
        method: "POST".to_string(),
        url: "{{base_url}}/users".to_string(),
        params: vec![key_value("verbose", "1")],
        headers: vec![key_value("Accept", "application/json")],
        body: Some(Body {
            mode: BodyMode::Raw,
            raw: "{\"name\":\"Ada\"}".to_string(),
            form: Vec::new(),
            url_encoded: Vec::new(),
            multipart: Vec::new(),
            file_path: None,
        }),
        auth: None,
        pre_request_script: None,
        post_response_script: None,
        assertions: vec![Assertion {
            id: Uuid::new_v4(),
            target: AssertionTarget::Status,
            path: None,
            operator: AssertionOperator::Eq,
            expected: TypedValue::Value(json!(201)),
            enabled: true,
        }],
        examples: Vec::new(),
        import_review: None,
    }
}

/// Requirement 1: a collection whose scripts live at collection, folder and
/// request level survives a JSON round trip unchanged.
#[test]
fn collection_round_trip_preserves_three_script_levels() {
    let collection = Collection {
        id: Uuid::new_v4(),
        name: "Demo".to_string(),
        variables: vec![key_value("base_url", "https://api.example.com")],
        pre_request_script: Some("// collection pre".to_string()),
        post_response_script: Some("// collection post".to_string()),
        auth: None,
        items: vec![CollectionItem::Folder(Folder {
            id: Uuid::new_v4(),
            name: "Users".to_string(),
            pre_request_script: Some("// folder pre".to_string()),
            post_response_script: Some("// folder post".to_string()),
            auth: None,
            items: vec![CollectionItem::Request(Request {
                pre_request_script: Some("// request pre".to_string()),
                post_response_script: Some("// request post".to_string()),
                ..sample_request()
            })],
        })],
    };

    let encoded = serde_json::to_string(&collection).expect("collection serializes");
    for needle in [
        "// collection pre",
        "// collection post",
        "// folder pre",
        "// folder post",
        "// request pre",
        "// request post",
        "\"preRequestScript\"",
        "\"postResponseScript\"",
    ] {
        assert!(
            encoded.contains(needle),
            "serialized collection is missing {needle}: {encoded}"
        );
    }

    let value: Value = serde_json::from_str(&encoded).expect("encoded collection is valid JSON");
    assert_eq!(value["items"][0]["type"], json!("folder"));
    assert_eq!(value["items"][0]["items"][0]["type"], json!("request"));

    let decoded: Collection = serde_json::from_str(&encoded).expect("collection deserializes");
    assert_eq!(collection, decoded);
}

/// Requirement 2: `Auth::ApiKey` keeps its header/query key, its secret
/// reference and its location across a round trip.
#[test]
fn api_key_auth_round_trip_keeps_secret_ref_and_query_location() {
    let request = Request {
        auth: Some(Auth::ApiKey {
            key: "api_key".to_string(),
            value: SecretRef::new("credential:demo/api-key"),
            location: AuthLocation::Query,
        }),
        ..sample_request()
    };

    let encoded = serde_json::to_string(&request).expect("request serializes");
    assert!(
        encoded.contains("\"apiKey\""),
        "auth tag missing: {encoded}"
    );
    assert!(
        encoded.contains("\"location\":\"query\""),
        "auth location missing: {encoded}"
    );

    let decoded: Request = serde_json::from_str(&encoded).expect("request deserializes");
    assert_eq!(request, decoded);
    match &decoded.auth {
        Some(Auth::ApiKey {
            key,
            value,
            location,
        }) => {
            assert_eq!(key, "api_key");
            assert_eq!(value.as_str(), "credential:demo/api-key");
            assert_eq!(*location, AuthLocation::Query);
        }
        other => panic!("expected API-key auth, got {other:?}"),
    }

    // A header location must stay distinguishable from the query location.
    let header_request = Request {
        auth: Some(Auth::ApiKey {
            key: "X-Api-Key".to_string(),
            value: SecretRef::new("credential:demo/header-key"),
            location: AuthLocation::Header,
        }),
        ..sample_request()
    };
    let header_json = serde_json::to_string(&header_request).expect("request serializes");
    assert!(
        header_json.contains("\"location\":\"header\""),
        "auth location missing: {header_json}"
    );
    let header_back: Request = serde_json::from_str(&header_json).expect("request deserializes");
    assert_eq!(header_request, header_back);
}

/// Requirement 3: an URL-encoded body is stored in the dedicated `url_encoded`
/// field and never leaks into `form` or `raw`.
#[test]
fn url_encoded_body_uses_dedicated_field() {
    let body = Body {
        mode: BodyMode::UrlEncoded,
        raw: "raw payload is not used in url-encoded mode".to_string(),
        form: Vec::new(),
        url_encoded: vec![
            key_value("grant_type", "client_credentials"),
            key_value("scope", "read:users"),
        ],
        multipart: Vec::new(),
        file_path: None,
    };
    let request = Request {
        body: Some(body.clone()),
        ..sample_request()
    };

    let encoded = serde_json::to_string(&request).expect("request serializes");
    assert!(
        encoded.contains("\"mode\":\"urlEncoded\""),
        "body mode missing: {encoded}"
    );
    assert!(
        encoded.contains("\"urlEncoded\":["),
        "url_encoded field missing: {encoded}"
    );

    let decoded: Request = serde_json::from_str(&encoded).expect("request deserializes");
    let decoded_body = decoded.body.expect("body survives the round trip");
    assert_eq!(decoded_body, body);
    assert_eq!(decoded_body.mode, BodyMode::UrlEncoded);
    assert!(
        decoded_body.form.is_empty(),
        "url-encoded bodies must not populate `form`"
    );
    assert_eq!(decoded_body.url_encoded.len(), 2);
}

/// Requirement 4: a document written by a newer build is refused and nothing is
/// dropped on the way to that refusal.
#[test]
fn migrate_rejects_future_versions_without_dropping_fields() {
    let future_version = CURRENT_SCHEMA_VERSION + 6;
    let document = json!({
        "schemaVersion": future_version,
        "name": "written by a newer build",
        "futureOnlyField": { "nested": [1, 2, 3], "flag": true },
    });

    assert_eq!(read_schema_version(&document), Ok(future_version));

    let error = migrate_to_current(document.clone()).expect_err("future versions must be refused");
    assert_eq!(
        error,
        SchemaError::NewerThanSupported {
            found: future_version,
            supported: CURRENT_SCHEMA_VERSION,
        }
    );
    assert!(
        error.to_string().contains("newer"),
        "error should explain the version gap: {error}"
    );

    // The caller is expected to keep the file read-only, so every field must
    // still be there for it to write back later.
    assert_eq!(document["futureOnlyField"]["nested"], json!([1, 2, 3]));
    assert_eq!(document["name"], json!("written by a newer build"));

    // A refused document is never rewritten.
    assert!(migrate(document.clone(), future_version, future_version).is_err());

    // Same-version migration is an identity that preserves unknown fields.
    let current = json!({
        "schemaVersion": CURRENT_SCHEMA_VERSION,
        "name": "written by this build",
        "futureOnlyField": { "nested": [1, 2, 3], "flag": true },
    });
    let identity = migrate(
        current.clone(),
        CURRENT_SCHEMA_VERSION,
        CURRENT_SCHEMA_VERSION,
    )
    .expect("identity migration");
    assert_eq!(identity, current);
    assert_eq!(identity["futureOnlyField"]["flag"], json!(true));
}

/// Requirement 5: `TestResult.phase` distinguishes the two script phases in
/// memory and on the wire.
#[test]
fn test_result_phase_distinguishes_pre_and_post() {
    let pre = TestResult {
        name: "token is defined".to_string(),
        phase: ScriptPhase::PreRequest,
        passed: true,
        error: None,
        actual: Some(TypedValue::Undefined),
        expected: Some(TypedValue::Value(json!("string"))),
        source: TestSource::Script,
    };
    let post = TestResult {
        phase: ScriptPhase::PostResponse,
        source: TestSource::Declarative,
        ..pre.clone()
    };
    assert_ne!(pre.phase, post.phase);

    let pre_json = serde_json::to_value(&pre).expect("pre-request result serializes");
    let post_json = serde_json::to_value(&post).expect("post-response result serializes");
    assert_eq!(pre_json["phase"], json!("preRequest"));
    assert_eq!(post_json["phase"], json!("postResponse"));
    assert_eq!(pre_json["source"], json!("script"));
    assert_eq!(post_json["source"], json!("declarative"));

    let pre_back: TestResult =
        serde_json::from_value(pre_json.clone()).expect("pre-request deserializes");
    let post_back: TestResult =
        serde_json::from_value(post_json).expect("post-response deserializes");
    assert_eq!(pre_back.phase, ScriptPhase::PreRequest);
    assert_eq!(post_back.phase, ScriptPhase::PostResponse);
    assert_ne!(pre_back.phase, post_back.phase);
    assert_eq!(pre, pre_back);
    assert_eq!(post, post_back);

    // `undefined` stays typed instead of collapsing into a plain JSON null.
    assert_eq!(pre_back.actual, Some(TypedValue::Undefined));
    assert_eq!(pre_json["actual"], json!({ "t": "undefined" }));
}

/// Requirement 6: every `TypedValue` variant has the §5.5 envelope encoding and
/// round trips exactly.
#[test]
fn typed_value_round_trips_every_variant() {
    let iso = "2026-12-01T17:00:00Z";
    let cases: Vec<(TypedValue, Value)> = vec![
        (
            TypedValue::Value(json!({ "id": 7, "tags": [true, null] })),
            json!({ "t": "value", "v": { "id": 7, "tags": [true, null] } }),
        ),
        (
            TypedValue::Value(Value::Null),
            json!({ "t": "value", "v": null }),
        ),
        (TypedValue::Undefined, json!({ "t": "undefined" })),
        (TypedValue::NaN, json!({ "t": "nan" })),
        (
            TypedValue::Date(iso.to_string()),
            json!({ "t": "date", "v": iso }),
        ),
        (
            TypedValue::RegExp("/^user-\\d+$/gi".to_string()),
            json!({ "t": "regexp", "v": "/^user-\\d+$/gi" }),
        ),
        (
            TypedValue::Map(vec![
                (
                    TypedValue::Value(json!("content-type")),
                    TypedValue::Value(json!("application/json")),
                ),
                (TypedValue::Undefined, TypedValue::NaN),
            ]),
            json!({ "t": "map", "v": [
                { "k": { "t": "value", "v": "content-type" }, "v": { "t": "value", "v": "application/json" } },
                { "k": { "t": "undefined" }, "v": { "t": "nan" } },
            ] }),
        ),
        (
            TypedValue::Set(vec![
                TypedValue::Value(json!(1)),
                TypedValue::Date(iso.to_string()),
                TypedValue::Circular,
            ]),
            json!({ "t": "set", "v": [
                { "t": "value", "v": 1 },
                { "t": "date", "v": iso },
                { "t": "circular" },
            ] }),
        ),
        (TypedValue::Circular, json!({ "t": "circular" })),
    ];

    // Eight variants; `Value` appears twice to cover both an object and `null`.
    assert_eq!(cases.len(), 9);
    for (value, expected) in cases {
        let encoded = serde_json::to_value(&value).expect("typed value serializes");
        assert_eq!(encoded, expected, "wire encoding mismatch for {value:?}");
        let decoded: TypedValue =
            serde_json::from_value(encoded).expect("typed value deserializes");
        assert_eq!(decoded, value, "round trip mismatch for {value:?}");
    }
}

/// An unknown envelope tag is an error, not a silent coercion into a plain value.
#[test]
fn typed_value_rejects_unknown_tags() {
    let error = serde_json::from_str::<TypedValue>(r#"{"t":"bigint","v":1}"#)
        .expect_err("unknown tags must be rejected");
    assert!(
        error.to_string().contains("bigint"),
        "the error should name the offending tag: {error}"
    );
}

/// Environments keep the initial/current/secret trio and the environment colour.
#[test]
fn environment_round_trip_keeps_secret_rows() {
    let environment = Environment {
        id: Uuid::new_v4(),
        name: "Staging".to_string(),
        color: "#22C55E".to_string(),
        initial: vec![key_value("base_url", "https://staging.example.com")],
        current: vec![key_value("base_url", "https://staging.example.com")],
        secret: vec![KeyValue {
            key: "token".to_string(),
            value: String::new(),
            enabled: true,
            secret: true,
        }],
    };

    let encoded = serde_json::to_string(&environment).expect("environment serializes");
    assert!(
        encoded.contains("\"secret\":true"),
        "the secret flag must be persisted: {encoded}"
    );
    let decoded: Environment = serde_json::from_str(&encoded).expect("environment deserializes");
    assert_eq!(environment, decoded);
    assert!(decoded.secret[0].secret);
}

/// Multipart parts carry either a text value or a file path, plus an optional mime.
#[test]
fn multipart_part_round_trip_keeps_file_path() {
    let part = MultipartPart {
        name: "avatar".to_string(),
        value: None,
        file_path: Some(PathBuf::from("fixtures/avatar.png")),
        mime: Some("image/png".to_string()),
    };
    let request = Request {
        body: Some(Body {
            mode: BodyMode::FormData,
            raw: String::new(),
            form: Vec::new(),
            url_encoded: Vec::new(),
            multipart: vec![
                MultipartPart {
                    name: "title".to_string(),
                    value: Some("Ada".to_string()),
                    file_path: None,
                    mime: None,
                },
                part.clone(),
            ],
            file_path: None,
        }),
        ..sample_request()
    };

    let encoded = serde_json::to_string(&request).expect("request serializes");
    assert!(
        encoded.contains("\"formData\""),
        "form-data mode missing: {encoded}"
    );
    let decoded: Request = serde_json::from_str(&encoded).expect("request deserializes");
    let decoded_body = decoded.body.expect("body survives the round trip");
    assert_eq!(decoded_body.multipart.len(), 2);
    assert_eq!(decoded_body.multipart[1], part);
    assert_eq!(
        decoded_body.multipart[1].file_path,
        Some(PathBuf::from("fixtures/avatar.png"))
    );
}

/// `Response` is runtime-only but must still survive serialization intact.
#[test]
fn response_round_trip_keeps_body_and_counters() {
    let response = Response {
        status: 429,
        status_text: "Too Many Requests".to_string(),
        headers: vec![key_value("Retry-After", "30")],
        body: b"{\"error\":\"slow down\"}".to_vec(),
        body_text: "{\"error\":\"slow down\"}".to_string(),
        cookies: vec![key_value("session", "abc123")],
        truncated: true,
        elapsed_ms: 128,
        size_bytes: 20,
    };

    let encoded = serde_json::to_string(&response).expect("response serializes");
    assert!(
        encoded.contains("\"statusText\""),
        "statusText missing: {encoded}"
    );
    assert!(
        encoded.contains("\"elapsedMs\""),
        "elapsedMs missing: {encoded}"
    );
    let decoded: Response = serde_json::from_str(&encoded).expect("response deserializes");
    assert_eq!(response, decoded);
    assert!(decoded.truncated);
}

/// Malformed and downgrade-shaped migration requests are rejected explicitly.
#[test]
fn migrate_reports_malformed_documents() {
    assert!(matches!(
        read_schema_version(&json!({ "name": "no version" })),
        Err(SchemaError::Malformed(_))
    ));
    assert!(matches!(
        read_schema_version(&json!([1, 2, 3])),
        Err(SchemaError::Malformed(_))
    ));

    let document = json!({ "schemaVersion": CURRENT_SCHEMA_VERSION });
    assert!(matches!(
        migrate(document, CURRENT_SCHEMA_VERSION, 0),
        Err(SchemaError::Malformed(_))
    ));
}

/// A hand-written row that omits `enabled`/`secret` must stay usable.
///
/// The dangerous failure mode is the opposite default: `enabled: false` would
/// silently drop a header or param the user wrote by hand, and the request
/// would go out wrong with no diagnostic.
#[test]
fn key_value_defaults_keep_a_hand_written_row_enabled_and_plain() {
    let decoded: KeyValue = serde_json::from_str(r#"{"key":"Accept","value":"application/json"}"#)
        .expect("a row without enabled/secret still deserializes");

    assert!(
        decoded.enabled,
        "a row missing `enabled` must default to true"
    );
    assert!(
        !decoded.secret,
        "a row missing `secret` must default to false"
    );
    assert_eq!(
        decoded,
        KeyValue {
            key: "Accept".to_string(),
            value: "application/json".to_string(),
            enabled: true,
            secret: false,
        }
    );
}

/// An explicit `enabled: false` must survive, so the editor can persist a
/// deliberately disabled row.
#[test]
fn key_value_keeps_an_explicitly_disabled_row_disabled() {
    let decoded: KeyValue =
        serde_json::from_str(r#"{"key":"X-Debug","value":"1","enabled":false,"secret":true}"#)
            .expect("an explicit row deserializes");

    assert!(!decoded.enabled, "explicit `enabled: false` must be kept");
    assert!(decoded.secret, "explicit `secret: true` must be kept");
}
