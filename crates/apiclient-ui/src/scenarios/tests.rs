use super::*;
use apiclient_core::model::{Auth, Body, BodyMode, KeyValue, SecretRef};
use serde_json::json;

struct WorkspaceDir(PathBuf);

impl WorkspaceDir {
    fn reopen(&self) -> AppState {
        let mut app = AppState::open(&self.0).unwrap();
        app.enable_scenarios();
        app
    }
}

impl Drop for WorkspaceDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn setup() -> (WorkspaceDir, AppState) {
    let root = WorkspaceDir(std::env::temp_dir().join(format!("qing-sun-test-{}", Uuid::new_v4())));
    let mut app = AppState::open(&root.0).unwrap();
    app.create_collection("订单".into()).unwrap();
    let folder = app.create_folder(0, None, "订单服务".into()).unwrap();
    app.create_request_in_folder(0, Some(folder), "创建订单".into())
        .unwrap();
    app.update_request(0, 0, |r| {
        r.method = "POST".into();
        r.url = "https://example.test/orders".into();
        r.headers
            .push(KeyValue::new("Content-Type", "application/json"));
        r.body = Some(Body {
            mode: BodyMode::Raw,
            raw: r#"{"customerId":"a","quantity":1}"#.into(),
            ..Body::default()
        });
    })
    .unwrap();
    app.enable_scenarios();
    (root, app)
}

fn read(app: &AppState) -> patch::Object {
    object(&app.request(0, 0).unwrap()).unwrap()
}

fn set_quantity(app: &mut AppState, value: &str) {
    app.update_scene_field(0, 0, 1, value).unwrap();
}

fn stock(app: &mut AppState) {
    set_quantity(app, "12");
    app.create_scene(0, 0, "库存不足").unwrap();
    app.select_scene(0, 0, 0).unwrap();
    app.discard_scene(0, 0).unwrap();
    app.select_scene(0, 0, 1).unwrap();
}

#[test]
fn draft_round_trip_and_saved_batch_are_independent() {
    let (root, mut app) = setup();
    stock(&mut app);
    set_quantity(&mut app, "20");
    let field = app.scene_fields(0, 0).remove(1);
    assert_eq!(
        (
            field.base.as_str(),
            field.saved.as_str(),
            field.value.as_str()
        ),
        ("1", "12", "20")
    );
    assert!(field.modified && !field.inherited);
    let mut app = root.reopen();
    assert_eq!(app.scene_info(0, 0).active, 1);
    assert_eq!(read(&app)["quantity"], 20);
    set_quantity(&mut app, "5");
    let batch = app.saved_scenarios(0, 0);
    assert_eq!(object(&batch[0]).unwrap()["quantity"], 1);
    assert_eq!(object(&batch[1]).unwrap()["quantity"], 12);
    assert_eq!(batch[0].id, batch[1].id);
    assert_eq!(app.scene_info(0, 0).changes[0].field, "quantity");
    app.revert_change(0, 0, 0).unwrap();
    assert_eq!(read(&app)["quantity"], 12);
    assert!(!app.scene_info(0, 0).dirty);
    app.restore_scene_field(0, 0, 1).unwrap();
    assert_eq!(read(&app)["quantity"], 1);
    assert!(app.scene_info(0, 0).dirty);
    app.discard_scene(0, 0).unwrap();
    assert_eq!(read(&app)["quantity"], 12);
    app.restore_scene_field(0, 0, 1).unwrap();
    app.save_scene(0, 0, false).unwrap();
    app.select_scene(0, 0, 0).unwrap();
    set_quantity(&mut app, "3");
    app.save_scene(0, 0, true).unwrap();
    app.select_scene(0, 0, 1).unwrap();
    assert_eq!(read(&app)["quantity"], 3);
}

#[test]
fn conflicts_cannot_be_forced_and_overridden_fields_stay_local() {
    let (_root, mut app) = setup();
    stock(&mut app);
    set_quantity(&mut app, "5");
    app.select_scene(0, 0, 0).unwrap();
    set_quantity(&mut app, "2");
    assert!(app.scene_info(0, 0).affected.is_empty());
    app.save_scene(0, 0, false).unwrap();
    app.update_scene_field(0, 0, 0, "b").unwrap();
    assert_eq!(app.scene_info(0, 0).conflicts, ["库存不足"]);
    assert!(app.save_scene(0, 0, true).is_err());
    app.select_scene(0, 0, 1).unwrap();
    assert_eq!(read(&app)["quantity"], 5);
    app.discard_scene(0, 0).unwrap();
    app.select_scene(0, 0, 0).unwrap();
    assert_eq!(app.scene_info(0, 0).affected, ["库存不足"]);
    assert!(app.save_scene(0, 0, false).is_err());
    app.save_scene(0, 0, true).unwrap();
    app.select_scene(0, 0, 1).unwrap();
    assert_eq!(read(&app)["customerId"], "b");
    assert_eq!(read(&app)["quantity"], 12);
}

