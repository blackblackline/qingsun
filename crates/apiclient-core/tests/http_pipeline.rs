//! End-to-end tests for the send-side pipeline.
//!
//! `wiremock` provides a real socket for the transport-level cases (ceiling,
//! cancellation, timeout, status handling); the gzip case uses a raw listener so
//! the exact wire bytes are known.
//!
//! NOTE: this environment cannot run `cargo`, so the suite is written but
//! **unverified** here.

use std::time::Duration;

use apiclient_core::http::{
    CancellationToken, HttpEngine, HttpError, PreparedRequest, ScriptRunner, prepare_request,
    prepare_request_with_scope, prepare_request_with_secrets,
};
use apiclient_core::model::{Auth, AuthLocation, Collection, Folder, KeyValue, Request, SecretRef};
use apiclient_core::variable::{Scope, ScopeStack};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ------------------------------------------------------------- test helpers

/// A bare GET request aimed at `url`.
fn request_to(url: impl Into<String>) -> Request {
    let mut request = Request::new("t6");
    request.url = url.into();
    request
}

/// Empty collection/folder script layers, for cases without inherited scripts.
fn no_scripts() -> (Vec<Option<&'static str>>, Vec<Option<&'static str>>) {
    (Vec::new(), Vec::new())
}

/// Resolves every credential reference to `s3cret`.
fn secret_s3cret(_reference: &SecretRef) -> Option<String> {
    Some("s3cret".to_string())
}

/// Resolves every credential reference to `abc123`.
fn secret_abc123(_reference: &SecretRef) -> Option<String> {
    Some("abc123".to_string())
}

/// Resolves every credential reference to `store-value`.
fn secret_store_value(_reference: &SecretRef) -> Option<String> {
    Some("store-value".to_string())
}

// ---------------------------------------------------------------- auth (1, 2)

#[test]
fn bearer_token_becomes_an_authorization_header() {
    let mut request = request_to("https://api.test/x");
    request.auth = Some(Auth::Bearer {
        token: SecretRef::new("token"),
    });

    let (collection, folder) = no_scripts();
    let prepared = prepare_request_with_secrets(
        &request,
        &collection,
        &folder,
        &ScopeStack::new(),
        None,
        &secret_s3cret,
    )
    .expect("prepare");

    assert_eq!(
        prepared.headers,
        vec![("Authorization".to_string(), "Bearer s3cret".to_string())]
    );
}

#[test]
fn api_key_can_be_injected_as_a_header_or_a_query_parameter() {
    let (collection, folder) = no_scripts();

    let mut header_request = request_to("https://api.test/x");
    header_request.auth = Some(Auth::ApiKey {
        key: "X-Api-Key".to_string(),
        value: SecretRef::new("key"),
        location: AuthLocation::Header,
    });
    let prepared = prepare_request_with_secrets(
        &header_request,
        &collection,
        &folder,
        &ScopeStack::new(),
        None,
        &secret_abc123,
    )
    .expect("prepare");
    assert_eq!(
        prepared.headers,
        vec![("X-Api-Key".to_string(), "abc123".to_string())]
    );

    let mut query_request = request_to("https://api.test/x");
    query_request.auth = Some(Auth::ApiKey {
        key: "api_key".to_string(),
        value: SecretRef::new("key"),
        location: AuthLocation::Query,
    });
    let prepared = prepare_request_with_secrets(
        &query_request,
        &collection,
        &folder,
        &ScopeStack::new(),
        None,
        &secret_abc123,
    )
    .expect("prepare");
    assert!(
        prepared.url.ends_with("?api_key=abc123"),
        "unexpected url: {}",
        prepared.url
    );
}

