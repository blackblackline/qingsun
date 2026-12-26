//! Declarative assertion evaluation.
//!
//! Evaluation is a pure function of an [`Assertion`] and a [`Response`]: no
//! script engine, no I/O. The two design points worth calling out are
//! deep equality (objects compare regardless of key order, arrays compare in
//! order) and header lookup, which is case-insensitive because HTTP field names
//! are.

use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use crate::model::{
    Assertion, AssertionOperator, AssertionTarget, Response, ScriptPhase, TestResult, TestSource,
    TypedValue,
};

use super::path::resolve_body_path;

/// Evaluate every enabled assertion; disabled ones are skipped entirely, so
/// they do not appear in the result list.
pub fn evaluate(assertions: &[Assertion], response: &Response) -> Vec<TestResult> {
    assertions
        .iter()
        .filter(|assertion| assertion.enabled)
        .map(|assertion| evaluate_one(assertion, response))
        .collect()
}

/// Evaluate one assertion. The result is always a `PostResponse` declarative
/// result, whatever the request phase was.
pub fn evaluate_one(assertion: &Assertion, response: &Response) -> TestResult {
    let actual = actual_value(assertion, response);
    let expected = &assertion.expected;
    let name = describe_name(assertion);

    match judge(assertion.operator, &actual, expected) {
        Ok(()) => TestResult {
            name,
            phase: ScriptPhase::PostResponse,
            passed: true,
            error: None,
            actual: Some(actual),
            expected: Some(expected.clone()),
            source: TestSource::Declarative,
        },
        Err(detail) => TestResult {
            name,
            phase: ScriptPhase::PostResponse,
            passed: false,
            error: Some(format!(
                "期望 {}，实际 {}（{}）",
                describe_expected(assertion.operator, expected),
                describe_actual(&actual),
                detail
            )),
            actual: Some(actual),
            expected: Some(expected.clone()),
            source: TestSource::Declarative,
        },
    }
}

// ---------------------------------------------------------------------------
// Actual value extraction
// ---------------------------------------------------------------------------

/// Pull the observed value for `assertion.target` out of `response`.
fn actual_value(assertion: &Assertion, response: &Response) -> TypedValue {
    match assertion.target {
        AssertionTarget::Status => TypedValue::Value(json!(response.status)),
        AssertionTarget::ResponseTime => TypedValue::Value(json!(response.elapsed_ms)),
        AssertionTarget::Header => {
            let Some(name) = assertion.path.as_deref() else {
                return TypedValue::Undefined;
            };
            let name = name.trim();
            if name.is_empty() {
                return TypedValue::Undefined;
            }
            response
                .headers
                .iter()
                .find(|header| header.key.eq_ignore_ascii_case(name))
                .map(|header| TypedValue::Value(Value::String(header.value.clone())))
                .unwrap_or(TypedValue::Undefined)
        }
        AssertionTarget::Body => {
            let body = parse_body(&response.body_text);
            let path = assertion.path.as_deref().unwrap_or("");
            match resolve_body_path(&body, path) {
                Some(value) => TypedValue::Value(value),
                None => TypedValue::Undefined,
            }
        }
    }
}

/// Parse the response body as JSON, falling back to the raw text.
fn parse_body(body_text: &str) -> Value {
    match serde_json::from_str::<Value>(body_text) {
        Ok(value) => value,
        Err(_) => Value::String(body_text.to_owned()),
    }
}

// ---------------------------------------------------------------------------
// Operator dispatch
// ---------------------------------------------------------------------------

