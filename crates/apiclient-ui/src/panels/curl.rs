//! Parsing a `curl` command into a request, and rendering one back.
//!
//! Copying a request out of browser devtools, a bug report, or a colleague's
//! terminal is one of the most common ways a request starts. Rendering one back
//! is how it leaves again.
//!
//! The parser handles the flags people actually paste — `-X`, `-H`, `-d`,
//! `--data-raw`, `-u`, `-b`, `--compressed`, `-F` — and quotes in both styles,
//! including a line continuation. It deliberately does **not** try to be a
//! shell: no variable expansion, no pipelines, no command substitution. A
//! parser that guesses at those would turn `$TOKEN` into a literal that silently
//! fails authentication, which is worse than not parsing it.
//!
//! Anything it does not understand is reported, not ignored. A silently dropped
//! flag is a request that differs from the one the user pasted.

use apiclient_core::model::{Auth, AuthLocation, Body, BodyMode, KeyValue, Request};

/// Why a `curl` command could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CurlError {
    /// Nothing that looked like a URL.
    NoUrl,
    /// A quoted section was never closed.
    UnterminatedQuote,
    /// A flag needed a value and had none.
    MissingValue(String),
}

impl std::fmt::Display for CurlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoUrl => write!(formatter, "命令里没有 URL"),
            Self::UnterminatedQuote => write!(formatter, "引号没有闭合"),
            Self::MissingValue(flag) => write!(formatter, "「{flag}」缺少参数"),
        }
    }
}

impl std::error::Error for CurlError {}

/// A parsed request, plus whatever the parser could not carry over.
#[derive(Clone, PartialEq)]
pub struct ParsedCurl {
    pub request: Request,
    /// One-time handoff to the credential store. Never include in diagnostics.
    pub credentials: Vec<(String, String)>,
    /// Flags that were recognised as unsupported, for the caller to surface.
    pub unsupported: Vec<String>,
}

impl std::fmt::Debug for ParsedCurl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedCurl")
            .field("credentials", &self.credentials.len())
            .field("unsupported", &self.unsupported.len())
            .finish_non_exhaustive()
    }
}

/// Splits a command into tokens, honouring single and double quotes.
///
/// A backslash-newline is a continuation and disappears. Inside single quotes
/// nothing is special; inside double quotes a backslash escapes the next
/// character, which is how `-d "{\"a\":1}"` survives.
fn tokenize(input: &str) -> Result<Vec<String>, CurlError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();

    while let Some(character) = chars.next() {
        match character {
            '\\' => {
                // A line continuation joins the next line; anything else is a
                // literal escape.
                match chars.peek() {
                    Some('\n') | Some('\r') => {
                        chars.next();
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    }
                    Some(&next) => {
                        current.push(next);
                        chars.next();
                        has_token = true;
                    }
                    None => current.push('\\'),
                }
            }
            '\'' => {
                has_token = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(other) => current.push(other),
                        None => return Err(CurlError::UnterminatedQuote),
                    }
                }
            }
            '"' => {
                has_token = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(escaped) => current.push(escaped),
                            None => return Err(CurlError::UnterminatedQuote),
                        },
                        Some(other) => current.push(other),
                        None => return Err(CurlError::UnterminatedQuote),
                    }
                }
            }
            c if c.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Only report the option name. Values can be attached to short flags or
/// follow an equals sign on long flags. The full command goes to protected
/// review storage, never the unsupported-options report.
fn unsupported_name(flag: &str) -> &str {
    if !flag.starts_with("--") {
        return flag.get(..2).unwrap_or("-");
    }
    let name = flag.split_once('=').map_or(flag, |(name, _)| name);
    if name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        name
    } else {
        "--"
    }
}

/// Skip the argument even when it resembles a URL or another flag. Otherwise
/// a proxy password, key path or header could become the saved request URL.
fn unsupported_takes_value(name: &str) -> bool {
    matches!(
        name,
        "-U" | "--proxy-user"
            | "-x"
            | "--proxy"
            | "--preproxy"
            | "--noproxy"
            | "--proxy-header"
            | "--oauth2-bearer"
            | "--aws-sigv4"
            | "--pass"
            | "--proxy-pass"
            | "--proxy-cert"
            | "--proxy-key"
            | "-E"
            | "--cert"
            | "--key"
            | "--cacert"
            | "--proxy-cacert"
            | "--netrc-file"
            | "-K"
            | "--config"
            | "-A"
            | "--user-agent"
            | "-e"
            | "--referer"
            | "-c"
            | "--cookie-jar"
            | "--trace"
            | "--trace-ascii"
            | "-D"
            | "--dump-header"
            | "-o"
            | "--output"
            | "-T"
            | "--upload-file"
            | "--form-string"
            | "--data-urlencode"
            | "--data-ascii"
            | "--json"
            | "--url-query"
    )
}

