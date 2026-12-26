//! Auth resolution across the collection → folder → request chain.
//!
//! A request does not always carry its own credentials. Postman's default is
//! `inherit`: the collection holds one Bearer token and every request in it
//! says "use whatever is above me". Reading `request.auth` alone therefore
//! misreads most real collections — the request looks unauthenticated while
//! the collection clearly is authenticated.
//!
//! This module owns the one rule that decides whose credentials apply, so the
//! HTTP pipeline, the GUI and the Postman importer cannot disagree about it.
//!
//! Two distinctions carry the whole design:
//!
//! 1. **`Auth::None` is not `Auth::Inherit`.** `None` means "send this request
//!    without credentials, even though something above me is configured" — the
//!    case of a public endpoint inside an otherwise authenticated collection.
//!    `Inherit` means "use whatever is above me". Collapsing them would take
//!    away the user's ability to say "anonymously, here".
//! 2. **A missing `auth` also inherits.** Postman writes requests without an
//!    `auth` key when the collection supplies one; treating that absence as
//!    `None` would silently strip credentials from the majority of imported
//!    requests.

use crate::model::collection::{Collection, Folder};
use crate::model::request::{Auth, Request};

/// The credentials a request actually sends with.
///
/// `folders` is the chain from the outermost folder to the innermost one; the
/// innermost match wins, which is what "the nearest scope above me" means.
pub fn resolve_auth(request: &Request, folders: &[&Folder], collection: &Collection) -> Auth {
    // An explicit request-level setting always decides — including `None`,
    // which is how a public endpoint opts out of an authenticated collection.
    match &request.auth {
        Some(Auth::Inherit) | None => {}
        Some(explicit) => return explicit.clone(),
    }

    // Walk outward: the closest folder that configures auth wins.
    for folder in folders.iter().rev() {
        if let Some(auth) = &folder.auth {
            // A folder may itself inherit; that is not a configuration, so
            // keep looking rather than stopping on it.
            if !matches!(auth, Auth::Inherit) {
                return auth.clone();
            }
        }
    }

    match &collection.auth {
        Some(auth) if !matches!(auth, Auth::Inherit) => auth.clone(),
        _ => Auth::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::request::SecretRef;

    fn bearer(reference: &str) -> Auth {
        Auth::Bearer {
            token: SecretRef::new(reference),
        }
    }

    fn basic(user: &str, reference: &str) -> Auth {
        Auth::Basic {
            username: user.to_string(),
            password: SecretRef::new(reference),
        }
    }

    #[test]
    fn a_request_level_auth_wins_over_everything() {
        let mut collection = Collection::new("c");
        collection.auth = Some(bearer("col"));
        let mut request = Request::new("r");
        request.auth = Some(bearer("req"));
        let folder = Folder::new("f");

        assert_eq!(
            resolve_auth(&request, &[&folder], &collection),
            bearer("req")
        );
    }

    #[test]
    fn inherit_falls_through_to_the_nearest_folder() {
        let mut collection = Collection::new("c");
        collection.auth = Some(bearer("col"));
        let mut outer = Folder::new("outer");
        outer.auth = Some(basic("outer-user", "outer-pw"));
        let mut inner = Folder::new("inner");
        inner.auth = Some(basic("inner-user", "inner-pw"));
        let mut request = Request::new("r");
        request.auth = Some(Auth::Inherit);

        // `folders` runs outermost → innermost, so the innermost match wins.
        assert_eq!(
            resolve_auth(&request, &[&outer, &inner], &collection),
            basic("inner-user", "inner-pw")
        );
    }

    #[test]
    fn inherit_skips_a_folder_that_only_inherits() {
        let mut collection = Collection::new("c");
        collection.auth = Some(bearer("col"));
        let mut outer = Folder::new("outer");
        outer.auth = Some(basic("outer-user", "outer-pw"));
        let mut inner = Folder::new("inner");
        inner.auth = Some(Auth::Inherit);
        let mut request = Request::new("r");
        request.auth = Some(Auth::Inherit);

        // The inner folder configures nothing of its own, so the outer one is
        // still the nearest real configuration.
        assert_eq!(
            resolve_auth(&request, &[&outer, &inner], &collection),
            basic("outer-user", "outer-pw")
        );
    }

    #[test]
    fn inherit_reaches_the_collection_when_no_folder_configures_auth() {
        let mut collection = Collection::new("c");
        collection.auth = Some(bearer("col"));
        let mut request = Request::new("r");
        request.auth = Some(Auth::Inherit);

        assert_eq!(resolve_auth(&request, &[], &collection), bearer("col"));
    }

    #[test]
    fn inherit_with_no_parent_auth_resolves_to_none() {
        let collection = Collection::new("c");
        let mut request = Request::new("r");
        request.auth = Some(Auth::Inherit);

        assert_eq!(resolve_auth(&request, &[], &collection), Auth::None);
    }

    #[test]
    fn an_explicit_none_is_not_inheritance() {
        let mut collection = Collection::new("c");
        collection.auth = Some(bearer("col"));
        let mut request = Request::new("r");
        request.auth = Some(Auth::None);

        // "Anonymously, here" must survive a collection that authenticates.
        assert_eq!(resolve_auth(&request, &[], &collection), Auth::None);
    }

    #[test]
    fn a_missing_request_auth_also_inherits() {
        let mut collection = Collection::new("c");
        collection.auth = Some(bearer("col"));
        let request = Request::new("r"); // auth: None, never configured

        // Postman omits `auth` on requests that use the collection's; treating
        // absence as "no auth" would strip credentials from most imports.
        assert_eq!(resolve_auth(&request, &[], &collection), bearer("col"));
    }
}