#[test]
fn save_as_preserves_source_drafts_and_response_key_follows_uuid() {
    let (root, mut app) = setup();
    stock(&mut app);
    let source = app.scene_key(0, 0);
    assert_eq!(source, app.scene_info(0, 0).key);
    set_quantity(&mut app, "5");
    app.create_scene(0, 0, "库存充足").unwrap();
    let key = app.scene_key(0, 0);
    assert_ne!(source, key);
    assert_eq!(app.scene_info(0, 0).drafts, [false, true, false]);
    assert!(app.create_scene(0, 0, "库存充足").is_err());
    assert!(app.delete_scene(0, 0, 0).is_err());
    assert!(app.select_scene(0, 0, 10).is_err());
    app.rename_scene(0, 0, 2, "仅余五件").unwrap();
    assert_eq!(key, app.scene_key(0, 0));
    app.select_scene(0, 0, 1).unwrap();
    assert_eq!(read(&app)["quantity"], 5);
    let copy = app.save_as_request(0, 0, "新接口").unwrap();
    assert_eq!(
        object(&app.saved_request(0, copy).unwrap()).unwrap()["quantity"],
        5
    );
    assert_eq!(app.folder_chain_for(0, copy), app.folder_chain_for(0, 0));
    assert_eq!(app.scene_info(0, copy).names, [DEFAULT]);
    assert!(app.scene_info(0, 0).dirty);
    app.select_scene(0, 0, 2).unwrap();
    app.delete_scene(0, 0, 1).unwrap();
    assert_eq!(key, app.scene_key(0, 0));
    let sidecar = path((app.collections[0].id, app.saved_request(0, 0).unwrap().id));
    app.delete_request(0, 0).unwrap();
    assert!(!root.0.join(sidecar).exists());
    assert_eq!(root.reopen().scene_info(0, 0).names, [DEFAULT]);
}

#[test]
fn field_removal_is_distinct_from_null_and_invalid_json_survives_reopen() {
    let (root, mut app) = setup();
    app.update_request(0, 0, |r| {
        r.body.as_mut().unwrap().raw = r#"{"quantity": null}"#.into()
    })
    .unwrap();
    app.create_scene(0, 0, "缺失客户").unwrap();
    let mut app = root.reopen();
    assert_eq!(Value::Object(read(&app)), json!({"quantity":null}));
    app.restore_scene_field(0, 0, 0).unwrap();
    app.restore_scene_field(0, 0, 1).unwrap();
    assert_eq!(app.scene_info(0, 0).changes.len(), 2);
    app.revert_change(0, 0, 1).unwrap();
    assert_eq!(
        Value::Object(read(&app)),
        json!({"customerId":"a","quantity":null})
    );
    app.update_request(0, 0, |r| r.body.as_mut().unwrap().raw = "{".into())
        .unwrap();
    assert_eq!(root.reopen().request(0, 0).unwrap().body.unwrap().raw, "{");
    assert!(app.save_scene(0, 0, true).is_err());
    assert!(app.create_scene(0, 0, "未完成").is_err());
    assert!(app.save_as_request(0, 0, "未完成").is_err());
    assert_eq!(
        object(&app.saved_scenarios(0, 0)[1]).unwrap()["quantity"],
        Value::Null
    );
}

#[test]
fn a_draft_never_changes_its_address_or_saved_assertions_by_accident() {
    let (_root, mut app) = setup();
    app.update_request(0, 0, |r| r.method = "PATCH".into())
        .unwrap();
    assert!(app.create_scene(0, 0, "改动方法").is_err());
    app.discard_scene(0, 0).unwrap();
    app.create_scene(0, 0, "检查结果").unwrap();
    assert!(
        app.update_request(0, 0, |r| r.url = "https://other.test".into())
            .is_err()
    );
    app.select_scene(0, 0, 0).unwrap();
    app.update_request(0, 0, |r| {
        r.assertions.push(crate::assertions::blank_assertion())
    })
    .unwrap();
    app.save_scene(0, 0, false).unwrap();
    assert!(app.saved_scenarios(0, 0)[1].assertions.is_empty());
}

