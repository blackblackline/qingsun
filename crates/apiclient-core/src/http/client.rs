//! The HTTP engine: a thin, cancellable, size-capped wrapper over `reqwest`.
//!
//! Two behaviours are deliberate:
//!
//! * A non-2xx status is a perfectly normal [`Response`]. Status interpretation
//!   belongs to the assertion layer, never to the transport.
//! * The body is read **chunk by chunk** and cut at the response ceiling, so a
//!   hostile 10 MB (or 10 GB) payload never lands in memory whole.

use std::time::{Duration, Instant};

use crate::http::cancel::CancellationToken;
use crate::model::{KeyValue, Response};

/// Body ceiling used by callers who want the project default.
pub const DEFAULT_RESPONSE_LIMIT: usize = 8 * 1024 * 1024;

/// How often the sender re-checks the cancellation flag while a request runs.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Fallback deadline when a [`PreparedRequest`] carries a zero timeout.
const FALLBACK_TIMEOUT: Duration = Duration::from_secs(30);

/// A fully resolved outgoing request, ready for [`HttpEngine::send`].
#[derive(Clone, Debug)]
pub struct PreparedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

impl Default for PreparedRequest {
    fn default() -> Self {
        Self {
            method: "GET".to_string(),
            url: String::new(),
            headers: Vec::new(),
            body: None,
            timeout: FALLBACK_TIMEOUT,
        }
    }
}

/// Everything that can stop an exchange from producing a [`Response`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpError {
    /// The connection could not be established, or a script aborted the request.
    Connect(String),
    /// The response started but the body could not be read.
    Read(String),
    /// The deadline expired.
    Timeout,
    /// The caller cancelled the exchange.
    Cancelled,
    /// TLS negotiation failed.
    Tls(String),
    /// The URL, or the request line built from it, is unusable.
    InvalidUrl(String),
    /// Reserved for callers that refuse an oversized payload instead of
    /// truncating it; [`HttpEngine`] itself truncates.
    TooLarge,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Connect(detail) => write!(formatter, "connection failed: {detail}"),
            HttpError::Read(detail) => write!(formatter, "could not read the response: {detail}"),
            HttpError::Timeout => formatter.write_str("the request timed out"),
            HttpError::Cancelled => formatter.write_str("the request was cancelled"),
            HttpError::Tls(detail) => write!(formatter, "TLS failure: {detail}"),
            HttpError::InvalidUrl(detail) => write!(formatter, "invalid URL: {detail}"),
            HttpError::TooLarge => formatter.write_str("the response exceeded the size limit"),
        }
    }
}

impl std::error::Error for HttpError {}

/// The transport: one reusable `reqwest::Client` plus one response ceiling.
#[derive(Clone, Debug)]
pub struct HttpEngine {
    client: reqwest::Client,
    response_limit: usize,
}

impl HttpEngine {
    /// Builds an engine whose bodies are cut at `response_limit` bytes.
    ///
    /// A limit of `0` means unbounded, which is only sensible for trusted peers;
    /// [`DEFAULT_RESPONSE_LIMIT`] is the intended default.
    pub fn new(response_limit: usize) -> Result<Self, HttpError> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("Qingsun/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| HttpError::Connect(error.to_string()))?;

        Ok(Self {
            client,
            response_limit,
        })
    }

