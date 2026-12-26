//! Integration tests for the five-layer variable scope, `{{...}}`
//! interpolation and the dynamic-variable registry.

use apiclient_core::variable::builtin::{DynamicError, resolve_dynamic};
use apiclient_core::variable::{Scope, ScopeStack, interpolate};

fn stack() -> ScopeStack {
    ScopeStack::new()
}

#[test]
fn lookup_precedence_is_local_data_environment_collection_globals() {
    let mut scopes = stack();
    scopes.set(Scope::Local, "key", "local");
    scopes.set(Scope::Data, "key", "data");
    scopes.set(Scope::Environment, "key", "environment");
    scopes.set(Scope::Collection, "key", "collection");
    scopes.set(Scope::Globals, "key", "globals");

    assert_eq!(scopes.get("key"), Some("local"));
    assert_eq!(scopes.scope_of("key"), Some(Scope::Local));

    assert_eq!(scopes.unset(Scope::Local, "key").as_deref(), Some("local"));
    assert_eq!(scopes.get("key"), Some("data"));
    assert_eq!(scopes.scope_of("key"), Some(Scope::Data));

    assert_eq!(scopes.unset(Scope::Data, "key").as_deref(), Some("data"));
    assert_eq!(scopes.get("key"), Some("environment"));
    assert_eq!(scopes.scope_of("key"), Some(Scope::Environment));

    assert_eq!(
        scopes.unset(Scope::Environment, "key").as_deref(),
        Some("environment")
    );
    assert_eq!(scopes.get("key"), Some("collection"));
    assert_eq!(scopes.scope_of("key"), Some(Scope::Collection));

    assert_eq!(
        scopes.unset(Scope::Collection, "key").as_deref(),
        Some("collection")
    );
    assert_eq!(scopes.get("key"), Some("globals"));
    assert_eq!(scopes.scope_of("key"), Some(Scope::Globals));

    assert_eq!(
        scopes.unset(Scope::Globals, "key").as_deref(),
        Some("globals")
    );
    assert_eq!(scopes.get("key"), None);
    assert_eq!(scopes.scope_of("key"), None);
}

#[test]
fn variable_set_this_round_interpolates_immediately() {
    let mut scopes = stack();
    scopes.set(Scope::Environment, "token", "abc");
    let result = interpolate("{{token}}", &scopes);
    assert_eq!(result.text, "abc");
    assert!(result.unresolved.is_empty());
    assert!(result.unknown_dynamic.is_empty());
}

#[test]
fn missing_variable_is_preserved_verbatim() {
    let scopes = stack();
    let result = interpolate("{{missing}}", &scopes);
    assert_eq!(result.text, "{{missing}}");
    assert_eq!(result.unresolved, vec!["missing".to_string()]);
    assert!(result.unknown_dynamic.is_empty());
    assert!(!result.is_fully_resolved());
}

#[test]
fn variables_mix_with_literal_text_and_repeat() {
    let mut scopes = stack();
    scopes.set(Scope::Local, "x", "1");
    scopes.set(Scope::Environment, "y", "2");
    scopes.set(Scope::Globals, "z", "3");

    let result = interpolate("a{{x}}b", &scopes);
    assert_eq!(result.text, "a1b");

    let result = interpolate("{{x}}-{{y}}-{{z}}/{{x}}{{y}}", &scopes);
    assert_eq!(result.text, "1-2-3/12");

    // Unresolved and resolved placeholders can coexist.
    let result = interpolate("{{x}}={{x}}/{{nope}}", &scopes);
    assert_eq!(result.text, "1=1/{{nope}}");
    assert_eq!(result.unresolved, vec!["nope".to_string()]);
}

#[test]
fn unterminated_placeholder_is_kept() {
    let mut scopes = stack();
    scopes.set(Scope::Local, "x", "1");

    let result = interpolate("prefix {{x", &scopes);
    assert_eq!(result.text, "prefix {{x");
    assert!(result.unresolved.is_empty());
    assert!(result.unknown_dynamic.is_empty());

    let result = interpolate("{{x}} then {{tail", &scopes);
    assert_eq!(result.text, "1 then {{tail");
}

#[test]
fn uuid_shapes_are_parseable() {
    for name in ["$guid", "$randomUUID", "$uuid"] {
        let dynamic = resolve_dynamic(name).expect("known dynamic");
        uuid::Uuid::parse_str(&dynamic.value)
            .unwrap_or_else(|err| panic!("{name} produced {:?}, not a UUID: {err}", dynamic.value));
        let parsed = uuid::Uuid::parse_str(&dynamic.value).expect("parse");
        assert_eq!(parsed.get_version_num(), 4, "{name} should be v4");
    }
}

#[test]
fn timestamp_variants_have_expected_shape() {
    let seconds = resolve_dynamic("$timestamp").expect("known dynamic").value;
    assert!(!seconds.is_empty() && seconds.chars().all(|c| c.is_ascii_digit()));
    // Sanity: current unix seconds are 10 digits, i.e. well past the epoch.
    assert!(seconds.len() >= 10, "unexpected timestamp {seconds}");

    let millis = resolve_dynamic("$timestampMs")
        .expect("known dynamic")
        .value;
    assert!(millis.chars().all(|c| c.is_ascii_digit()));
    assert!(millis.len() >= 13, "unexpected ms timestamp {millis}");

    let iso = resolve_dynamic("$isoTimestamp")
        .expect("known dynamic")
        .value;
    // `YYYY-MM-DDTHH:MM:SSZ`
    assert_eq!(iso.len(), 20, "unexpected iso timestamp {iso}");
    assert_eq!(iso.as_bytes()[4], b'-');
    assert_eq!(iso.as_bytes()[7], b'-');
    assert_eq!(iso.as_bytes()[10], b'T');
    assert_eq!(iso.as_bytes()[13], b':');
    assert_eq!(iso.as_bytes()[16], b':');
    assert_eq!(iso.as_bytes()[19], b'Z');
    assert_eq!(&iso[0..2], "20");
}