#[test]
fn a_script_set_authorization_header_is_not_overwritten() {
    let mut request = request_to("https://api.test/x");
    request.headers = vec![KeyValue::new("authorization", "Bearer from-script")];
    request.auth = Some(Auth::Bearer {
        token: SecretRef::new("token"),
    });

    let (collection, folder) = no_scripts();
    let prepared = prepare_request_with_secrets(
        &request,
        &collection,
        &folder,
        &ScopeStack::new(),
        None,
        &secret_store_value,
    )
    .expect("prepare");

    assert_eq!(prepared.headers.len(), 1);
    assert_eq!(prepared.headers[0].1, "Bearer from-script");
}

// ------------------------------------------------------- url / params (3, 4)

#[test]
fn params_override_the_inline_query_and_keep_the_rest() {
    let mut request = request_to("https://api.test/x?a=1&b=2");
    request.params = vec![KeyValue::new("b", "3"), KeyValue::new("c", "4")];

    let (collection, folder) = no_scripts();
    let prepared =
        prepare_request(&request, &collection, &folder, &ScopeStack::new(), None).expect("prepare");

    assert!(
        prepared.url.ends_with("?a=1&b=3&c=4"),
        "unexpected url: {}",
        prepared.url
    );
}

#[test]
fn interpolation_resolves_a_scope_variable_in_the_url() {
    let mut scopes = ScopeStack::new();
    scopes.set(Scope::Environment, "base", "https://api.test");
    let request = request_to("{{base}}/x");

    let (collection, folder) = no_scripts();
    let prepared = prepare_request(&request, &collection, &folder, &scopes, None).expect("prepare");

    assert_eq!(prepared.url, "https://api.test/x");
}

// ------------------------------------------- the ordering invariant (5, key)

#[test]
fn a_variable_written_by_a_pre_request_script_is_interpolated_in_the_same_run() {
    let mut request = request_to("https://api.test/items?token={{token}}");
    request.pre_request_script = Some("pm.environment.set('token', 'fresh')".to_string());

    let runner = ScriptRunner {
        run_pre_request: Box::new(|state| {
            state.set_variable(Scope::Environment, "token", "fresh");
            Ok(())
        }),
    };

    let (collection, folder) = no_scripts();
    let prepared = prepare_request(
        &request,
        &collection,
        &folder,
        &ScopeStack::new(),
        Some(&runner),
    )
    .expect("prepare");

    assert!(
        prepared.url.ends_with("?token=fresh"),
        "the script-set value was not interpolated: {}",
        prepared.url
    );
    assert!(!prepared.url.contains("{{"));
}

#[test]
fn the_whole_script_chain_runs_before_a_single_interpolation_pass() {
    let mut request = request_to("https://api.test/{{b}}");
    request.pre_request_script = Some("request".to_string());

    let runner = ScriptRunner {
        run_pre_request: Box::new(|state| {
            // Each script sees what the previous one wrote.
            let seen = state.scopes.get("a").unwrap_or("missing").to_string();
            state.set_variable(Scope::Local, "b", format!("{seen}-done"));
            Ok(())
        }),
    };

    let mut scopes = ScopeStack::new();
    scopes.set(Scope::Local, "a", "first");

    // Three layers run: collection, folder, request.
    let collection = vec![Some("collection"), None];
    let folder = vec![Some("folder")];
    let prepared =
        prepare_request(&request, &collection, &folder, &scopes, Some(&runner)).expect("prepare");

    assert_eq!(prepared.url, "https://api.test/first-done");
}

// ----------------------------------------------------------- transport (6-10)

#[tokio::test]
async fn a_body_past_the_ceiling_is_truncated() {
    let server = MockServer::start().await;
    let payload = vec![b'x'; 10 * 1024 * 1024];
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(payload))
        .mount(&server)
        .await;

    let engine = HttpEngine::new(8 * 1024 * 1024).expect("engine");
    let request = PreparedRequest {
        method: "GET".to_string(),
        url: format!("{}/big", server.uri()),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_secs(30),
    };

    let response = engine
        .send(request, CancellationToken::new())
        .await
        .expect("send");

    assert!(response.truncated, "the ceiling was not reported");
    assert!(
        response.body.len() <= 8 * 1024 * 1024,
        "body was not cut: {} bytes",
        response.body.len()
    );
    assert_eq!(response.size_bytes as usize, response.body.len());
}