/// Apply `operator`; `Err` carries a short explanation used in the message.
fn judge(
    operator: AssertionOperator,
    actual: &TypedValue,
    expected: &TypedValue,
) -> Result<(), String> {
    match operator {
        AssertionOperator::Eq => {
            if deep_eq(actual, expected) {
                Ok(())
            } else {
                Err(operator.detail())
            }
        }
        AssertionOperator::Neq => {
            if deep_eq(actual, expected) {
                Err("两者相等".into())
            } else {
                Ok(())
            }
        }
        AssertionOperator::Gt
        | AssertionOperator::Gte
        | AssertionOperator::Lt
        | AssertionOperator::Lte => compare_numbers(operator, actual, expected),
        AssertionOperator::In | AssertionOperator::NotIn => {
            let items =
                expected_items(expected).ok_or_else(|| "期望的操作数必须是数组".to_string())?;
            let found = items.iter().any(|item| deep_eq(actual, item));
            let want_present = operator == AssertionOperator::In;
            if found == want_present {
                Ok(())
            } else {
                Err(operator.detail())
            }
        }
        AssertionOperator::Contains | AssertionOperator::NotContains => {
            let contained = match actual {
                TypedValue::Value(Value::String(text)) => {
                    let needle =
                        text_of(expected).ok_or_else(|| "期望的操作数必须是字符串".to_string())?;
                    text.contains(needle.as_str())
                }
                TypedValue::Value(Value::Array(items)) => items
                    .iter()
                    .any(|item| deep_eq(&TypedValue::Value(item.clone()), expected)),
                TypedValue::Set(items) => items.iter().any(|item| deep_eq(item, expected)),
                TypedValue::Undefined => false,
                _ => return Err("实际值不是字符串或数组".into()),
            };
            let want_contained = operator == AssertionOperator::Contains;
            if contained == want_contained {
                Ok(())
            } else {
                Err(operator.detail())
            }
        }
        AssertionOperator::Matches => {
            let pattern =
                text_of(expected).ok_or_else(|| "期望的操作数必须是正则字符串".to_string())?;
            let regex = build_regex(&pattern)?;
            let text = text_of(actual).ok_or_else(|| "实际值不是字符串".to_string())?;
            if regex.is_match(&text) {
                Ok(())
            } else {
                Err(format!("输入未匹配 {}", regex.as_str()))
            }
        }
        AssertionOperator::Type => {
            let wanted = text_of(expected).ok_or_else(|| "期望的操作数必须是类型名".to_string())?;
            let actual_type = type_name(actual);
            if actual_type == wanted.trim().to_ascii_lowercase() {
                Ok(())
            } else {
                Err(format!("类型不是 {wanted}"))
            }
        }
        AssertionOperator::Exists => {
            if matches!(actual, TypedValue::Undefined) {
                Err("路径不存在".into())
            } else {
                Ok(())
            }
        }
        AssertionOperator::Length => {
            let wanted = number_of(expected).ok_or_else(|| "期望的操作数必须是数值".to_string())?;
            let actual_len = length_of(actual).ok_or_else(|| "实际值没有长度".to_string())?;
            if (actual_len as f64) == wanted {
                Ok(())
            } else {
                Err(format!("长度应为 {wanted}，实为 {actual_len}"))
            }
        }
    }
}

impl AssertionOperator {
    /// Short human label for the operator, used in the result name.
    fn label(self) -> &'static str {
        match self {
            Self::Eq => "Eq",
            Self::Neq => "Neq",
            Self::Gt => "Gt",
            Self::Gte => "Gte",
            Self::Lt => "Lt",
            Self::Lte => "Lte",
            Self::In => "In",
            Self::NotIn => "NotIn",
            Self::Contains => "Contains",
            Self::NotContains => "NotContains",
            Self::Matches => "Matches",
            Self::Type => "Type",
            Self::Exists => "Exists",
            Self::Length => "Length",
        }
    }

    /// Free-form explanation appended to a failure message.
    fn detail(self) -> String {
        match self {
            Self::Neq => "期望不相等".into(),
            Self::NotIn => "期望不在集合中".into(),
            Self::NotContains => "期望不包含".into(),
            _ => "比较不成立".into(),
        }
    }
}

fn compare_numbers(
    operator: AssertionOperator,
    actual: &TypedValue,
    expected: &TypedValue,
) -> Result<(), String> {
    let left = number_of(actual).ok_or_else(|| "实际值不是数值".to_string())?;
    let right = number_of(expected).ok_or_else(|| "期望的操作数不是数值".to_string())?;
    let ok = match operator {
        AssertionOperator::Gt => left > right,
        AssertionOperator::Gte => left >= right,
        AssertionOperator::Lt => left < right,
        AssertionOperator::Lte => left <= right,
        _ => unreachable!("compare_numbers only handles ordering operators"),
    };
    if ok { Ok(()) } else { Err(operator.detail()) }
}