#[test]
fn random_shapes_have_expected_ranges() {
    for _ in 0..32 {
        let int: i64 = resolve_dynamic("$randomInt")
            .expect("known dynamic")
            .value
            .parse()
            .expect("integer");
        assert!((0..=1000).contains(&int), "randomInt out of range: {int}");

        let float: f64 = resolve_dynamic("$randomFloat")
            .expect("known dynamic")
            .value
            .parse()
            .expect("float");
        assert!(
            (0.0..1.0).contains(&float),
            "randomFloat out of range: {float}"
        );

        let string = resolve_dynamic("$randomString")
            .expect("known dynamic")
            .value;
        assert_eq!(string.len(), 8);
        assert!(
            string
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
            "randomString had unexpected characters: {string}"
        );

        let email = resolve_dynamic("$randomEmail")
            .expect("known dynamic")
            .value;
        let (local, domain) = email.split_once('@').expect("email shape");
        assert_eq!(local.len(), 8);
        assert_eq!(domain, "example.com");

        let ip = resolve_dynamic("$randomIP").expect("known dynamic").value;
        let octets: Vec<&str> = ip.split('.').collect();
        assert_eq!(octets.len(), 4, "ip shape: {ip}");
        assert_eq!((octets[0], octets[1]), ("192", "168"));
        for octet in &octets[2..] {
            let n: u16 = octet.parse().expect("octet");
            assert!(n <= 255, "octet out of range: {ip}");
        }

        let port: u16 = resolve_dynamic("$randomPort")
            .expect("known dynamic")
            .value
            .parse()
            .expect("port");
        assert!(port >= 1024, "port below range: {port}");

        let bytes = resolve_dynamic("$randomBytes")
            .expect("known dynamic")
            .value;
        assert_eq!(bytes.len(), 16, "randomBytes should be 8 hex bytes");
        assert!(bytes.chars().all(|c| c.is_ascii_hexdigit()), "{bytes}");
    }
}

#[test]
fn postman_compat_and_extension_flags_differ() {
    for name in [
        "$guid",
        "$randomUUID",
        "$timestamp",
        "$isoTimestamp",
        "$randomInt",
        "$randomFloat",
        "$randomString",
        "$randomEmail",
        "$randomIP",
    ] {
        let dynamic = resolve_dynamic(name).expect("known dynamic");
        assert!(!dynamic.extension, "{name} should not be an extension");
    }

    for name in ["$uuid", "$timestampMs", "$randomPort", "$randomBytes"] {
        let dynamic = resolve_dynamic(name).expect("known dynamic");
        assert!(dynamic.extension, "{name} should be an extension");
    }
}

#[test]
fn unknown_dynamic_is_reported_and_preserved() {
    let scopes = stack();
    let result = interpolate("{{$foo}}", &scopes);
    assert_eq!(result.text, "{{$foo}}");
    assert_eq!(result.unknown_dynamic, vec!["$foo".to_string()]);
    assert!(result.unresolved.is_empty());
    assert_eq!(resolve_dynamic("$foo"), Err(DynamicError::UnknownDynamic));

    // Mixed with a resolvable dynamic variable and literal text.
    let result = interpolate("{{$foo}} and {{$timestamp}}", &scopes);
    assert!(result.text.starts_with("{{$foo}} and "));
    assert_eq!(result.unknown_dynamic, vec!["$foo".to_string()]);
}

#[test]
fn dynamic_variables_interpolate_inside_text() {
    let scopes = stack();
    let result = interpolate("id={{$guid}}", &scopes);
    let rendered = result.text.strip_prefix("id=").expect("prefix");
    assert!(uuid::Uuid::parse_str(rendered).is_ok());
    assert!(result.is_fully_resolved());
}

#[test]
fn scope_of_reports_the_winning_layer_per_key() {
    let mut scopes = stack();
    scopes.set(Scope::Globals, "shared", "g");
    scopes.set(Scope::Collection, "only_collection", "c");
    scopes.set(Scope::Environment, "only_environment", "e");

    assert_eq!(scopes.scope_of("shared"), Some(Scope::Globals));
    assert_eq!(scopes.scope_of("only_collection"), Some(Scope::Collection));
    assert_eq!(
        scopes.scope_of("only_environment"),
        Some(Scope::Environment)
    );
    assert_eq!(scopes.scope_of("absent"), None);

    // A higher layer takes over, then hands back on unset.
    scopes.set(Scope::Local, "shared", "l");
    assert_eq!(scopes.scope_of("shared"), Some(Scope::Local));
    scopes.unset(Scope::Local, "shared");
    assert_eq!(scopes.scope_of("shared"), Some(Scope::Globals));
}

#[test]
fn clear_empties_one_layer_only() {
    let mut scopes = stack();
    scopes.set(Scope::Local, "a", "1");
    scopes.set(Scope::Globals, "b", "2");

    scopes.clear(Scope::Local);
    assert_eq!(scopes.get("a"), None);
    assert_eq!(scopes.get("b"), Some("2"));
    assert_eq!(scopes.scope_of("b"), Some(Scope::Globals));
}
