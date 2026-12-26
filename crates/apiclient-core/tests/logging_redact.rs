//! Task 3c conformance tests: application logging and secret redaction.
//!
//! These were written before `apiclient_core::logging` existed (TDD red phase).
//! The first run fails at compile time with "unresolved import
//! `apiclient_core::logging`" — that is the red phase, not a bug in the tests.
//!
//! WARNING: `cargo` could not be executed in the session that authored these
//! tests (`bash.exe` aborts with "couldn't create signal pipe, Win32 error 5",
//! and every other command channel routes through the same binary). **Nothing
//! in this file has ever been observed to pass or fail.** See
//! `.superpowers/sdd/task-3c-report.md`.
//!
//! Everything that touches the file system writes into a uniquely named
//! `CARGO_TARGET_TMPDIR` subdirectory that removes itself, so the tests can run
//! in parallel and leave nothing behind.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use apiclient_core::logging::LogError;
use apiclient_core::logging::init_logging;
use apiclient_core::logging::redact::REDACTED;
use apiclient_core::logging::redact::Redactor;
use apiclient_core::model::KeyValue;

// ---------------------------------------------------------------------------
// Scratch directories
// ---------------------------------------------------------------------------

static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A throw-away directory that removes itself, so a failing assertion does not
/// leave debris behind on the machine.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        // Cargo provides this to integration-test processes at run time; the
        // system temp directory is only the fallback for a bare `rustc` run.
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let name = format!("logging-{label}-{}-{unique}-{stamp}", std::process::id());
        let root = base.join(name);
        fs::create_dir_all(&root).expect("scratch directory is created");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn join(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn header(key: &str, value: &str) -> KeyValue {
    KeyValue::new(key, value)
}

// ---------------------------------------------------------------------------
// Requirement 1: which header names are secret
// ---------------------------------------------------------------------------

/// The five names from the specification, in every casing a real client might
/// use. HTTP field names are case-insensitive, so matching them
/// case-sensitively would leak the very header this module exists to hide.
#[test]
fn sensitive_headers_are_recognized_case_insensitively() {
    for name in [
        "authorization",
        "cookie",
        "set-cookie",
        "x-api-key",
        "proxy-authorization",
    ] {
        let title_case = name
            .split('-')
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join("-");
        for spelling in [name.to_string(), name.to_uppercase(), title_case] {
            assert!(
                Redactor::is_sensitive_header(&spelling),
                "{spelling} must be treated as sensitive"
            );
        }
    }

    // Surrounding whitespace must not defeat the check: a header read from a
    // hand-edited collection file can carry it.
    assert!(Redactor::is_sensitive_header(" X-Api-Key "));
    assert!(Redactor::is_sensitive_header("\tAuthorization"));

    for name in [
        "accept",
        "content-type",
        "user-agent",
        "x-custom",
        "authorization-hint",
        "",
    ] {
        assert!(
            !Redactor::is_sensitive_header(name),
            "{name:?} must not be treated as sensitive"
        );
    }
}

// ---------------------------------------------------------------------------
// Requirement 2: header masking keeps everything else intact
// ---------------------------------------------------------------------------

/// Masking must be surgical: the value of a sensitive header becomes `***`, the
/// other headers keep their exact value, and the order of the list never moves
/// (it is rendered in the GUI and written back to the collection file).
#[test]
fn redact_headers_masks_sensitive_values_and_keeps_the_rest_in_order() {
    let redactor = Redactor::new(&[]);
    let headers = vec![
        header("Authorization", "Bearer super-secret-token"),
        header("Accept", "application/json"),
        header("Cookie", "session=abc123"),
        header("Content-Type", "text/plain"),
        header("X-Api-Key", "key-123"),
        header("Proxy-Authorization", "Basic Zm9vYmFy"),
        header("Set-Cookie", "sid=xyz; HttpOnly"),
    ];

    let redacted = redactor.redact_headers(&headers);

    assert_eq!(redacted.len(), headers.len(), "no header may be dropped");
    for (before, after) in headers.iter().zip(&redacted) {
        assert_eq!(before.key, after.key, "order and names must not change");
        assert_eq!(before.enabled, after.enabled);
        assert_eq!(before.secret, after.secret);
        if Redactor::is_sensitive_header(&before.key) {
            assert_eq!(after.value, REDACTED, "{} must be masked", before.key);
        } else {
            assert_eq!(
                after.value, before.value,
                "{} must pass through",
                before.key
            );
        }
    }

    // The point of the whole exercise: no fragment of a secret value survives.
    let rendered: String = redacted
        .iter()
        .map(|entry| format!("{}: {}\n", entry.key, entry.value))
        .collect();
    for leak in [
        "super-secret-token",
        "session=abc123",
        "key-123",
        "Zm9vYmFy",
        "sid=xyz",
    ] {
        assert!(!rendered.contains(leak), "{leak} leaked into the log line");
    }

    // The input is borrowed, not consumed: redaction must never mutate the
    // request that is about to be sent.
    assert_eq!(headers[0].value, "Bearer super-secret-token");
}

// ---------------------------------------------------------------------------
// Requirement 3: sensitive query values
// ---------------------------------------------------------------------------

#[test]
fn redact_text_masks_sensitive_query_values_and_keeps_other_parameters() {
    let redactor = Redactor::new(&[]);

    // The exact example from the specification.
    let given = "https://x/y?token=abc&page=1";
    assert_eq!(redactor.redact_text(given), "https://x/y?token=***&page=1");

    // Several sensitive parameters mixed with ordinary ones: order preserved,
    // only the secret values replaced.
    let given = "https://api.example.com/v1/items?page=2&api_key=K&access_token=T&size=50";
    let expected = "https://api.example.com/v1/items?page=2&api_key=***&access_token=***&size=50";
    assert_eq!(redactor.redact_text(given), expected);

    // Nothing sensitive present: byte-for-byte unchanged.
    let given = "https://x/y?page=1&size=2";
    assert_eq!(redactor.redact_text(given), given);

    // A parameter whose *name* merely contains a sensitive word is not a
    // credential and must survive: over-redaction destroys debuggability.
    let given = "https://x/y?monkey=1&keyword=2&turkeys=3&passwords=4";
    assert_eq!(redactor.redact_text(given), given);

    // All six specified names, as written and upper-cased.
    for name in [
        "token",
        "key",
        "secret",
        "password",
        "access_token",
        "api_key",
    ] {
        let lower = format!("https://x/y?{name}=value&page=1");
        let lower_expected = format!("https://x/y?{name}=***&page=1");
        assert_eq!(redactor.redact_text(&lower), lower_expected, "{name}");

        let upper = name.to_uppercase();
        let upper_url = format!("https://x/y?{upper}=value&page=1");
        let upper_expected = format!("https://x/y?{upper}=***&page=1");
        assert_eq!(
            redactor.redact_text(&upper_url),
            upper_expected,
            "{upper} must be masked too"
        );
    }
}

/// A URL inside a larger log line (a request line, an error message) is masked
/// without disturbing its surroundings.
#[test]
fn redact_text_masks_a_url_embedded_in_a_log_line() {
    let redactor = Redactor::new(&[]);

    let given = "GET https://x/y?token=abc&page=1 HTTP/1.1";
    assert_eq!(
        redactor.redact_text(given),
        "GET https://x/y?token=***&page=1 HTTP/1.1"
    );

    let given = "request failed: https://x/y?token=abc&page=1 (timeout)";
    assert_eq!(
        redactor.redact_text(given),
        "request failed: https://x/y?token=***&page=1 (timeout)"
    );
}

/// The same rule applies to a bare `name=value` fragment, because that is how a
/// form body or a query is logged when it is not wrapped in a URL.
#[test]
fn redact_text_masks_parameter_pairs_outside_a_url() {
    let redactor = Redactor::new(&[]);

    let given = "form body: user=ann&password=hunter2&token=t0k";
    let expected = "form body: user=ann&password=***&token=***";
    assert_eq!(redactor.redact_text(given), expected);

    // Prose is not a parameter list: a colon is not an assignment, an empty
    // value has nothing to hide, and a harmless name is left alone.
    for prose in [
        "Authorization: Bearer abcdef",
        "the cache key= was empty",
        "user=ann",
    ] {
        assert_eq!(redactor.redact_text(prose), prose);
    }
}

/// A truncated log line can leave a quote unclosed. Falling back to "not a
/// quoted value" would then log the credential verbatim, so an unterminated
/// quote masks to the end of the token instead.
///
/// The structural rule keys off `name=value`, so this is written in query / form
/// shape. A JSON fragment (`"password": "..."`) is *not* covered structurally:
/// only a registered secret literal hides it. See the report.
#[test]
fn an_unterminated_quote_still_masks_the_value() {
    let redactor = Redactor::new(&[]);

    let given = "GET /login?user=ann&password=\"hunter2";
    let redacted = redactor.redact_text(given);
    assert!(
        !redacted.contains("hunter2"),
        "an unclosed quote must not leak the value: {redacted}"
    );
    assert_eq!(redacted, "GET /login?user=ann&password=\"***");

    // A closed quoted value keeps its quotes and hides its content.
    let given = "?token=\"abc\"&page=1";
    let redacted = redactor.redact_text(given);
    assert_eq!(redacted, "?token=\"***\"&page=1");
    assert!(!redacted.contains("abc"));
}

// ---------------------------------------------------------------------------
// Requirement 4: registered secret literals, anywhere
// ---------------------------------------------------------------------------

/// A secret value registered with the redactor is removed from the text no
/// matter where it appears: path segment, header line, body fragment, tail. This
/// is the last line of defence for a credential that ended up somewhere nobody
/// expected (a URL matcher, a template, a script error).
#[test]
fn registered_secret_literals_are_replaced_anywhere_in_the_text() {
    let secret = "s3cr3t-literal-value";
    let redactor = Redactor::new(&[secret.to_string()]);

    let text = format!(
        "GET https://x/y/{secret}/items?page=1\n\
         X-Custom: {secret}\n\
         body: {{\"credential\":\"{secret}\"}}\n\
         tail:{secret}"
    );

    let redacted = redactor.redact_text(&text);
    assert!(
        !redacted.contains(secret),
        "the literal must not survive anywhere: {redacted}"
    );
    assert_eq!(
        redacted.matches(REDACTED).count(),
        4,
        "each of the four occurrences must be masked exactly once: {redacted}"
    );
    assert!(redacted.contains("https://x/y/***/items"));
    assert!(
        redacted.contains("?page=1"),
        "the harmless parameter survives"
    );
}

/// Two registered secrets where one is a prefix of the other: the longer one has
/// to win, otherwise `abc` eats the front of `abc123` and leaves `123` behind —
/// still a leak.
#[test]
fn a_longer_secret_is_replaced_before_its_own_prefix() {
    let redactor = Redactor::new(&["abc".to_string(), "abc123".to_string()]);

    assert_eq!(
        redactor.redact_text("abc123"),
        REDACTED,
        "the tail of a partially replaced secret must not survive"
    );
    assert_eq!(redactor.redact_text("abc"), REDACTED);
    assert_eq!(
        redactor.redact_text("first=abc second=abc123"),
        "first=*** second=***"
    );
}

// ---------------------------------------------------------------------------
// Requirement 5: empty secrets are inert
// ---------------------------------------------------------------------------

/// An unset credential is usually an empty string. Replacing it would insert
/// `***` between every character and destroy the log, so empty (and
/// whitespace-only) values must be ignored entirely.
#[test]
fn empty_secret_values_do_not_rewrite_the_text() {
    let text = "GET https://x/y?page=1";
    let redactor = Redactor::new(&[String::new(), String::from("   ")]);
    assert_eq!(
        redactor.redact_text(text),
        text,
        "an empty secret must not turn every gap into ***"
    );

    // A real secret next to an empty one still does its job, and nothing else
    // in the text is touched.
    let mixed = Redactor::new(&[String::new(), String::from("real-secret")]);
    let quiet = "nothing sensitive here";
    assert_eq!(mixed.redact_text(quiet), quiet);
    assert_eq!(
        mixed.redact_text("header value real-secret and more"),
        "header value *** and more"
    );
}

// ---------------------------------------------------------------------------
// Requirement 6: the file subscriber
// ---------------------------------------------------------------------------

/// `init_logging` must create a daily-rotated log file in the directory it is
/// given, name it for the day, deliver records to it, and keep the guard's
/// flush on drop working.
///
/// This is the only test that installs the process-wide subscriber, and it also
/// covers the second-install case, because `tracing` allows exactly one global
/// default per process while cargo runs the tests in this file concurrently.
#[test]
fn init_logging_writes_a_daily_file_and_refuses_a_second_subscriber() {
    let scratch = Scratch::new("daily");
    let guard = init_logging(scratch.path()).expect("a writable directory yields a subscriber");

    // Only one global subscriber may exist: the second attempt is a programming
    // error the caller should see, not a panic inside a logging library.
    let second = Scratch::new("second");
    let refused = init_logging(second.path());
    assert!(
        matches!(&refused, Err(LogError::AlreadyInitialized { .. })),
        "a second global subscriber must be reported as AlreadyInitialized"
    );

    // `error!` rather than `info!`: the default filter is `info`, but `RUST_LOG`
    // may be set in the environment running the suite, and this assertion is
    // about the file writer, not about the level filter.
    tracing::error!(target: "apiclient_test", "logging smoke test marker");
    drop(guard);

    let mut files: Vec<PathBuf> = fs::read_dir(scratch.path())
        .expect("the log directory is readable")
        .map(|entry| entry.expect("the directory entry is readable").path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    assert_eq!(files.len(), 1, "exactly one daily file, found {files:?}");

    let file_name = files[0].file_name().expect("the log file has a name");
    let name = file_name.to_string_lossy().into_owned();
    assert!(
        name.starts_with("apiclient"),
        "the configured prefix must survive into the file name: {name}"
    );

    // Daily rotation, so the name carries the day the file belongs to. The
    // neighbouring days are accepted as well, which keeps the test honest about
    // the rotation clock without depending on a date crate.
    let days = utc_days();
    assert!(
        days.iter().any(|day| name.contains(day.as_str())),
        "the file must be named for the day: {name} (expected one of {days:?})"
    );

    let contents = fs::read_to_string(&files[0]).expect("the log file is text");
    assert!(
        contents.contains("logging smoke test marker"),
        "the record must reach the file, not just the level filter: {contents:?}"
    );
}

/// A path that cannot be a log directory is reported, not panicked on: logging
/// failures must never take the application down. The path is validated before
/// the global subscriber is touched, so this test does not race the one above.
#[test]
fn an_unusable_log_directory_is_reported() {
    let scratch = Scratch::new("init-blocked");
    let blocked = scratch.join("occupied-by-a-file");
    let payload: &[u8] = b"not a directory";
    fs::write(&blocked, payload).expect("the fixture is written");

    let error = init_logging(&blocked).expect_err("a regular file is not a log directory");
    assert!(
        matches!(&error, LogError::Directory { .. }),
        "expected LogError::Directory, got {error:?}"
    );
    assert!(
        !error.to_string().is_empty(),
        "the error must explain itself to the user"
    );

    // The blocker is untouched and nothing was created next to it.
    assert!(blocked.is_file());
    assert_eq!(fs::read(&blocked).expect("readable"), payload.to_vec());
}

// ---------------------------------------------------------------------------
// UTC day helper (no date crate in the dependency set)
// ---------------------------------------------------------------------------

/// `YYYY-MM-DD` for yesterday, today and tomorrow in UTC.
fn utc_days() -> [String; 3] {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let day = (seconds / 86_400) as i64;
    [
        civil_from_days(day - 1),
        civil_from_days(day),
        civil_from_days(day + 1),
    ]
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to `YYYY-MM-DD`.
///
/// Written out step by step rather than in one nested expression: an `if`
/// expression followed by a binary operator does not parse the way this
/// arithmetic reads.
fn civil_from_days(days_since_epoch: i64) -> String {
    let shifted = days_since_epoch + 719_468;
    let era_base = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    };
    let era = era_base / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

// ------------------------------------------------- auth token at the wire (M1.2)

/// A token handed to the auth editor must not survive a redacted line.
///
/// The auth editor is the one place a user pastes a plaintext credential, so
/// it is the one place a stray `println!` or log call would leak it. The
/// registered-secret rule is the backstop: every value the store holds goes
/// through `snapshot_secrets`, and every log line goes through the redactor.
#[test]
fn an_auth_token_is_masked_in_a_log_line() {
    let token = "auth-token-do-not-leak";
    let redactor = Redactor::new(&[token.to_string()]);

    let line = format!("POST /login -> Authorization: Bearer {token}");
    let masked = redactor.redact_text(&line);

    assert!(
        !masked.contains(token),
        "the token survived redaction: {masked}"
    );
    assert!(masked.contains("/login"), "non-sensitive text must survive");
}

/// An `Authorization` header is masked structurally, without registering the
/// value — the header name alone is enough.
#[test]
fn an_authorization_header_is_masked_without_being_registered() {
    let redactor = Redactor::new(&[]);
    let headers = vec![
        header("Authorization", "Bearer never-registered"),
        header("Accept", "application/json"),
    ];

    let masked = redactor.redact_headers(&headers);

    assert_eq!(masked[0].value, "***");
    assert_eq!(
        masked[1].value, "application/json",
        "an ordinary header must pass through"
    );
}
