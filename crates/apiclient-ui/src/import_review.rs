//! Attach a review to the affected request, including incompatible inherited
//! settings. Only the opaque slot ID and a short description enter the project.

use crate::state::AppState;
use apiclient_core::model::{Collection, CollectionItem, Request, request::ImportReview};
use serde_json::{Value, json};
use uuid::Uuid;

fn slot(id: Uuid) -> String {
    format!("import-review:{id}")
}

/// Only call for slots minted by this import, never for IDs read from a file.
pub(crate) fn rollback(app: &AppState, project: &Collection) {
    for review in project
        .requests()
        .into_iter()
        .filter_map(Request::pending_import)
    {
        let _ = app.secrets().delete(&slot(review.source_id));
    }
}

pub fn hold(
    app: &AppState,
    request: &mut Request,
    reason: String,
    source: &str,
) -> Result<(), String> {
    let source_id = Uuid::new_v4();
    app.secrets().set(&slot(source_id), source).map_err(|_| {
        "无法安全保留未支持的导入内容，本次未创建项目。请检查本机凭据存储和工作区权限。".to_owned()
    })?;
    request.import_review = Some(ImportReview {
        source_id,
        reason,
        confirmed: false,
    });
    Ok(())
}

impl AppState {
    pub fn import_source(&self, c: usize, r: usize) -> Result<String, String> {
        let review = self
            .saved_request(c, r)
            .and_then(|request| request.import_review)
            .ok_or("当前接口没有待核对的导入内容")?;
        self.secrets()
            .get(&slot(review.source_id))
            .ok()
            .flatten()
            .ok_or_else(|| "无法读取受保护原文。请使用原导入设备和系统账户，或核对原文件。".into())
    }

    pub fn confirm_import(&mut self, c: usize, r: usize, source_id: &str) -> Result<(), String> {
        let request = self.saved_request(c, r).ok_or("接口已不存在")?;
        let review = request.pending_import().ok_or("接口已变更，请重新打开")?;
        if review.source_id.to_string() != source_id {
            return Err("接口已变更，请重新核对".into());
        }
        self.update_saved_request(c, r, |request| {
            if let Some(review) = request.import_review.as_mut() {
                review.confirmed = true;
            }
        })
    }
}

#[derive(Clone, Default)]
struct Inherited {
    auth: Option<Value>,
    events: Vec<Value>,
}

impl Inherited {
    fn auth(&mut self, owner: &str, node: &Value) {
        let Some(auth) = node.get("auth").filter(|v| !v.is_null()) else {
            return;
        };
        match auth.get("type").and_then(Value::as_str) {
            Some("inherit") => {}
            Some("noauth" | "bearer" | "basic" | "apikey") => self.auth = None,
            _ => self.auth = Some(json!({"层级":owner, "auth":auth})),
        }
    }

    fn scripts(
        &mut self,
        owner: &str,
        node: &Value,
        pre: &mut Option<String>,
        post: &mut Option<String>,
    ) {
        // Rebuild all three levels consistently, including folder events and
        // multiple events of the same type. Disabled events must never execute.
        *pre = None;
        *post = None;
        let Some(events) = node.get("event").filter(|v| !v.is_null()) else {
            return;
        };
        let Some(list) = events.as_array() else {
            self.events.push(json!({"层级":owner,"event":events}));
            return;
        };
        for event in list {
            if event["disabled"] == true {
                continue;
            }
            let script = &event["script"];
            let code = match &script["exec"] {
                Value::String(text) => Some(text.clone()),
                Value::Array(lines) => lines
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<Vec<_>>>()
                    .map(|v| v.join("\n")),
                _ => None,
            };
            let destination = match event["listen"].as_str() {
                Some("prerequest") => Some(&mut *pre),
                Some("test") => Some(&mut *post),
                _ => None,
            };
            if let (Some(code), Some(target)) = (code, destination)
                && matches!(
                    script["type"].as_str(),
                    None | Some("text/javascript" | "application/javascript")
                )
                && !requires_review(&code)
            {
                let text = target.get_or_insert_with(String::new);
                if !text.is_empty() {
                    text.push_str("\n;\n");
                }
                text.push_str(&code);
            } else {
                self.events.push(json!({"层级":owner,"event":event}));
            }
        }
    }
}