    /// Builds an engine with [`DEFAULT_RESPONSE_LIMIT`].
    /// Builds an engine from application settings.
    ///
    /// The settings are read once at startup and never re-read, which is why a
    /// change to any of them says "restart to apply": a `reqwest::Client` is
    /// built around a connection pool, and rebuilding it per request would throw
    /// the pool away.
    ///
    /// An invalid proxy is an error rather than a silent fallback to a direct
    /// connection: a user who typed a proxy expects traffic to go through it,
    /// and sending it direct instead would be a privacy surprise.
    pub fn with_settings(settings: &crate::model::Settings) -> Result<Self, HttpError> {
        let mut builder =
            reqwest::Client::builder().user_agent(concat!("Qingsun/", env!("CARGO_PKG_VERSION")));

        builder = if settings.follow_redirects {
            builder.redirect(reqwest::redirect::Policy::limited(10))
        } else {
            // Not `none()`: a disabled redirect surface should still show the
            // 3xx response, which `none()` does, so this is exactly right.
            builder.redirect(reqwest::redirect::Policy::none())
        };

        if !settings.verify_tls {
            builder = builder.danger_accept_invalid_certs(true);
        }

        if !settings.proxy.trim().is_empty() {
            let proxy = reqwest::Proxy::all(settings.proxy.trim())
                .map_err(|error| HttpError::Connect(format!("代理地址无效: {error}")))?;
            builder = builder.proxy(proxy);
        }

        let client = builder
            .build()
            .map_err(|error| HttpError::Connect(error.to_string()))?;
        Ok(Self {
            client,
            response_limit: DEFAULT_RESPONSE_LIMIT,
        })
    }

    /// Builds an engine that uses the documented defaults.
    pub fn with_defaults() -> Result<Self, HttpError> {
        Self::new(DEFAULT_RESPONSE_LIMIT)
    }

    /// The configured response ceiling in bytes (`0` means unbounded).
    pub fn response_limit(&self) -> usize {
        self.response_limit
    }

    /// Sends a prepared request.
    ///
    /// Cancellation, the deadline and the exchange race each other: the first to
    /// settle wins and the losers are dropped, so a cancelled or timed-out send
    /// never keeps a connection open.
    pub async fn send(
        &self,
        request: PreparedRequest,
        cancel: CancellationToken,
    ) -> Result<Response, HttpError> {
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        if request.url.trim().is_empty() {
            return Err(HttpError::InvalidUrl("empty URL".to_string()));
        }

        let timeout = if request.timeout.is_zero() {
            FALLBACK_TIMEOUT
        } else {
            request.timeout
        };
        let started = Instant::now();
        let exchange = self.exchange(request, started);

        tokio::select! {
            biased;
            () = poll_cancellation(cancel) => Err(HttpError::Cancelled),
            () = tokio::time::sleep(timeout) => Err(HttpError::Timeout),
            outcome = exchange => outcome,
        }
    }

    /// Performs the exchange, including the capped body read.
    async fn exchange(
        &self,
        request: PreparedRequest,
        started: Instant,
    ) -> Result<Response, HttpError> {
        let method_bytes = request.method.trim().to_ascii_uppercase().into_bytes();
        let method = reqwest::Method::from_bytes(&method_bytes)
            .map_err(|error| HttpError::InvalidUrl(format!("bad method: {error}")))?;
        let url = url::Url::parse(request.url.trim())
            .map_err(|error| HttpError::InvalidUrl(format!("{error}: {}", request.url)))?;

        let mut builder = self.client.request(method, url);
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }

        let mut response = builder.send().await.map_err(classify)?;

        let status = response.status().as_u16();
        let reason = status_text(status).to_string();
        let headers: Vec<KeyValue> = response
            .headers()
            .iter()
            .map(|(name, value)| KeyValue::new(name.as_str(), value.to_str().unwrap_or_default()))
            .collect();
        let cookies: Vec<KeyValue> = response
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|value| {
                let text = value.to_str().ok()?;
                let (name, rest) = text.split_once('=')?;
                let value = rest.split(';').next().unwrap_or_default();
                Some(KeyValue::new(name.trim(), value.trim()))
            })
            .collect();
        let charset = charset_from(&response);

        let (body, truncated) = self.read_capped(&mut response).await?;
        let size_bytes = body.len() as u64;
        let body_text = decode_text(&body, charset.as_deref());

        Ok(Response {
            status,
            status_text: reason,
            headers,
            body,
            body_text,
            cookies,
            truncated,
            elapsed_ms: started.elapsed().as_millis() as u64,
            size_bytes,
        })
    }

    /// Streams the body, stopping as soon as the ceiling is reached.
    ///
    /// At most `response_limit` bytes are ever buffered, which is what makes
    /// `truncated` trustworthy without reading the whole payload.
    async fn read_capped(
        &self,
        response: &mut reqwest::Response,
    ) -> Result<(Vec<u8>, bool), HttpError> {
        let limit = self.response_limit;
        let mut buffer: Vec<u8> = Vec::new();

        while let Some(chunk) = response.chunk().await.map_err(classify_read)? {
            if limit == 0 {
                buffer.extend_from_slice(&chunk);
                continue;
            }
            let remaining = limit.saturating_sub(buffer.len());
            if chunk.len() > remaining {
                buffer.extend_from_slice(&chunk[..remaining]);
                return Ok((buffer, true));
            }
            buffer.extend_from_slice(&chunk);
        }

        Ok((buffer, false))
    }
}

