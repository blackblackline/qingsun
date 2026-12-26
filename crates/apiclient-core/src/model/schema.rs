//! Workspace file schema versioning and the upgrade chain (design §3.6).
//!
//! Every workspace file (collection, environment, globals, settings) carries its
//! own `schemaVersion`. On open, a file at or below [`CURRENT_SCHEMA_VERSION`]
//! runs through the upgrade chain; a file above it is refused so the caller can
//! open it read-only rather than downgrade-write it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The schema version this build writes.
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// The JSON field carrying the version, spelled as in the on-disk format.
pub const SCHEMA_VERSION_FIELD: &str = "schemaVersion";

/// The version header every versioned workspace document carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaVersioned {
    pub schema_version: u32,
}

impl SchemaVersioned {
    pub fn new(schema_version: u32) -> Self {
        Self { schema_version }
    }

    /// `true` when this build can read the document without a downgrade.
    pub fn is_supported(self) -> bool {
        self.schema_version <= CURRENT_SCHEMA_VERSION
    }
}

impl Default for SchemaVersioned {
    fn default() -> Self {
        Self::new(CURRENT_SCHEMA_VERSION)
    }
}

/// Why a versioned document could not be read or migrated.
///
/// [`SchemaError::NewerThanSupported`] is not a corruption report: the file is
/// intact but was written by a newer build, and the caller must keep it
/// read-only instead of writing a downgraded copy back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// The document's version is ahead of this build.
    NewerThanSupported { found: u32, supported: u32 },
    /// The document is not a versioned object, or the request makes no sense.
    Malformed(String),
}

impl fmt::Display for SchemaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NewerThanSupported { found, supported } => write!(
                formatter,
                "document schema version {found} is newer than the supported version {supported}; \
                 open it read-only instead of writing it back"
            ),
            Self::Malformed(reason) => write!(formatter, "malformed versioned document: {reason}"),
        }
    }
}

impl std::error::Error for SchemaError {}

/// One upgrade step: it consumes the old document and returns the new one.
///
/// Steps are pure so they can be unit tested against literal JSON, and they must
/// copy unknown fields through untouched — a migration that drops data the
/// current model does not know about is data loss, not a migration.
type MigrationStep = fn(serde_json::Value) -> Result<serde_json::Value, SchemaError>;

/// Upgrade steps indexed by their source version: `STEPS[i]` turns version
/// `i + 1` into version `i + 2`.
///
/// v1 -> v2 added `auth` on collections and folders, and `examples` on requests.
/// Both are `#[serde(default)]`, so a v1 document deserialises into the v2 shape
/// without rewriting: the step only has to bump the header, which `migrate`
/// does itself.
const STEPS: &[MigrationStep] = &[identity_v1_to_v2];

/// v1 -> v2. The new fields carry serde defaults, so nothing needs rewriting.
fn identity_v1_to_v2(document: serde_json::Value) -> Result<serde_json::Value, SchemaError> {
    Ok(document)
}
pub fn read_schema_version(value: &serde_json::Value) -> Result<u32, SchemaError> {
    let object = value.as_object().ok_or_else(|| {
        SchemaError::Malformed(format!(
            "expected a JSON object with a `{SCHEMA_VERSION_FIELD}` field, found {}",
            json_type_name(value)
        ))
    })?;
    let raw = object
        .get(SCHEMA_VERSION_FIELD)
        .ok_or_else(|| SchemaError::Malformed(format!("missing `{SCHEMA_VERSION_FIELD}` field")))?;
    let version = raw.as_u64().ok_or_else(|| {
        SchemaError::Malformed(format!(
            "`{SCHEMA_VERSION_FIELD}` must be a non-negative integer, found {raw}"
        ))
    })?;
    u32::try_from(version).map_err(|_| {
        SchemaError::Malformed(format!(
            "`{SCHEMA_VERSION_FIELD}` {version} does not fit in u32"
        ))
    })
}

/// Migrate a document up to [`CURRENT_SCHEMA_VERSION`] in one step.
pub fn migrate_to_current(value: serde_json::Value) -> Result<serde_json::Value, SchemaError> {
    let found = read_schema_version(&value)?;
    migrate(value, found, CURRENT_SCHEMA_VERSION)
}

