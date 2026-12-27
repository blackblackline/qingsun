//! Read-only inspection for the import dialog. Discard the parsed model and
//! credentials immediately. Only identity metadata and aggregate counts leave
//! this module, never parser diagnostics, URLs, scripts or unsupported flags.

use crate::panels::curl::{CurlError, parse_curl};
use apiclient_core::storage;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Collection,
    Environment,
    Curl,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Preview {
    pub kind: Kind,
    pub native_id: Option<uuid::Uuid>,
    pub name: String,
    pub details: String,
    pub warning: String,
}

pub(super) fn inspect(text: &str) -> Result<Preview, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("没有可导入的内容".into());
    }
    if text.split_whitespace().next() == Some("curl") {
        return curl(text);
    }
    if storage::is_postman_environment(text) {
        return environment(text);
    }
    collection(text)
}

pub(super) fn curl_name(method: &str) -> String {
    // -X accepts arbitrary input. Do not echo custom method strings.
    let method = method.to_ascii_uppercase();
    match method.as_str() {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" => {
            format!("cURL 导入 {method}")
        }
        _ => "cURL 导入".into(),
    }
}

fn curl(text: &str) -> Result<Preview, String> {
    let parsed = parse_curl(text).map_err(|error| match error {
        CurlError::NoUrl => "cURL 命令缺少请求地址",
        CurlError::UnterminatedQuote => "cURL 命令中的引号没有闭合",
        CurlError::MissingValue(_) => "cURL 参数不完整，请检查命令",
    })?;
    let flags = parsed.unsupported.len();
    Ok(Preview {
        kind: Kind::Curl,
        native_id: None,
        name: curl_name(&parsed.request.method),
        details: format!("1 个请求 · {} 个请求头", parsed.request.headers.len()),
        warning: if flags == 0 {
            String::new()
        } else {
            format!("{flags} 个 cURL 参数暂不支持，导入后需核对，确认前无法发送。")
        },
    })
}

fn environment(text: &str) -> Result<Preview, String> {
    let environment = storage::import_postman_environment(text)
        .map_err(|_| "无法解析 Postman 环境，请检查变量列表")?;
    // The importer keeps two copies of ordinary variables (initial/current).
    let secrets = environment.secret.len();
    let total = environment.current.len() + secrets;
    let unnamed = environment
        .secret
        .iter()
        .filter(|row| row.key.trim().is_empty() && !row.value.is_empty())
        .count();
    let document: serde_json::Value =
        serde_json::from_str(text).map_err(|_| "无法解析 Postman 环境")?;
    let rows = document["values"].as_array().map_or(0, Vec::len);
    let mut warning = String::new();
    if rows > total {
        warning.push_str(&format!("{} 条变量缺少有效名称，无法导入。", rows - total));
    }
    if unnamed > 0 {
        warning.push_str(&format!(
            "{unnamed} 条密钥未命名，导入后需在退出前补充名称。"
        ));
    }
    Ok(Preview {
        kind: Kind::Environment,
        native_id: None,
        name: environment.name,
        details: format!("{total} 个环境变量 · 其中 {secrets} 个密钥"),
        warning,
    })
}

