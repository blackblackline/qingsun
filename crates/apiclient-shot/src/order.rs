//! Repeatable order draft for the side-by-side and focus layouts.
//! Everything is local to the offscreen component, including the response.

use crate::Scene;
use apiclient_ui::highlight::highlight_json;
use apiclient_ui::ui::{
    AssertionRowItem, CollectionRow, DraftChange, HeaderItem, MainWindow, ParamRow, ResultItem,
    ScenarioField, SidebarRow, TabInfo,
};
use slint::{ModelRc, VecModel};

const CREATE_URL: &str = "{{baseUrl}}/api/order/create";
const REQUEST: &str = r#"{
  "customerId": "U-10086",
  "productId": "SKU-2048",
  "quantity": 20,
  "amount": 2000,
  "currency": "CNY",
  "remark": "测试订单"
}"#;
const RESPONSE: &str = r#"{
  "code": "INSUFFICIENT_STOCK",
  "success": false,
  "message": "商品库存不足",
  "data": {
    "available": 10,
    "requested": 20
  }
}"#;

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

fn folder(id: &str, name: &str) -> SidebarRow {
    SidebarRow {
        id: id.into(),
        name: name.into(),
        is_folder: true,
        has_children: true,
        expanded: true,
        request_index: -1,
        ..Default::default()
    }
}

fn request(index: i32, name: &str, method: &str, url: &str) -> SidebarRow {
    SidebarRow {
        id: format!("r{index}").into(),
        name: name.into(),
        method: method.into(),
        url: url.into(),
        depth: 1,
        request_index: index,
        ..Default::default()
    }
}

pub(super) fn apply(window: &MainWindow, scene: &Scene) {
    let method = scene.method.as_deref().unwrap_or("POST");
    let url = scene.url.as_deref().unwrap_or(CREATE_URL);
    window.set_collections(model(vec![CollectionRow {
        name: window.get_current_project_name(),
        id: window.get_current_project_id(),
        collection_index: 0,
    }]));
    window.set_requests(model(vec![
        folder("f1", "订单服务"),
        request(0, "创建订单", method, url),
        request(1, "查询订单", "GET", "{{baseUrl}}/api/order/{{orderId}}"),
        request(2, "取消订单", "POST", "{{baseUrl}}/api/order/cancel"),
        folder("f2", "用户服务"),
        request(3, "用户列表", "GET", "{{baseUrl}}/api/users"),
        request(4, "创建用户", "POST", "{{baseUrl}}/api/users"),
        folder("f3", "库存服务"),
        request(5, "库存查询", "GET", "{{baseUrl}}/api/stock"),
        request(6, "锁定库存", "POST", "{{baseUrl}}/api/stock/lock"),
        request(7, "释放库存", "POST", "{{baseUrl}}/api/stock/release"),
    ]));
    window.set_tabs(model(vec![
        TabInfo {
            title: "创建订单".into(),
            active: true,
            index: 0,
        },
        TabInfo {
            title: "查询订单".into(),
            active: false,
            index: 1,
        },
    ]));
    window.set_selected_request(0);
    window.set_current_request_name("创建订单".into());
    window.set_method(method.into());
    window.set_url(url.into());
    window.set_body_mode(scene.body_mode.unwrap_or(0));
    window.set_request_body(scene.body.as_deref().unwrap_or(REQUEST).into());
    if scene.headers.is_empty() {
        window.set_headers(model(vec![ParamRow {
            key: "Content-Type".into(),
            value: "application/json".into(),
            enabled: true,
        }]));
    }
    apply_draft(window);
    apply_response(window);
}

fn apply_draft(window: &MainWindow) {
    window.set_scene_name("库存不足".into());
    window.set_scene_names(model(vec![
        "基础请求".into(),
        "库存不足".into(),
        "商品不存在".into(),
        "金额异常".into(),
    ]));
    window.set_scene_index(1);
    window.set_scenario_active(true);
    window.set_has_draft(true);
    let mut fields = Vec::new();
    let mut changes = Vec::new();
    for (key, base, edits) in [
        ("customerId", r#""U-10086""#, None),
        ("productId", r#""SKU-2048""#, None),
        ("quantity", "1", Some(("12", "20"))),
        ("amount", "100", Some(("1200", "2000"))),
        ("currency", r#""CNY""#, None),
        ("remark", r#""测试订单""#, None),
    ] {
        let (saved, value) = edits.unwrap_or((base, base));
        let inherited = base == value;
        let modified = saved != value;
        fields.push(ScenarioField {
            key: key.into(),
            base: base.into(),
            saved: saved.into(),
            value: value.into(),
            source: if modified { "草稿" } else { "继承" }.into(),
            modified,
            inherited,
        });
        if modified {
            changes.push(DraftChange {
                key: key.into(),
                before: saved.into(),
                after: value.into(),
            });
        }
    }
    window.set_scenario_fields(model(fields));
    window.set_draft_changes(model(changes));
}

fn apply_response(window: &MainWindow) {
    window.set_response_origin("14:32:16 · 开发环境 · 库存不足 · 草稿".into());
    window.set_has_response(true);
    window.set_awaiting_response(false);
    window.set_response_status(200);
    window.set_response_status_text("OK".into());
    window.set_response_time(128);
    window.set_response_size(RESPONSE.len() as i32);
    window.set_body_lines(model(highlight_json(RESPONSE)));
    window.set_response_headers(model(vec![
        HeaderItem {
            key: "content-type".into(),
            value: "application/json; charset=utf-8".into(),
        },
        HeaderItem {
            key: "content-length".into(),
            value: RESPONSE.len().to_string().into(),
        },
    ]));
    window.set_assertion_rows(model(vec![
        AssertionRowItem {
            id: "a1".into(),
            target: "status".into(),
            operator: "eq".into(),
            enabled: true,
            expected: "200".into(),
            ..Default::default()
        },
        AssertionRowItem {
            id: "a2".into(),
            target: "body".into(),
            target_index: 2,
            path: "code".into(),
            operator: "eq".into(),
            enabled: true,
            expected: "INSUFFICIENT_STOCK".into(),
            ..Default::default()
        },
    ]));
    window.set_results(model(vec![
        ResultItem {
            name: "HTTP 状态码等于 200".into(),
            passed: true,
            detail: "200".into(),
        },
        ResultItem {
            name: "业务码等于 INSUFFICIENT_STOCK".into(),
            passed: true,
            detail: "INSUFFICIENT_STOCK".into(),
        },
    ]));
    window.set_passed_count(2);
    window.set_failed_count(0);
}
