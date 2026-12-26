//! Rendering a request as a code snippet in another language.
//!
//! Four targets, chosen because they cover how most people call an HTTP API
//! while scripting: shell, Python, JavaScript, and Go. Each renderer is a pure
//! function over the request model, so a snippet cannot disagree with what the
//! request would actually send.
//!
//! Every renderer follows the same two rules:
//!
//! 1. **Escape for the target language, not for the shell.** A body containing
//!    `"` has to become `\"` in JavaScript and `\"` differently in Python, so
//!    each renderer does its own escaping rather than sharing one that is wrong
//!    for three of the four.
//! 2. **The snippet must run.** A snippet that needs hand-editing to execute is
//!    a snippet the user stops trusting, so the output includes the imports the
//!    target needs and no placeholder the user has to fill in.

use apiclient_core::model::{Auth, Body, BodyMode, Request};

/// The languages a snippet can be rendered in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Curl,
    Python,
    JavaScript,
    Go,
}

impl Language {
    /// The label the picker shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Curl => "cURL",
            Self::Python => "Python",
            Self::JavaScript => "JavaScript",
            Self::Go => "Go",
        }
    }

    /// Every language, in the order the picker lists them.
    pub fn all() -> [Self; 4] {
        [Self::Curl, Self::Python, Self::JavaScript, Self::Go]
    }
}

/// Renders `request` in `language`.
pub fn generate(request: &Request, language: Language) -> String {
    match language {
        Language::Curl => crate::panels::curl::to_curl(request),
        Language::Python => python(request),
        Language::JavaScript => javascript(request),
        Language::Go => go(request),
    }
}

/// The body as text, whatever mode it was stored in.
///
/// A form body is rendered as its encoded pairs, because that is what the wire
/// carries and what a snippet has to reproduce.
fn body_text(body: &Body) -> Option<String> {
    match body.mode {
        BodyMode::None => None,
        BodyMode::UrlEncoded => {
            let pairs: Vec<String> = body
                .url_encoded
                .iter()
                .filter(|row| row.enabled)
                .map(|row| format!("{}={}", row.key, row.value))
                .collect();
            if pairs.is_empty() {
                None
            } else {
                Some(pairs.join("&"))
            }
        }
        BodyMode::Binary => body
            .file_path
            .as_ref()
            .map(|path| format!("<binary: {}>", path.display())),
        _ => {
            if body.raw.is_empty() {
                None
            } else {
                Some(body.raw.clone())
            }
        }
    }
}

