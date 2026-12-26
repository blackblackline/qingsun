//! Declarative assertions and the type-preserving value envelope.
//!
//! [`TypedValue`] implements its serde by hand rather than by derive: the wire
//! format is the `{"t": ..., "v": ...}` envelope from design §5.5, which no
//! derive representation produces, and the tag set must stay closed so an
//! unknown tag fails loudly instead of degrading to a plain JSON value.

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// Which part of a response a declarative assertion inspects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssertionTarget {
    Status,
    Header,
    Body,
    ResponseTime,
}

/// The comparison an assertion performs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssertionOperator {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    In,
    NotIn,
    Contains,
    NotContains,
    Matches,
    Type,
    Exists,
    Length,
}

impl AssertionOperator {
    /// Whether the operator reads its right-hand side. `Exists` is unary.
    pub fn takes_operand(self) -> bool {
        !matches!(self, Self::Exists)
    }
}

fn enabled_by_default() -> bool {
    true
}

/// A declarative assertion, editable in the GUI and evaluated without JS.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assertion {
    pub id: Uuid,
    pub target: AssertionTarget,
    /// Path such as `body.users[0].email`; header names are case-insensitive.
    pub path: Option<String>,
    pub operator: AssertionOperator,
    pub expected: TypedValue,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

/// A JS value with its type preserved across the JSON boundary (design §5.5).
///
/// Encoding:
///
/// | variant | wire form |
/// |---|---|
/// | `Value` | `{"t":"value","v":<json>}` |
/// | `Undefined` | `{"t":"undefined"}` |
/// | `NaN` | `{"t":"nan"}` |
/// | `Date` | `{"t":"date","v":"<iso 8601>"}` |
/// | `RegExp` | `{"t":"regexp","v":"/pattern/flags"}` |
/// | `Map` | `{"t":"map","v":[{"k":<tv>,"v":<tv>}, ...]}` |
/// | `Set` | `{"t":"set","v":[<tv>, ...]}` |
/// | `Circular` | `{"t":"circular"}` |
#[derive(Clone, Debug, PartialEq)]
pub enum TypedValue {
    /// An ordinary JSON value, including `null`.
    Value(serde_json::Value),
    Undefined,
    NaN,
    /// ISO-8601 timestamp.
    Date(String),
    /// Pattern with flags attached, e.g. `/^a$/gi`.
    RegExp(String),
    /// Insertion-ordered map; keys are typed values, as in JS.
    Map(Vec<(TypedValue, TypedValue)>),
    /// Unordered collection; comparison ignores order.
    Set(Vec<TypedValue>),
    /// A cycle was detected while encoding.
    Circular,
}

impl TypedValue {
    /// Shorthand for `TypedValue::Value(...)`.
    pub fn from_json(value: impl Into<serde_json::Value>) -> Self {
        Self::Value(value.into())
    }

    /// The plain JSON payload, if this is a `Value` variant.
    pub fn as_json(&self) -> Option<&serde_json::Value> {
        match self {
            Self::Value(value) => Some(value),
            _ => None,
        }
    }

    /// The stored text for `Date` / `RegExp`.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Date(text) | Self::RegExp(text) => Some(text),
            _ => None,
        }
    }

    /// The envelope tag, useful for diagnostics and the GUI.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Value(_) => "value",
            Self::Undefined => "undefined",
            Self::NaN => "nan",
            Self::Date(_) => "date",
            Self::RegExp(_) => "regexp",
            Self::Map(_) => "map",
            Self::Set(_) => "set",
            Self::Circular => "circular",
        }
    }
}

impl From<serde_json::Value> for TypedValue {
    fn from(value: serde_json::Value) -> Self {
        Self::Value(value)
    }
}