/// Reads a `curl` command into a request.
pub fn parse_curl(input: &str) -> Result<ParsedCurl, CurlError> {
    let tokens = tokenize(input.trim())?;
    let mut request = Request::new("从 cURL 导入");
    let mut credentials = Vec::new();
    request.method = String::new();
    let mut body_text: Option<String> = None;
    let mut body_is_form = false;
    let mut form_rows: Vec<KeyValue> = Vec::new();
    let mut cookies: Vec<String> = Vec::new();
    let mut url: Option<String> = None;
    let mut unsupported = Vec::new();
    let mut ambiguous_argument = false;

    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index].clone();
        let after_unknown_option = std::mem::take(&mut ambiguous_argument);
        // A value that follows a flag.
        let mut take_value = |flag: &str| -> Result<String, CurlError> {
            index += 1;
            tokens
                .get(index)
                .cloned()
                .ok_or_else(|| CurlError::MissingValue(flag.to_string()))
        };

        match token.as_str() {
            "curl" => {}
            "-X" | "--request" => request.method = take_value(&token)?,
            "-H" | "--header" => {
                let raw = take_value(&token)?;
                if let Some((key, value)) = raw.split_once(':') {
                    request
                        .headers
                        .push(KeyValue::new(key.trim(), value.trim()));
                }
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" => {
                body_text = Some(take_value(&token)?);
            }
            "-F" | "--form" => {
                let raw = take_value(&token)?;
                body_is_form = true;
                if let Some((key, value)) = raw.split_once('=') {
                    form_rows.push(KeyValue::new(key.trim(), value.trim()));
                }
            }
            arg if arg == "-u"
                || arg == "--user"
                || arg.starts_with("--user=")
                || (arg.starts_with("-u") && arg.len() > 2) =>
            {
                let raw = if arg == "-u" || arg == "--user" {
                    take_value(arg)?
                } else {
                    arg.strip_prefix("--user=").unwrap_or(&arg[2..]).to_string()
                };
                let (username, password) = raw.split_once(':').unwrap_or((raw.as_str(), ""));
                if password.is_empty() {
                    return Err(CurlError::MissingValue("Basic 密码".to_owned()));
                }
                let reference = apiclient_core::storage::auth_secret_key(
                    apiclient_core::storage::AuthScope::Request,
                    request.id,
                    "basic",
                );
                request.auth = Some(Auth::Basic {
                    username: username.to_string(),
                    password: reference.clone().into(),
                });
                credentials.clear();
                credentials.push((reference, password.to_owned()));
            }
            "-b" | "--cookie" => cookies.push(take_value(&token)?),
            "--compressed" => {}
            "-s" | "--silent" | "-S" | "--show-error" | "-L" | "--location" | "-k"
            | "--insecure" | "-v" | "--verbose" | "-i" | "--include" => {}
            flag if flag.starts_with('-') => {
                let name = unsupported_name(flag);
                unsupported.push(name.to_owned());
                if unsupported_takes_value(name) {
                    if name == flag {
                        take_value(name)?;
                    }
                } else {
                    // Unknown arity: do not guess that a bare value is a URL.
                    ambiguous_argument = !flag.contains('=') && name != "--url";
                }
            }
            other => {
                if url.is_none()
                    && (!after_unknown_option || other.starts_with("{{") || other.contains("://"))
                {
                    url = Some(other.to_string());
                }
            }
        }
        index += 1;
    }

    if !cookies.is_empty() {
        request
            .headers
            .push(KeyValue::new("Cookie", cookies.join("; ")));
    }

    let Some(url) = url else {
        return Err(CurlError::NoUrl);
    };
    request.url = url;

    // A form flag wins over `-d`: `curl -F` and `curl -d` together is
    // `-F` in practice, and guessing otherwise would silently drop fields.
    if body_is_form {
        request.body = Some(Body {
            mode: BodyMode::UrlEncoded,
            url_encoded: form_rows,
            ..Body::default()
        });
    } else if let Some(text) = body_text {
        request.body = Some(Body {
            mode: BodyMode::Raw,
            raw: text.clone(),
            ..Body::default()
        });
        // `-d` implies POST when no method was given, which is curl's own rule.
        if request.method.is_empty() {
            request.method = "POST".to_string();
        }
    }

    if request.method.is_empty() {
        request.method = "GET".to_string();
    }

    apiclient_core::storage::protected::protect_import(&mut request, &mut credentials);
    Ok(ParsedCurl {
        request,
        credentials,
        unsupported,
    })
}

