//! Declarative assertions: the bridge between the stored model and the rows
//! the GUI edits.
//!
//! A declarative assertion lives in the model as an [`Assertion`]: a target
//! (status, header, body, response time), an optional path, an operator and a
//! type-preserving expected value. The GUI cannot edit that shape directly —
//! Slint wants flat strings, and the view must never see a half-parsed value.
//!
//! This module owns the conversion in both directions. It is deliberately free
//! of Slint types so it can be unit-tested without a window: the tests here are
//! the proof that a row the user typed round-trips back into the exact
//! assertion the model stores.
//!
//! Two rules hold everywhere in this module:
//!
//! 1. **Nothing is silently defaulted.** An unknown target or operator is an
//!    error, not a fallback to `status`/`eq`. A typo must not quietly turn
//!    "assert the body" into "assert the status code".
//! 2. **Bad input never reaches the model.** The expected value is JSON text;
//!    if it does not parse, the caller gets an error and the stored assertion
//!    stays exactly as it was.

use apiclient_core::model::{Assertion, AssertionOperator, AssertionTarget, TypedValue};
use serde_json::Value;
use uuid::Uuid;

/// The assertion targets the GUI offers, in the order they are listed.
///
/// The strings are the model's own `serde` spellings, so the GUI and the
/// on-disk format never drift apart.
pub const TARGETS: [&str; 4] = ["status", "header", "body", "responseTime"];

/// The operators the GUI offers, in the order they are listed.
pub const OPERATORS: [&str; 14] = [
    "eq",
    "neq",
    "gt",
    "gte",
    "lt",
    "lte",
    "in",
    "notIn",
    "contains",
    "notContains",
    "matches",
    "type",
    "exists",
    "length",
];

/// One assertion as the GUI sees it: every field is display text.
#[derive(Clone, Debug, PartialEq)]
pub struct AssertionRow {
    /// The assertion's UUID, stringified. Empty for a row that does not exist
    /// yet; the editor fills it in when the row is first committed.
    pub id: String,
    /// One of [`TARGETS`].
    pub target: String,
    /// The path within the target, e.g. `body.users[0].email`.
    pub path: String,
    /// One of [`OPERATORS`].
    pub operator: String,
    /// The expected value as JSON text, e.g. `200` or `"Ada"`.
    pub expected: String,
    /// Whether the assertion takes part in the run.
    pub enabled: bool,
}

impl AssertionRow {
    /// A blank row for a newly added assertion.
    pub fn blank() -> Self {
        Self {
            id: String::new(),
            target: TARGETS[0].to_string(),
            path: String::new(),
            operator: OPERATORS[0].to_string(),
            expected: "200".to_string(),
            enabled: true,
        }
    }

    /// A blank row that already carries a fresh identity, so it can be stored
    /// the moment the user fills it in.
    pub fn new() -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            ..Self::blank()
        }
    }
}

impl Default for AssertionRow {
    /// The same blank row [`AssertionRow::new`] creates, so `Default` cannot
    /// drift from the constructor the UI calls.
    fn default() -> Self {
        Self::new()
    }
}

/// The model's target names, in the same order as [`TARGETS`].
fn target_from_name(name: &str) -> Option<AssertionTarget> {
    match name {
        "status" => Some(AssertionTarget::Status),
        "header" => Some(AssertionTarget::Header),
        "body" => Some(AssertionTarget::Body),
        "responseTime" => Some(AssertionTarget::ResponseTime),
        _ => None,
    }
}

/// The model's operator names, in the same order as [`OPERATORS`].
fn operator_from_name(name: &str) -> Option<AssertionOperator> {
    match name {
        "eq" => Some(AssertionOperator::Eq),
        "neq" => Some(AssertionOperator::Neq),
        "gt" => Some(AssertionOperator::Gt),
        "gte" => Some(AssertionOperator::Gte),
        "lt" => Some(AssertionOperator::Lt),
        "lte" => Some(AssertionOperator::Lte),
        "in" => Some(AssertionOperator::In),
        "notIn" => Some(AssertionOperator::NotIn),
        "contains" => Some(AssertionOperator::Contains),
        "notContains" => Some(AssertionOperator::NotContains),
        "matches" => Some(AssertionOperator::Matches),
        "type" => Some(AssertionOperator::Type),
        "exists" => Some(AssertionOperator::Exists),
        "length" => Some(AssertionOperator::Length),
        _ => None,
    }
}

/// The model's own spelling of a target, used when writing a row back.
fn target_name(target: AssertionTarget) -> &'static str {
    match target {
        AssertionTarget::Status => "status",
        AssertionTarget::Header => "header",
        AssertionTarget::Body => "body",
        AssertionTarget::ResponseTime => "responseTime",
    }
}

