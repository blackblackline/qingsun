//! Turning the cookies a response carried into rows the panel shows.
//!
//! Cookies are captured on every exchange already (`Response::cookies`), but
//! nothing displayed them, so a session cookie was invisible unless the user
//! opened the raw headers and read `Set-Cookie` by hand.
//!
//! The rows keep the cookie's name and value only. Attributes such as `Path`,
//! `Domain`, `Expires` and `HttpOnly` are not modelled: this is a viewer, not a
//! cookie jar, and a half-parsed attribute list would be read as authoritative
//! when it is not.

use apiclient_core::model::{KeyValue, Response};
use slint::SharedString;

use crate::ui::ParamRow;

/// The rows the cookies panel shows for `response`.
///
/// A response with no cookies yields no rows; the panel renders its own empty
/// message rather than a blank table, so "no cookies" is distinguishable from
/// "the panel is broken".
pub fn cookie_rows(response: &Response) -> Vec<ParamRow> {
    response
        .cookies
        .iter()
        .map(|cookie| ParamRow {
            key: SharedString::from(cookie.key.as_str()),
            value: SharedString::from(cookie.value.as_str()),
            enabled: true,
        })
        .collect()
}

/// How many cookies the response carried, for the panel's tab badge.
pub fn count(response: Option<&Response>) -> usize {
    response.map(|response| response.cookies.len()).unwrap_or(0)
}

/// A cookie as `Name=Value`, for a copy-to-clipboard action.
///
/// The pair form is what a `Cookie` request header takes, which is the one
/// thing a user does with a cookie they have just inspected.
pub fn as_header_pair(cookie: &KeyValue) -> String {
    format!("{}={}", cookie.key, cookie.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response_with(cookies: Vec<KeyValue>) -> Response {
        Response {
            cookies,
            ..Response::default()
        }
    }

    #[test]
    fn response_cookies_become_rows() {
        let response = response_with(vec![KeyValue::new("session", "abc")]);
        let rows = cookie_rows(&response);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "session");
        assert_eq!(rows[0].value, "abc");
    }

    #[test]
    fn several_cookies_keep_their_order() {
        let response = response_with(vec![KeyValue::new("a", "1"), KeyValue::new("b", "2")]);
        let rows = cookie_rows(&response);

        assert_eq!(rows[0].key, "a");
        assert_eq!(rows[1].key, "b");
    }

    #[test]
    fn a_response_with_no_cookies_yields_no_rows() {
        let response = response_with(Vec::new());
        assert!(cookie_rows(&response).is_empty());
    }

    #[test]
    fn a_cookie_with_an_empty_value_still_appears() {
        // `Set-Cookie: name=` is a real thing: clearing a cookie sends an empty
        // value, and hiding the row would make the clear look like a no-op.
        let response = response_with(vec![KeyValue::new("session", "")]);
        let rows = cookie_rows(&response);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "session");
        assert_eq!(rows[0].value, "");
    }

    #[test]
    fn the_count_matches_the_rows() {
        let response = response_with(vec![KeyValue::new("a", "1")]);
        assert_eq!(count(Some(&response)), 1);
        assert_eq!(count(None), 0);
    }

    #[test]
    fn a_cookie_renders_as_a_header_pair() {
        let cookie = KeyValue::new("session", "abc");
        assert_eq!(as_header_pair(&cookie), "session=abc");
    }

    #[test]
    fn every_row_is_enabled() {
        // The panel is read-only; an `enabled` flag would suggest the user can
        // switch a cookie off, which they cannot.
        let response = response_with(vec![KeyValue::new("a", "1")]);
        assert!(cookie_rows(&response)[0].enabled);
    }
}
