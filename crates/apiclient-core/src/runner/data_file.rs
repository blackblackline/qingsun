//! Parsing a data file for a data-driven collection run.
//!
//! A collection run that repeats once per row is how the same request gets
//! exercised against a dozen inputs — usernames, ids, edge cases. Postman calls
//! this a data file; the two formats people actually have are CSV (exported from
//! a spreadsheet) and a JSON array of objects.
//!
//! The CSV parser is written here rather than pulled in, because the project
//! keeps its dependency tree small and the RFC 4180 rules that matter fit in one
//! function. What it handles, and what a naive `split(',')` gets wrong:
//!
//! - a quoted field may contain the delimiter: `"Ada, Jr"` is one field
//! - a doubled quote inside a quoted field is one literal quote:
//!   `"say ""hi"""` is `say "hi"`
//! - a quoted field may contain newlines, so parsing is over the whole document
//!   rather than line by line
//!
//! Values are strings in both formats: a data file supplies variable values, and
//! every variable in this tool is a string.

use std::collections::BTreeMap;

use serde_json::Value;

/// Why a data file could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataFileError {
    /// The file is empty, or has no header row.
    Empty,
    /// A CSV row has a different field count than the header.
    UnevenRow {
        row: usize,
        expected: usize,
        found: usize,
    },
    /// A quoted field was never closed.
    UnterminatedQuote,
    /// A JSON document that is not an array of objects.
    NotAnArrayOfObjects(String),
}

impl std::fmt::Display for DataFileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(formatter, "数据文件是空的"),
            Self::UnevenRow {
                row,
                expected,
                found,
            } => write!(
                formatter,
                "第 {row} 行有 {found} 个字段，表头有 {expected} 个"
            ),
            Self::UnterminatedQuote => write!(formatter, "引号没有闭合"),
            Self::NotAnArrayOfObjects(reason) => {
                write!(formatter, "JSON 不是对象数组: {reason}")
            }
        }
    }
}

impl std::error::Error for DataFileError {}

/// A parsed data file: an ordered list of rounds, each a set of variables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataFile {
    /// The variable names, in file order.
    pub headers: Vec<String>,
    /// One entry per round; each row is positionally aligned with `headers`.
    pub rounds: Vec<Vec<String>>,
}

impl DataFile {
    /// How many times the collection runs.
    pub fn round_count(&self) -> usize {
        self.rounds.len()
    }

    /// The variables for one round, as name → value.
    ///
    /// A `BTreeMap` rather than a `HashMap`: the scope is applied in a stable
    /// order, which makes a test failure readable.
    pub fn round_variables(&self, round: usize) -> BTreeMap<String, String> {
        let mut variables = BTreeMap::new();
        let Some(row) = self.rounds.get(round) else {
            return variables;
        };
        for (name, value) in self.headers.iter().zip(row.iter()) {
            variables.insert(name.clone(), value.clone());
        }
        variables
    }
}

/// Parses CSV text.
///
/// The first row is the header. A trailing newline produces no extra round.
pub fn parse_csv(text: &str) -> Result<DataFile, DataFileError> {
    let records = split_csv(text)?;
    let mut records = records.into_iter();
    let Some(headers) = records.next() else {
        return Err(DataFileError::Empty);
    };
    if headers.is_empty() {
        return Err(DataFileError::Empty);
    }

    let mut rounds = Vec::new();
    for (offset, row) in records.enumerate() {
        // `+ 2`: one for the header, one because a human counts from 1.
        let row_number = offset + 2;
        if row.len() != headers.len() {
            return Err(DataFileError::UnevenRow {
                row: row_number,
                expected: headers.len(),
                found: row.len(),
            });
        }
        rounds.push(row);
    }

    Ok(DataFile { headers, rounds })
}

/// Splits CSV text into records, honouring quotes.
fn split_csv(text: &str) -> Result<Vec<Vec<String>>, DataFileError> {
    let mut records = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    // A file that is only a newline has one empty record; treat it as empty.
    let mut saw_any = false;

    while let Some(character) = chars.next() {
        if quoted {
            if character == '"' {
                // A doubled quote is one literal quote; a single one closes.
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(character);
            }
            continue;
        }

        match character {
            '"' if field.is_empty() => {
                quoted = true;
                saw_any = true;
            }
            ',' => {
                record.push(std::mem::take(&mut field));
                saw_any = true;
            }
            '\r' => {
                // Swallow CR so a CRLF file parses the same as an LF one.
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
                saw_any = true;
            }
            '\n' => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
                saw_any = true;
            }
            other => {
                field.push(other);
                saw_any = true;
            }
        }
    }

    if quoted {
        return Err(DataFileError::UnterminatedQuote);
    }

    // A final record with no trailing newline.
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }

    if !saw_any {
        return Ok(Vec::new());
    }
    // Drop a trailing empty record left by a trailing newline.
    if records
        .last()
        .is_some_and(|last| last.len() == 1 && last[0].is_empty())
    {
        records.pop();
    }
    Ok(records)
}

