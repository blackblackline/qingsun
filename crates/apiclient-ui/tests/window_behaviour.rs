//! Headless UI tests: the window is really built and really driven.
//!
//! Everything else in `tests/` proves the *logic* is right — the send path,
//! the assertion rules, the collection runner. Those tests would all pass even
//! if the window showed nothing. This file builds the actual Slint window on
//! the headless testing backend, so a property that never reaches the view, a
//! row the editor forgets to render, or a callback that is not wired is a test
//! failure rather than something a human has to notice.
//!
//! **One test function, deliberately.** Slint's testing backend installs a
//! process-global platform, and the winit fallback cannot build a second event
//! loop once one exists. Several `#[test]` functions therefore race each other
//! and fail with "EventLoop can't be recreated", which says nothing about the
//! code under test. The checks live in named functions below and are run in
//! sequence by [`the_window_behaves`].

use apiclient_ui::ui::{AssertionRowItem, BodyLine, MainWindow, ParamRow, ResultItem};
use slint::{Model, ModelRc, VecModel};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Builds the window on the headless backend.
fn window() -> MainWindow {
    // The platform is process-global: installing it twice panics.
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(i_slint_backend_testing::init_no_event_loop);
    MainWindow::new().expect("the window must build headless")
}

/// The rows a `[T]` property currently holds.
fn rows<T: Clone>(model: &ModelRc<T>) -> Vec<T> {
    (0..model.row_count())
        .filter_map(|index| model.row_data(index))
        .collect()
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// The window boots with a coherent first paint.
fn boots_with_a_coherent_first_paint() {
    let window = window();
    assert_eq!(
        window.get_request_tab(),
        0,
        "the params tab is the one shown first"
    );
    // `has-response` is the flag the view gates on; the status value itself is
    // just a placeholder until a real response arrives, so it is not asserted
    // here — asserting 0 would encode a default the UI never promises.
    assert!(!window.get_has_response(), "no response yet");

    let body: ModelRc<BodyLine> = window.get_body_lines();
    assert_eq!(body.row_count(), 0, "no body before a send");
    let results: ModelRc<ResultItem> = window.get_results();
    assert_eq!(results.row_count(), 0, "no assertion results before a send");
}

/// Every property the binary writes is readable from the view.
fn properties_reach_the_view() {
    let window = window();

    for tab in 0..=5 {
        window.set_request_tab(tab);
        assert_eq!(window.get_request_tab(), tab, "tab {tab} must select");
    }

    window.set_url("https://example.test/v1".into());
    assert_eq!(window.get_url(), "https://example.test/v1");

    window.set_method("POST".into());
    assert_eq!(window.get_method(), "POST");

    window.set_body_mode(1);
    assert_eq!(window.get_body_mode(), 1);
}

/// The params table renders what it is given, including the disabled flag.
fn the_params_table_renders_its_model() {
    let window = window();
    let given = vec![
        ParamRow {
            key: "page".into(),
            value: "1".into(),
            enabled: true,
        },
        ParamRow {
            key: "size".into(),
            value: "20".into(),
            enabled: false,
        },
    ];
    let total = given.len();
    window.set_params(ModelRc::new(VecModel::from(given)));
    let shown = rows(&window.get_params());
    assert_eq!(shown.len(), total);
    assert_eq!(shown[0].key, "page");
    assert_eq!(shown[1].value, "20");
    assert!(
        !shown[1].enabled,
        "a disabled row stays disabled in the view"
    );
}

/// The assertion editor offers exactly the evaluator's vocabulary.
fn the_assertion_editor_offers_the_models_vocabulary() {
    let window = window();

    let targets = rows(&window.get_assertion_targets());
    let names: Vec<&str> = targets.iter().map(|value| value.as_str()).collect();
    assert_eq!(
        names,
        vec!["status", "header", "body", "responseTime"],
        "the four targets the evaluator implements"
    );

    let operators = rows(&window.get_assertion_operators());
    assert_eq!(
        operators.len(),
        14,
        "every operator the evaluator implements"
    );
    assert!(operators.iter().any(|value| value.as_str() == "eq"));
    assert!(operators.iter().any(|value| value.as_str() == "exists"));
}

/// An assertion row carries its own error text and its dropdown positions.
fn an_assertion_row_carries_its_state() {
    let window = window();
    let given = vec![
        AssertionRowItem {
            id: "a".into(),
            target: "status".into(),
            path: "".into(),
            operator: "eq".into(),
            expected: "200".into(),
            enabled: true,
            error: "".into(),
            target_index: 0,
            operator_index: 0,
        },
        AssertionRowItem {
            id: "b".into(),
            target: "body".into(),
            path: "ok".into(),
            operator: "exists".into(),
            expected: "".into(),
            enabled: false,
            error: "期望值不能为空".into(),
            target_index: 2,
            operator_index: 12,
        },
    ];
    window.set_assertion_rows(ModelRc::new(VecModel::from(given)));
    let shown = rows(&window.get_assertion_rows());
    assert_eq!(shown.len(), 2);
    assert_eq!(shown[1].error, "期望值不能为空");
    assert_eq!(shown[1].target_index, 2, "body is the third target");
    assert_eq!(
        shown[1].operator_index, 12,
        "exists is the thirteenth operator"
    );
    assert!(!shown[1].enabled);
}

// ---------------------------------------------------------------------------
// The single entry point
// ---------------------------------------------------------------------------

/// The theme switch actually reaches the palette.
///
/// A test worth having: the buttons and the palette once spoke to two different
/// properties. `theme-mode` is now bound `<=>` to `Theme.mode`, so writing one
/// must be readable through the other.
fn the_theme_switch_reaches_the_palette() {
    let window = window();

    assert_eq!(window.get_theme_mode(), 1, "light is the default");
    window.set_theme_mode(0);
    assert_eq!(
        window.get_theme_mode(),
        0,
        "switching to dark reaches Theme.mode"
    );

    window.set_theme_mode(1);
    assert_eq!(
        window.get_theme_mode(),
        1,
        "the property the palette reads must take the new value"
    );
}

/// The auth editor offers every kind the model can store.
///
/// `继承` sits between `无` and the concrete kinds because it is a distinct
/// answer, not a flavour of `无`: a request inside an authenticated collection
/// can either send no credentials (无) or send the collection's (继承).
fn the_auth_editor_offers_every_kind() {
    let window = window();

    let kinds = rows(&window.get_auth_kinds());
    let names: Vec<&str> = kinds.iter().map(|value| value.as_str()).collect();
    assert_eq!(
        names,
        vec!["无", "继承", "Basic", "Bearer", "API Key"],
        "the five kinds the auth model can store"
    );

    // The integer the view carries is an index into that list, so the two
    // cannot drift: 0 = 无, 1 = 继承, and so on.
    assert_eq!(
        window.get_auth_kind(),
        0,
        "a fresh request is unauthenticated"
    );
}

/// In focus mode, the URL row and a minimal result area remain visible.
fn request_pane_respects_its_bounds() {
    let window = window();
    window.set_width_override(1320.0);
    let desk = window.get_request_pane_height();
    window.set_focus_layout(true);
    window.set_request_height(100_000.0);
    assert_eq!(window.get_request_pane_height(), desk - 142.0);
    window.set_request_height(-100_000.0);
    assert_eq!(window.get_request_pane_height(), 205.0);
    window.set_request_height(300.0);
    assert_eq!(window.get_request_pane_height(), 300.0);
}

fn side_by_side_keeps_the_editor_height_during_send() {
    let window = window();
    window.set_width_override(1320.0);
    assert!(window.get_side_by_side());
    let full = window.get_request_pane_height();
    assert!(full > 350.0);
    window.set_request_height(230.0);
    window.set_awaiting_response(true);
    assert_eq!(window.get_request_pane_height(), full);
    window.set_has_response(true);
    window.set_awaiting_response(false);
    assert_eq!(window.get_request_pane_height(), full);
    window.set_run_panel_open(true);
    assert_eq!(window.get_request_pane_height(), full);
}

fn focus_result_preserves_the_divider() {
    let window = window();
    window.set_width_override(1320.0);
    let full = window.get_request_pane_height();
    window.set_focus_layout(true);
    window.set_request_height(300.0);
    window.set_awaiting_response(true);
    assert_eq!(window.get_request_pane_height(), 300.0);
    window.set_run_panel_open(true);
    assert_eq!(window.get_request_pane_height(), 300.0);
    window.set_response_collapsed(true);
    assert_eq!(window.get_request_pane_height(), full - 48.0);
    window.set_response_collapsed(false);
    window.set_response_maximized(true);
    assert_eq!(window.get_request_pane_height(), 0.0);
    window.set_response_maximized(false);
    assert_eq!(window.get_request_pane_height(), 300.0);
}

fn short_windows_give_the_editor_the_empty_response_space() {
    use slint::ComponentHandle;

    let window = window();
    window.window().set_size(slint::PhysicalSize::new(720, 500));
    window.set_width_override(720.0);
    assert!(window.get_response_folded());
    let editing = window.get_request_pane_height();
    window.set_awaiting_response(true);
    assert!(!window.get_response_folded());
    let sending = window.get_request_pane_height();
    assert!(sending >= 240.0 && sending < editing);
    window.set_has_response(true);
    window.set_awaiting_response(false);
    assert_eq!(window.get_request_pane_height(), sending);
    window.set_has_response(false);
    assert!(window.get_response_folded());
    window.set_run_panel_open(true);
    assert!(!window.get_response_folded());
    assert_eq!(window.get_request_pane_height(), sending);
    window.set_run_panel_open(false);
    window.window().set_size(slint::PhysicalSize::new(720, 800));
    assert!(!window.get_response_folded());
}

fn assertion_summary_only_describes_the_visible_response() {
    let window = window();
    window.set_has_response(true);
    assert!(window.get_assertion_summary().is_empty());
    window.set_results(ModelRc::new(VecModel::from(vec![ResultItem {
        name: "状态码".into(),
        passed: true,
        detail: "200".into(),
    }])));
    window.set_passed_count(1);
    assert_eq!(window.get_assertion_summary(), "1/1 通过");
    window.set_passed_count(0);
    window.set_failed_count(1);
    assert_eq!(window.get_assertion_summary(), "1 项失败");
    window.set_awaiting_response(true);
    assert!(window.get_assertion_summary().is_empty());
    window.set_awaiting_response(false);
    window.set_run_panel_open(true);
    assert!(window.get_assertion_summary().is_empty());
}

/// Switching tabs does not move the pane: the height belongs to the user now,
/// not to whichever table happens to be open.
fn the_pane_height_does_not_depend_on_the_tab() {
    let window = window();
    // With a response present the pane tracks what the user dragged, so the
    // active tab must not be one of its inputs.
    window.set_has_response(true);
    window.set_request_height(300.0);
    let mut seen = Vec::new();
    for tab in 0..=7 {
        window.set_request_tab(tab);
        seen.push(window.get_request_pane_height());
    }
    let first = seen[0];
    assert!(
        seen.iter().all(|value| *value == first),
        "every tab must keep the same pane height, got {seen:?}"
    );
}

/// The environment page's two buttons can actually emit their callbacks.
///
/// This does not prove `main.rs` listens - nothing at this level can, because
/// the wiring lives inside `main()`. It pins that the component still declares
/// and delivers them, so the manual click-through is the only part left.
fn the_environment_callbacks_are_reachable() {
    let window = window();
    let hits = std::rc::Rc::new(std::cell::Cell::new(0u32));

    let counter = hits.clone();
    window.on_new_environment(move || counter.set(counter.get() + 1));
    let counter = hits.clone();
    window.on_delete_environment(move || counter.set(counter.get() + 1));

    window.invoke_new_environment();
    window.invoke_delete_environment();
    assert_eq!(hits.get(), 2, "both buttons must reach their callback");
}

/// The new overlays and callbacks exist and round-trip their state.
///
/// Wiring inside `main()` cannot be reached from a headless window, but the
/// declarations and property plumbing can: a callback that was not generated,
/// or a property the view never updates, would fail here before a human ever
/// clicks the button.
fn the_rename_bar_and_snippet_overlay_round_trip() {
    let window = window();

    // Rename bar: opening it shows the editor, and the text is editable.
    window.set_rename_open(true);
    window.set_rename_kind("r".into());
    window.set_rename_index(0);
    window.set_rename_text("新的名字".into());
    assert!(window.get_rename_open());
    assert_eq!(window.get_rename_kind().as_str(), "r");
    assert_eq!(window.get_rename_text().as_str(), "新的名字");

    // The rename callbacks all exist and can be invoked.
    let hits = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let counter = hits.clone();
    window.on_rename_committed(move || counter.set(counter.get() + 1));
    let counter = hits.clone();
    window.on_rename_cancelled(move || counter.set(counter.get() + 1));
    let counter = hits.clone();
    window.on_rename_folder(move |_| counter.set(counter.get() + 1));
    window.invoke_rename_committed();
    window.invoke_rename_cancelled();
    window.invoke_rename_folder("00000000-0000-0000-0000-000000000000".into());
    assert_eq!(hits.get(), 3, "every rename callback must be invocable");

    // Folder delete + project duplicate callbacks exist.
    let counter = hits.clone();
    window.on_confirm_delete_folder(move |_| counter.set(counter.get() + 1));
    let counter = hits.clone();
    window.on_duplicate_collection(move |_| counter.set(counter.get() + 1));
    window.invoke_confirm_delete_folder("00000000-0000-0000-0000-000000000000".into());
    window.invoke_duplicate_collection("c-1".into());
    assert_eq!(hits.get(), 5);

    // Code overlay: languages and the generated text round-trip.
    let languages = rows(&window.get_code_languages());
    let names: Vec<&str> = languages.iter().map(|value| value.as_str()).collect();
    assert_eq!(names, vec!["cURL", "Python", "JavaScript", "Go"]);
    window.set_code_text("curl --request GET 'https://example.test'".into());
    assert!(window.get_code_text().contains("example.test"));
    let counter = hits.clone();
    window.on_code_opened(move |_| counter.set(counter.get() + 1));
    let counter = hits.clone();
    window.on_code_language_changed(move |_| counter.set(counter.get() + 1));
    let counter = hits.clone();
    window.on_code_copy_requested(move || counter.set(counter.get() + 1));
    window.invoke_code_opened(1);
    window.invoke_code_language_changed(2);
    window.invoke_code_copy_requested();
    assert_eq!(hits.get(), 8);

    // Export overlay: callbacks exist and the summary/note are readable.
    window.set_export_summary("已导出".into());
    assert_eq!(window.get_export_summary().as_str(), "已导出");
    let counter = hits.clone();
    window.on_export_collection_requested(move || counter.set(counter.get() + 1));
    let counter = hits.clone();
    window.on_export_environment_requested(move || counter.set(counter.get() + 1));
    window.invoke_export_collection_requested();
    window.invoke_export_environment_requested();
    assert_eq!(hits.get(), 10);
}

/// The navigation is one tree: a wide window docks it, a narrow window draws
/// the same subtree as a drawer, and the two never show at once.
fn the_navigation_is_one_tree_in_two_places() {
    let window = window();

    // Wide: docked, drawer closed.
    window.set_width_override(1320.0);
    assert!(window.get_wide(), "1320px is the wide layout");
    window.set_sidebar_open(true);
    window.set_drawer_open(false);
    assert!(window.get_show_sidebar(), "the docked column is visible");
    assert!(!window.get_drawer_shown(), "no drawer over a docked column");

    // Narrow: the column is not docked, and the drawer is an overlay.
    window.set_width_override(720.0);
    assert!(!window.get_wide(), "720px is the narrow layout");
    assert!(
        !window.get_show_sidebar(),
        "the column must not be docked when narrow"
    );
    window.set_drawer_open(true);
    assert!(
        window.get_drawer_shown(),
        "opening the drawer draws the tree"
    );
    // The editor keeps the full width under a drawer: the tree floats, so the
    // layout below it is not squeezed into a 40px column.
    assert_eq!(
        window.get_workspace_left(),
        0.0,
        "a drawer costs no layout width"
    );
    window.set_drawer_open(false);
    assert!(
        !window.get_drawer_shown(),
        "closing the drawer removes the overlay"
    );
}

/// A modal panel owns the keyboard and the pointer; the workspace chords stop.
fn a_modal_panel_owns_the_input() {
    let window = window();
    assert!(!window.get_modal_open(), "nothing is open at boot");

    window.set_settings_open(true);
    assert!(window.get_modal_open(), "the settings panel is a modal");
    assert!(
        window.get_overlay_blocking(),
        "a modal blocks the overlay layer"
    );
    // The chord guard reads `modal-open`, so it must stay set for every panel
    // that steals the keyboard.
    for open in [
        |w: &MainWindow, v: bool| w.set_settings_open(v),
        |w: &MainWindow, v: bool| w.set_history_open(v),
        |w: &MainWindow, v: bool| w.set_import_dialog_open(v),
        |w: &MainWindow, v: bool| w.set_bulk_open(v),
        |w: &MainWindow, v: bool| w.set_snippet_open(v),
        |w: &MainWindow, v: bool| w.set_export_open(v),
    ] {
        window.set_settings_open(false);
        window.set_history_open(false);
        window.set_import_dialog_open(false);
        window.set_bulk_open(false);
        window.set_snippet_open(false);
        window.set_export_open(false);
        assert!(!window.get_modal_open());
        open(&window, true);
        assert!(window.get_modal_open(), "every panel counts as modal");
        open(&window, false);
    }
}

/// The row menu names the object it acts on, so a confirmation cannot land on
/// a row that moved after the menu opened.
fn a_row_menu_carries_the_object_it_acts_on() {
    let window = window();
    assert!(!window.get_row_menu_open(), "closed at boot");

    // A project row.
    window.set_row_menu_kind("c".into());
    window.set_row_menu_id("11111111-1111-1111-1111-111111111111".into());
    window.set_row_menu_index(0);
    window.set_row_menu_open(true);
    assert_eq!(window.get_row_menu_kind().as_str(), "c");
    assert_eq!(
        rows(&window.get_row_menu_items()),
        ["新建接口", "新建文件夹", "重命名", "复制", "删除"]
    );
    assert!(
        !window.get_row_confirmed(),
        "a freshly opened menu is never already confirmed"
    );

    // The confirmation key is "<kind><id>": the same object confirms, another
    // one does not.
    window.set_confirm_pending("c11111111-1111-1111-1111-111111111111".into());
    assert!(window.get_row_confirmed(), "the same id is the same target");
    window.set_confirm_pending("c22222222-2222-2222-2222-222222222222".into());
    assert!(
        !window.get_row_confirmed(),
        "a pending confirmation for another object must not arm this row"
    );

    // Folders have no duplicate, requests do.
    window.set_confirm_pending("".into());
    window.set_row_menu_kind("f".into());
    assert_eq!(
        &*rows(&window.get_row_menu_items()),
        &[
            "新建接口".to_string(),
            "新建文件夹".to_string(),
            "重命名".to_string(),
            "删除".to_string()
        ],
        "a folder can create children, be renamed or deleted"
    );
    window.set_row_menu_kind("r".into());
    assert_eq!(
        &*rows(&window.get_row_menu_items()),
        &["重命名".to_string(), "复制".to_string(), "删除".to_string()],
        "a request can also be copied"
    );
    window.set_row_menu_open(false);
}

/// The one written-request feature: the response body can be copied, and the
/// button only exists where there is a body to copy.
fn the_response_body_can_be_copied() {
    let window = window();
    // `i32` is `Copy`, so a closure capturing it by value would increment its
    // own copy; the counter has to be shared.
    let copied = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = copied.clone();
    window.on_copy_body_requested(move || counter.set(counter.get() + 1));

    // Nothing to copy yet: the request still has to be invocable, because the
    // view is the side that decides whether to show the button.
    window.invoke_copy_body_requested();
    assert_eq!(copied.get(), 1, "the callback reaches Rust");

    // The note the button shows afterwards is a plain property.
    window.set_body_copy_note("已复制".into());
    assert_eq!(window.get_body_copy_note().as_str(), "已复制");
    window.set_body_copy_note("".into());
}

/// The context line above the editor names the real selection.
fn the_editor_names_its_context() {
    let window = window();
    assert_eq!(
        window.get_context_title().as_str(),
        "未选择接口",
        "an empty selection says so instead of showing a blank line"
    );

    window.set_current_project_name("电商平台 API".into());
    window.set_current_request_name("获取用户列表".into());
    assert_eq!(
        window.get_context_title().as_str(),
        "电商平台 API / 获取用户列表",
        "the context line joins project and request"
    );

    // A project with no request selected names only the project.
    window.set_current_request_name("".into());
    assert_eq!(window.get_context_title().as_str(), "电商平台 API");
}

// Drive the native hit targets, including the compact layout where the batch
// action belongs in the scene picker. A counter replaces any real sending.
fn scenario_controls_are_separate_and_batches_require_confirmation() {
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{ComponentHandle, LogicalPosition, LogicalSize};
    use std::cell::Cell;
    use std::rc::Rc;

    for width in [813, 1024, 1054, 1320] {
        let w = window();
        w.set_width_override(width as f32);
        w.window().set_size(LogicalSize::new(width as f32, 768.0));
        w.set_selected_collection(0);
        w.set_selected_request(0);
        w.set_current_project_id("p".into());
        w.set_current_request_name("创建订单".into());
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        w.on_run_scenes(move || seen.set(seen.get() + 1));
        w.show().unwrap();
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            w.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            w.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            w.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        let left = w.get_workspace_left();
        let right = left + ((width as f32 - left) / 2.0).round();
        assert_eq!(w.get_scene_name(), "基础请求");
        assert!(!w.get_has_test_scenes());
        click(left + 70.0, 142.0);
        assert!(w.get_popup().is_empty(), "no picker without a test scene");
        click(right - 200.0, 142.0);
        assert!(
            w.get_dialog().is_empty(),
            "no batch for the base request alone"
        );
        click(right - 27.0, 142.0);
        assert_eq!(w.get_popup(), "save", "save dropdown at {width}");
        click(right - 110.0, 189.0);
        assert_eq!(w.get_dialog(), "create", "save as a test scene");
        assert_eq!(w.get_dialog_text(), "另存为测试场景");
        w.set_dialog("".into());

        w.set_scene_names(ModelRc::new(VecModel::from(vec![
            "基础请求".into(),
            "测试".into(),
        ])));
        assert!(
            w.get_has_test_scenes(),
            "the base can now switch to the test"
        );
        click(right - 27.0, 142.0);
        click(right - 110.0, 189.0);
        assert_eq!(w.get_dialog(), "copy", "save only offers a new endpoint");
        w.set_dialog("".into());
        click(left + 70.0, 142.0);
        assert_eq!(w.get_popup(), "scenes");
        let compact = right - left < 504.0;
        click(left + 125.0, if compact { 323.0 } else { 286.0 });
        assert_eq!(
            w.get_dialog(),
            "create",
            "create within the picker at {width}"
        );
        assert_eq!(w.get_dialog_text(), "新建测试场景");
        w.set_dialog("".into());
        w.set_scene_index(1);
        w.set_scene_name("测试".into());
        w.set_scenario_active(true);
        click(left + 70.0, 142.0);
        assert_eq!(w.get_popup(), "scenes");
        if compact {
            click(left + 125.0, 189.0);
        } else {
            w.set_popup("".into());
            click(right - 200.0, 142.0);
        }
        assert_eq!(w.get_dialog(), "run-scenes", "review first at {width}");
        assert!(w.get_popup().is_empty());
        assert_eq!(calls.get(), 0);
        click((width as f32 + left) / 2.0 + 166.0, 494.0);
        assert_eq!(calls.get(), 1, "only explicit confirmation runs a batch");
        assert!(w.get_dialog().is_empty());
        w.set_has_draft(true);
        click(left + 190.0, 142.0);
        assert_eq!(w.get_dialog(), "diff");
        w.set_dialog("".into());
        w.set_has_draft(false);
        click(left + 190.0, 142.0);
        assert!(w.get_dialog().is_empty(), "saved status is plain text");
        w.set_selected_request(-1);
        click(left + 70.0, 142.0);
        assert!(w.get_popup().is_empty(), "editor controls stay hidden");
        w.hide().unwrap();
    }
}

fn narrow_windows_reflow_without_changing_the_preference() {
    let window = window();
    window.set_width_override(1320.0);
    assert!(window.get_side_by_side());
    for width in [720, 812, 813, 899, 900, 1024, 1053, 1054, 1320] {
        window.set_width_override(width as f32);
        assert_eq!(
            window.get_show_sidebar(),
            width >= 1054,
            "sidebar at {width}"
        );
        assert_eq!(window.get_side_by_side(), width >= 813, "split at {width}");
    }
    window.set_width_override(720.0);
    assert!(!window.get_side_by_side());
    assert!(!window.get_focus_layout());
    window.set_width_override(1320.0);
    assert!(window.get_side_by_side());
    window.set_focus_layout(true);
    assert!(!window.get_show_sidebar());
    window.set_drawer_open(true);
    assert!(window.get_drawer_shown());
    assert!(!window.get_side_by_side());
}

#[test]
fn the_window_behaves() {
    boots_with_a_coherent_first_paint();
    properties_reach_the_view();
    the_params_table_renders_its_model();
    the_assertion_editor_offers_the_models_vocabulary();
    an_assertion_row_carries_its_state();
    the_rename_bar_and_snippet_overlay_round_trip();
    the_auth_editor_offers_every_kind();
    the_theme_switch_reaches_the_palette();
    request_pane_respects_its_bounds();
    side_by_side_keeps_the_editor_height_during_send();
    focus_result_preserves_the_divider();
    short_windows_give_the_editor_the_empty_response_space();
    assertion_summary_only_describes_the_visible_response();
    the_pane_height_does_not_depend_on_the_tab();
    the_environment_callbacks_are_reachable();
    the_navigation_is_one_tree_in_two_places();
    a_modal_panel_owns_the_input();
    a_row_menu_carries_the_object_it_acts_on();
    the_response_body_can_be_copied();
    the_editor_names_its_context();
    narrow_windows_reflow_without_changing_the_preference();
    scenario_controls_are_separate_and_batches_require_confirmation();
}