#[test]
fn sensitive_rows_and_json_are_session_only_and_never_echo_in_diffs() {
    let (root, mut app) = setup();
    let sidecar = path((app.collections[0].id, app.saved_request(0, 0).unwrap().id));
    app.update_request(0, 0, |r| {
        r.headers
            .push(KeyValue::new("Authorization", "Bearer test-credential"))
    })
    .unwrap();
    let info = app.scene_info(0, 0);
    assert!(!info.warning.is_empty());
    assert!(!info.changes[0].after.contains("test-credential"));
    assert!(app.save_scene(0, 0, true).is_err());
    assert!(app.create_scene(0, 0, "x").is_err());
    assert!(app.save_as_request(0, 0, "x").is_err());
    assert!(
        !std::fs::read_to_string(root.0.join(&sidecar))
            .unwrap()
            .contains("test-credential")
    );
    app.discard_scene(0, 0).unwrap();
    for text in [
        r#"{"password":"test-credential"}"#,
        r#"{"password":"test-credential"#,
    ] {
        app.update_request(0, 0, |r| r.body.as_mut().unwrap().raw = text.into())
            .unwrap();
        assert!(
            !std::fs::read_to_string(root.0.join(&sidecar))
                .unwrap()
                .contains("test-credential")
        );
        assert!(app.save_scene(0, 0, true).is_err());
    }
    app.discard_scene(0, 0).unwrap();
    app.update_request(0, 0, |r| {
        r.headers
            .push(KeyValue::new("Authorization", "Bearer {{token}}"))
    })
    .unwrap();
    app.save_scene(0, 0, true).unwrap();
}

#[test]
fn request_credentials_are_isolated_across_saves_and_resolve_without_an_environment() {
    let (_root, mut app) = setup();
    let prefix = format!("request-{}-bearer", app.request(0, 0).unwrap().id);
    let first = app.draft_auth_reference(0, 0, &prefix);
    app.auth_values.insert(first.clone(), "one".into());
    app.update_request(0, 0, |r| {
        r.auth = Some(Auth::Bearer {
            token: SecretRef::new(&first),
        })
    })
    .unwrap();
    assert_eq!(first, app.draft_auth_reference(0, 0, &prefix));
    app.save_scene(0, 0, false).unwrap();
    app.create_scene(0, 0, "备用凭据").unwrap();
    let next = app.draft_auth_reference(0, 0, &prefix);
    assert_ne!(first, next);
    app.auth_values.insert(next.clone(), "two".into());
    app.update_request(0, 0, |r| {
        r.auth = Some(Auth::Bearer {
            token: SecretRef::new(&next),
        })
    })
    .unwrap();
    let manual = app.snapshot_for_requests(0, &[&app.request(0, 0).unwrap()]);
    assert!(!manual.contains_key(&first));
    assert_eq!(manual[&next], "two");
    let batch = app.saved_scenarios(0, 0);
    let official = app.snapshot_for_requests(0, &[&batch[0], &batch[1]]);
    assert!(!official.contains_key(&next));
    assert_eq!(official[&first], "one");
}

#[test]
fn existing_user_scene_named_like_the_new_base_is_still_editable() {
    let (root, mut app) = setup();
    assert!(app.create_scene(0, 0, "基础请求").is_err());
    assert!(app.create_scene(0, 0, LEGACY_BASE).is_err());
    stock(&mut app);
    let key = app.scene_key(0, 0);
    let relative = path((app.collections[0].id, app.request(0, 0).unwrap().id));
    // Use the real versioned writer. Serializing Book directly would strip the
    // workspace's schemaVersion and exercise corruption handling instead.
    let mut book: Book = app.workspace.load_json(&relative).unwrap();
    book.scenes[0].name = "基础请求".into();
    app.workspace.save_json(&relative, &book).unwrap();
    let file = root.0.join(&relative);
    let old = std::fs::read(&file).unwrap();

    let mut app = root.reopen();
    let info = app.scene_info(0, 0);
    assert!(info.warning.is_empty(), "{}", info.warning);
    assert_eq!(info.active, 1);
    assert_eq!(info.names[1], "基础请求");
    assert_eq!(info.label(0), "基础请求");
    assert_eq!(info.label(1), "基础请求（测试场景）");
    assert_eq!(app.saved_scenarios(0, 0)[1].name, info.label(1));
    assert_eq!(std::fs::read(&file).unwrap(), old);
    app.rename_scene(0, 0, 1, "库存不足").unwrap();
    let renamed = root.reopen();
    assert_eq!(renamed.scene_key(0, 0), key);
    assert_eq!(renamed.scene_info(0, 0).label(1), "库存不足");
    assert_eq!(read(&renamed)["quantity"], 12);
}

