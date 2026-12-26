//! Collection-side model: the recursive folder/request tree.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::request::{Auth, KeyValue, Request};

/// A folder inside a collection tree.
///
/// Folders carry scripts because script chaining is collection → folder →
/// request; a folder that could not hold a script would silently drop the
/// middle level of that chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub pre_request_script: Option<String>,
    #[serde(default)]
    pub post_response_script: Option<String>,
    /// Credentials for everything in this folder; `None` means this folder
    /// configures nothing of its own, not that it disables authentication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default)]
    pub items: Vec<CollectionItem>,
}

impl Folder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            pre_request_script: None,
            post_response_script: None,
            auth: None,
            items: Vec::new(),
        }
    }
}

/// One node of a collection tree.
///
/// Tagged internally with `"type"`, matching the `.apicollection.json` format
/// in design §3.4 (`{"type": "folder", ...}` / `{"type": "request", ...}`).
///
/// `Request` is much larger than `Folder`, so the untagged size gap trips
/// `clippy::large_enum_variant`. Boxing would change the on-disk shape and the
/// newtype construction the design format relies on, so the lint is allowed
/// here deliberately: the enum is a short-lived parse/serialize node, not a
/// hot collection element.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CollectionItem {
    Folder(Folder),
    Request(Request),
}

impl CollectionItem {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Folder(folder) => folder.id,
            Self::Request(request) => request.id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Folder(folder) => &folder.name,
            Self::Request(request) => &request.name,
        }
    }
}

impl From<Folder> for CollectionItem {
    fn from(folder: Folder) -> Self {
        Self::Folder(folder)
    }
}

impl From<Request> for CollectionItem {
    fn from(request: Request) -> Self {
        Self::Request(request)
    }
}

/// A collection: a named tree plus collection-scope variables and scripts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: Uuid,
    pub name: String,
    /// Collection-scope variables (writable through `pm.collectionVariables`).
    #[serde(default)]
    pub variables: Vec<KeyValue>,
    #[serde(default)]
    pub pre_request_script: Option<String>,
    #[serde(default)]
    pub post_response_script: Option<String>,
    /// Credentials inherited by every request that does not override them.
    /// `None` means no collection-level configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default)]
    pub items: Vec<CollectionItem>,
}

impl Collection {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            variables: Vec::new(),
            pre_request_script: None,
            post_response_script: None,
            auth: None,
            items: Vec::new(),
        }
    }

    /// Depth-first walk over every request in the tree.
    pub fn requests(&self) -> Vec<&Request> {
        fn walk<'a>(items: &'a [CollectionItem], out: &mut Vec<&'a Request>) {
            for item in items {
                match item {
                    CollectionItem::Request(request) => out.push(request),
                    CollectionItem::Folder(folder) => walk(&folder.items, out),
                }
            }
        }

        let mut out = Vec::new();
        walk(&self.items, &mut out);
        out
    }
}