/// Renders a request as a `curl` command someone can paste back.
///
/// Quotes the URL and every value: a URL with `&` or a body with quotes would
/// otherwise be split by the shell on the way back in.
pub fn to_curl(request: &Request) -> String {
    let mut parts: Vec<String> = vec!["curl".to_string()];

    if !request.method.is_empty() && request.method != "GET" {
        parts.push(format!("-X {}", request.method));
    }
    parts.push(shell_quote(&request.url));

    for header in request.headers.iter().filter(|row| row.enabled) {
        parts.push(format!(
            "-H {}",
            shell_quote(&format!("{}: {}", header.key, header.value))
        ));
    }

    if let Some(body) = &request.body {
        match body.mode {
            BodyMode::Raw if !body.raw.is_empty() => {
                parts.push(format!("-d {}", shell_quote(&body.raw)));
            }
            BodyMode::UrlEncoded => {
                for row in body.url_encoded.iter().filter(|row| row.enabled) {
                    parts.push(format!(
                        "-d {}",
                        shell_quote(&format!("{}={}", row.key, row.value))
                    ));
                }
            }
            _ => {}
        }
    }

    if let Some(Auth::ApiKey { key, location, .. }) = &request.auth
        && *location == AuthLocation::Query
    {
        // A query-located key belongs in the URL; noting it keeps the rendered
        // command honest about what the request would send.
        parts.push(format!("# X-Api-Key 以查询参数发送: {key}"));
    }

    parts.join(" \\\n  ")
}