/// Resolves once the flag flips, checking at a bounded interval (no `unsafe`).
async fn poll_cancellation(cancel: CancellationToken) {
    loop {
        if cancel.is_cancelled() {
            return;
        }
        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
    }
}

/// Maps a `reqwest` transport error onto [`HttpError`].
fn classify(error: reqwest::Error) -> HttpError {
    if error.is_timeout() {
        return HttpError::Timeout;
    }
    if error.is_body() || error.is_decode() {
        return HttpError::Read(error.to_string());
    }
    if error.is_builder() {
        return HttpError::InvalidUrl(error.to_string());
    }
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("tls")
        || lower.contains("certificate")
        || lower.contains("handshake")
        || lower.contains("ssl")
    {
        return HttpError::Tls(text);
    }
    HttpError::Connect(text)
}

/// Mapping for a failure that happened while draining the body.
fn classify_read(error: reqwest::Error) -> HttpError {
    if error.is_timeout() {
        HttpError::Timeout
    } else {
        HttpError::Read(error.to_string())
    }
}

/// Canonical reason phrase for a status code; unknown codes get `""`.
pub fn status_text(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        102 => "Processing",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        506 => "Variant Also Negotiates",
        507 => "Insufficient Storage",
        508 => "Loop Detected",
        510 => "Not Extended",
        511 => "Network Authentication Required",
        _ => "",
    }
}

/// Extracts the media-type `charset` parameter, if the response declares one.
fn charset_from(response: &reqwest::Response) -> Option<String> {
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)?
        .to_str()
        .ok()?;
    for parameter in content_type.split(';').skip(1) {
        // A parameter without `=` is malformed; keep looking instead of giving up.
        let Some((name, value)) = parameter.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("charset") {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Decodes the body bytes into `body_text`, honouring a declared charset.
///
/// UTF-8 (the overwhelming majority of APIs, and what `reqwest`'s `charset`
/// feature negotiates for) decodes exactly. A declared single-byte Latin
/// charset is mapped byte-for-byte, which is what ISO-8859-1 actually is. Any
/// other payload falls back to a lossy decode rather than failing the whole
/// exchange. `body` keeps the raw bytes, so a GUI can re-decode later with a
/// charset of the user's choosing.
fn decode_text(body: &[u8], charset: Option<&str>) -> String {
    match charset.map(str::trim) {
        Some(name) if is_latin1(name) => body.iter().map(|byte| char::from(*byte)).collect(),
        _ => match std::str::from_utf8(body) {
            Ok(text) => text.to_string(),
            Err(_) => String::from_utf8_lossy(body).into_owned(),
        },
    }
}

/// `true` for the single-byte charsets whose code points equal their bytes.
fn is_latin1(name: &str) -> bool {
    name.eq_ignore_ascii_case("iso-8859-1")
        || name.eq_ignore_ascii_case("iso8859-1")
        || name.eq_ignore_ascii_case("latin1")
        || name.eq_ignore_ascii_case("latin-1")
}