impl Serialize for TypedValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Undefined | Self::NaN | Self::Circular => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("t", self.tag())?;
                map.end()
            }
            Self::Value(value) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("t", "value")?;
                map.serialize_entry("v", value)?;
                map.end()
            }
            Self::Date(text) | Self::RegExp(text) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("t", self.tag())?;
                map.serialize_entry("v", text)?;
                map.end()
            }
            Self::Set(items) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("t", "set")?;
                map.serialize_entry("v", items)?;
                map.end()
            }
            Self::Map(entries) => {
                let pairs: Vec<MapEntry> = entries
                    .iter()
                    .map(|(key, value)| MapEntry {
                        k: key.clone(),
                        v: value.clone(),
                    })
                    .collect();
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("t", "map")?;
                map.serialize_entry("v", &pairs)?;
                map.end()
            }
        }
    }
}

/// The `{"k": ..., "v": ...}` shape used inside the `map` envelope.
#[derive(Serialize, Deserialize)]
struct MapEntry {
    k: TypedValue,
    v: TypedValue,
}

const VARIANT_TAGS: &[&str] = &[
    "value",
    "undefined",
    "nan",
    "date",
    "regexp",
    "map",
    "set",
    "circular",
];

impl<'de> Deserialize<'de> for TypedValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(TypedValueVisitor)
    }
}

struct TypedValueVisitor;

impl<'de> Visitor<'de> for TypedValueVisitor {
    type Value = TypedValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a typed value envelope such as {\"t\":\"undefined\"}")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        let mut tag: Option<String> = None;
        let mut payload: Option<serde_json::Value> = None;

        while let Some(key) = access.next_key::<String>()? {
            match key.as_str() {
                "t" => {
                    if tag.is_some() {
                        return Err(de::Error::duplicate_field("t"));
                    }
                    tag = Some(access.next_value()?);
                }
                "v" => {
                    if payload.is_some() {
                        return Err(de::Error::duplicate_field("v"));
                    }
                    // Buffered as JSON first so that each variant can decode
                    // `v` against the shape it expects.
                    payload = Some(access.next_value()?);
                }
                // Unknown envelope keys are tolerated so that a future field
                // can be added without breaking older readers.
                _ => {
                    let _: de::IgnoredAny = access.next_value()?;
                }
            }
        }

        // The error type is spelled out so that inference never has to guess
        // between `A::Error` and the `?` conversion target.
        let tag = match tag {
            Some(tag) => tag,
            None => return Err(<A::Error as de::Error>::missing_field("t")),
        };
        let decoded = match tag.as_str() {
            "undefined" => TypedValue::Undefined,
            "nan" => TypedValue::NaN,
            "circular" => TypedValue::Circular,
            "value" => match payload {
                Some(value) => TypedValue::Value(value),
                None => return Err(<A::Error as de::Error>::missing_field("v")),
            },
            "date" => TypedValue::Date(decode_text::<A::Error>(&tag, payload)?),
            "regexp" => TypedValue::RegExp(decode_text::<A::Error>(&tag, payload)?),
            "set" => TypedValue::Set(decode_payload::<A::Error, Vec<TypedValue>>(&tag, payload)?),
            "map" => {
                let entries: Vec<MapEntry> =
                    decode_payload::<A::Error, Vec<MapEntry>>(&tag, payload)?;
                TypedValue::Map(
                    entries
                        .into_iter()
                        .map(|entry| (entry.k, entry.v))
                        .collect(),
                )
            }
            other => return Err(de::Error::unknown_variant(other, VARIANT_TAGS)),
        };
        Ok(decoded)
    }
}

fn decode_text<E: de::Error>(tag: &str, payload: Option<serde_json::Value>) -> Result<String, E> {
    match decode_payload::<E, serde_json::Value>(tag, payload)? {
        serde_json::Value::String(text) => Ok(text),
        other => Err(E::custom(format!(
            "`{tag}` expects a string payload, found {other}"
        ))),
    }
}

fn decode_payload<E: de::Error, T: serde::de::DeserializeOwned>(
    tag: &str,
    payload: Option<serde_json::Value>,
) -> Result<T, E> {
    let value = payload.ok_or_else(|| E::missing_field("v"))?;
    serde_json::from_value(value).map_err(|error| E::custom(format!("`{tag}` payload: {error}")))
}
