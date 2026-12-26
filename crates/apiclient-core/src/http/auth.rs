//! Credential injection: turns [`Auth`] into headers and query parameters.
//!
//! Injection happens **before** interpolation and before the URL is assembled,
//! so an auth value is never re-scanned for `{{...}}` placeholders.
//!
//! Rule enforced here: a script (or the user) that already set `Authorization`
//! wins — auth never overwrites it. The comparison is ASCII-case-insensitive.

use crate::model::{Auth, AuthLocation, KeyValue, SecretRef};

/// Header that carries every scheme-based credential.
const AUTHORIZATION: &str = "Authorization";

/// Resolves a credential reference to its secret value.
pub type SecretLookup<'a> = &'a dyn Fn(&SecretRef) -> Option<String>;

/// Applies `auth` to the outgoing header and query rows, in place.
///
/// * `Bearer` / `Basic` write the `Authorization` header.
/// * `ApiKey` writes either a header or a query row, according to
///   [`AuthLocation`], replacing an existing row of the same name instead of
///   duplicating it.
/// * An `Authorization` row that already carries a non-empty value is treated as
///   authoritative and nothing is injected at all.
/// * A credential the `secrets` lookup cannot resolve leaves the request
///   unauthenticated; the parameter list keeps the request shape predictable.
pub fn apply_auth(
    headers: &mut Vec<KeyValue>,
    params: &mut Vec<KeyValue>,
    auth: &Auth,
    secrets: SecretLookup<'_>,
) {
    if authorization_is_set(headers) {
        return;
    }

    match auth {
        Auth::None => {}
        // `Inherit` should have been resolved before reaching this function:
        // `resolve_auth` walks the folder and collection chain and never
        // returns it. Reaching here means a caller skipped that step, and the
        // honest behaviour is to send no credentials rather than guess which
        // scope the user meant.
        Auth::Inherit => {}
        Auth::Basic { username, password } => {
            let Some(password) = secrets(password) else {
                return;
            };
            let encoded = base64_encode(format!("{username}:{password}").as_bytes());
            upsert_header(headers, AUTHORIZATION, format!("Basic {encoded}"));
        }
        Auth::Bearer { token } => {
            let Some(token) = secrets(token) else {
                return;
            };
            upsert_header(headers, AUTHORIZATION, format!("Bearer {token}"));
        }
        Auth::ApiKey {
            key,
            value,
            location,
        } => {
            if key.trim().is_empty() {
                return;
            }
            let Some(value) = secrets(value) else {
                return;
            };
            match location {
                AuthLocation::Header => upsert_header(headers, key, value),
                AuthLocation::Query => upsert_param(params, key, value),
            }
        }
    }
}

/// `true` when an enabled header already names `Authorization` with a real value.
fn authorization_is_set(headers: &[KeyValue]) -> bool {
    headers.iter().any(|header| {
        header.enabled
            && header.key.eq_ignore_ascii_case(AUTHORIZATION)
            && !header.value.trim().is_empty()
    })
}

/// Overwrites an existing enabled row of the same (case-insensitive) name, or appends one.
fn upsert_header(headers: &mut Vec<KeyValue>, key: &str, value: String) {
    if let Some(existing) = headers
        .iter_mut()
        .find(|header| header.enabled && header.key.eq_ignore_ascii_case(key))
    {
        existing.value = value;
        return;
    }
    headers.push(KeyValue::new(key, value));
}

/// Overwrites an existing enabled query row of the same name, or appends one.
fn upsert_param(params: &mut Vec<KeyValue>, key: &str, value: String) {
    if let Some(existing) = params
        .iter_mut()
        .find(|param| param.enabled && param.key == key)
    {
        existing.value = value;
        return;
    }
    params.push(KeyValue::new(key, value));
}

/// Standard base64 with `=` padding, enough for the `Basic` scheme.
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).copied().map_or(0, u32::from);
        let third = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (first << 16) | (second << 8) | third;

        out.push(ALPHABET[(triple >> 18) as usize & 0x3F] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 0x3F] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 0x3F] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 0x3F] as char
        } else {
            '='
        });
    }
    out
}