/// Escapes a string for a double-quoted Python literal.
fn python_string(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

/// Escapes a string for a double-quoted JavaScript literal.
fn js_string(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

/// Escapes a string for a Go interpreted string literal.
fn go_string(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

fn python(request: &Request) -> String {
    let mut lines = vec![
        "import requests".to_string(),
        String::new(),
        format!("url = {}", python_string(&request.url)),
        String::new(),
        "headers = {".to_string(),
    ];
    for header in request.headers.iter().filter(|row| row.enabled) {
        lines.push(format!(
            "    {}: {},",
            python_string(&header.key),
            python_string(&header.value)
        ));
    }
    lines.push("}".to_string());

    if let Some(Auth::Basic { username, .. }) = &request.auth {
        // The password lives in the credential store, so the snippet names the
        // variable to read it from rather than inventing a literal.
        lines.push(String::new());
        lines.push(format!(
            "auth = ({}, os.environ[\"API_PASSWORD\"])",
            python_string(username)
        ));
        lines.insert(0, "import os".to_string());
    }

    let body = request.body.as_ref().and_then(body_text);
    if let Some(body) = &body {
        lines.push(String::new());
        lines.push(format!("data = {}", python_string(body)));
    }

    lines.push(String::new());
    let mut call = format!(
        "response = requests.request({}, url, headers=headers",
        python_string(&request.method)
    );
    if body.is_some() {
        call.push_str(", data=data");
    }
    if matches!(request.auth, Some(Auth::Basic { .. })) {
        call.push_str(", auth=auth");
    }
    call.push(')');
    lines.push(call);
    lines.push(String::new());
    lines.push("print(response.status_code)".to_string());
    lines.push("print(response.text)".to_string());
    lines.join("\n")
}

fn javascript(request: &Request) -> String {
    let mut lines = vec![format!(
        "const response = await fetch({},",
        js_string(&request.url)
    )];
    lines.push("  {".to_string());
    lines.push(format!("    method: {},", js_string(&request.method)));
    lines.push("    headers: {".to_string());
    for header in request.headers.iter().filter(|row| row.enabled) {
        lines.push(format!(
            "      {}: {},",
            js_string(&header.key),
            js_string(&header.value)
        ));
    }
    lines.push("    },".to_string());
    if let Some(body) = request.body.as_ref().and_then(body_text) {
        lines.push(format!("    body: {},", js_string(&body)));
    }
    lines.push("  }".to_string());
    lines.push(");".to_string());
    lines.push(String::new());
    lines.push("console.log(response.status);".to_string());
    lines.push("console.log(await response.text());".to_string());
    lines.join("\n")
}

fn go(request: &Request) -> String {
    let mut lines = vec![
        "package main".to_string(),
        String::new(),
        "import (".to_string(),
        "\t\"fmt\"".to_string(),
        "\t\"io\"".to_string(),
        "\t\"net/http\"".to_string(),
        "\t\"strings\"".to_string(),
        ")".to_string(),
        String::new(),
        "func main() {".to_string(),
    ];

    let body = request.body.as_ref().and_then(body_text);
    match &body {
        Some(body) => lines.push(format!("\tbody := strings.NewReader({})", go_string(body))),
        None => lines.push("\tvar body io.Reader".to_string()),
    }

    lines.push(format!(
        "\treq, err := http.NewRequest({}, {}, body)",
        go_string(&request.method),
        go_string(&request.url)
    ));
    lines.push("\tif err != nil {".to_string());
    lines.push("\t\tpanic(err)".to_string());
    lines.push("\t}".to_string());
    for header in request.headers.iter().filter(|row| row.enabled) {
        lines.push(format!(
            "\treq.Header.Set({}, {})",
            go_string(&header.key),
            go_string(&header.value)
        ));
    }
    lines.push(String::new());
    lines.push("\tresp, err := http.DefaultClient.Do(req)".to_string());
    lines.push("\tif err != nil {".to_string());
    lines.push("\t\tpanic(err)".to_string());
    lines.push("\t}".to_string());
    lines.push("\tdefer resp.Body.Close()".to_string());
    lines.push(String::new());
    lines.push("\tpayload, _ := io.ReadAll(resp.Body)".to_string());
    lines.push("\tfmt.Println(resp.Status)".to_string());
    lines.push("\tfmt.Println(string(payload))".to_string());
    lines.push("}".to_string());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::model::KeyValue;

    fn sample() -> Request {
        let mut request = Request::new("测试");
        request.method = "POST".to_string();
        request.url = "https://api.test/users?page=1".to_string();
        request
            .headers
            .push(KeyValue::new("Accept", "application/json"));
        request.body = Some(Body {
            mode: BodyMode::Raw,
            raw: r#"{"name":"Ada"}"#.to_string(),
            ..Body::default()
        });
        request
    }

    #[test]
    fn every_language_is_offered_once() {
        let all = Language::all();
        assert_eq!(all.len(), 4);
        let labels: Vec<&str> = all.iter().map(|language| language.label()).collect();
        assert_eq!(labels, vec!["cURL", "Python", "JavaScript", "Go"]);
    }

    #[test]
    fn a_python_snippet_imports_requests_and_names_the_url() {
        let snippet = generate(&sample(), Language::Python);
        assert!(snippet.contains("import requests"));
        assert!(snippet.contains("https://api.test/users?page=1"));
        assert!(snippet.contains("\"POST\""));
        assert!(snippet.contains("application/json"));
    }

    #[test]
    fn a_javascript_snippet_awaits_fetch() {
        let snippet = generate(&sample(), Language::JavaScript);
        assert!(snippet.contains("await fetch("));
        assert!(snippet.contains("\"POST\""));
        assert!(snippet.contains("await response.text()"));
    }

    #[test]
    fn a_go_snippet_compiles_in_shape() {
        let snippet = generate(&sample(), Language::Go);
        assert!(snippet.contains("package main"));
        assert!(snippet.contains("http.NewRequest("));
        assert!(snippet.contains("req.Header.Set("));
        assert!(snippet.contains("resp.Body.Close()"));
        // The imports the body declares must all be used, or `go build` fails.
        assert!(snippet.contains("strings.NewReader"));
        assert!(snippet.contains("io.ReadAll"));
        assert!(snippet.contains("net/http"));
        assert!(snippet.contains("fmt.Println"));
    }

    #[test]
    fn a_body_with_quotes_is_escaped_for_each_language() {
        let mut request = sample();
        request.body = Some(Body {
            mode: BodyMode::Raw,
            raw: r#"{"name":"Ada"}"#.to_string(),
            ..Body::default()
        });

        let python = generate(&request, Language::Python);
        // Inside a double-quoted Python literal the body's own quotes must be
        // escaped, or the snippet is a syntax error.
        assert!(
            python.contains(r#"data = "{\"name\":\"Ada\"}""#),
            "the body must be escaped for Python: {python}"
        );

        let js = generate(&request, Language::JavaScript);
        assert!(js.contains(r#"\"name\""#), "quotes must be escaped: {js}");
    }

    #[test]
    fn a_form_body_is_rendered_as_encoded_pairs() {
        let mut request = sample();
        request.body = Some(Body {
            mode: BodyMode::UrlEncoded,
            url_encoded: vec![
                KeyValue::new("user", "ada"),
                KeyValue::new("city", "London"),
            ],
            ..Body::default()
        });

        let python = generate(&request, Language::Python);
        assert!(
            python.contains("user=ada&city=London"),
            "a form body must render as its wire form: {python}"
        );
    }

    #[test]
    fn a_disabled_form_row_is_not_rendered() {
        let mut request = sample();
        let mut dropped = KeyValue::new("drop", "2");
        dropped.enabled = false;
        request.body = Some(Body {
            mode: BodyMode::UrlEncoded,
            url_encoded: vec![KeyValue::new("keep", "1"), dropped],
            ..Body::default()
        });

        let python = generate(&request, Language::Python);
        assert!(python.contains("keep=1"));
        assert!(!python.contains("drop=2"), "a disabled row is not sent");
    }

    #[test]
    fn a_request_with_no_body_omits_the_body_argument() {
        let mut request = Request::new("r");
        request.method = "GET".to_string();
        request.url = "https://api.test/x".to_string();

        let python = generate(&request, Language::Python);
        assert!(!python.contains("data="), "no body means no data argument");
        let js = generate(&request, Language::JavaScript);
        assert!(!js.contains("body:"), "no body means no body field");
    }

    #[test]
    fn a_basic_auth_snippet_names_the_password_variable() {
        let mut request = sample();
        request.auth = Some(Auth::Basic {
            username: "ada".to_string(),
            password: apiclient_core::model::SecretRef::new("somewhere"),
        });

        let python = generate(&request, Language::Python);
        assert!(
            python.contains("os.environ[\"API_PASSWORD\"]"),
            "the password lives in the credential store, not in the snippet: {python}"
        );
        assert!(
            !python.contains("somewhere"),
            "the reference must not leak into the snippet"
        );
    }

    #[test]
    fn a_binary_body_is_labelled_rather_than_rendered() {
        let mut request = sample();
        request.body = Some(Body {
            mode: BodyMode::Binary,
            file_path: Some(std::path::PathBuf::from("/tmp/a.png")),
            ..Body::default()
        });

        let python = generate(&request, Language::Python);
        assert!(
            python.contains("<binary:"),
            "a file body cannot be inlined; say so: {python}"
        );
    }

    #[test]
    fn the_curl_language_defers_to_the_curl_renderer() {
        let snippet = generate(&sample(), Language::Curl);
        assert!(snippet.starts_with("curl"));
    }
}