/// The model's own spelling of an operator, used when writing a row back.
fn operator_name(operator: AssertionOperator) -> &'static str {
    match operator {
        AssertionOperator::Eq => "eq",
        AssertionOperator::Neq => "neq",
        AssertionOperator::Gt => "gt",
        AssertionOperator::Gte => "gte",
        AssertionOperator::Lt => "lt",
        AssertionOperator::Lte => "lte",
        AssertionOperator::In => "in",
        AssertionOperator::NotIn => "notIn",
        AssertionOperator::Contains => "contains",
        AssertionOperator::NotContains => "notContains",
        AssertionOperator::Matches => "matches",
        AssertionOperator::Type => "type",
        AssertionOperator::Exists => "exists",
        AssertionOperator::Length => "length",
    }
}

/// How an expected value is shown as text.
///
/// An ordinary JSON value is printed as JSON, because that is what the user
/// types back. The other variants have no JSON spelling that would parse back
/// into the same variant, so they are shown by their tag — and editing such a
/// row turns it into a plain JSON value, which is a deliberate, visible
/// change rather than a silent corruption.
fn expected_to_text(expected: &TypedValue) -> String {
    match expected {
        TypedValue::Value(value) => value.to_string(),
        TypedValue::Undefined => "\"undefined\"".to_string(),
        TypedValue::NaN => "\"NaN\"".to_string(),
        TypedValue::Date(text) => format!("\"{text}\""),
        TypedValue::RegExp(text) => format!("\"{text}\""),
        TypedValue::Map(_) | TypedValue::Set(_) => expected.tag().to_string(),
        TypedValue::Circular => "\"[Circular]\"".to_string(),
    }
}

/// A blank assertion, ready to be stored.
///
/// The "add" button starts from this: `status` / `eq` / `200` is the most
/// common assertion, so a new row is one edit away from a working one rather
/// than an empty form.
pub fn blank_assertion() -> Assertion {
    assertion_from_row(&AssertionRow::new()).expect("a blank row must be valid")
}

/// Turns the stored assertions into rows the GUI can display.
pub fn rows_from(assertions: &[Assertion]) -> Vec<AssertionRow> {
    assertions
        .iter()
        .map(|assertion| AssertionRow {
            id: assertion.id.to_string(),
            target: target_name(assertion.target).to_string(),
            path: assertion.path.clone().unwrap_or_default(),
            operator: operator_name(assertion.operator).to_string(),
            expected: expected_to_text(&assertion.expected),
            enabled: assertion.enabled,
        })
        .collect()
}