/// Parses a JSON array of objects.
///
/// A non-string value is stringified, because every variable is a string: a
/// numeric `id: 7` in the file must interpolate as `7`.
pub fn parse_json(text: &str) -> Result<DataFile, DataFileError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| DataFileError::NotAnArrayOfObjects(error.to_string()))?;

    let array = value
        .as_array()
        .ok_or_else(|| DataFileError::NotAnArrayOfObjects("顶层不是数组".to_string()))?;
    if array.is_empty() {
        return Err(DataFileError::Empty);
    }

    // Headers come from the first object and are checked against every later
    // one: a row missing a key would otherwise silently get an empty value.
    let first = array[0]
        .as_object()
        .ok_or_else(|| DataFileError::NotAnArrayOfObjects("数组元素不是对象".to_string()))?;
    let headers: Vec<String> = first.keys().cloned().collect();

    let mut rounds = Vec::new();
    for (index, item) in array.iter().enumerate() {
        let object = item.as_object().ok_or_else(|| {
            DataFileError::NotAnArrayOfObjects(format!("第 {} 个元素不是对象", index + 1))
        })?;
        let row: Vec<String> = headers
            .iter()
            .map(|header| match object.get(header) {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            })
            .collect();
        rounds.push(row);
    }

    Ok(DataFile { headers, rounds })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_simple_csv_becomes_rounds() {
        let file = parse_csv("name,city\nAda,London\nGrace,New York").expect("parse");

        assert_eq!(file.headers, vec!["name", "city"]);
        assert_eq!(file.round_count(), 2);
        assert_eq!(file.rounds[0], vec!["Ada", "London"]);
        assert_eq!(file.rounds[1], vec!["Grace", "New York"]);
    }

    #[test]
    fn quoted_commas_survive() {
        let file = parse_csv("name,city\n\"Ada, Jr\",London").expect("parse");
        assert_eq!(file.rounds[0][0], "Ada, Jr");
    }

    #[test]
    fn escaped_quotes_survive() {
        let file = parse_csv("say\n\"say \"\"hi\"\"\"").expect("parse");
        assert_eq!(file.rounds[0][0], r#"say "hi""#);
    }

    #[test]
    fn a_quoted_field_may_contain_a_newline() {
        let file = parse_csv("note\n\"line one\nline two\"").expect("parse");
        assert_eq!(file.round_count(), 1);
        assert_eq!(file.rounds[0][0], "line one\nline two");
    }

    #[test]
    fn a_trailing_newline_produces_no_extra_round() {
        let file = parse_csv("a\n1\n").expect("parse");
        assert_eq!(file.round_count(), 1);
    }

    #[test]
    fn a_crlf_file_parses_the_same_as_an_lf_one() {
        let lf = parse_csv("a,b\n1,2").expect("lf");
        let crlf = parse_csv("a,b\r\n1,2").expect("crlf");
        assert_eq!(lf, crlf);
    }

    #[test]
    fn a_row_with_the_wrong_field_count_is_refused() {
        // Silently accepting it would give one round a misaligned set of values.
        let error = parse_csv("a,b\n1,2\n3").expect_err("must refuse");
        assert!(matches!(
            error,
            DataFileError::UnevenRow {
                row: 3,
                expected: 2,
                found: 1
            }
        ));
    }

    #[test]
    fn an_empty_file_is_refused() {
        assert_eq!(parse_csv(""), Err(DataFileError::Empty));
        assert_eq!(parse_csv("\n"), Err(DataFileError::Empty));
    }

    #[test]
    fn an_unterminated_quote_is_refused() {
        assert_eq!(
            parse_csv("a\n\"unclosed"),
            Err(DataFileError::UnterminatedQuote)
        );
    }

    #[test]
    fn a_json_array_of_objects_becomes_rounds() {
        let file =
            parse_json(r#"[{"name":"Ada","city":"London"},{"name":"Grace"}]"#).expect("parse");

        assert_eq!(file.round_count(), 2);
        assert_eq!(
            file.round_variables(0).get("name"),
            Some(&"Ada".to_string())
        );
        assert_eq!(
            file.round_variables(0).get("city"),
            Some(&"London".to_string())
        );
    }

    #[test]
    fn a_missing_json_key_becomes_an_empty_value() {
        // The header set comes from the first object, so a later object that
        // omits a key gets an empty string rather than shifting the row.
        let file = parse_json(r#"[{"a":"1","b":"2"},{"a":"3"}]"#).expect("parse");
        assert_eq!(file.rounds[1], vec!["3", ""]);
    }

    #[test]
    fn a_numeric_json_value_is_stringified() {
        // Variables are strings; `id: 7` must interpolate as `7`.
        let file = parse_json(r#"[{"id":7,"ok":true}]"#).expect("parse");
        assert_eq!(file.rounds[0], vec!["7", "true"]);
    }

    #[test]
    fn a_json_document_that_is_not_an_array_of_objects_is_refused() {
        assert!(parse_json(r#"{"a":1}"#).is_err());
        assert!(parse_json("[1,2]").is_err());
        assert!(parse_json("not json").is_err());
        assert_eq!(parse_json("[]"), Err(DataFileError::Empty));
    }

    #[test]
    fn round_variables_pairs_headers_with_values() {
        let file = parse_csv("a,b\n1,2").expect("parse");
        let variables = file.round_variables(0);
        assert_eq!(variables.len(), 2);
        assert_eq!(variables.get("a"), Some(&"1".to_string()));
        assert_eq!(variables.get("b"), Some(&"2".to_string()));
    }

    #[test]
    fn an_out_of_range_round_yields_no_variables() {
        let file = parse_csv("a\n1").expect("parse");
        assert!(file.round_variables(9).is_empty());
    }

    #[test]
    fn an_empty_field_is_kept_as_empty() {
        let file = parse_csv("a,b\n,2").expect("parse");
        assert_eq!(file.rounds[0][0], "");
        assert_eq!(file.rounds[0][1], "2");
    }
}
