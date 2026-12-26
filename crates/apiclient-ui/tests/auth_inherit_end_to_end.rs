//! End-to-end proof that inherited credentials reach the wire.
//!
//! The unit tests prove `resolve_auth` picks the right scope. These tests prove
//! the pick survives the whole send path — request model → `SendJob` → prepared
//! request → mock server — because the bug that motivated the inheritance chain
//! was not a wrong rule, it was a pipeline that never asked.

use apiclient_core::http::CancellationToken;
use apiclient_core::model::{Auth, Collection, Folder, Request, SecretRef};
use apiclient_core::variable::ScopeStack;
use apiclient_ui::runner::{Engines, SendJob};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn request_at(base: &str, route: &str) -> Request {
    let mut request = Request::new("继承测试");
    request.method = "GET".to_string();
    request.url = format!("{base}{route}");
    request
}

/// Runs one request with the given tree on a blocking thread, as the GUI does.
///
/// `secrets` maps a reference to the plaintext the store would return, so a
/// test can tell which scope supplied the token instead of only that one
/// arrived.
async fn send_with<F>(
    request: Request,
    collection: Option<Collection>,
    folders: Vec<Folder>,
    secrets: F,
) -> u16
where
    F: Fn(&SecretRef) -> Option<String> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let engines = Engines::with_defaults().expect("engines");
        let job = SendJob {
            request,
            collection_script: None,
            collection,
            folders,
            scopes: ScopeStack::new(),
            cancel: CancellationToken::new(),
        };
        let (summary, _scopes) = apiclient_ui::runner::execute_with_state(&engines, job, &secrets);
        summary.http.expect("the mock server must answer").status
    })
    .await
    .expect("the send worker must not panic")
}

/// A resolver that answers one reference only.
async fn send(
    request: Request,
    collection: Option<Collection>,
    folders: Vec<Folder>,
    token: &'static str,
) -> u16 {
    send_with(
        request,
        collection,
        folders,
        move |_reference: &SecretRef| Some(token.to_string()),
    )
    .await
}

#[tokio::test]
async fn a_collection_level_bearer_reaches_an_inheriting_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/inherited"))
        .and(header("authorization", "Bearer coltok"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut collection = Collection::new("受保护集合");
    collection.auth = Some(Auth::Bearer {
        token: SecretRef::new("collection-token"),
    });

    let mut request = request_at(&server.uri(), "/inherited");
    request.auth = Some(Auth::Inherit);

    // The mock only answers 200 when the Authorization header matches, so a
    // resolved token is the difference between 200 and wiremock's 404.
    assert_eq!(
        send(request, Some(collection), Vec::new(), "coltok").await,
        200
    );
}

#[tokio::test]
async fn a_folder_between_the_collection_and_the_request_wins() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/folder"))
        .and(header("authorization", "Bearer foldertok"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut collection = Collection::new("c");
    collection.auth = Some(Auth::Bearer {
        token: SecretRef::new("collection-token"),
    });
    let mut folder = Folder::new("子文件夹");
    folder.auth = Some(Auth::Bearer {
        token: SecretRef::new("folder-token"),
    });

    let mut request = request_at(&server.uri(), "/folder");
    request.auth = Some(Auth::Inherit);

    // Resolve per reference so the two scopes cannot be confused: only the
    // folder's token satisfies the mock.
    let status = send_with(
        request,
        Some(collection),
        vec![folder],
        |reference: &SecretRef| match reference.as_str() {
            "folder-token" => Some("foldertok".to_string()),
            "collection-token" => Some("coltok".to_string()),
            _ => None,
        },
    )
    .await;

    assert_eq!(
        status, 200,
        "the nearest folder's token must be the one sent"
    );
}

#[tokio::test]
async fn an_explicit_none_stays_anonymous_inside_an_authenticated_collection() {
    let server = MockServer::start().await;
    // No `header` matcher: the mock answers either way, so the assertion is
    // made against what actually arrived.
    Mock::given(method("GET"))
        .and(path("/public"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut collection = Collection::new("c");
    collection.auth = Some(Auth::Bearer {
        token: SecretRef::new("collection-token"),
    });

    let mut request = request_at(&server.uri(), "/public");
    request.auth = Some(Auth::None);

    assert_eq!(
        send(request, Some(collection), Vec::new(), "coltok").await,
        200
    );

    let received = server.received_requests().await.unwrap_or_default();
    let header_names: Vec<String> = received[0]
        .headers
        .iter()
        .map(|(name, _)| name.as_str().to_ascii_lowercase())
        .collect();
    assert!(
        !header_names.iter().any(|name| name == "authorization"),
        "a public endpoint must not carry the collection's credentials: {header_names:?}"
    );
}

#[tokio::test]
async fn a_request_level_auth_wins_over_the_collection() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/own"))
        .and(header("authorization", "Bearer reqtok"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut collection = Collection::new("c");
    collection.auth = Some(Auth::Bearer {
        token: SecretRef::new("collection-token"),
    });

    let mut request = request_at(&server.uri(), "/own");
    request.auth = Some(Auth::Bearer {
        token: SecretRef::new("request-token"),
    });

    let status = send_with(
        request,
        Some(collection),
        Vec::new(),
        |reference: &SecretRef| match reference.as_str() {
            "request-token" => Some("reqtok".to_string()),
            "collection-token" => Some("coltok".to_string()),
            _ => None,
        },
    )
    .await;

    assert_eq!(status, 200);
}

#[tokio::test]
async fn a_job_without_a_collection_falls_back_to_the_requests_own_auth() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/bare"))
        .and(header("authorization", "Bearer own"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut request = request_at(&server.uri(), "/bare");
    request.auth = Some(Auth::Bearer {
        token: SecretRef::new("own"),
    });

    // No tree: a bare request has nothing above it to inherit from.
    let status = send(request, None, Vec::new(), "own").await;

    assert_eq!(status, 200);
}