#[tokio::test]
async fn a_cancelled_send_reports_cancelled() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;

    let engine = HttpEngine::new(1024).expect("engine");
    let token = CancellationToken::new();
    token.cancel();

    let request = PreparedRequest {
        method: "GET".to_string(),
        url: format!("{}/slow", server.uri()),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_secs(60),
    };

    assert_eq!(engine.send(request, token).await, Err(HttpError::Cancelled));
}

#[tokio::test]
async fn a_send_past_the_deadline_reports_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;

    let engine = HttpEngine::new(1024).expect("engine");
    let request = PreparedRequest {
        method: "GET".to_string(),
        url: format!("{}/slow", server.uri()),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_millis(50),
    };

    assert_eq!(
        engine.send(request, CancellationToken::new()).await,
        Err(HttpError::Timeout)
    );
}

#[tokio::test]
async fn a_gzipped_body_is_decoded_into_text() {
    // A raw listener is used instead of a mock so the exact wire bytes are ours:
    // `reqwest` must undo the `Content-Encoding: gzip` we advertise.
    let plain = "hello from inside the gzip stream";
    let compressed = gzip_stored(plain.as_bytes());
    let address = serve_once(raw_gzip_response(&compressed));

    let engine = HttpEngine::new(1024 * 1024).expect("engine");
    let request = PreparedRequest {
        method: "GET".to_string(),
        url: format!("http://{address}/gzip"),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_secs(10),
    };

    let response = engine
        .send(request, CancellationToken::new())
        .await
        .expect("send");

    assert_eq!(response.body_text, plain);
    assert_eq!(response.status_text, "OK");
}

#[tokio::test]
async fn a_non_two_hundred_status_is_a_normal_response() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404).set_body_string("nope"))
        .mount(&server)
        .await;

    let engine = HttpEngine::new(1024 * 1024).expect("engine");
    let request = PreparedRequest {
        method: "GET".to_string(),
        url: format!("{}/missing", server.uri()),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_secs(10),
    };

    let response = engine
        .send(request, CancellationToken::new())
        .await
        .expect("send");

    assert_eq!(response.status, 404);
    assert_eq!(response.status_text, "Not Found");
    assert_eq!(response.body_text, "nope");
    assert!(!response.truncated);
}

#[tokio::test]
async fn prepared_headers_and_params_reach_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/echo"))
        .and(header("X-Trace", "abc"))
        .and(query_param("q", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let engine = HttpEngine::new(1024 * 1024).expect("engine");
    let request = PreparedRequest {
        method: "post".to_string(),
        url: format!("{}/echo?q=1", server.uri()),
        headers: vec![("X-Trace".to_string(), "abc".to_string())],
        body: Some(b"payload".to_vec()),
        timeout: Duration::from_secs(10),
    };

    let response = engine
        .send(request, CancellationToken::new())
        .await
        .expect("send");

    assert_eq!(response.status, 200);
    assert_eq!(response.body_text, "ok");
}

// --------------------------------------------------------- gzip scaffolding

/// Serves exactly one response on a loopback socket and returns its address.
///
/// A raw listener keeps this test independent of the mock server's compression
/// behaviour: the bytes `reqwest` sees are exactly the ones handed in here.
fn serve_once(response: Vec<u8>) -> std::net::SocketAddr {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");

    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        // Drain the request head; its content does not matter for this test.
        let mut scratch = [0u8; 1024];
        let _ = stream.read(&mut scratch);
        let _ = stream.write_all(&response);
        let _ = stream.flush();
    });

    address
}

/// A complete HTTP/1.1 response whose body is gzip-framed.
fn raw_gzip_response(body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Encoding: gzip\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let mut response = head.into_bytes();
    response.extend_from_slice(body);
    response
}