fn collection(text: &str) -> Result<Preview, String> {
    let (mut project, report) = storage::import_collection_with_report(text)
        .map_err(|_| "无法识别导入内容，请检查集合、环境或 cURL 格式")?;
    let reviews = crate::import_review::preview_postman(text, &mut project)
        .map_err(|_| "集合目录格式有误，请检查文件夹和请求列表")?;
    let (folders, pending) = match reviews {
        Some(count) => (report.folders, count),
        None => {
            // Native imports do not populate ImportReport.folders.
            let folders = apiclient_core::model::flatten(&project)
                .iter()
                .filter(|row| !row.is_request())
                .count();
            let pending = project
                .requests()
                .iter()
                .filter(|request| request.pending_import().is_some())
                .count();
            (folders, pending)
        }
    };
    let mut warning = String::new();
    if pending > 0 {
        warning = format!("{pending} 个请求待核对，确认前无法发送。");
    }
    if !report.is_clean() {
        warning.push_str(&format!("{} 项内容无法完整导入。", report.skipped.len()));
    }
    Ok(Preview {
        kind: Kind::Collection,
        native_id: reviews.is_none().then_some(project.id),
        name: project.name,
        details: format!(
            "{folders} 个文件夹 · {} 个请求 · {} 个项目变量",
            report.requests,
            project.variables.len()
        ),
        warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::model::{Collection, Folder, Request, request::ImportReview};
    use serde_json::json;

    fn postman(items: serde_json::Value) -> String {
        json!({
            "info": {
                "name": "订单",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
            },
            "variable": [{"key":"token", "type":"secret", "value":"preview-marker"}],
            "item": items
        })
        .to_string()
    }

    #[test]
    fn inherited_gaps_count_affected_requests_once_without_exposing_the_source() {
        let text = postman(json!([
            {
                "name": "preview-marker",
                "auth": {"type": "oauth2"},
                "item": [
                    {"name": "preview-marker", "request": {
                        "url": "https://example.invalid",
                        "body": {"mode":"graphql", "graphql":{"query":"preview-marker"}}
                    }},
                    {"request": {"url": "https://example.invalid", "auth": {"type":"noauth"}}},
                    {"item": [
                        {"request": {"url": "https://example.invalid", "auth": {"type":"noauth"}}}
                    ], "event": [
                        {"listen":"test", "script":{"exec":"pm.sendRequest('preview-marker')"}}
                    ]}
                ]
            },
            {"request":{"url":"https://example.invalid"}}
        ]));
        let preview = inspect(&text).unwrap();
        assert_eq!(preview.kind, Kind::Collection);
        assert_eq!(preview.name, "订单");
        assert_eq!(preview.details, "2 个文件夹 · 4 个请求 · 1 个项目变量");
        assert!(preview.warning.contains("2 个请求待核对"));
        assert!(!format!("{preview:?}").contains("preview-marker"));
        assert_eq!(inspect(&text).unwrap(), preview);
    }

    #[test]
    fn disabled_events_do_not_block_a_compatible_request() {
        let text = postman(json!([{
            "event":[{"listen":"test", "disabled":true, "script":{"exec":"pm.sendRequest()"}}],
            "request":{"url":"https://example.invalid"}
        }]));
        assert!(inspect(&text).unwrap().warning.is_empty());
    }

    #[test]
    fn a_skipped_example_does_not_mark_the_request_as_blocked() {
        let text = postman(json!([{
            "name":"preview-marker", "request":{"url":"https://example.invalid"},
            "response":[{"body":"preview-marker"}]
        }]));
        let preview = inspect(&text).unwrap();
        assert_eq!(preview.warning, "1 项内容无法完整导入。");
        assert!(!format!("{preview:?}").contains("preview-marker"));
    }

    #[test]
    fn environment_counts_records_once_and_excludes_skipped_rows() {
        let text = json!({"name":"开发", "values":[
            {"key":"base","value":"https://example.invalid"},
            {"key":"token","type":"secret","value":"preview-marker"},
            {"key":" ", "type":"secret","value":"preview-marker"},
            {"value":"preview-marker"}
        ]});
        let preview = inspect(&text.to_string()).unwrap();
        assert_eq!(preview.kind, Kind::Environment);
        assert_eq!(preview.name, "开发");
        assert_eq!(preview.details, "3 个环境变量 · 其中 2 个密钥");
        assert!(preview.warning.contains("1 条变量"));
        assert!(preview.warning.contains("1 条密钥"));
        assert!(!format!("{preview:?}").contains("preview-marker"));
    }

    #[test]
    fn curl_preview_never_echoes_urls_headers_credentials_or_unknown_flags() {
        let preview = inspect(
            "curl -X preview-marker -u demo:preview-marker --other=preview-marker \
             -H 'Authorization: Bearer preview-marker' https://example.invalid/preview-marker",
        )
        .unwrap();
        assert_eq!(preview.kind, Kind::Curl);
        assert_eq!(preview.name, "cURL 导入");
        assert!(preview.warning.contains("确认前无法发送"));
        assert!(
            !format!("{preview:?}")
                .to_lowercase()
                .contains("preview-marker")
        );
        let ordinary = inspect("  curl -d '{}' https://example.invalid  ").unwrap();
        assert_eq!(ordinary.name, "cURL 导入 POST");
        assert!(ordinary.warning.is_empty());
    }

    #[test]
    fn native_collections_keep_nested_folders_and_existing_review_counts() {
        let mut project = Collection::new("订单");
        let mut folder = Folder::new("分组");
        let mut request = Request::new("接口");
        request.import_review = Some(ImportReview {
            source_id: uuid::Uuid::new_v4(),
            reason: "preview-marker".into(),
            confirmed: false,
        });
        folder.items.push(Folder::new("空文件夹").into());
        folder.items.push(request.into());
        project.items.push(folder.into());
        let preview = inspect(&storage::export_collection(&project).unwrap()).unwrap();
        assert_eq!(preview.kind, Kind::Collection);
        assert!(preview.details.contains("2 个文件夹 · 1 个请求"));
        assert!(preview.warning.contains("1 个请求待核对"));
        assert!(!format!("{preview:?}").contains("preview-marker"));
    }

    #[test]
    fn invalid_input_reports_safe_errors_including_malformed_folder_structure() {
        for text in [
            "   ",
            "preview-marker",
            "curl 'preview-marker",
            r#"{"id":"preview-marker"}"#,
            &postman(json!([{"name":"preview-marker"}])),
            &postman(json!([{"name":"preview-marker","item":false}])),
        ] {
            let error = inspect(text).unwrap_err();
            assert!(!error.is_empty());
            assert!(!error.contains("preview-marker"));
        }
    }
}