// Explicitly known gaps in the embedded pm bridge. This is a compatibility
// check, not a promise that arbitrary JavaScript can be validated statically.
fn requires_review(code: &str) -> bool {
    let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "pm.sendRequest",
        "pm.execution",
        "pm.cookies",
        "pm.iterationData",
        "pm.vault",
        "pm.require",
        "pm.visualizer",
        "pm.request.headers.add",
        "pm.request.headers.upsert",
        "pm.request.headers.remove",
        "pm.request.body.update",
        "pm.response.headers.get",
        "pm.response.to.",
        "pm.request.headers.get",
        "pm.request.url.get",
        "pm.request.url.addQueryParams",
        "postman.",
        "require(",
        "CryptoJS.",
    ]
    .iter()
    .any(|token| compact.contains(token))
}

pub(crate) fn check_postman(
    app: &AppState,
    source: &str,
    collection: &mut Collection,
    skipped: &mut Vec<String>,
) -> Result<bool, String> {
    // Row commands resolve request/folder UUIDs across the entire workspace.
    // A second Postman import may carry exactly the same item IDs. Regenerate
    // only collisions after reading extensions that refer to the source IDs.
    let mut seen: std::collections::HashSet<Uuid> = app
        .collections
        .iter()
        .flat_map(apiclient_core::model::flatten)
        .map(|entry| entry.id)
        .collect();
    unique_tree_ids(&mut collection.items, &mut seen);
    let document: Value = serde_json::from_str(source).map_err(|e| e.to_string())?;
    let result = review_requests(
        &document,
        collection,
        &mut |request, path, reason, source| {
            let original = serde_json::to_string_pretty(&source).map_err(|e| e.to_string())?;
            hold(app, request, reason.clone(), &original)?;
            skipped.push(format!(
                "待核对「{path} / {}」{reason}。核对前无法发送。",
                request.name
            ));
            Ok(())
        },
    );
    if result.is_err() {
        rollback(app, collection);
    }
    result
}

/// Run the same compatibility checks on a disposable model. No workspace or
/// credential store is available here. Native projects carry their own reviews.
pub(crate) fn preview_postman(
    source: &str,
    collection: &mut Collection,
) -> Result<Option<usize>, String> {
    let document: Value = serde_json::from_str(source).map_err(|e| e.to_string())?;
    let mut pending = 0;
    let postman = review_requests(&document, collection, &mut |_, _, _, _| {
        pending += 1;
        Ok(())
    })?;
    Ok(postman.then_some(pending))
}

fn review_requests(
    document: &Value,
    collection: &mut Collection,
    review: &mut impl FnMut(&mut Request, &str, String, Value) -> Result<(), String>,
) -> Result<bool, String> {
    if !document["info"]["schema"]
        .as_str()
        .is_some_and(|s| s.contains("postman.com"))
    {
        return Ok(false);
    }
    let mut parent = Inherited::default();
    parent.auth("项目", document);
    parent.scripts(
        "项目",
        document,
        &mut collection.pre_request_script,
        &mut collection.post_response_script,
    );
    walk(
        document,
        &mut collection.items,
        &parent,
        &collection.name,
        review,
    )?;
    Ok(true)
}

fn unique_tree_ids(items: &mut [CollectionItem], seen: &mut std::collections::HashSet<Uuid>) {
    for item in items {
        let id = match item {
            CollectionItem::Folder(folder) => &mut folder.id,
            CollectionItem::Request(request) => &mut request.id,
        };
        while !seen.insert(*id) {
            *id = Uuid::new_v4();
        }
        if let CollectionItem::Folder(folder) = item {
            unique_tree_ids(&mut folder.items, seen);
        }
    }
}