#[test]
fn corrupted_scene_document_is_preserved_before_any_further_writes() {
    let (root, mut app) = setup();
    stock(&mut app);
    let file = root
        .0
        .join(path((app.collections[0].id, app.request(0, 0).unwrap().id)));
    std::fs::write(&file, "not-json").unwrap();
    let mut app = root.reopen();
    assert!(!app.scene_info(0, 0).warning.is_empty());
    assert!(app.update_request(0, 0, |r| r.url.clear()).is_err());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "not-json");
}

#[test]
fn removing_a_field_and_restoring_it_is_local_until_explicit_save() {
    let (root, mut app) = setup();
    app.create_scene(0, 0, "缺省值").unwrap();
    app.remove_scene_field(0, 0, 1).unwrap();
    assert!(!read(&app).contains_key("quantity"));
    assert_eq!(
        object(&app.saved_scenarios(0, 0)[1]).unwrap()["quantity"],
        1
    );
    app.save_scene(0, 0, false).unwrap();
    let mut app = root.reopen();
    app.select_scene(0, 0, 0).unwrap();
    set_quantity(&mut app, "4");
    app.save_scene(0, 0, false).unwrap();
    app.select_scene(0, 0, 1).unwrap();
    assert!(!read(&app).contains_key("quantity"));
    app.restore_scene_field(0, 0, 1).unwrap();
    assert_eq!(read(&app)["quantity"], 4);
    assert!(app.scene_fields(0, 0)[1].inherited);
}

#[test]
fn query_and_header_edits_inherit_other_rows_and_keep_duplicate_keys() {
    let (root, mut app) = setup();
    app.update_request(0, 0, |r| {
        r.params = vec![KeyValue::new("page", "1"), KeyValue::new("limit", "10")];
        r.headers.push(KeyValue::new("Accept", "application/json"));
    })
    .unwrap();
    app.save_scene(0, 0, false).unwrap();
    app.create_scene(0, 0, "第二页").unwrap();
    app.update_request(0, 0, |r| {
        r.params[0].value = "2".into();
        r.headers[1].enabled = false;
    })
    .unwrap();
    app.save_scene(0, 0, false).unwrap();
    app.select_scene(0, 0, 0).unwrap();
    app.update_request(0, 0, |r| {
        r.params[1].value = "20".into();
        r.headers.push(KeyValue::new("X-Trace", "yes"));
    })
    .unwrap();
    app.save_scene(0, 0, true).unwrap();
    app.select_scene(0, 0, 1).unwrap();
    let stored = app.request(0, 0).unwrap();
    assert_eq!(stored.params[0].value, "2");
    assert_eq!(stored.params[1].value, "20");
    assert!(!stored.headers[1].enabled);
    assert_eq!(stored.headers[2].value, "yes");
    app.update_request(0, 0, |r| r.params.push(KeyValue::new("page", "3")))
        .unwrap();
    app.save_scene(0, 0, false).unwrap();
    assert_eq!(root.reopen().request(0, 0).unwrap().params[2].value, "3");
}

#[test]
fn failed_autosave_keeps_the_current_draft_but_does_not_commit_a_new_scene() {
    let (root, mut app) = setup();
    std::fs::write(root.0.join("scenarios"), "blocked").unwrap();
    assert!(app.update_scene_field(0, 0, 1, "42").is_err());
    assert_eq!(read(&app)["quantity"], 42);
    assert!(!app.scene_info(0, 0).warning.is_empty());
    assert!(app.create_scene(0, 0, "未写入").is_err());
    assert_eq!(app.scene_info(0, 0).names, [DEFAULT]);
    assert_eq!(read(&root.reopen())["quantity"], 1);
}