/// Wraps `input` in a gzip stream built from stored (uncompressed) deflate blocks.
///
/// This is the smallest correct encoder: no compression, hence no dependency on
/// a deflate crate, while remaining a spec-compliant gzip member that any decoder
/// must accept.
fn gzip_stored(input: &[u8]) -> Vec<u8> {
    const MAX_BLOCK: usize = 0xFFFF;

    let mut out = vec![
        0x1F, 0x8B, // magic
        0x08, // deflate
        0x00, // no flags
        0x00, 0x00, 0x00, 0x00, // mtime
        0x00, // no extra flags
        0xFF, // unknown OS
    ];

    if input.is_empty() {
        // One empty final stored block.
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    }

    let mut rest = input;
    while !rest.is_empty() {
        let take = rest.len().min(MAX_BLOCK);
        let (block, remainder) = rest.split_at(take);
        rest = remainder;
        // Bit 0 of the block header is BFINAL: set only on the last block.
        out.push(u8::from(rest.is_empty()));
        let length = block.len() as u16;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(block);
    }

    out.extend_from_slice(&crc32(input).to_le_bytes());
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());
    out
}

/// CRC-32 (IEEE) as required by the gzip trailer.
fn crc32(input: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in input {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// -------------------------------------------- auth inheritance (M1.1)

/// A collection-level Bearer reaches the wire through a request that inherits.
///
/// This is the case Postman writes by default — the collection holds the
/// token, every request says `inherit` (or omits `auth` entirely). Reading
/// `request.auth` alone would send none of it.
#[test]
fn a_collection_level_bearer_reaches_an_inheriting_request() {
    let mut collection = Collection::new("c");
    collection.auth = Some(Auth::Bearer {
        token: SecretRef::new("col-token"),
    });

    let mut request = request_to("https://api.test/x");
    request.auth = Some(Auth::Inherit);

    let prepared = prepare_request_with_scope(
        &request,
        &collection,
        &[],
        &ScopeStack::new(),
        None,
        &secret_s3cret,
    )
    .expect("prepare");

    let authorization = prepared
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.clone());
    assert_eq!(authorization.as_deref(), Some("Bearer s3cret"));
}

/// A folder between the collection and the request overrides the collection.
#[test]
fn the_nearest_folder_auth_wins_over_the_collection() {
    let mut collection = Collection::new("c");
    collection.auth = Some(Auth::Bearer {
        token: SecretRef::new("col-token"),
    });
    let mut folder = Folder::new("f");
    folder.auth = Some(Auth::Bearer {
        token: SecretRef::new("folder-token"),
    });

    let mut request = request_to("https://api.test/x");
    request.auth = Some(Auth::Inherit);

    // `secret_abc123` is a different resolver, so the header value proves which
    // scope supplied the token rather than just that one arrived.
    let prepared = prepare_request_with_scope(
        &request,
        &collection,
        &[&folder],
        &ScopeStack::new(),
        None,
        &secret_abc123,
    )
    .expect("prepare");

    let authorization = prepared
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.clone());
    assert_eq!(authorization.as_deref(), Some("Bearer abc123"));
}

/// An explicit `Auth::None` opts out even when the collection authenticates.
#[test]
fn an_explicit_none_sends_no_credentials_inside_an_authenticated_collection() {
    let mut collection = Collection::new("c");
    collection.auth = Some(Auth::Bearer {
        token: SecretRef::new("col-token"),
    });

    let mut request = request_to("https://api.test/public");
    request.auth = Some(Auth::None);

    let prepared = prepare_request_with_scope(
        &request,
        &collection,
        &[],
        &ScopeStack::new(),
        None,
        &secret_s3cret,
    )
    .expect("prepare");

    assert!(
        prepared
            .headers
            .iter()
            .all(|(key, _)| !key.eq_ignore_ascii_case("authorization")),
        "a public endpoint inside an authenticated collection must stay public"
    );
}