// ---------------------------------------------------------------------------
// Deep equality
// ---------------------------------------------------------------------------

/// Type-aware deep equality: object keys are unordered, arrays are ordered.
pub fn deep_eq(left: &TypedValue, right: &TypedValue) -> bool {
    match (left, right) {
        (TypedValue::Value(a), TypedValue::Value(b)) => json_eq(a, b),
        (TypedValue::Undefined, TypedValue::Undefined) => true,
        (TypedValue::NaN, TypedValue::NaN) => true,
        (TypedValue::Circular, TypedValue::Circular) => true,
        (TypedValue::Date(a), TypedValue::Date(b)) => a == b,
        (TypedValue::RegExp(a), TypedValue::RegExp(b)) => a == b,
        (TypedValue::Set(a), TypedValue::Set(b)) => a.len() == b.len() && same_multiset(a, b),
        (TypedValue::Map(a), TypedValue::Map(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    b.iter().any(|(other_key, other_value)| {
                        deep_eq(key, other_key) && deep_eq(value, other_value)
                    })
                })
        }
        _ => false,
    }
}

/// Order-insensitive comparison of two sets of values.
fn same_multiset(left: &[TypedValue], right: &[TypedValue]) -> bool {
    let mut matched = vec![false; right.len()];
    for item in left {
        let mut hit = None;
        for (index, candidate) in right.iter().enumerate() {
            if !matched[index] && deep_eq(item, candidate) {
                hit = Some(index);
                break;
            }
        }
        match hit {
            Some(index) => matched[index] = true,
            None => return false,
        }
    }
    true
}

/// Compare two JSON values: objects ignore key order, arrays keep it.
fn json_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => {
            // Compare numerically so `1` and `1.0` are the same value; fall
            // back to structural equality for numbers outside `f64` range.
            match (a.as_f64(), b.as_f64()) {
                (Some(left), Some(right)) => left == right,
                _ => a == b,
            }
        }
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| json_eq(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| json_eq(value, other)))
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Value helpers
// ---------------------------------------------------------------------------

/// The text payload of a `Value(String)`, `Date` or `RegExp`.
///
/// Numeric and boolean JSON values are deliberately *not* stringified: the
/// string operators (`Contains`, `Matches`) are typed, so `5 Matches "5"` must
/// fail rather than silently coerce.
fn text_of(value: &TypedValue) -> Option<String> {
    match value {
        TypedValue::Value(Value::String(text)) => Some(text.clone()),
        TypedValue::Date(text) | TypedValue::RegExp(text) => Some(text.clone()),
        _ => None,
    }
}

