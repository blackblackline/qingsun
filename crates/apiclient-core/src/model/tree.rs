//! Flattening a collection tree into the rows a sidebar shows.
//!
//! A collection is a tree: folders hold requests and other folders. A sidebar is
//! a list. This module owns the mapping between them, and it lives in core
//! rather than the view because the same flattening decides two other things:
//!
//! - which request a row index refers to (a click gives a row, not an id)
//! - what a collection run visits, in what order
//!
//! Those three must agree. A sidebar that shows a folder's request at row 3
//! while the runner treats it as unreachable is the bug that motivated this
//! module: `run_collection` walked only top-level requests, and the sidebar
//! silently hid everything else, so a folder's requests could not be seen or
//! run at all.
//!
//! Flattening is depth-first in document order, which is the order a user reads
//! and the order a run should follow.

use uuid::Uuid;

use crate::model::{Collection, CollectionItem, Folder, Request};

/// What a row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeKind {
    Folder,
    Request,
}

/// One row of the flattened tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    /// Nesting depth; 0 for a top-level item.
    pub depth: usize,
    pub name: String,
    pub kind: TreeKind,
    /// The item's own id, so a row can be located after the tree moves.
    pub id: Uuid,
    /// For a request, its index in the flattened request order — the same index
    /// `Collection::requests` and a click handler both use. `None` for a folder.
    pub request_index: Option<usize>,
    /// For a folder, whether it has children worth expanding.
    pub has_children: bool,
}

impl TreeEntry {
    /// `true` for a request row.
    pub fn is_request(&self) -> bool {
        self.kind == TreeKind::Request
    }
}

/// Flattens `collection` depth-first, in document order.
///
/// Every item appears, including folders, so the view does not have to know the
/// tree's shape. A request's `request_index` counts only requests, which is what
/// [`Collection::requests`] returns and what a click handler resolves.
pub fn flatten(collection: &Collection) -> Vec<TreeEntry> {
    let mut entries = Vec::new();
    let mut request_index = 0usize;
    walk(&collection.items, 0, &mut entries, &mut request_index);
    entries
}

fn walk(
    items: &[CollectionItem],
    depth: usize,
    entries: &mut Vec<TreeEntry>,
    request_index: &mut usize,
) {
    for item in items {
        match item {
            CollectionItem::Folder(folder) => {
                entries.push(TreeEntry {
                    depth,
                    name: folder.name.clone(),
                    kind: TreeKind::Folder,
                    id: folder.id,
                    request_index: None,
                    has_children: !folder.items.is_empty(),
                });
                walk(&folder.items, depth + 1, entries, request_index);
            }
            CollectionItem::Request(request) => {
                entries.push(TreeEntry {
                    depth,
                    name: request.name.clone(),
                    kind: TreeKind::Request,
                    id: request.id,
                    request_index: Some(*request_index),
                    has_children: false,
                });
                *request_index += 1;
            }
        }
    }
}

/// Every request in `collection`, depth-first.
///
/// This is what a collection run visits. Kept here beside [`flatten`] so the two
/// orders cannot drift: a run that skipped a folder while the sidebar showed it
/// is exactly the inconsistency this module exists to prevent.
pub fn all_requests(collection: &Collection) -> Vec<&Request> {
    fn walk<'a>(items: &'a [CollectionItem], out: &mut Vec<&'a Request>) {
        for item in items {
            match item {
                CollectionItem::Folder(folder) => walk(&folder.items, out),
                CollectionItem::Request(request) => out.push(request),
            }
        }
    }
    let mut out = Vec::new();
    walk(&collection.items, &mut out);
    out
}