/// Run the upgrade chain from version `from` to version `to`.
///
/// * `from` must match the document's own `schemaVersion`, so a caller cannot
///   silently relabel a file.
/// * A document already newer than [`CURRENT_SCHEMA_VERSION`] is refused with
///   [`SchemaError::NewerThanSupported`], and its content is left untouched.
/// * `to == from` is an identity that still validates the header.
pub fn migrate(
    value: serde_json::Value,
    from: u32,
    to: u32,
) -> Result<serde_json::Value, SchemaError> {
    if from == 0 {
        return Err(SchemaError::Malformed(
            "schema versions start at 1, found 0".to_string(),
        ));
    }
    if from > CURRENT_SCHEMA_VERSION {
        return Err(SchemaError::NewerThanSupported {
            found: from,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    if to > CURRENT_SCHEMA_VERSION {
        return Err(SchemaError::Malformed(format!(
            "cannot migrate to version {to}: this build only writes up to \
             {CURRENT_SCHEMA_VERSION}"
        )));
    }
    if to < from {
        return Err(SchemaError::Malformed(format!(
            "refusing to downgrade from version {from} to {to}"
        )));
    }

    let declared = read_schema_version(&value)?;
    if declared != from {
        return Err(SchemaError::Malformed(format!(
            "document declares version {declared} but the migration starts at {from}"
        )));
    }

    let mut document = value;
    let mut version = from;
    while version < to {
        // STEPS[i] upgrades i+1 -> i+2, so the step leaving `version` sits at
        // index `version - 1`.
        let step = STEPS.get((version - 1) as usize).ok_or_else(|| {
            SchemaError::Malformed(format!("no upgrade step registered for version {version}"))
        })?;
        document = step(document)?;
        version += 1;
        // Keep the header authoritative even if a step forgot to rewrite it.
        if let Some(object) = document.as_object_mut() {
            object.insert(
                SCHEMA_VERSION_FIELD.to_string(),
                serde_json::Value::from(version),
            );
        }
    }
    Ok(document)
}

fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_current_version_accepts_itself_and_refuses_newer() {
        assert_eq!(CURRENT_SCHEMA_VERSION, 2, "v2 added auth and examples");
        assert!(SchemaVersioned::default().is_supported());
        assert!(!SchemaVersioned::new(CURRENT_SCHEMA_VERSION + 1).is_supported());
    }

    #[test]
    fn a_v1_document_upgrades_to_v2_without_losing_anything() {
        let v1 = json!({
            "schemaVersion": 1,
            "name": "旧集合",
            "items": [{"type": "request", "id": "x", "name": "r", "method": "GET", "url": ""}]
        });

        let migrated = migrate_to_current(v1.clone()).expect("migrate");

        assert_eq!(migrated[SCHEMA_VERSION_FIELD], 2);
        assert_eq!(
            migrated["name"], "旧集合",
            "unknown-but-real fields survive"
        );
        assert_eq!(migrated["items"][0]["name"], "r");
    }

    #[test]
    fn a_v1_document_still_deserialises_into_the_v2_model() {
        // The new fields are `#[serde(default)]`, so a v1 file needs no rewrite
        // to load — only the header has to move.
        let v1 = json!({
            "schemaVersion": 1,
            "id": "11111111-1111-4111-8111-111111111111",
            "name": "旧集合",
            "items": [],
        });
        let migrated = migrate_to_current(v1).expect("migrate");
        let collection: crate::model::Collection =
            serde_json::from_value(migrated).expect("deserialise");

        assert_eq!(collection.name, "旧集合");
        assert!(collection.auth.is_none(), "a v1 collection has no auth");
    }

    #[test]
    fn identity_migration_preserves_unknown_fields() {
        let document = json!({
            "schemaVersion": CURRENT_SCHEMA_VERSION,
            "unknownToTheModel": { "nested": [1, 2, 3] },
        });
        let migrated = migrate(
            document.clone(),
            CURRENT_SCHEMA_VERSION,
            CURRENT_SCHEMA_VERSION,
        )
        .expect("identity migration succeeds");
        assert_eq!(migrated, document);
    }

    #[test]
    fn future_versions_are_refused_before_any_step_runs() {
        let document = json!({ "schemaVersion": 9, "kept": true });
        let error = migrate_to_current(document.clone()).expect_err("v9 is refused");
        assert_eq!(
            error,
            SchemaError::NewerThanSupported {
                found: 9,
                supported: CURRENT_SCHEMA_VERSION,
            }
        );
        // Refusal must not consume or rewrite the document.
        assert_eq!(document["kept"], json!(true));
    }

    #[test]
    fn downgrades_and_forward_targets_are_malformed() {
        let document = json!({ "schemaVersion": CURRENT_SCHEMA_VERSION });
        assert!(matches!(
            migrate(document.clone(), CURRENT_SCHEMA_VERSION, 0),
            Err(SchemaError::Malformed(_))
        ));
        assert!(matches!(
            migrate(document, CURRENT_SCHEMA_VERSION, CURRENT_SCHEMA_VERSION + 1),
            Err(SchemaError::Malformed(_))
        ));
    }

    #[test]
    fn a_mismatched_header_is_rejected() {
        let document = json!({ "schemaVersion": 1 });
        assert!(matches!(
            migrate(document, 0, CURRENT_SCHEMA_VERSION),
            Err(SchemaError::Malformed(_))
        ));
    }

    #[test]
    fn non_objects_and_non_integers_are_malformed() {
        assert!(matches!(
            read_schema_version(&json!([1])),
            Err(SchemaError::Malformed(_))
        ));
        assert!(matches!(
            read_schema_version(&json!({})),
            Err(SchemaError::Malformed(_))
        ));
        assert!(matches!(
            read_schema_version(&json!({ "schemaVersion": "1" })),
            Err(SchemaError::Malformed(_))
        ));
        assert!(matches!(
            read_schema_version(&json!({ "schemaVersion": -1 })),
            Err(SchemaError::Malformed(_))
        ));
    }

    #[test]
    fn every_declared_step_is_addressable() {
        // Guards the indexing convention: STEPS[i] upgrades i+1 -> i+2.
        assert_eq!(STEPS.len() as u32, CURRENT_SCHEMA_VERSION - 1);
    }
}