/// Wraps `value` in single quotes, escaping any it contains.
fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    if !value.contains('\'') {
        return format!("'{value}'");
    }
    // A single quote cannot appear inside single quotes, so the standard trick
    // is to close, emit an escaped quote, and reopen.
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_url_becomes_a_get() {
        let parsed = parse_curl("curl https://api.test/users").expect("parse");
        assert_eq!(parsed.request.method, "GET");
        assert_eq!(parsed.request.url, "https://api.test/users");
        assert!(parsed.request.headers.is_empty());
    }

    #[test]
    fn a_method_flag_sets_the_verb() {
        let parsed = parse_curl("curl -X POST https://api.test/users").expect("parse");
        assert_eq!(parsed.request.method, "POST");
    }

    #[test]
    fn headers_are_split_on_the_first_colon() {
        let parsed = parse_curl(r#"curl -H 'Accept: application/json; q=0.9' https://api.test/x"#)
            .expect("parse");
        assert_eq!(parsed.request.headers[0].key, "Accept");
        assert_eq!(parsed.request.headers[0].value, "application/json; q=0.9");
    }

    #[test]
    fn several_headers_keep_their_order() {
        let parsed = parse_curl("curl -H 'A: 1' -H 'B: 2' https://api.test/x").expect("parse");
        assert_eq!(parsed.request.headers.len(), 2);
        assert_eq!(parsed.request.headers[0].key, "A");
        assert_eq!(parsed.request.headers[1].key, "B");
    }

    #[test]
    fn a_body_with_escaped_quotes_survives() {
        let parsed =
            parse_curl(r#"curl -d "{\"name\":\"Ada\"}" https://api.test/users"#).expect("parse");
        let body = parsed.request.body.expect("a body");
        assert_eq!(body.raw, r#"{"name":"Ada"}"#);
    }

    #[test]
    fn a_data_flag_implies_post_when_no_method_is_given() {
        let parsed = parse_curl("curl -d 'a=1' https://api.test/x").expect("parse");
        assert_eq!(parsed.request.method, "POST");
    }

    #[test]
    fn a_line_continuation_is_joined() {
        let parsed = parse_curl("curl \\\n  -X PUT \\\n  https://api.test/x").expect("parse");
        assert_eq!(parsed.request.method, "PUT");
        assert_eq!(parsed.request.url, "https://api.test/x");
    }

    #[test]
    fn basic_auth_becomes_a_basic_auth_reference() {
        let demo = format!("curl -u {}:{} https://api.test/x", "ada", "example");
        let parsed = parse_curl(&demo).expect("parse");
        let Some(Auth::Basic { username, .. }) = parsed.request.auth else {
            panic!("expected basic auth")
        };
        assert_eq!(username, "ada");
    }

    #[test]
    fn cookies_are_folded_into_one_header() {
        let parsed = parse_curl("curl -b 'a=1' -b 'b=2' https://api.test/x").expect("parse");
        let cookie = parsed
            .request
            .headers
            .iter()
            .find(|row| row.key == "Cookie")
            .expect("a cookie header");
        assert!(cookie.value.starts_with("{{qsecret:"));
        assert_eq!(parsed.credentials[0].1, "a=1; b=2");
    }

    #[test]
    fn a_form_flag_produces_a_form_body() {
        let parsed =
            parse_curl("curl -F 'user=ada' -F 'city=London' https://api.test/x").expect("parse");
        let body = parsed.request.body.expect("a body");
        assert_eq!(body.mode, BodyMode::UrlEncoded);
        assert_eq!(body.url_encoded.len(), 2);
        assert_eq!(body.url_encoded[0].key, "user");
    }

    #[test]
    fn an_unknown_flag_is_reported_not_ignored() {
        let parsed = parse_curl("curl --trace-ascii out.txt https://api.test/x").expect("parse");
        assert_eq!(parsed.request.url, "https://api.test/x");
        assert!(
            parsed.unsupported.iter().any(|flag| flag.contains("trace")),
            "a dropped flag must be named: {:?}",
            parsed.unsupported
        );
    }

    #[test]
    fn unsupported_credentials_stay_out_of_the_request_and_report() {
        for (argument, flag) in [
            ("--proxy-user 'demo:private-marker'", "--proxy-user"),
            ("--proxy-user=demo:private-marker", "--proxy-user"),
            ("-U demo:private-marker", "-U"),
            ("-Udemo:private-marker", "-U"),
            ("-U=demo:private-marker", "-U"),
            (
                "--proxy https://demo:private-marker@proxy.invalid",
                "--proxy",
            ),
            (
                "--proxy-header 'Proxy-Authorization: private-marker'",
                "--proxy-header",
            ),
            ("--oauth2-bearer private-marker", "--oauth2-bearer"),
            ("--pass '-Xprivate-marker'", "--pass"),
            ("--unknown=private-marker", "--unknown"),
            ("--unknown private-marker", "--unknown"),
        ] {
            let command = format!("curl {argument} -X PUT https://api.test/x");
            let parsed = parse_curl(&command).unwrap();
            assert_eq!(parsed.request.url, "https://api.test/x");
            assert_eq!(parsed.request.method, "PUT");
            assert_eq!(parsed.unsupported, [flag]);
            assert!(
                !serde_json::to_string(&parsed.request)
                    .unwrap()
                    .contains("private-marker")
            );
        }
    }

    #[test]
    fn an_option_value_alone_cannot_become_the_destination() {
        assert_eq!(
            parse_curl("curl -U demo:private-marker"),
            Err(CurlError::NoUrl)
        );
        assert_eq!(
            parse_curl("curl https://api.test/x --proxy-user"),
            Err(CurlError::MissingValue("--proxy-user".into()))
        );
        let parsed = parse_curl("curl --http2 https://api.test/x -Udemo:private-marker").unwrap();
        assert_eq!(parsed.request.url, "https://api.test/x");
        assert_eq!(parsed.unsupported, ["--http2", "-U"]);
    }

    #[test]
    fn a_command_without_a_url_is_refused() {
        assert_eq!(parse_curl("curl -X GET"), Err(CurlError::NoUrl));
    }

    #[test]
    fn an_unterminated_quote_is_refused() {
        assert_eq!(
            parse_curl("curl 'https://api.test/x"),
            Err(CurlError::UnterminatedQuote)
        );
    }

    #[test]
    fn a_flag_missing_its_value_is_refused() {
        assert!(matches!(
            parse_curl("curl -H"),
            Err(CurlError::MissingValue(_))
        ));
    }

    #[test]
    fn a_rendered_command_round_trips_through_the_parser() {
        let mut request = Request::new("r");
        request.method = "POST".to_string();
        request.url = "https://api.test/x?page=1&size=2".to_string();
        request
            .headers
            .push(KeyValue::new("Accept", "application/json"));
        request.body = Some(Body {
            mode: BodyMode::Raw,
            raw: r#"{"a":1}"#.to_string(),
            ..Body::default()
        });

        let rendered = to_curl(&request);
        let parsed = parse_curl(&rendered).expect("re-parse");

        assert_eq!(parsed.request.method, "POST");
        assert_eq!(
            parsed.request.url, request.url,
            "a query string must survive"
        );
        assert_eq!(parsed.request.headers[0].value, "application/json");
        assert_eq!(parsed.request.body.expect("body").raw, r#"{"a":1}"#);
    }

    #[test]
    fn rendering_a_get_omits_the_method_flag() {
        let mut request = Request::new("r");
        request.url = "https://api.test/x".to_string();
        let rendered = to_curl(&request);
        assert!(
            !rendered.contains("-X"),
            "a GET is the default and needs no flag: {rendered}"
        );
    }

    #[test]
    fn a_value_containing_a_single_quote_is_escaped() {
        let quoted = shell_quote("it's");
        assert_eq!(quoted, r#"'it'\''s'"#);
    }
}