/// The numeric payload, accepting numeric strings so a JSON body field that
/// arrived quoted still compares sensibly.
fn number_of(value: &TypedValue) -> Option<f64> {
    match value {
        TypedValue::Value(Value::Number(number)) => number.as_f64(),
        TypedValue::Value(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

/// The members of an array-shaped operand: a JSON array or a JS `Set`.
fn expected_items(value: &TypedValue) -> Option<Vec<TypedValue>> {
    match value {
        TypedValue::Value(Value::Array(items)) => Some(
            items
                .iter()
                .cloned()
                .map(TypedValue::Value)
                .collect::<Vec<_>>(),
        ),
        TypedValue::Set(items) => Some(items.clone()),
        _ => None,
    }
}

/// `length` semantics: array items, string characters, or object keys.
fn length_of(value: &TypedValue) -> Option<usize> {
    match value {
        TypedValue::Value(Value::Array(items)) => Some(items.len()),
        TypedValue::Value(Value::String(text)) => Some(text.chars().count()),
        TypedValue::Value(Value::Object(map)) => Some(map.len()),
        TypedValue::Set(items) => Some(items.len()),
        TypedValue::Map(entries) => Some(entries.len()),
        _ => None,
    }
}

/// The JS-style type name used by the `Type` operator.
fn type_name(value: &TypedValue) -> String {
    match value {
        TypedValue::Undefined => "undefined".into(),
        TypedValue::NaN => "number".into(),
        TypedValue::Date(_) | TypedValue::RegExp(_) | TypedValue::Map(_) => "object".into(),
        TypedValue::Set(_) => "array".into(),
        TypedValue::Circular => "object".into(),
        TypedValue::Value(json) => match json {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
        .into(),
    }
}

/// Render a value compactly for names and error messages.
fn render(value: &TypedValue) -> String {
    match value {
        TypedValue::Value(json) => json.to_string(),
        TypedValue::Undefined => "undefined".into(),
        TypedValue::NaN => "NaN".into(),
        TypedValue::Date(text) | TypedValue::RegExp(text) => text.clone(),
        TypedValue::Map(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(key, value)| format!("{}: {}", render(key), render(value)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        TypedValue::Set(items) => {
            let inner: Vec<String> = items.iter().map(render).collect();
            format!("[{}]", inner.join(", "))
        }
        TypedValue::Circular => "[Circular]".into(),
    }
}

/// The left-hand side of a failure message.
fn describe_actual(actual: &TypedValue) -> String {
    match actual {
        TypedValue::Undefined => "<不存在>".into(),
        other => render(other),
    }
}

/// The right-hand side of a failure message; binary operators stay concrete.
fn describe_expected(operator: AssertionOperator, expected: &TypedValue) -> String {
    match operator {
        AssertionOperator::Type => format!("类型 {}", render(expected)),
        AssertionOperator::Matches => format!("匹配 {}", render(expected)),
        _ => render(expected),
    }
}

// ---------------------------------------------------------------------------
// Naming
// ---------------------------------------------------------------------------

/// A readable result name such as `Status Eq 200` or
/// `body users[0].email Contains "@"`.
fn describe_name(assertion: &Assertion) -> String {
    let operator = assertion.operator;
    let subject = match assertion.target {
        AssertionTarget::Status => "Status".to_owned(),
        AssertionTarget::ResponseTime => "ResponseTime".to_owned(),
        AssertionTarget::Header => match assertion.path.as_deref() {
            Some(path) if !path.trim().is_empty() => format!("header {}", path.trim()),
            _ => "header".to_owned(),
        },
        AssertionTarget::Body => match assertion.path.as_deref() {
            Some(path) if !path.trim().is_empty() => format!("body {}", path.trim()),
            _ => "body".to_owned(),
        },
    };
    if operator == AssertionOperator::Exists {
        format!("{subject} {}", operator.label())
    } else {
        format!(
            "{subject} {} {}",
            operator.label(),
            render(&assertion.expected)
        )
    }
}

// ---------------------------------------------------------------------------
// Regex
// ---------------------------------------------------------------------------

/// Compile an expected pattern, accepting both a bare pattern and the
/// `/pattern/flags` form that scripts store in `TypedValue::RegExp`.
fn build_regex(pattern: &str) -> Result<Regex, String> {
    let (body, flags) = split_regex_literal(pattern);
    let mut builder = RegexBuilder::new(body);
    for flag in flags.chars() {
        match flag {
            'i' => {
                builder.case_insensitive(true);
            }
            'm' => {
                builder.multi_line(true);
            }
            's' => {
                builder.dot_matches_new_line(true);
            }
            'g' | 'u' | 'y' => {}
            other => return Err(format!("不支持的正则标志 {other}")),
        }
    }
    builder
        .build()
        .map_err(|error| format!("正则无效：{error}"))
}

/// Split `/pattern/flags`; a bare pattern has no flags.
///
/// The delimited form is only recognised when the trailing flags are all valid
/// JS regex flags, so a pattern that merely starts with a slash is not mangled.
fn split_regex_literal(pattern: &str) -> (&str, &str) {
    const VALID_FLAGS: &str = "gimsuy";
    let Some(rest) = pattern.strip_prefix('/') else {
        return (pattern, "");
    };
    let Some(end) = rest.rfind('/') else {
        return (pattern, "");
    };
    let (body, flags) = rest.split_at(end);
    let flags = &flags[1..];
    if flags.chars().all(|flag| VALID_FLAGS.contains(flag)) {
        (body, flags)
    } else {
        (pattern, "")
    }
}