fn walk(
    source: &Value,
    items: &mut [CollectionItem],
    parent: &Inherited,
    path: &str,
    review: &mut impl FnMut(&mut Request, &str, String, Value) -> Result<(), String>,
) -> Result<(), String> {
    let rows = source["item"]
        .as_array()
        .ok_or("导入目录格式错误，请检查原文件")?;
    if rows.len() != items.len() {
        return Err("导入目录与原文件不一致，已停止导入".into());
    }
    for (row, item) in rows.iter().zip(items) {
        let mut context = parent.clone();
        match item {
            CollectionItem::Folder(folder) => {
                let path = format!("{path} / {}", folder.name);
                context.auth(&path, row);
                context.scripts(
                    &path,
                    row,
                    &mut folder.pre_request_script,
                    &mut folder.post_response_script,
                );
                walk(row, &mut folder.items, &context, &path, review)?;
            }
            CollectionItem::Request(request) => {
                let original = &row["request"];
                context.auth("接口", original);
                context.scripts(
                    "接口",
                    row,
                    &mut request.pre_request_script,
                    &mut request.post_response_script,
                );
                let mut reasons = Vec::new();
                let mut source = json!({});
                if request.url.trim().is_empty() {
                    reasons.push("未能读取完整地址，请补齐请求地址");
                    source["地址"] = original["url"].clone();
                }
                if let Some(auth) = context.auth {
                    reasons.push("鉴权方式未支持，请重新配置鉴权");
                    source["鉴权"] = auth;
                }
                if !context.events.is_empty() {
                    reasons.push("脚本含未支持的操作，已停用对应脚本");
                    source["脚本"] = Value::Array(context.events);
                }
                if let Some(body) = original.get("body").filter(|v| !v.is_null()) {
                    if body["disabled"] == true {
                        request.body = None;
                    } else if !matches!(body["mode"].as_str(), Some("raw" | "urlencoded"))
                        || (body["mode"] == "raw" && !body["raw"].is_string())
                        || (body["mode"] == "urlencoded" && !body["urlencoded"].is_array())
                    {
                        // Form-data must not silently become urlencoded. The same
                        // applies to GraphQL and file paths from another machine.
                        reasons.push("请求体未完整支持，已移除转换结果，请重新配置");
                        source["请求体"] = body.clone();
                        request.body = None;
                    }
                }
                if reasons.is_empty() {
                    continue;
                }
                review(request, path, reasons.join("；"), source)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_import_does_not_redirect_row_actions_to_the_first_project() {
        let root = std::env::temp_dir().join(format!("qing-sun-repeat-{}", Uuid::new_v4()));
        let mut app = AppState::open(&root).unwrap();
        let source = json!({
            "info":{"name":"订单","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
            "item":[{"id":Uuid::new_v4(), "name":"创建订单", "request":{"url":"https://example.invalid"}}]
        }).to_string();
        app.import_collection_text(&source).unwrap();
        app.import_collection_text(&source).unwrap();
        let first = app.saved_request(0, 0).unwrap().id;
        let second = app.saved_request(1, 0).unwrap().id;
        assert_ne!(first, second);
        assert_eq!(app.locate_request(&second.to_string()), Some((1, 0)));
        let native = apiclient_core::storage::export_collection(&app.collections[0]).unwrap();
        let reason = app.import_collection_text(&native).unwrap_err();
        assert!(reason.contains("未覆盖"), "{reason}");
        assert_eq!(app.collections.len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compatible_folder_scripts_survive_and_disabled_events_stay_inactive() {
        let scope = json!({"event":[
            {"listen":"prerequest","script":{"exec":["pm.environment.set('x','ok');"]}},
            {"listen":"test","disabled":true,"script":{"exec":["pm.sendRequest('skipped')"]}},
            {"listen":"test","script":{"exec":"pm.test('ok', () => true);"}}
        ]});
        let mut inherited = Inherited::default();
        let (mut pre, mut post) = (None, None);
        inherited.scripts("文件夹", &scope, &mut pre, &mut post);
        assert!(inherited.events.is_empty());
        assert_eq!(pre.as_deref(), Some("pm.environment.set('x','ok');"));
        assert_eq!(post.as_deref(), Some("pm.test('ok', () => true);"));
        assert!(!requires_review("setTimeout(() => {}, 100);"));
        assert!(requires_review("pm . sendRequest('test')"));
        assert!(requires_review("pm.response.to.have.status(200)"));
    }
}