/// Every folder in `collection`, depth-first.
pub fn all_folders(collection: &Collection) -> Vec<&Folder> {
    fn walk<'a>(items: &'a [CollectionItem], out: &mut Vec<&'a Folder>) {
        for item in items {
            if let CollectionItem::Folder(folder) = item {
                out.push(folder);
                walk(&folder.items, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(&collection.items, &mut out);
    out
}

/// The folder chain leading to `request_id`, outermost first.
///
/// What `resolve_auth` needs: the innermost folder that configures auth wins.
/// Empty when the request sits at the top level.
pub fn folder_chain_for(collection: &Collection, request_id: Uuid) -> Vec<&Folder> {
    fn walk<'a>(
        items: &'a [CollectionItem],
        target: Uuid,
        path: &mut Vec<&'a Folder>,
    ) -> Option<Vec<&'a Folder>> {
        for item in items {
            match item {
                CollectionItem::Folder(folder) => {
                    path.push(folder);
                    if let Some(found) = walk(&folder.items, target, path) {
                        return Some(found);
                    }
                    path.pop();
                }
                CollectionItem::Request(request) => {
                    if request.id == target {
                        return Some(path.clone());
                    }
                }
            }
        }
        None
    }
    let mut path = Vec::new();
    walk(&collection.items, request_id, &mut path).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Folder, Request};

    fn request(name: &str) -> CollectionItem {
        CollectionItem::Request(Request::new(name))
    }

    fn folder(name: &str, items: Vec<CollectionItem>) -> CollectionItem {
        let mut folder = Folder::new(name);
        folder.items = items;
        CollectionItem::Folder(folder)
    }

    /// top-request
    /// folder A
    ///   request a1
    ///   folder B
    ///     request b1
    /// folder C (empty)
    fn tree() -> Collection {
        let mut collection = Collection::new("树");
        collection.items = vec![
            request("top-request"),
            folder("A", vec![request("a1"), folder("B", vec![request("b1")])]),
            folder("C", Vec::new()),
        ];
        collection
    }

    #[test]
    fn flattening_is_depth_first_in_document_order() {
        let names: Vec<String> = flatten(&tree())
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        assert_eq!(
            names,
            vec!["top-request", "A", "a1", "B", "b1", "C"],
            "the order a user reads the tree is the order the run follows"
        );
    }

    #[test]
    fn folders_carry_the_depth_and_requests_count_only_requests() {
        let entries = flatten(&tree());

        let folder_a = entries.iter().find(|entry| entry.name == "A").expect("A");
        assert_eq!(folder_a.depth, 0);
        assert_eq!(folder_a.kind, TreeKind::Folder);
        assert_eq!(folder_a.request_index, None, "a folder is not a request");
        assert!(folder_a.has_children);

        let nested = entries.iter().find(|entry| entry.name == "b1").expect("b1");
        assert_eq!(nested.depth, 2, "a1 is at 1, b1 one folder deeper");
        assert_eq!(
            nested.request_index,
            Some(2),
            "requests are numbered in tree order: top-request, a1, b1"
        );
    }

    #[test]
    fn the_request_indices_match_collection_requests() {
        // The sidebar resolves a click by this index, so it must agree with the
        // order `Collection::requests` returns.
        let collection = tree();
        let flattened: Vec<usize> = flatten(&collection)
            .iter()
            .filter_map(|entry| entry.request_index)
            .collect();
        assert_eq!(flattened, vec![0, 1, 2]);
        assert_eq!(
            collection.requests().len(),
            3,
            "both sides count the same three requests"
        );
    }

    #[test]
    fn an_empty_collection_flattens_to_nothing() {
        assert!(flatten(&Collection::new("空")).is_empty());
    }

    #[test]
    fn an_empty_folder_is_marked_as_having_nothing_to_expand() {
        let entries = flatten(&tree());
        let folder_c = entries.iter().find(|entry| entry.name == "C").expect("C");
        assert!(!folder_c.has_children, "an expand arrow would open nothing");
    }

    #[test]
    fn all_requests_visits_inside_folders() {
        // The defect this fixes: a run once walked only top-level requests, so a
        // folder's requests were never sent.
        let collection = tree();
        let names: Vec<String> = all_requests(&collection)
            .iter()
            .map(|request| request.name.clone())
            .collect();
        assert_eq!(names, vec!["top-request", "a1", "b1"]);
    }

    #[test]
    fn all_folders_lists_every_level() {
        let names: Vec<String> = all_folders(&tree())
            .iter()
            .map(|folder| folder.name.clone())
            .collect();
        assert_eq!(names, vec!["A", "B", "C"]);
    }

    #[test]
    fn the_folder_chain_runs_outermost_first() {
        let collection = tree();
        let b1 = all_requests(&collection)
            .into_iter()
            .find(|request| request.name == "b1")
            .expect("b1")
            .id;

        let chain: Vec<String> = folder_chain_for(&collection, b1)
            .iter()
            .map(|folder| folder.name.clone())
            .collect();
        assert_eq!(
            chain,
            vec!["A", "B"],
            "resolve_auth reads the innermost last"
        );
    }

    #[test]
    fn a_top_level_request_has_no_folder_chain() {
        let collection = tree();
        let top = all_requests(&collection)
            .into_iter()
            .find(|request| request.name == "top-request")
            .expect("top")
            .id;

        assert!(folder_chain_for(&collection, top).is_empty());
    }

    #[test]
    fn an_unknown_request_has_no_chain() {
        assert!(folder_chain_for(&tree(), Uuid::new_v4()).is_empty());
    }

    #[test]
    fn a_request_row_reports_itself_as_a_request() {
        let entries = flatten(&tree());
        assert!(
            entries
                .iter()
                .find(|e| e.name == "a1")
                .expect("a1")
                .is_request()
        );
        assert!(
            !entries
                .iter()
                .find(|e| e.name == "A")
                .expect("A")
                .is_request()
        );
    }
}