/// Turns one row back into a storable assertion.
///
/// The returned error is written for the person who typed the row, not for a
/// log file: it names the offending field and says what is wrong with it.
pub fn assertion_from_row(row: &AssertionRow) -> Result<Assertion, String> {
    let target = target_from_name(&row.target).ok_or_else(|| {
        format!(
            "未知的断言目标「{}」，可选值：{}",
            row.target,
            TARGETS.join("、")
        )
    })?;
    let operator = operator_from_name(&row.operator).ok_or_else(|| {
        format!(
            "未知的断言运算符「{}」，可选值：{}",
            row.operator,
            OPERATORS.join("、")
        )
    })?;

    // `Exists` is unary: it asks whether the path is there, so an expected
    // value would be meaningless. Everything else needs one, and an empty
    // field is the most common typo.
    let expected = if operator == AssertionOperator::Exists {
        TypedValue::Value(Value::Bool(true))
    } else {
        let text = row.expected.trim();
        if text.is_empty() {
            return Err("期望值不能为空".to_string());
        }
        let value: Value = serde_json::from_str(text)
            .map_err(|error| format!("期望值必须是合法 JSON：{error}"))?;
        TypedValue::Value(value)
    };

    // A path only means something for the targets that have one. Status and
    // response time are scalars; a path there is a mistake worth reporting
    // rather than ignoring.
    let path = match (target, row.path.trim()) {
        (AssertionTarget::Status, text) | (AssertionTarget::ResponseTime, text) => {
            if text.is_empty() {
                None
            } else {
                return Err(format!(
                    "目标「{}」不接受路径，请清空路径字段",
                    target_name(target)
                ));
            }
        }
        (_, "") => None,
        (_, text) => Some(text.to_string()),
    };

    let id = if row.id.trim().is_empty() {
        Uuid::new_v4()
    } else {
        Uuid::parse_str(row.id.trim()).map_err(|error| format!("断言标识无效：{error}"))?
    };

    Ok(Assertion {
        id,
        target,
        path,
        operator,
        expected,
        enabled: row.enabled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Assertion {
        Assertion {
            id: Uuid::nil(),
            target: AssertionTarget::Status,
            path: None,
            operator: AssertionOperator::Eq,
            expected: TypedValue::from_json(200),
            enabled: true,
        }
    }

    #[test]
    fn status_assertion_round_trips_through_the_row() {
        let rows = rows_from(&[sample()]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, "status");
        assert_eq!(rows[0].operator, "eq");
        assert_eq!(rows[0].expected, "200");

        let back = assertion_from_row(&rows[0]).expect("parse");
        assert_eq!(back.target, AssertionTarget::Status);
        assert_eq!(back.operator, AssertionOperator::Eq);
        assert_eq!(back.expected, TypedValue::from_json(200));
    }

    #[test]
    fn a_string_expected_value_keeps_its_quotes() {
        let row = AssertionRow {
            id: String::new(),
            target: "body".into(),
            path: "body.name".into(),
            operator: "eq".into(),
            expected: "\"Ada\"".into(),
            enabled: true,
        };
        let assertion = assertion_from_row(&row).expect("parse");
        assert_eq!(assertion.expected, TypedValue::from_json("Ada"));
        assert_eq!(assertion.path.as_deref(), Some("body.name"));
    }

    #[test]
    fn invalid_json_expected_is_rejected_with_a_readable_message() {
        let row = AssertionRow {
            id: String::new(),
            target: "status".into(),
            path: String::new(),
            operator: "eq".into(),
            expected: "{oops".into(),
            enabled: true,
        };
        let error = assertion_from_row(&row).expect_err("must reject");
        assert!(error.contains("JSON"), "got: {error}");
    }

    #[test]
    fn unknown_target_is_rejected_rather_than_defaulted() {
        let row = AssertionRow {
            id: String::new(),
            target: "cookies".into(),
            path: String::new(),
            operator: "eq".into(),
            expected: "1".into(),
            enabled: true,
        };
        let error = assertion_from_row(&row).expect_err("must reject");
        assert!(error.contains("cookies"), "got: {error}");
    }

    #[test]
    fn unknown_operator_is_rejected_rather_than_defaulted() {
        let row = AssertionRow {
            id: String::new(),
            target: "status".into(),
            path: String::new(),
            operator: "approximately".into(),
            expected: "1".into(),
            enabled: true,
        };
        let error = assertion_from_row(&row).expect_err("must reject");
        assert!(error.contains("approximately"), "got: {error}");
    }

    #[test]
    fn a_new_row_is_a_valid_assertion() {
        let row = AssertionRow::new();
        let assertion = assertion_from_row(&row).expect("default row must parse");
        assert_eq!(assertion.target, AssertionTarget::Status);
        assert!(assertion.enabled);
        assert!(!assertion.id.is_nil());
    }

    #[test]
    fn exists_needs_no_expected_value() {
        let row = AssertionRow {
            id: String::new(),
            target: "body".into(),
            path: "body.id".into(),
            operator: "exists".into(),
            expected: String::new(),
            enabled: true,
        };
        let assertion = assertion_from_row(&row).expect("parse");
        assert_eq!(assertion.operator, AssertionOperator::Exists);
    }

    #[test]
    fn an_empty_expected_value_is_rejected() {
        let row = AssertionRow {
            id: String::new(),
            target: "status".into(),
            path: String::new(),
            operator: "eq".into(),
            expected: "   ".into(),
            enabled: true,
        };
        let error = assertion_from_row(&row).expect_err("must reject");
        assert!(error.contains("不能为空"), "got: {error}");
    }

    #[test]
    fn a_path_on_the_status_target_is_rejected() {
        let row = AssertionRow {
            id: String::new(),
            target: "status".into(),
            path: "body.id".into(),
            operator: "eq".into(),
            expected: "200".into(),
            enabled: true,
        };
        let error = assertion_from_row(&row).expect_err("must reject");
        assert!(error.contains("路径"), "got: {error}");
    }

    #[test]
    fn the_identity_survives_a_round_trip() {
        let original = sample();
        let rows = rows_from(std::slice::from_ref(&original));
        let back = assertion_from_row(&rows[0]).expect("parse");
        assert_eq!(back.id, original.id);
    }

    #[test]
    fn every_offered_target_and_operator_is_understood() {
        for target in TARGETS {
            for operator in OPERATORS {
                let row = AssertionRow {
                    id: String::new(),
                    target: target.to_string(),
                    path: String::new(),
                    operator: operator.to_string(),
                    expected: "1".into(),
                    enabled: true,
                };
                assert!(
                    assertion_from_row(&row).is_ok(),
                    "target {target} / operator {operator} must be understood"
                );
            }
        }
    }
}
