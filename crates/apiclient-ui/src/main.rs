//! Native entry point for the Slint UI.
//!
//! The UI runs on Slint's **software renderer**, which is the whole reason this
//! crate exists: it never opens a GPU context, so the graphics driver is never
//! mapped into the process. Measured on the development machine, that is the
//! difference between ~6 MB and ~149 MB of private memory, because egui's GL
//! path loaded `amdxc64.dll` (135 MB) and `atio6axx.dll` (80 MB).
//!
//! View logic stays in `.slint` files; this file owns the state and the
//! translation from `apiclient-core` types into Slint models.

// Only development builds need a console. Startup errors in the Windows
// desktop app are reported through a native dialog.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::rc::Rc;
use std::sync::Arc;

use slint::{Model, SharedString};

use apiclient_core::http::CancellationToken;
use apiclient_core::model::KeyValue;

use apiclient_ui::{assertion_editor, body, collection_runner, runner, state};

mod navigation;
mod scene_run;
mod studio;
#[cfg(windows)]
mod windows_shell;

use runner::{Engines, SendJob};
use state::AppState;

use apiclient_ui::ui::*;

/// Splits a JSON document into colourised lines for the response viewer.
///
/// A hand-written scanner rather than a serializer round-trip: the viewer must
/// show the body exactly as received, including whitespace and key order, which
/// `serde_json` would normalise away.
fn param_rows(rows: &[KeyValue]) -> Vec<ParamRow> {
    rows.iter()
        .map(|row| ParamRow {
            key: row.key.as_str().into(),
            value: row.value.as_str().into(),
            enabled: row.enabled,
        })
        .collect()
}

/// Builds the sidebar rows for a collection: folders and requests in tree order.
///
/// `collapsed` contains the IDs of folders the user closed. A collapsed folder hides its
/// descendants but keeps its own row, so the arrow that closed it is still
/// there to reopen it.
fn request_rows(
    collection: &apiclient_core::model::Collection,
    collapsed: &[String],
    query: &str,
) -> Vec<SidebarRow> {
    let entries = apiclient_core::model::flatten(collection);
    let requests = apiclient_core::model::all_requests(collection);
    let query = query.trim().to_lowercase();
    let direct_matches: Vec<bool> = entries
        .iter()
        .map(|entry| {
            if query.is_empty() {
                return true;
            }
            if entry.name.to_lowercase().contains(&query) {
                return true;
            }
            entry
                .request_index
                .and_then(|index| requests.get(index))
                .is_some_and(|request| {
                    request.method.to_lowercase().contains(&query)
                        || request.url.to_lowercase().contains(&query)
                })
        })
        .collect();

    // A matching request keeps its ancestor folders visible. A matching folder
    // shows its descendants too, and search mode always expands those folders.
    let mut visible = vec![query.is_empty(); entries.len()];
    if !query.is_empty() {
        let mut folder_stack = Vec::<usize>::new();
        for index in 0..entries.len() {
            while folder_stack
                .last()
                .is_some_and(|parent| entries[*parent].depth >= entries[index].depth)
            {
                folder_stack.pop();
            }

            if direct_matches[index] {
                visible[index] = true;
                for parent in &folder_stack {
                    visible[*parent] = true;
                }
                if entries[index].kind == apiclient_core::model::TreeKind::Folder {
                    for descendant in (index + 1)..entries.len() {
                        if entries[descendant].depth <= entries[index].depth {
                            break;
                        }
                        visible[descendant] = true;
                    }
                }
            }

            if entries[index].kind == apiclient_core::model::TreeKind::Folder {
                folder_stack.push(index);
            }
        }
    }

    let mut rows = Vec::new();
    // While inside a collapsed folder, deeper rows are skipped. `hidden_at` is
    // the depth of the folder that hid them, which is only meaningful while the
    // walk stays deeper than it.
    let mut hidden_at: Option<usize> = None;

    for (index, entry) in entries.into_iter().enumerate() {
        if !visible[index] {
            continue;
        }
        if let Some(depth) = hidden_at {
            if entry.depth > depth {
                continue;
            }
            hidden_at = None;
        }

        let entry_id = entry.id.to_string();
        let is_collapsed = query.is_empty()
            && entry.kind == apiclient_core::model::TreeKind::Folder
            && collapsed.iter().any(|id| id == &entry_id);
        let (method, url) = entry
            .request_index
            .and_then(|request_index| requests.get(request_index))
            .map(|request| (request.method.as_str(), request.url.as_str()))
            .unwrap_or(("", ""));

        let review = entry
            .request_index
            .and_then(|i| requests.get(i))
            .is_some_and(|request| request.pending_import().is_some());
        rows.push(SidebarRow {
            name: if review {
                format!("待核对 · {}", entry.name).into()
            } else {
                entry.name.as_str().into()
            },
            id: entry_id.into(),
            method: method.into(),
            url: url.into(),
            depth: entry.depth as i32,
            is_folder: entry.kind == apiclient_core::model::TreeKind::Folder,
            request_index: entry.request_index.map_or(-1, |index| index as i32),
            expanded: !is_collapsed,
            has_children: entry.has_children,
        });

        if is_collapsed && entry.has_children {
            hidden_at = Some(entry.depth);
        }
    }
    rows
}

/// A completed send, carried from the worker to the UI thread as plain values.
struct SendCompletion {
    target_ids: (String, String),
    snapshot: apiclient_ui::panels::response_pane::ResponseSnapshot,
    scene_key: String,
}

/// A directory may exist but deny file creation. Test an actual write using a
/// unique, exclusively created file, and remove only that file even on error.
fn probe_workspace(root: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(root)?;
    let path = root.join(format!(".write-check-{}", uuid::Uuid::new_v4()));
    let mut file = std::fs::File::create_new(&path)?;
    let write = file.write_all(b"1").and_then(|_| file.sync_data());
    drop(file);
    let cleanup = std::fs::remove_file(&path);
    write.and(cleanup)
}

fn open_startup_workspace(root: &std::path::Path) -> Result<AppState, String> {
    probe_workspace(root).map_err(|error| format!(
        "无法在程序所在目录创建或写入工作区。\n{}\n\n请检查目录写入权限和磁盘空间，或将青隼和已有的 workspace 文件夹一起移到可写目录后重试。\n\n{error}",
        root.display()
    ))?;
    AppState::open(root).map_err(|error| {
        format!(
            "无法打开工作区。\n{}\n\n请检查目录及文件访问权限后重试。\n\n{error}",
            root.display()
        )
    })
}

fn startup_error(message: String) -> slint::PlatformError {
    #[cfg(any(not(windows), debug_assertions))]
    eprintln!("[state] {message}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let title: Vec<u16> = "青隼启动失败\0".encode_utf16().collect();
        let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
        // SAFETY: MessageBoxW is synchronous. Both UTF-16 buffers are terminated
        // and remain alive for the call. The main window does not yet exist.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    slint::PlatformError::from(message)
}

fn main() -> Result<(), slint::PlatformError> {
    let root = state::default_workspace_root().map_err(|error| {
        startup_error(format!(
            "无法确定青隼所在目录。请从完整的安装目录重新启动程序。\n\n{error}"
        ))
    })?;
    // Keep the guard alive until the window and the workspace have closed.
    // Two independent in-memory snapshots would otherwise overwrite each other.
    let _workspace_lock =
        apiclient_core::storage::WorkspaceLock::acquire(&root).map_err(|error| {
            startup_error(match error {
                apiclient_core::storage::LockError::AlreadyRunning => format!(
                    "这个工作区已在另一个青隼窗口中打开。请使用已有窗口，或关闭后重试。\n\n{}",
                    root.display()
                ),
                other => format!(
                    "无法锁定工作区，请检查安装目录的读写权限。\n\n{}\n\n{other}",
                    root.display()
                ),
            })
        })?;
    let app = open_startup_workspace(&root).map_err(startup_error)?;
    let app = Rc::new(std::cell::RefCell::new(app));
    #[cfg(windows)]
    windows_shell::configure()
        .map_err(|error| startup_error(format!("无法初始化桌面窗口。\n\n{error}")))?;
    let window = MainWindow::new()
        .map_err(|error| startup_error(format!("无法创建青隼窗口。\n\n{error}")))?;

    // --- engines: built once from the saved settings, reused by every send ---
    //
    // "Once" is why a proxy or TLS change says "restart to apply": the client is
    // built around a connection pool, and rebuilding it per request would throw
    // the pool away.
    let startup_settings = app.borrow().settings();
    let engines = Arc::new(
        Engines::with_settings(&startup_settings)
            .map_err(|error| startup_error(format!("无法初始化请求引擎。\n\n{error}")))?,
    );

    // The theme is applied before the first paint: a saved light workspace
    // should not flash dark for a frame while the rest loads.
    window.set_theme_mode(startup_settings.theme.as_index());
    window.set_focus_layout(startup_settings.focus_layout);
    window.set_fields_view(startup_settings.focus_layout);

    // The assertion editor reads and writes the open request through the same
    // state the rest of the application uses.
    apiclient_ui::assertion_editor::connect(&window, &app);

    // The auth editor writes through the same credential store the rest of the
    // application uses: a second store under a different service name would
    // orphan every secret the first one wrote.
    let auth_backend: apiclient_ui::panels::auth_editor::Backend = {
        let store = app.borrow().secrets().clone();
        std::rc::Rc::new(store)
    };
    apiclient_ui::panels::auth_editor::connect(&window, &app, auth_backend);

    // The environment editor reuses the existing picker refresh, so a rename or
    // a delete in the editor cannot leave the toolbar showing a stale name.
    apiclient_ui::panels::env_editor::connect(
        &window,
        &app,
        std::rc::Rc::new(|window: &MainWindow, app: &AppState| refresh_env_list(window, app)),
    );

    apiclient_ui::panels::bulk_overlay::connect(
        &window,
        &app,
        std::rc::Rc::new(|window: &MainWindow, app: &AppState| refresh_request_editor(window, app)),
    );

    apiclient_ui::panels::history_panel::connect(
        &window,
        &app,
        std::rc::Rc::new(|window: &MainWindow, app: &AppState| {
            refresh_sidebar(window, app);
            refresh_request_editor(window, app);
        }),
    );

    // The code overlay renders the current request as cURL/Python/JS/Go and
    // copies it; the export overlay writes Postman JSON under workspace/exports.

    // Every click, keystroke and timer this application answers to is connected
    // in `wire`, so an integration test can build the very same window instead
    // of a bare component with no behaviour behind it.
    wire(window.as_weak(), app, engines);

    #[cfg(windows)]
    let _tray = windows_shell::attach(&window)
        .map_err(|error| startup_error(format!("无法创建青隼托盘图标。\n\n{error}")))?;

    window
        .run()
        .map_err(|error| startup_error(format!("青隼窗口运行失败。\n\n{error}")))
}

/// Connects the whole application to one window.
///
/// Everything a click, a keystroke or a timer can reach lives here. It is a free
/// function rather than the body of `main` so an integration test can call it
/// against a real workspace: a window built by `MainWindow::new()` alone has the
/// widgets but none of the behaviour, which left these callbacks — the surface a
/// user actually touches — with no test at all.
fn wire(
    window: slint::Weak<MainWindow>,
    app: Rc<std::cell::RefCell<AppState>>,
    engines: Arc<Engines>,
) {
    // A weak handle is what every handler holds anyway, and `MainWindow` is not
    // `Clone`; the caller keeps ownership of the window it will run.
    let Some(window) = window.upgrade() else {
        return;
    };
    app.borrow_mut().enable_scenarios();
    scene_run::wire(&window, app.clone(), engines.clone());
    // Match the initial tab even if earlier projects are empty. Never invent
    // an index for an empty workspace: creation and import choose it later.
    {
        let app = app.borrow();
        if let Some(index) = app
            .collections
            .iter()
            .position(|collection| !apiclient_core::model::all_requests(collection).is_empty())
        {
            select_tab_request(&window, &app, index, 0);
        } else {
            window.set_selected_collection(if app.collections.is_empty() { -1 } else { 0 });
            window.set_selected_request(-1);
        }
    }
    refresh_sidebar(&window, &app.borrow());
    refresh_request_editor(&window, &app.borrow());
    refresh_env_list(&window, &app.borrow());
    apiclient_ui::panels::code_panel::connect(&window, &app);
    apiclient_ui::panels::export_panel::connect(&window, &app);

    // ---- response body copy ----
    // Copies exactly the lines the response pane is showing: no line numbers,
    // no headers, no implicit credentials. The clipboard backend is the same
    // Win32 one used by the snippet/export panels.
    {
        let weak = window.as_weak();
        window.on_copy_body_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            let model = window.get_body_lines();
            let text = (0..model.row_count())
                .filter_map(|index| model.row_data(index))
                .map(|line| line.text.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let note = match apiclient_ui::clipboard::copy_to_clipboard(&text) {
                Ok(()) => "已复制".to_string(),
                Err(error) => {
                    eprintln!("[clipboard] {error}");
                    "复制失败".to_string()
                }
            };
            window.set_body_copy_note(note.into());
        });
    }
    // --- sidebar search and folder disclosure ---
    let weak = window.as_weak();
    let app_for_search = app.clone();
    window.on_sidebar_search_changed(move |_| {
        let Some(window) = weak.upgrade() else { return };
        window.set_project_collapsed(false);
        refresh_sidebar(&window, &app_for_search.borrow());
    });

    // Collapsed folders live in the view (a `[string]` of IDs), so toggling one
    // is a view edit followed by a sidebar repaint. Nothing persists: a folder
    // the user closed to read the list is a transient choice, and restoring it
    // expanded on the next launch is the friendlier default.
    let weak = window.as_weak();
    let app_for_folders = app.clone();
    window.on_folder_toggled(move |folder_id| {
        let Some(window) = weak.upgrade() else { return };
        let model = window.get_collapsed_folders();
        let mut collapsed: Vec<SharedString> = (0..model.row_count())
            .filter_map(|index| model.row_data(index))
            .collect();

        let id_text = folder_id.to_string();
        if let Some(position) = collapsed
            .iter()
            .position(|candidate| candidate.as_str() == id_text)
        {
            collapsed.remove(position);
        } else {
            collapsed.push(folder_id);
        }

        window.set_collapsed_folders(slint::ModelRc::new(slint::VecModel::from(collapsed)));
        refresh_sidebar(&window, &app_for_folders.borrow());
    });

    // --- settings ---
    fn save_network(
        window: &MainWindow,
        app: &AppState,
        update: impl FnOnce(&mut apiclient_core::model::Settings),
    ) {
        let mut settings = app.settings();
        settings.proxy = window.get_settings_proxy().to_string();
        update(&mut settings);
        match app.save_settings(&settings) {
            Ok(()) => {
                window.set_settings_follow_redirects(settings.follow_redirects);
                window.set_settings_verify_tls(settings.verify_tls);
                window.set_settings_network_error(false);
                window.set_settings_note("网络设置已保存，重启后生效。".into());
            }
            Err(error) => {
                // Keep the previously saved toggle positions and the proxy text for retry.
                eprintln!("[state] {error}");
                window.set_settings_network_error(true);
                window.set_settings_note(
                    "网络设置未保存，请检查工作区写入权限和磁盘空间后重试。".into(),
                );
            }
        }
    }

    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_settings_opened(move || {
            let Some(window) = weak.upgrade() else { return };
            let settings = app.borrow().settings();
            window.set_theme_mode(settings.theme.as_index());
            window.set_settings_proxy(settings.proxy.as_str().into());
            window.set_settings_follow_redirects(settings.follow_redirects);
            window.set_settings_verify_tls(settings.verify_tls);
            // The theme is live; the network settings are not, and the note says
            // so rather than letting the user believe a proxy change took.
            window.set_settings_network_error(false);
            window.set_settings_note("网络设置将在重启后生效。".into());
            apiclient_ui::panels::script_templates::refresh_snippets(&window, &app.borrow());
            // A snippet draft belongs to the window, including across Escape and quick actions.
            if !window.get_snippet_dirty() {
                apiclient_ui::panels::script_templates::reset_snippet_draft(&window);
            }
            window.set_settings_open(true);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_settings_closed(move || {
            let Some(window) = weak.upgrade() else { return };
            window.set_settings_open(false);
            window.set_theme_mode(app.borrow().settings().theme.as_index());
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_theme_changed(move |index| {
            let Some(window) = weak.upgrade() else { return };
            // Repaint first, then persist: a settings write must not make the
            // toggle feel laggy. Slint inlines a global's properties onto the
            // window, so `theme-mode` is the `Theme.mode` the components read.
            window.set_theme_mode(index);

            let mut settings = app.borrow().settings();
            settings.theme = apiclient_core::model::ThemeMode::from_index(index);
            if let Err(error) = app.borrow().save_settings(&settings) {
                eprintln!("[state] {error}");
            }
        });
    }

    {
        let app = app.clone();
        let weak = window.as_weak();
        window.on_proxy_changed(move |proxy| {
            let Some(window) = weak.upgrade() else { return };
            if window.get_settings_proxy() != proxy {
                window.set_settings_proxy(proxy);
            }
            save_network(&window, &app.borrow(), |_| {});
        });
    }
    {
        let app = app.clone();
        let weak = window.as_weak();
        window.on_follow_redirects_changed(move |enabled| {
            let Some(window) = weak.upgrade() else { return };
            save_network(&window, &app.borrow(), |s| s.follow_redirects = enabled);
        });
    }
    {
        let app = app.clone();
        let weak = window.as_weak();
        window.on_verify_tls_changed(move |enabled| {
            let Some(window) = weak.upgrade() else { return };
            save_network(&window, &app.borrow(), |s| s.verify_tls = enabled);
        });
    }

    // The environment editor is a popover, so its rows need to be ready before
    // the first time the user opens it.
    apiclient_ui::panels::env_editor::refresh(&window, &app.borrow());

    // --- script templates and custom snippets ---
    // One module owns both halves: the picker above the script editor offers
    // the built-in templates for the phase on screen plus the user's own
    // fragments for that phase, and the settings panel edits those fragments.
    apiclient_ui::panels::script_templates::connect(&window, &app);

    // --- editor tabs: which requests are open, and which one is active ---
    //
    // Tabs are keyed by stable project/request UUIDs, never by a mutable list
    // index. A tab keeps the last response it displayed and the selected request
    // section so switching away and back is lossless for what is on screen.
    // Request edits themselves are persisted by AppState on every change.
    let tab_set: Rc<std::cell::RefCell<apiclient_ui::tabs::TabSet>> =
        Rc::new(std::cell::RefCell::new(apiclient_ui::tabs::TabSet::new()));
    let tab_note_timer: Rc<slint::Timer> = Rc::new(slint::Timer::default());
    // One send may be in flight. These UUIDs identify where its result belongs,
    // independently of whichever tab happens to be active when it returns.
    let in_flight: Rc<std::cell::RefCell<Option<(String, String)>>> =
        Rc::new(std::cell::RefCell::new(None));

    // Paint the tab strip from the tab set + current workspace. Titles are
    // resolved by UUID so a rename or reorder never labels a tab with a
    // neighbour's name.
    let paint_tabs = {
        let tab_set = tab_set.clone();
        Rc::new(move |window: &MainWindow, app: &AppState| {
            let set = tab_set.borrow();
            let titles: Vec<String> = set
                .tabs()
                .iter()
                .map(|tab| {
                    app.collections
                        .get(tab.collection)
                        .and_then(|collection| {
                            apiclient_core::model::all_requests(collection)
                                .get(tab.request)
                                .filter(|request| request.id.to_string() == tab.request_id)
                                .map(|request| request.name.clone())
                        })
                        .unwrap_or_else(|| "已关闭的接口".to_string())
                })
                .collect();
            let rows = set.view_rows(&titles);
            window.set_tabs(slint::ModelRc::new(slint::VecModel::<TabInfo>::from(rows)));
        })
    };

    // Every (collection index, request index, collection UUID, request UUID)
    // currently in the model. This is the only source of addresses for tabs.
    let tab_entries = |app: &AppState| -> Vec<(usize, usize, String, String)> {
        app.collections
            .iter()
            .enumerate()
            .flat_map(|(collection_index, collection)| {
                let collection_id = collection.id.to_string();
                apiclient_core::model::all_requests(collection)
                    .into_iter()
                    .enumerate()
                    .map(move |(request_index, request)| {
                        (
                            collection_index,
                            request_index,
                            collection_id.clone(),
                            request.id.to_string(),
                        )
                    })
            })
            .collect()
    };

    // Initial tab for the first request on screen.
    {
        let borrowed = app.borrow();
        let entries = tab_entries(&borrowed);
        if let Some((collection, request, collection_id, request_id)) = entries.first() {
            tab_set
                .borrow_mut()
                .open(*collection, *request, collection_id, request_id);
        }
        paint_tabs(&window, &borrowed);
    }

    // Store what is currently on screen in the active tab. Only the tab whose
    // identity matches the window may be overwritten.
    let capture_active = {
        let tab_set = tab_set.clone();
        let app = app.clone();
        Rc::new(move |window: &MainWindow| {
            let mut set = tab_set.borrow_mut();
            let Some(tab) = set.active().cloned() else {
                return;
            };
            if window.get_selected_collection() as usize == tab.collection
                && window.get_selected_request() == tab.request as i32
                && let Some(slot) = set.active_mut()
            {
                *slot = apiclient_ui::tabs::TabState::capture_from(
                    window,
                    tab.collection,
                    &tab.collection_id,
                    tab.request,
                    &tab.request_id,
                );
                slot.scene_key = app.borrow().scene_key(tab.collection, tab.request);
            }
        })
    };

    // Show the tab at `index`: save the current tab's response, then restore
    // the target's response and request-editor section. Request data itself is
    // always reloaded from the persisted model.
    let switch_to_tab = {
        let tab_set = tab_set.clone();
        let paint_tabs = paint_tabs.clone();
        let app = app.clone();
        let capture_active = capture_active.clone();
        let in_flight = in_flight.clone();
        Rc::new(move |window: &MainWindow, index: usize| {
            capture_active(window);
            let mut set = tab_set.borrow_mut();
            if index >= set.len() {
                return;
            }
            set.activate(index);
            let Some(target) = set.active().cloned() else {
                return;
            };
            drop(set);
            let borrowed = app.borrow();
            select_tab_request(window, &borrowed, target.collection, target.request);
            refresh_request_editor(window, &borrowed);
            apiclient_ui::panels::response_pane::clear_response(window);
            target.restore_into(window);
            window.set_awaiting_response(in_flight.borrow().as_ref().is_some_and(|(cid, rid)| {
                *cid == target.collection_id && *rid == target.request_id
            }));
            refresh_sidebar(window, &borrowed);
            paint_tabs(window, &borrowed);
        })
    };

    // Open an existing request in a tab, or focus its tab if already open.
    let open_request_tab = {
        let tab_set = tab_set.clone();
        let switch_to_tab = switch_to_tab.clone();
        let paint_tabs = paint_tabs.clone();
        let app_tabs = app.clone();
        let tab_note_timer = tab_note_timer.clone();
        let capture_active = capture_active.clone();
        Rc::new(
            move |window: &MainWindow, collection: usize, request: usize| {
                let borrowed = app_tabs.borrow();
                let Some((collection_id, request_id)) =
                    borrowed.collections.get(collection).and_then(|selected| {
                        apiclient_core::model::all_requests(selected)
                            .get(request)
                            .map(|stored| (selected.id.to_string(), stored.id.to_string()))
                    })
                else {
                    return;
                };
                // Save the outgoing tab before `open` can change which tab is
                // active, so its response and editor section are never lost.
                capture_active(window);
                let outcome =
                    tab_set
                        .borrow_mut()
                        .open(collection, request, &collection_id, &request_id);
                match outcome {
                    apiclient_ui::tabs::OpenOutcome::Activated => {
                        let Some(index) = tab_set.borrow().active_index() else {
                            return;
                        };
                        drop(borrowed);
                        switch_to_tab(window, index);
                    }
                    apiclient_ui::tabs::OpenOutcome::Added => {
                        let Some(index) = tab_set.borrow().active_index() else {
                            return;
                        };
                        // Start the new tab clean before it is captured. The tab
                        // stores the selected request-editor section and the last
                        // response, not the request's editable fields.
                        select_tab_request(window, &borrowed, collection, request);
                        window.set_request_tab(
                            if borrowed
                                .request(collection, request)
                                .is_some_and(|r| r.body.is_some())
                            {
                                2
                            } else {
                                0
                            },
                        );
                        studio::clear_response(window);
                        window.set_awaiting_response(false);
                        refresh_request_editor(window, &borrowed);
                        refresh_sidebar(window, &borrowed);
                        paint_tabs(window, &borrowed);
                        drop(borrowed);
                        switch_to_tab(window, index);
                    }
                    apiclient_ui::tabs::OpenOutcome::AtLimit => {
                        window.set_tab_note("最多同时打开 5 个接口，请先关闭一个标签".into());
                        let weak = window.as_weak();
                        tab_note_timer.start(
                            slint::TimerMode::SingleShot,
                            std::time::Duration::from_millis(2600),
                            move || {
                                if let Some(window) = weak.upgrade() {
                                    window.set_tab_note("".into());
                                }
                            },
                        );
                    }
                }
            },
        )
    };

    // Relink surviving tabs by UUID after CRUD/import and restore the active
    // view. `prefer_ids` opens (or focuses) a specific request if still present.
    let reconcile_tabs = {
        let tab_set = tab_set.clone();
        let paint_tabs = paint_tabs.clone();
        let app = app.clone();
        let capture_active = capture_active.clone();
        let in_flight = in_flight.clone();
        Rc::new(
            move |window: &MainWindow, prefer_ids: Option<(String, String)>| {
                capture_active(window);
                let borrowed = app.borrow();
                let entries = tab_entries(&borrowed);
                let mut set = tab_set.borrow_mut();
                set.sync(&entries);
                if let Some((collection_id, request_id)) = prefer_ids
                    && let Some((collection, request, _, _)) = entries
                        .iter()
                        .find(|(_, _, cid, rid)| cid == &collection_id && rid == &request_id)
                {
                    if set.open(*collection, *request, &collection_id, &request_id)
                        == apiclient_ui::tabs::OpenOutcome::AtLimit
                    {
                        window.set_tab_note(
                            "已保存到接口目录。请关闭一个标签后再打开新接口。".into(),
                        );
                    } else {
                        window.set_tab_note("".into());
                    }
                }
                let target = set.active().cloned();
                drop(set);
                if let Some(target) = target {
                    select_tab_request(window, &borrowed, target.collection, target.request);
                    refresh_request_editor(window, &borrowed);
                    apiclient_ui::panels::response_pane::clear_response(window);
                    target.restore_into(window);
                    window.set_awaiting_response(in_flight.borrow().as_ref().is_some_and(
                        |(cid, rid)| *cid == target.collection_id && *rid == target.request_id,
                    ));
                } else {
                    window.set_selected_request(-1);
                    window.set_awaiting_response(false);
                    clear_request_editor(window);
                }
                refresh_sidebar(window, &borrowed);
                paint_tabs(window, &borrowed);
            },
        )
    };
    studio::wire(
        &window,
        app.clone(),
        reconcile_tabs.clone(),
        capture_active.clone(),
    );
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_import_review_requested(move || {
            let Some(w) = weak.upgrade() else { return };
            let (c, r) = studio::active(&w);
            let Some(request) = app.borrow().saved_request(c, r) else {
                return;
            };
            let Some(review) = request.pending_import() else {
                return;
            };
            w.set_review_id(review.source_id.to_string().into());
            w.set_review_source("".into());
            w.set_dialog_text(format!("核对导入 · {}", request.name).into());
            w.set_dialog_error("".into());
            w.set_dialog("import-review".into());
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_review_source_requested(move || {
            let Some(w) = weak.upgrade() else { return };
            let (c, r) = studio::active(&w);
            let app = app.borrow();
            match app.import_source(c, r) {
                Ok(source) => w.set_review_source(source.into()),
                Err(error) => w.set_dialog_error(error.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_confirm_import_review(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_dialog() != "import-review" {
                return;
            }
            let (c, r) = studio::active(&w);
            let mut app = app.borrow_mut();
            if let Err(error) = app.confirm_import(c, r, w.get_review_id().as_str()) {
                w.set_dialog_error(error.into());
                return;
            }
            w.set_review_source("".into());
            w.set_dialog("".into());
            refresh_sidebar(&w, &app);
            refresh_request_editor(&w, &app);
            // Never send automatically on acknowledgement.
        });
    }

    // Tab callbacks.
    {
        let weak = window.as_weak();
        let switch_to_tab = switch_to_tab.clone();
        window.on_tab_selected(move |index| {
            let Some(window) = weak.upgrade() else { return };
            switch_to_tab(&window, index.max(0) as usize);
        });
    }
    {
        let weak = window.as_weak();
        let tab_set = tab_set.clone();
        let paint_tabs = paint_tabs.clone();
        let app = app.clone();
        let capture_active = capture_active.clone();
        let in_flight = in_flight.clone();
        window.on_tab_closed(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let index = index.max(0) as usize;
            if index >= tab_set.borrow().len() {
                return;
            }
            let was_active = tab_set.borrow().active_index() == Some(index);
            // Closing a background tab must not replace the active editor.
            if !was_active {
                tab_set.borrow_mut().close(index);
                paint_tabs(&window, &app.borrow());
                return;
            }
            capture_active(&window);
            let closed_ids = tab_set
                .borrow()
                .tabs()
                .get(index)
                .map(|tab| (tab.collection_id.clone(), tab.request_id.clone()));
            tab_set.borrow_mut().close(index);
            let target = tab_set.borrow().active().cloned();
            let borrowed = app.borrow();
            // A response in flight belongs to its request, not to the window.
            // If that request's tab was closed, a late result must not paint
            // over a different editor.
            let closed_was_in_flight = in_flight.borrow().as_ref().is_some_and(|(cid, rid)| {
                closed_ids
                    .as_ref()
                    .is_some_and(|(closed_cid, closed_rid)| closed_cid == cid && closed_rid == rid)
            });
            if closed_was_in_flight {
                *in_flight.borrow_mut() = None;
                window.set_sending(false);
            }
            if let Some(target) = target {
                select_tab_request(&window, &borrowed, target.collection, target.request);
                refresh_request_editor(&window, &borrowed);
                apiclient_ui::panels::response_pane::clear_response(&window);
                target.restore_into(&window);
                window.set_awaiting_response(in_flight.borrow().as_ref().is_some_and(
                    |(cid, rid)| *cid == target.collection_id && *rid == target.request_id,
                ));
            } else {
                window.set_selected_request(-1);
                window.set_awaiting_response(false);
                clear_request_editor(&window);
            }
            refresh_sidebar(&window, &borrowed);
            paint_tabs(&window, &borrowed);
        });
    }
    {
        let weak = window.as_weak();
        let tab_note_timer = tab_note_timer.clone();
        let open_request_tab = open_request_tab.clone();
        let app = app.clone();
        window.on_new_tab_requested(move || {
            let Some(window) = weak.upgrade() else { return };
            let collection = window.get_selected_collection();
            let request = window.get_selected_request();
            if collection < 0 || request < 0 {
                return;
            }
            // Ctrl+T / "+" opens the next request in the same project, or
            // wraps to its first request. A single-request project says why.
            let next = {
                let borrowed = app.borrow();
                let total = borrowed
                    .collections
                    .get(collection as usize)
                    .map(|c| apiclient_core::model::all_requests(c).len())
                    .unwrap_or(0);
                if total > 1 {
                    Some((request as usize + 1) % total)
                } else {
                    None
                }
            };
            let Some(next) = next else {
                window.set_tab_note("当前项目只有一个接口".into());
                let weak = window.as_weak();
                tab_note_timer.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_millis(1800),
                    move || {
                        if let Some(window) = weak.upgrade() {
                            window.set_tab_note("".into());
                        }
                    },
                );
                return;
            };
            open_request_tab(&window, collection as usize, next);
        });
    }

    apiclient_ui::panels::import_panel::connect(
        &window,
        &app,
        std::rc::Rc::new(
            move |window: &MainWindow, app: &AppState, imported: Option<usize>| {
                refresh_env_list(window, app);
                apiclient_ui::panels::env_editor::refresh(window, app);
                if imported.is_some() {
                    window.set_sidebar_search("".into());
                    window.set_project_collapsed(false);
                }
                refresh_sidebar(window, app);
                // Keep failed pastes and environment imports out of tab navigation.
                // A new project follows the same capture/selection path as a click.
                if let Some(index) = imported {
                    window.invoke_collection_selected(index as i32);
                    if window.get_selected_collection() != index as i32 {
                        window.set_import_summary(format!(
                        "{}\n项目已加入接口目录。当前已打开 5 个标签，请关闭一个后再打开新接口。",
                        window.get_import_summary()
                    ).into());
                    }
                }
            },
        ),
    );

    // --- shared send state, mutated from the worker through slint's queue ---
    // `invoke_from_event_loop` moves the summary back onto the UI thread, where
    // the weak window handle is upgraded to paint it.
    let weak_for_send = window.as_weak();
    let engines_for_send = engines.clone();
    let app_for_send = app.clone();
    // A `Send` slot the worker fills and the UI thread drains. The worker
    // cannot touch `AppState` (an `Rc<RefCell>`), so the row travels out as a
    // plain value and is written where the state lives.
    let history_slot: std::sync::Arc<std::sync::Mutex<Vec<apiclient_core::model::HistoryEntry>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    // Cloned before the `move` closure below takes ownership of its copy, so
    // the timer can still read the queue.
    let history_slot_for_send = history_slot.clone();
    // A response example may only be attached to the request that produced it.
    // The UUID check also prevents a late response from being saved against a
    // different request after the user changes selection.
    let latest_response = Arc::new(std::sync::Mutex::new(
        None::<(
            String,
            apiclient_core::model::Response,
            apiclient_core::logging::Redactor,
        )>,
    ));
    let latest_response_for_send = latest_response.clone();
    let latest_response_for_save = latest_response.clone();
    let in_flight_for_send = in_flight.clone();
    let capture_for_send = capture_active.clone();
    // The send worker is not allowed to touch UI-owned `Rc` state. It posts a
    // plain snapshot here; this UI-thread timer drains it and files the result
    // under the request's UUID, even if the user switched tabs while waiting.
    let completed: Arc<std::sync::Mutex<Vec<SendCompletion>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let completed_for_worker = completed.clone();
    // `Rc` so the closure below holds a reference: a `slint::Timer` stops when
    // it is dropped, and a plain local would be dropped as soon as `wire`
    // returns — leaving every send stuck on "正在等待响应…" for ever.
    let completed_timer = Rc::new(slint::Timer::default());
    {
        let completed_timer = completed_timer.clone();
        // The closure below must actually OWN this handle: `start` only borrows
        // it, so without a capture the last `Rc` drops when `wire` returns and
        // the timer is removed from Slint's list before it ever fires.
        let keep_alive = completed_timer.clone();
        let weak = window.as_weak();
        let app = app.clone();
        let in_flight = in_flight.clone();
        let tab_set = tab_set.clone();
        let paint_tabs = paint_tabs.clone();
        completed_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(50),
            move || {
                let _ = &keep_alive;
                let ready: Vec<SendCompletion> = completed
                    .lock()
                    .map(|mut queue| queue.drain(..).collect())
                    .unwrap_or_default();
                if ready.is_empty() {
                    return;
                }
                let Some(window) = weak.upgrade() else {
                    return;
                };
                let mut changed = false;
                for done in ready {
                    let is_current = in_flight.borrow().as_ref().is_some_and(|(cid, rid)| {
                        *cid == done.target_ids.0 && *rid == done.target_ids.1
                    });
                    if !is_current {
                        continue;
                    }
                    *in_flight.borrow_mut() = None;
                    window.set_sending(false);
                    let current_scene = app
                        .borrow()
                        .locate_request(&done.target_ids.1)
                        .is_some_and(|(c, r)| app.borrow().scene_key(c, r) == done.scene_key);
                    if !current_scene {
                        continue;
                    }
                    let (c, r) = studio::active(&window);
                    let active_matches = app.borrow().scene_key(c, r) == done.scene_key;
                    if active_matches {
                        window.set_awaiting_response(false);
                        window.set_run_panel_open(false);
                        done.snapshot.apply_to(&window);
                    }
                    let mut set = tab_set.borrow_mut();
                    done.snapshot
                        .store_in(&mut set, &done.target_ids.0, &done.target_ids.1);
                    changed = true;
                }
                if changed {
                    paint_tabs(&window, &app.borrow());
                }
            },
        );
    }
    window.on_send_clicked(move || {
        let Some(window) = weak_for_send.upgrade() else {
            return;
        };
        // One send at a time: a second click while busy must not start a
        // parallel request or overwrite the response of the first.
        if window.get_sending() {
            return;
        }
        let app = app_for_send.borrow();
        let (collection_index, request_index) = (
            window.get_selected_collection() as usize,
            window.get_selected_request(),
        );
        if request_index < 0 {
            return;
        }
        let Some(request) = app.request(collection_index, request_index as usize) else {
            return;
        };
        if request.pending_import().is_some() {
            window.invoke_import_review_requested();
            return;
        }
        let request_id = request.id;
        // The method and url as sent, before any script rewrites them: history
        // records what the user asked for, and the summary already records what
        // actually happened.
        let job_method = request.method.clone();
        let job_url = request.url.clone();
        let collection_script = app
            .collections
            .get(collection_index)
            .and_then(|collection| collection.pre_request_script.clone());
        let scopes = app.scopes_for(app.collections.get(collection_index));
        // Secrets are snapshotted to plain strings up front: the worker must
        // not touch the Rc state, and a send that outlives an environment
        // switch still uses the values it was started with.
        let secrets = app.snapshot_for_requests(collection_index, &[&request]);
        let scene_key = app.scene_key(collection_index, request_index as usize);
        let origin = format!(
            "{}  ·  {}  ·  {}",
            if window.get_environment().is_empty() {
                "无环境".to_owned()
            } else {
                window.get_environment().to_string()
            },
            window.get_scene_name(),
            if window.get_has_draft() {
                "草稿"
            } else {
                "已保存"
            }
        );
        let details = format!(
            "{} {}\n\n{}",
            request.method,
            request.url,
            body::text_of(&request)
        );
        // The tree travels with the job so an `inherit` request can resolve
        // the credentials configured on its folder or collection.
        let tree = {
            let chain = app.folder_chain_for(collection_index, request_index as usize);
            let folders = app
                .collections
                .get(collection_index)
                .map(|collection| {
                    chain
                        .iter()
                        .filter_map(|id| find_folder(&collection.items, *id))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let collection = app.collections.get(collection_index).cloned();
            (collection, folders)
        };
        // A history row identifies the request that was sent, not whatever is
        // selected when the response returns — the user may have clicked
        // elsewhere while it was in flight.
        // Everything the history row needs, as plain values: the worker closure
        // and the UI callback it schedules must not capture the `Rc<RefCell>`.
        // The environment and its credentials may change after sending. Bind
        // redaction to this send, including the copy used to save an example.
        let redactor = apiclient_core::logging::Redactor::for_send(secrets.values());
        let mut history_seed = HistorySeed {
            collection_id: app
                .collections
                .get(collection_index)
                .map(|collection| collection.id),
            request_id: app
                .request(collection_index, request_index as usize)
                .map(|stored| stored.id),
            name: app
                .request(collection_index, request_index as usize)
                .map(|stored| stored.name)
                .unwrap_or_default(),
            method: job_method.clone(),
            url: job_url.clone(),
        };
        history_seed.url = redactor.redact_text(&apiclient_core::storage::protected::history_url(
            &history_seed.url,
        ));
        history_seed.name = redactor.redact_text(&apiclient_core::storage::protected::history_url(
            &history_seed.name,
        ));

        let job = SendJob {
            request,
            collection_script,
            collection: tree.0,
            folders: tree.1,
            scopes,
            cancel: CancellationToken::new(),
        };
        let target_ids = (
            history_seed
                .collection_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            request_id.to_string(),
        );
        drop(app);

        // Defect D-04: the previous response used to stay on screen while the
        // new request was in flight, so a slow send showed the last result next
        // to a "发送中" badge. Clearing it means the pane never describes a
        // request that has already been replaced. The cleared in-flight state is
        // captured into this tab so switching away and back keeps the spinner.
        studio::clear_response(&window);
        window.set_response_origin(origin.into());
        window.set_send_details(details.into());
        window.set_response_collapsed(false);
        window.set_run_panel_open(false);
        if let Ok(mut latest) = latest_response_for_send.lock() {
            *latest = None;
        }
        window.set_sending(true);
        window.set_awaiting_response(true);
        *in_flight_for_send.borrow_mut() = Some(target_ids.clone());
        capture_for_send(&window);

        // Run on a detached thread; the result lands back in `completed` and
        // the UI-thread timer above applies it.
        let engines = engines_for_send.clone();
        let history_seed = history_seed.clone();
        let history_slot = history_slot_for_send.clone();
        let latest_response = latest_response_for_send.clone();
        // The worker only carries Send values. UI state is reached back on the
        // event loop through the weak window handle; the closure below owns the
        // non-Send Rc handles on the UI thread.
        let completed_for_worker = completed_for_worker.clone();
        std::thread::Builder::new()
            .name("send-request".into())
            .spawn(move || {
                let summary = runner::execute(
                    &engines,
                    job,
                    &|reference: &apiclient_core::model::SecretRef| {
                        secrets.get(reference.as_str()).cloned()
                    },
                );
                if let Ok(mut latest) = latest_response.lock() {
                    *latest = summary
                        .http
                        .clone()
                        .map(|response| (scene_key.clone(), response, redactor));
                }
                // The row is built here because only this side knows the
                // timing; the slot is what makes it cross the thread boundary.
                {
                    let mut entry = history_seed.to_entry(apiclient_core::storage::now_ms());
                    if let Some(response) = &summary.http {
                        entry.status = Some(response.status);
                        entry.elapsed_ms = Some(response.elapsed_ms);
                        entry.size_bytes = Some(response.size_bytes);
                    }
                    if let Ok(mut slot) = history_slot.lock() {
                        slot.push(entry);
                    }
                }

                let snapshot =
                    apiclient_ui::panels::response_pane::ResponseSnapshot::from_summary(&summary);
                if let Ok(mut queue) = completed_for_worker.lock() {
                    queue.push(SendCompletion {
                        target_ids,
                        snapshot,
                        scene_key,
                    });
                }
            })
            .expect("spawn send worker");
    });

    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_save_response_example(move || {
            let Some(window) = weak.upgrade() else { return };
            let collection = window.get_selected_collection() as usize;
            let request_index = window.get_selected_request();
            if request_index < 0 {
                return;
            }
            let saved = latest_response_for_save
                .lock()
                .ok()
                .and_then(|latest| latest.clone());
            let Some((response_request_id, response, redactor)) = saved else {
                return;
            };

            let mut borrowed = app.borrow_mut();
            let Some(request) = borrowed.request(collection, request_index as usize) else {
                return;
            };
            if borrowed.scene_key(collection, request_index as usize) != response_request_id {
                return;
            }
            let next_number = request.examples.len() + 1;
            let name = format!("响应示例 {next_number}");
            match borrowed.save_redacted_example(
                collection,
                request_index as usize,
                name,
                &response,
                apiclient_core::storage::now_ms(),
                &redactor,
            ) {
                Ok(()) => refresh_request_editor(&window, &borrowed),
                Err(error) => eprintln!("[state] {error}"),
            }
        });
    }

    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_delete_response_example(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let request_index = window.get_selected_request();
            if request_index < 0 {
                return;
            }
            let collection = window.get_selected_collection() as usize;
            let mut borrowed = app.borrow_mut();
            if let Err(error) =
                borrowed.delete_example(collection, request_index as usize, index as usize)
            {
                eprintln!("[state] {error}");
            }
            refresh_request_editor(&window, &borrowed);
        });
    }

    // --- history drain ---
    // A timer rather than a drain inside the send callback: the worker cannot
    // touch `AppState` (an `Rc<RefCell>`), and draining on the next click would
    // mean a row written one send late. The timer runs on the UI thread, where
    // both the queue and the state are reachable.
    let history_timer = Rc::new(slint::Timer::default());
    {
        let history_timer = history_timer.clone();
        let keep_alive = history_timer.clone();
        let app = app.clone();
        let slot = history_slot.clone();
        history_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(750),
            move || {
                let _ = &keep_alive;
                drain_history(&app, &slot);
            },
        );
    }

    // --- collection run: every request, in order, on one worker thread ---
    let weak_for_run = window.as_weak();
    let engines_for_run = engines.clone();
    let app_for_run = app.clone();
    window.on_run_collection_clicked(move || {
        let Some(window) = weak_for_run.upgrade() else {
            return;
        };
        if window.get_run_in_progress() {
            return;
        }
        window.set_response_collapsed(false);
        let app = app_for_run.borrow();
        let collection_index = window.get_selected_collection() as usize;
        let Some(collection) = app.collections.get(collection_index) else {
            return;
        };
        if apiclient_core::model::all_requests(collection).is_empty() {
            studio::notice(&window, "当前项目还没有可以运行的接口");
            return;
        }
        let collection = collection.clone();
        let scopes = app.scopes_for(app.collections.get(collection_index));
        let secrets = app.snapshot_for_requests(
            collection_index,
            &apiclient_core::model::all_requests(&collection),
        );
        drop(app);

        window.set_run_in_progress(true);
        window.set_run_panel_open(true);
        window.set_run_passed(0);
        window.set_run_failed(0);
        window.set_run_progress(format!("运行「{}」…", collection.name).into());

        let weak = weak_for_run.clone();
        let engines = engines_for_run.clone();
        std::thread::Builder::new()
            .name("run-collection".into())
            .spawn(move || {
                let options = collection_runner::RunOptions::default();
                let result = collection_runner::run_collection(
                    &engines,
                    &collection,
                    &scopes,
                    &|reference: &apiclient_core::model::SecretRef| {
                        secrets.get(reference.as_str()).cloned()
                    },
                    &options,
                );
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = weak.upgrade() else {
                        return;
                    };
                    let rows: Vec<RunRow> = result
                        .outcomes
                        .iter()
                        .map(|outcome| {
                            let (passed, failed) = outcome.summary.counts();
                            let total = passed + failed;
                            RunRow {
                                name: format!("{}. {}", outcome.index + 1, outcome.name).into(),
                                passed: outcome.passed(),
                                detail: if outcome.passed() {
                                    format!("{passed}/{total} 断言通过").into()
                                } else {
                                    outcome
                                        .summary
                                        .script_error
                                        .clone()
                                        .unwrap_or_else(|| "存在失败断言".into())
                                        .into()
                                },
                            }
                        })
                        .collect();
                    let (passed, total) = result.counts();
                    window.set_run_rows(rows.as_slice().into());
                    window.set_run_passed(passed as i32);
                    window.set_run_failed((total - passed) as i32);
                    window.set_run_in_progress(false);
                    window.set_run_progress(String::new().into());
                });
            })
            .expect("spawn collection runner");
    });

    // --- interactions ---
    let weak = window.as_weak();
    let app_for_env = app.clone();
    window.on_env_changed(move |index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = app_for_env.borrow_mut();
        if index < 0 || index as usize >= app.environments.len() {
            return;
        }
        let next = index as usize;
        app.active_env = Some(next);
        window.set_response_stale(true);
        if let Some(name) = app.environments.get(next) {
            window.set_environment(SharedString::from(name.name.as_str()));
        }
        // The dot list and the picker must agree after the switch.
        refresh_sidebar(&window, &app);
        apiclient_ui::panels::env_editor::refresh(&window, &app);
        // Switching environments must not fail the whole session over a
        // transient credential-store hiccup; the scope stack rebuilds on send.
        if let Err(error) = app.save_environments() {
            eprintln!("[state] {error}");
        }
    });

    // Every destructive action goes through the two-click confirmation, so a
    // misclick on a 30px row cannot delete a request. Declared here because
    // the selection handler below also clears it.
    let confirm = std::rc::Rc::new(std::cell::RefCell::new(
        apiclient_ui::panels::confirm::ConfirmState::default(),
    ));

    let weak = window.as_weak();
    let app_for_select = app.clone();
    let open_tab_for_collection = open_request_tab.clone();
    let capture_for_select = capture_active.clone();
    let confirm_for_select = confirm.clone();
    // This is the only registration for `collection-selected`: Slint keeps one
    // handler per callback, so a second `on_collection_selected` would silently
    // replace this one — which is exactly the bug that made a click in the tree
    // stop selecting a project.
    window.on_collection_selected(move |index| {
        // Any selection clears a pending confirmation: the user moved on.
        confirm_for_select.borrow_mut().clear();
        if let Some(window) = weak.upgrade() {
            window.set_confirm_pending("".into());
            window.set_row_menu_open(false);
            capture_for_select(&window);
            let has_requests = app_for_select
                .borrow()
                .collections
                .get(index as usize)
                .is_some_and(|collection| {
                    !apiclient_core::model::all_requests(collection).is_empty()
                });
            window.set_env_editor_open(false);
            if has_requests {
                open_tab_for_collection(&window, index.max(0) as usize, 0);
            } else {
                window.set_selected_collection(index);
                window.set_selected_request(-1);
                window.set_selected_folder_id("".into());
                window.set_request_tab(0);
                window.set_awaiting_response(false);
                apiclient_ui::panels::response_pane::clear_response(&window);
                refresh_sidebar(&window, &app_for_select.borrow());
                refresh_request_editor(&window, &app_for_select.borrow());
            }
        }
    });

    let weak = window.as_weak();
    let app_for_pick = app.clone();
    let open_tab_for_request = open_request_tab.clone();
    let capture_for_pick = capture_active.clone();
    window.on_request_selected(move |index| {
        if let Some(window) = weak.upgrade() {
            capture_for_pick(&window);
            let collection = window.get_selected_collection().max(0) as usize;
            window.set_env_editor_open(false);
            if index >= 0 {
                open_tab_for_request(&window, collection, index as usize);
            } else {
                window.set_selected_request(-1);
                window.set_awaiting_response(false);
                apiclient_ui::panels::response_pane::clear_response(&window);
                refresh_request_editor(&window, &app_for_pick.borrow());
            }
        }
    });

    // --- table editing ---
    // Params and headers live in the Rust model; every edit round-trips through
    // `update_request`, which persists the collection document.
    let weak = window.as_weak();
    let app_for_add = app.clone();
    window.on_add_param(move || {
        let mut app = app_for_add.borrow_mut();
        if let Some(window) = weak.upgrade() {
            let collection = window.get_selected_collection() as usize;
            let request = window.get_selected_request();
            if request < 0 {
                return;
            }
            let _ = app.update_request(collection, request as usize, |r| {
                r.params.push(KeyValue::new("", ""));
            });
            window.set_response_stale(true);
            refresh_request_editor(&window, &app);
        }
    });

    let weak = window.as_weak();
    let app_for_add_h = app.clone();
    window.on_add_header(move || {
        let mut app = app_for_add_h.borrow_mut();
        if let Some(window) = weak.upgrade() {
            let collection = window.get_selected_collection() as usize;
            let request = window.get_selected_request();
            if request < 0 {
                return;
            }
            let _ = app.update_request(collection, request as usize, |r| {
                r.headers.push(KeyValue::new("", ""));
            });
            window.set_response_stale(true);
            refresh_request_editor(&window, &app);
        }
    });

    // --- inline edit persistence ---
    // Every keystroke lands here: the view holds the canonical strings, the
    // model is updated and the collection document is saved. Saving on each
    // keystroke is deliberate — the workspace write is atomic and tiny, and
    // "crash-safe without a save button" beats write amplification.

    let weak = window.as_weak();
    let app_for_url = app.clone();
    window.on_url_edited(move |text| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_url.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let text = text.to_string();
        let _ = app.update_request(collection, request as usize, |r| {
            r.url = text;
        });
        studio::edited(&window, &app);
        refresh_sidebar(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_body = app.clone();
    window.on_body_edited(move |text| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_body.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let text = text.to_string();
        let mode = window.get_body_mode();
        let _ = app.update_request(collection, request as usize, |r| {
            body::apply_text(r, mode, &text);
        });
        studio::edited(&window, &app);
    });

    // Switching the body mode keeps the text and rewrites the content type.
    let weak = window.as_weak();
    let app_for_body_mode = app.clone();
    window.on_body_mode_changed(move |mode| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_body_mode.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let _ = app.update_request(collection, request as usize, |r| {
            body::apply_mode(r, mode);
        });
        // Repaint so the editor shows the text under the new mode.
        window.set_response_stale(true);
        refresh_request_editor(&window, &app);
    });

    // ---- form body rows ----
    // A form body is edited as pairs, not as text. Every edit rewrites the
    // model's `urlEncoded` list, so the payload and what the user sees cannot
    // disagree.
    let weak = window.as_weak();
    let app_for_form = app.clone();
    window.on_form_edited(move |index, key, value| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_form.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let key = key.to_string();
        let value = value.to_string();
        let _ = app.update_request(collection, request as usize, |r| {
            let Some(body) = r.body.as_mut() else { return };
            if let Some(row) = body.url_encoded.get_mut(index as usize) {
                row.key = key;
                row.value = value;
            }
        });
        studio::edited(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_form_t = app.clone();
    window.on_form_toggled(move |index| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_form_t.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let _ = app.update_request(collection, request as usize, |r| {
            let Some(body) = r.body.as_mut() else { return };
            if let Some(row) = body.url_encoded.get_mut(index as usize) {
                row.enabled = !row.enabled;
            }
        });
        studio::edited(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_form_add = app.clone();
    window.on_add_form_row(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_form_add.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let _ = app.update_request(collection, request as usize, |r| {
            let Some(body) = r.body.as_mut() else { return };
            body.url_encoded.push(KeyValue::new("", ""));
        });
        window.set_response_stale(true);
        refresh_request_editor(&window, &app);
    });

    // The method picker writes straight through to the model.
    let weak = window.as_weak();
    let app_for_method = app.clone();
    window.on_method_changed(move |method| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_method.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let method = method.to_string();
        let _ = app.update_request(collection, request as usize, |r| {
            r.method = method;
        });
        studio::edited(&window, &app);
        refresh_sidebar(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_pre = app.clone();
    window.on_pre_script_edited(move |text| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_pre.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let text = text.to_string();
        let _ = app.update_request(collection, request as usize, |r| {
            r.pre_request_script = if text.trim().is_empty() {
                None
            } else {
                Some(text)
            };
        });
        studio::edited(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_post = app.clone();
    window.on_post_script_edited(move |text| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_post.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let text = text.to_string();
        let _ = app.update_request(collection, request as usize, |r| {
            r.post_response_script = if text.trim().is_empty() {
                None
            } else {
                Some(text)
            };
        });
        studio::edited(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_param = app.clone();
    window.on_param_edited(move |index, key, value| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_param.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let key = key.to_string();
        let value = value.to_string();
        let _ = app.update_request(collection, request as usize, |r| {
            if let Some(row) = r.params.get_mut(index as usize) {
                row.key = key;
                row.value = value;
            }
        });
        studio::edited(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_param_t = app.clone();
    window.on_param_toggled(move |index| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_param_t.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let _ = app.update_request(collection, request as usize, |r| {
            if let Some(row) = r.params.get_mut(index as usize) {
                row.enabled = !row.enabled;
            }
        });
        window.set_response_stale(true);
        refresh_request_editor(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_header = app.clone();
    window.on_header_edited(move |index, key, value| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_header.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let key = key.to_string();
        let value = value.to_string();
        let _ = app.update_request(collection, request as usize, |r| {
            if let Some(row) = r.headers.get_mut(index as usize) {
                row.key = key;
                row.value = value;
            }
        });
        studio::edited(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_header_t = app.clone();
    window.on_header_toggled(move |index| {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_header_t.borrow_mut();
        let collection = window.get_selected_collection() as usize;
        let request = window.get_selected_request();
        if request < 0 {
            return;
        }
        let _ = app.update_request(collection, request as usize, |r| {
            if let Some(row) = r.headers.get_mut(index as usize) {
                row.enabled = !row.enabled;
            }
        });
        window.set_response_stale(true);
        refresh_request_editor(&window, &app);
    });

    let weak = window.as_weak();
    let app_for_new = app.clone();
    window.on_new_collection(move || {
        let mut app = app_for_new.borrow_mut();
        if let Some(window) = weak.upgrade() {
            let name = format!("新项目 {}", app.collections.len() + 1);
            match app.create_collection(name) {
                Ok(index) => {
                    window.set_sidebar_search("".into());
                    window.set_selected_collection(index as i32);
                    window.set_selected_request(-1);
                    window.set_selected_folder_id("".into());
                    window.set_request_tab(0);
                    window.set_env_editor_open(false);
                    refresh_sidebar(&window, &app);
                    refresh_request_editor(&window, &app);
                }
                Err(error) => eprintln!("[state] {error}"),
            }
        }
    });

    let weak = window.as_weak();
    let app_for_new_folder = app.clone();
    window.on_new_folder(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut app = app_for_new_folder.borrow_mut();
        window.set_sidebar_search("".into());

        let collection = if app
            .collections
            .get(window.get_selected_collection() as usize)
            .is_some()
        {
            window.get_selected_collection() as usize
        } else {
            let name = format!("新项目 {}", app.collections.len() + 1);
            match app.create_collection(name) {
                Ok(index) => {
                    window.set_selected_collection(index as i32);
                    window.set_selected_request(-1);
                    window.set_selected_folder_id("".into());
                    index
                }
                Err(error) => {
                    eprintln!("[state] {error}");
                    return;
                }
            }
        };
        let parent_folder = uuid::Uuid::parse_str(window.get_selected_folder_id().as_str()).ok();
        let name = format!(
            "新文件夹 {}",
            apiclient_core::model::all_folders(&app.collections[collection]).len() + 1
        );
        match app.create_folder(collection, parent_folder, name) {
            Ok(folder_id) => {
                window.set_selected_folder_id(folder_id.to_string().into());
                window.set_collapsed_folders(slint::ModelRc::new(
                    slint::VecModel::<SharedString>::default(),
                ));
                refresh_sidebar(&window, &app);
                refresh_request_editor(&window, &app);
            }
            Err(error) => eprintln!("[state] {error}"),
        }
    });

    // --- sidebar CRUD ---
    // A row menu snapshot cancels any pending confirmation from another target.
    {
        let weak = window.as_weak();
        let confirm = confirm.clone();
        let app = app.clone();
        window.on_row_menu_opened(move |kind, _index, id, _project_id| {
            confirm.borrow_mut().clear();
            if let Some(window) = weak.upgrade() {
                window.set_confirm_pending("".into());
                window.set_delete_summary(
                    navigation::deletion_summary(&app.borrow(), kind.as_str(), id.as_str()).into(),
                );
            }
        });
    }
    {
        let weak = window.as_weak();
        let confirm = confirm.clone();
        window.on_dismiss_row_actions(move || {
            confirm.borrow_mut().clear();
            if let Some(window) = weak.upgrade() {
                window.set_confirm_pending("".into());
                window.set_row_menu_open(false);
            }
        });
    }

    // --- layer dismissal ---
    // One path closes the top-most layer. A modal panel is closed through its
    // own callback so the Rust side sees the same close it would see from the
    // panel's own button; menus are plain view state.
    {
        let weak = window.as_weak();
        let confirm = confirm.clone();
        window.on_dismiss_top_layer(move || {
            let Some(window) = weak.upgrade() else { return };
            // A modal panel wins over any menu that happened to be open.
            if window.get_settings_open() {
                window.set_settings_open(false);
                window.invoke_settings_closed();
            } else if window.get_history_open() {
                window.set_history_open(false);
                window.invoke_history_closed();
            } else if window.get_import_dialog_open() {
                window.invoke_import_cancelled();
            } else if window.get_import_open() {
                window.set_import_open(false);
                window.invoke_import_closed();
            } else if window.get_bulk_open() {
                window.set_bulk_open(false);
                window.invoke_bulk_cancelled();
            } else if window.get_snippet_open() {
                window.set_snippet_open(false);
                window.invoke_code_closed();
            } else if window.get_export_open() {
                window.set_export_open(false);
                window.invoke_export_closed();
            } else if window.get_row_menu_open() {
                confirm.borrow_mut().clear();
                window.set_confirm_pending("".into());
                window.set_row_menu_open(false);
            } else if window.get_method_menu_open() {
                window.set_method_menu_open(false);
            } else if window.get_new_menu_open() {
                window.set_new_menu_open(false);
            } else if window.get_env_menu_open() {
                window.set_env_menu_open(false);
            } else if window.get_env_editor_open() {
                window.set_env_editor_open(false);
            } else if window.get_template_menu_open() {
                window.set_template_menu_open(false);
            }
            window.set_row_menu_open(false);
        });
    }

    // --- inline rename ---
    // One overlay serves projects, folders and requests. The "改" buttons only
    // open it; the actual rename happens in `on_rename_committed`, which reads
    // the text the user typed and routes by `rename-kind`.
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_rename_request(move |request_id| {
            let Some(window) = weak.upgrade() else { return };
            let Some((collection, index)) = app.borrow().locate_request(request_id.as_str()) else {
                return;
            };
            let Some(request) = app.borrow().request(collection, index) else {
                return;
            };
            window.set_rename_open(true);
            window.set_rename_kind("r".into());
            window.set_rename_id(request_id);
            window.set_rename_index(index as i32);
            window.set_rename_text(request.name.as_str().into());
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_rename_collection(move |collection_id| {
            let Some(window) = weak.upgrade() else { return };
            let borrow = app.borrow();
            let Some(index) = borrow.collection_index_by_id(collection_id.as_str()) else {
                return;
            };
            let Some(name) = borrow
                .collections
                .get(index)
                .map(|collection| collection.name.clone())
            else {
                return;
            };
            drop(borrow);
            window.set_rename_open(true);
            window.set_rename_kind("c".into());
            window.set_rename_id(collection_id);
            window.set_rename_index(index as i32);
            window.set_rename_text(name.into());
        });
    }
    {
        // Folder ids arrive as strings from the view; parse failure is a stale
        // or bogus row, which simply does not open an editor.
        let weak = window.as_weak();
        let app = app.clone();
        window.on_rename_folder(move |folder_id| {
            let Some(window) = weak.upgrade() else { return };
            let Ok(id) = uuid::Uuid::parse_str(folder_id.as_str()) else {
                return;
            };
            let collection = window.get_selected_collection().max(0) as usize;
            let borrow = app.borrow();
            let Some(name) = borrow.collections.get(collection).and_then(|selected| {
                find_folder(&selected.items, id).map(|folder| folder.name.clone())
            }) else {
                return;
            };
            drop(borrow);
            window.set_rename_open(true);
            window.set_rename_kind("f".into());
            window.set_rename_id(folder_id);
            window.set_rename_index(-1);
            window.set_rename_text(name.into());
        });
    }
    {
        let weak = window.as_weak();
        window.on_rename_text_edited(move |text| {
            if let Some(window) = weak.upgrade() {
                window.set_rename_text(text);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_rename_cancelled(move || {
            if let Some(window) = weak.upgrade() {
                window.set_rename_open(false);
                window.set_rename_kind("".into());
                window.set_rename_id("".into());
                window.set_rename_text("".into());
            }
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        window.on_rename_committed(move || {
            let Some(window) = weak.upgrade() else { return };
            let kind = window.get_rename_kind().to_string();
            let raw = window.get_rename_text().to_string();
            let name = raw.trim().to_string();
            // An empty name would make the row unreadable and unclickable by
            // name; treat it as "cancel" rather than writing it.
            if name.is_empty() {
                window.set_rename_open(false);
                window.set_rename_kind("".into());
                return;
            }
            let id = window.get_rename_id().to_string();
            let collection = window.get_selected_collection().max(0) as usize;
            let mut borrowed = app.borrow_mut();
            // Every branch resolves its target by id: the row may have moved
            // while the editor was open (a search, a collapse, a delete).
            let outcome = match kind.as_str() {
                "c" => match borrowed.collection_index_by_id(id.as_str()) {
                    Some(index) => borrowed.rename_collection(index, name),
                    None => Ok(()),
                },
                "r" => match borrowed.locate_request(id.as_str()) {
                    Some((collection, index)) => borrowed.rename_request(collection, index, name),
                    None => Ok(()),
                },
                "f" => match uuid::Uuid::parse_str(id.as_str()) {
                    Ok(folder) => borrowed.rename_folder(collection, folder, name),
                    Err(_) => Ok(()),
                },
                _ => Ok(()),
            };
            if let Err(error) = outcome {
                eprintln!("[state] {error}");
            }
            window.set_rename_open(false);
            window.set_rename_kind("".into());
            window.set_rename_id("".into());
            window.set_rename_text("".into());
            drop(borrowed);
            refresh_sidebar(&window, &app.borrow());
            refresh_request_editor(&window, &app.borrow());
            paint_tabs(&window, &app.borrow());
        });
    }

    // --- folder delete: two-click confirmation, carried on the view's
    // `confirm-pending` key so a folder row shows the same "确认删除" strip as
    // a request row. The key is `f<uuid>`; ids are stable while a request's
    // index shifts as the tree changes.
    {
        let weak = window.as_weak();
        let app = app.clone();
        let confirm = confirm.clone();
        let reconcile = reconcile_tabs.clone();
        window.on_confirm_delete_folder(move |folder_id| {
            let Some(window) = weak.upgrade() else { return };
            let Ok(id) = uuid::Uuid::parse_str(folder_id.as_str()) else {
                return;
            };
            let key = format!("f{id}");
            let ready = {
                let mut state = confirm.borrow_mut();
                if state.is_asking(&key) {
                    state.take(&key)
                } else {
                    state.ask(&key);
                    false
                }
            };
            window.set_confirm_pending(confirm.borrow().pending().unwrap_or_default().into());
            if !ready {
                return;
            }
            let Some(collection) = navigation::folder_owner(&app.borrow(), id) else {
                return;
            };
            let removed = app.borrow_mut().delete_folder(collection, id);
            if let Err(error) = removed {
                eprintln!("[state] {error}");
            }
            // The target can also be any descendant of the removed folder.
            if let Ok(selected) = uuid::Uuid::parse_str(window.get_selected_folder_id().as_str())
                && navigation::folder_owner(&app.borrow(), selected).is_none()
            {
                window.set_selected_folder_id("".into());
            }
            // Requests inside the deleted subtree are gone by UUID. Tabs for
            // surviving requests keep their results; a late response for a
            // deleted request can no longer paint over another editor.
            reconcile(&window, None);
        });
    }

    // --- project duplicate ---
    {
        let weak = window.as_weak();
        let app = app.clone();
        let reconcile = reconcile_tabs.clone();
        let open_tab = open_request_tab.clone();
        window.on_duplicate_collection(move |collection_id| {
            let Some(window) = weak.upgrade() else { return };
            let Some(index) = app.borrow().collection_index_by_id(collection_id.as_str()) else {
                return;
            };
            // Taken out of the borrow first: the `match` scrutinee's
            // `borrow_mut()` lives for the whole arm, so a nested
            // `borrow()` would panic.
            let outcome = app.borrow_mut().duplicate_collection(index);
            match outcome {
                Ok(copy) => {
                    window.set_selected_folder_id("".into());
                    window.set_env_editor_open(false);
                    // The copy has fresh UUIDs: it is not the same request as
                    // anything already open. Open its first request in its own
                    // tab when there is room; the original tabs stay untouched.
                    let first = app
                        .borrow()
                        .collections
                        .get(copy)
                        .is_some_and(|c| !apiclient_core::model::all_requests(c).is_empty());
                    if first {
                        open_tab(&window, copy, 0);
                    } else {
                        window.set_selected_collection(copy as i32);
                        window.set_selected_request(-1);
                        reconcile(&window, None);
                    }
                }
                Err(error) => eprintln!("[state] {error}"),
            }
        });
    }

    // --- environment CRUD ---
    // Environment creation, renaming, row edits and deletion are registered in
    // exactly one place: `panels::env_editor::connect` (called from `main`).
    // `wire` used to register `new-environment` / `delete-environment` a second
    // time; Slint keeps one handler per callback, so those duplicates silently
    // replaced the editor's own handlers and let the two code paths drift.
    // Integration harnesses call `env_editor::connect` themselves (see harness).

    {
        let weak = window.as_weak();
        let app = app.clone();
        let confirm = confirm.clone();
        let reconcile = reconcile_tabs.clone();
        window.on_confirm_delete_request(move |request_id| {
            let Some(window) = weak.upgrade() else { return };
            // The key is the object id, so the second click can only ever
            // confirm the row it was opened on, whatever the tree did between
            // the two clicks.
            let key = format!("r{request_id}");
            let ready = {
                let mut confirm = confirm.borrow_mut();
                if confirm.is_asking(&key) {
                    confirm.take(&key)
                } else {
                    confirm.ask(&key);
                    false
                }
            };
            // The view renders whatever is pending, so both branches repaint.
            window.set_confirm_pending(confirm.borrow().pending().unwrap_or_default().into());
            if !ready {
                return;
            }
            // Resolve the id now, not when the menu opened: a stale id must be
            // a no-op rather than a delete of whatever row now sits in that
            // project at that index.
            let Some((collection, index)) = app.borrow().locate_request(request_id.as_str()) else {
                window.set_confirm_pending("".into());
                return;
            };
            if let Err(error) = app.borrow_mut().delete_request(collection, index) {
                eprintln!("[state] {error}");
            }
            reconcile(&window, None);
        });
    }

    {
        let weak = window.as_weak();
        let app = app.clone();
        let confirm = confirm.clone();
        let reconcile = reconcile_tabs.clone();
        window.on_confirm_delete_collection(move |collection_id| {
            let Some(window) = weak.upgrade() else { return };
            let key = format!("c{collection_id}");
            let ready = {
                let mut confirm = confirm.borrow_mut();
                if confirm.is_asking(&key) {
                    confirm.take(&key)
                } else {
                    confirm.ask(&key);
                    false
                }
            };
            window.set_confirm_pending(confirm.borrow().pending().unwrap_or_default().into());
            if !ready {
                return;
            }
            let Some(index) = app.borrow().collection_index_by_id(collection_id.as_str()) else {
                window.set_confirm_pending("".into());
                return;
            };
            if let Err(error) = app.borrow_mut().delete_collection(index) {
                eprintln!("[state] {error}");
            }
            // The visible selection may have shifted: point it at the same
            // project by id, or at nothing when that project is gone.
            let current = window.get_current_project_id().to_string();
            if current == collection_id.as_str() {
                window.set_selected_collection(-1);
                window.set_selected_request(-1);
                window.set_current_project_id("".into());
                window.set_current_project_name("".into());
                window.set_current_request_name("".into());
            } else if let Some(next) = app.borrow().collection_index_by_id(current.as_str()) {
                window.set_selected_collection(next as i32);
            }
            window.set_selected_folder_id("".into());
            reconcile(&window, None);
        });
    }

    {
        let weak = window.as_weak();
        let app = app.clone();
        let reconcile = reconcile_tabs.clone();
        let tab_set = tab_set.clone();
        window.on_duplicate_request(move |request_id| {
            let Some(window) = weak.upgrade() else { return };
            let Some((collection, index)) = app.borrow().locate_request(request_id.as_str()) else {
                return;
            };
            // Same reason as `duplicate_collection` above.
            let outcome = app.borrow_mut().duplicate_request(collection, index);
            match outcome {
                Ok(copy) => {
                    let preferred = app
                        .borrow()
                        .collections
                        .get(collection)
                        .and_then(|selected| {
                            apiclient_core::model::all_requests(selected)
                                .get(copy)
                                .map(|request| (selected.id.to_string(), request.id.to_string()))
                        });
                    if tab_set.borrow().len() >= apiclient_ui::tabs::MAX_TABS {
                        // The copy is saved and visible in the sidebar. Do not
                        // evict or replace an existing tab; leave a hint that
                        // it can be opened after closing one.
                        reconcile(&window, None);
                        window.set_tab_note(
                            "已复制到列表；同时最多打开 5 个标签，请先关闭一个".into(),
                        );
                    } else {
                        reconcile(&window, preferred);
                    }
                }
                Err(error) => eprintln!("[state] {error}"),
            }
        });
    }

    {
        let weak = window.as_weak();
        let app = app.clone();
        let reconcile = reconcile_tabs.clone();
        window.on_new_request(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut borrowed = app.borrow_mut();
            let selected = window.get_selected_collection() as usize;
            window.set_sidebar_search("".into());
            let collection = if borrowed.collections.get(selected).is_some() {
                selected
            } else {
                let name = format!("新项目 {}", borrowed.collections.len() + 1);
                match borrowed.create_collection(name) {
                    Ok(index) => index,
                    Err(error) => {
                        eprintln!("[state] {error}");
                        return;
                    }
                }
            };
            window.set_selected_collection(collection as i32);
            let parent_folder =
                uuid::Uuid::parse_str(window.get_selected_folder_id().as_str()).ok();
            let name = format!(
                "新接口 {}",
                apiclient_core::model::all_requests(&borrowed.collections[collection]).len() + 1
            );
            match borrowed.create_request_in_folder(collection, parent_folder, name) {
                Ok(index) => {
                    let preferred = borrowed.collections.get(collection).and_then(|selected| {
                        apiclient_core::model::all_requests(selected)
                            .get(index)
                            .map(|request| (selected.id.to_string(), request.id.to_string()))
                    });
                    window.set_env_editor_open(false);
                    window
                        .set_collapsed_folders(slint::ModelRc::new(
                            slint::VecModel::<SharedString>::default(),
                        ));
                    drop(borrowed);
                    // The new request gets its own tab when there is room. At
                    // the limit it is still created and listed; no existing
                    // tab is evicted to make room for it.
                    let at_limit = tab_set.borrow().len() >= apiclient_ui::tabs::MAX_TABS;
                    reconcile(&window, if at_limit { None } else { preferred });
                    if at_limit {
                        window
                            .set_tab_note("已创建接口；同时最多打开 5 个标签，请先关闭一个".into());
                    }
                }
                Err(error) => eprintln!("[state] {error}"),
            }
        });
    }

    // --- window controls ---
    // The native caption is disabled (`no-frame`), so these callbacks are the
    // only way to minimise, maximise or close.
    let weak = window.as_weak();
    window.on_minimize_requested(move || {
        if let Some(window) = weak.upgrade() {
            window.window().set_minimized(true);
        }
    });

    let weak = window.as_weak();
    window.on_toggle_maximize(move || {
        if let Some(window) = weak.upgrade() {
            let win = window.window();
            win.set_maximized(!win.is_maximized());
        }
    });

    let weak = window.as_weak();
    window.on_close_requested(move || {
        if let Some(window) = weak.upgrade() {
            let _ = window.hide();
        }
        let _ = slint::quit_event_loop();
    });
}

/// Repaints the sidebar (collections, requests, environments) from state.
/// Writes every row the worker queued, then empties the queue.
///
/// Called on the UI thread, where `AppState` is reachable. History is
/// best-effort: `record_history` logs and drops a failure rather than turning a
/// successful request into a visible error.
fn drain_history(
    app: &std::rc::Rc<std::cell::RefCell<AppState>>,
    slot: &std::sync::Arc<std::sync::Mutex<Vec<apiclient_core::model::HistoryEntry>>>,
) {
    let Ok(mut queued) = slot.lock() else {
        return;
    };
    if queued.is_empty() {
        return;
    }
    let app = app.borrow();
    for entry in queued.drain(..) {
        app.record_history(&entry);
    }
}

/// What a history row needs from the request, as plain values.
///
/// A plain struct rather than captured references because the send worker runs
/// on its own thread and the UI callback it schedules outlives the borrow of
/// `AppState` that produced these values.
#[derive(Clone, Debug, Default)]
struct HistorySeed {
    collection_id: Option<uuid::Uuid>,
    request_id: Option<uuid::Uuid>,
    name: String,
    method: String,
    url: String,
}

impl HistorySeed {
    fn to_entry(&self, at_ms: u64) -> apiclient_core::model::HistoryEntry {
        let mut entry =
            apiclient_core::model::HistoryEntry::new(self.method.clone(), self.url.clone(), at_ms);
        entry.name = self.name.clone();
        entry.collection_id = self.collection_id;
        entry.request_id = self.request_id;
        entry
    }
}

/// Finds a folder by id anywhere in the tree.
fn find_folder(
    items: &[apiclient_core::model::CollectionItem],
    id: uuid::Uuid,
) -> Option<apiclient_core::model::Folder> {
    for item in items {
        if let apiclient_core::model::CollectionItem::Folder(folder) = item {
            if folder.id == id {
                return Some(folder.clone());
            }
            if let Some(found) = find_folder(&folder.items, id) {
                return Some(found);
            }
        }
    }
    None
}

// Derive the default destination only once a tab really opens. A failed open
// at the tab limit must not redirect the next creation into a different folder.
fn select_tab_request(window: &MainWindow, app: &AppState, collection: usize, request: usize) {
    let parent = app.collections.get(collection).and_then(|project| {
        let id = apiclient_core::model::all_requests(project)
            .get(request)?
            .id;
        apiclient_core::model::folder_chain_for(project, id)
            .last()
            .map(|folder| folder.id.to_string())
    });
    window.set_selected_collection(collection as i32);
    window.set_selected_request(request as i32);
    window.set_selected_folder_id(parent.unwrap_or_default().into());
    window.set_project_collapsed(false);
}

fn refresh_sidebar(window: &MainWindow, app: &AppState) {
    let query = window.get_sidebar_search().to_string();
    let normalized_query = query.trim().to_lowercase();
    let collections: Vec<CollectionRow> = app
        .collections
        .iter()
        .enumerate()
        .filter(|(_, collection)| {
            normalized_query.is_empty()
                || collection.name.to_lowercase().contains(&normalized_query)
                || !request_rows(collection, &[], &normalized_query).is_empty()
        })
        .map(|(index, collection)| CollectionRow {
            name: collection.name.as_str().into(),
            id: collection.id.to_string().into(),
            collection_index: index as i32,
        })
        .collect();
    window.set_collections(slint::ModelRc::new(slint::VecModel::<CollectionRow>::from(
        collections,
    )));

    let selected = window.get_selected_collection();
    // `ModelRc` has no iterator; the rows are read by index.
    let collapsed_model = window.get_collapsed_folders();
    let collapsed: Vec<String> = (0..collapsed_model.row_count())
        .filter_map(|index| collapsed_model.row_data(index))
        .map(|name| name.to_string())
        .collect();
    let requests = app
        .collections
        .get(selected as usize)
        .map_or_else(Vec::new, |collection| {
            let local_query = if normalized_query.is_empty()
                || collection.name.to_lowercase().contains(&normalized_query)
            {
                ""
            } else {
                &normalized_query
            };
            let collapsed = if normalized_query.is_empty() {
                collapsed.as_slice()
            } else {
                &[]
            };
            request_rows(collection, collapsed, local_query)
        });
    window.set_requests(slint::ModelRc::new(slint::VecModel::<SidebarRow>::from(
        requests,
    )));

    let env_names: Vec<SharedString> = app
        .environments
        .iter()
        .map(|environment| SharedString::from(environment.name.as_str()))
        .collect();
    window.set_env_names(slint::ModelRc::new(slint::VecModel::<SharedString>::from(
        env_names.clone(),
    )));
    window.set_env_menu_items(slint::ModelRc::new(slint::VecModel::<SharedString>::from(
        env_menu_items(app),
    )));
    window.set_active_environment_index(app.active_env.map_or(-1, |index| index as i32));

    if let Some(environment) = app.active_environment() {
        window.set_environment(SharedString::from(environment.name.as_str()));
    }

    // Real selected entities, never derived from the filtered rows.
    let selected_collection = app.collections.get(selected as usize);
    window.set_current_project_id(
        selected_collection
            .map(|c| c.id.to_string())
            .unwrap_or_default()
            .into(),
    );
    window.set_current_project_name(
        selected_collection
            .map(|c| c.name.clone())
            .unwrap_or_default()
            .into(),
    );
    let selected_request = window.get_selected_request();
    let request_name = if selected_request < 0 || selected_collection.is_none() {
        String::new()
    } else {
        app.request(selected as usize, selected_request as usize)
            .map(|r| r.name.clone())
            .unwrap_or_default()
    };
    window.set_current_request_name(request_name.into());
}

/// Repaints the request editor (method, URL, params, headers, body, scripts)
/// from the currently selected request.
///
/// An empty selection clears the editor rather than leaving the previous
/// request on screen. A collection with no requests, or a click on a folder,
/// selects `-1`; keeping the old request visible there would show one
/// collection's request while another is selected, which is how a request gets
/// sent against the wrong collection.
fn refresh_request_editor(window: &MainWindow, app: &AppState) {
    let collection = window.get_selected_collection() as usize;
    let request = window.get_selected_request();
    let selected = if request < 0 {
        None
    } else {
        app.request(collection, request as usize)
    };

    let Some(request) = selected else {
        clear_request_editor(window);
        return;
    };

    window.set_review_reason(
        request
            .pending_import()
            .map_or("", |item| item.reason.as_str())
            .into(),
    );
    window.set_method(SharedString::from(request.method.as_str()));
    window.set_url(SharedString::from(request.url.as_str()));
    window.set_params(param_rows(&request.params).as_slice().into());
    window.set_headers(param_rows(&request.headers).as_slice().into());

    // The body mode and its text come from the shared mapping, so the view and
    // the model cannot disagree about what mode a stored body is in.
    window.set_body_mode(body::mode_of(&request));
    window.set_request_body(SharedString::from(body::text_of(&request)));
    window.set_form_rows(
        param_rows(
            request
                .body
                .as_ref()
                .map(|body| body.url_encoded.as_slice())
                .unwrap_or_default(),
        )
        .as_slice()
        .into(),
    );
    // Refreshing happens when the selection moves (a different request now
    // occupies the editor), never as the echo of typing inside the script
    // editor: the insert acknowledgement belongs to the request it was made in.
    window.set_template_note("".into());
    window.set_pre_request_script(SharedString::from(
        request.pre_request_script.as_deref().unwrap_or(""),
    ));
    window.set_post_response_script(SharedString::from(
        request.post_response_script.as_deref().unwrap_or(""),
    ));
    let examples: Vec<ResponseExampleItem> = request
        .examples
        .iter()
        .map(|example| ResponseExampleItem {
            name: example.name.as_str().into(),
            status: example.status as i32,
            status_text: example.status_text.as_str().into(),
            body_text: example.body_text.as_str().into(),
            truncated: example.truncated,
        })
        .collect();
    window.set_response_examples(examples.as_slice().into());

    // The assertion editor reads the same request. Refreshing it here keeps
    // one rule: whatever selects a request also repaints everything that
    // shows it.
    assertion_editor::refresh(window, app);
    studio::refresh(window, app);
}

/// Blanks every field of the request editor.
///
/// Used when nothing is selected. The response pane is cleared with it: a
/// response belongs to a request, so showing one next to an empty editor is
/// the same mistake as showing a stale request.
fn clear_request_editor(window: &MainWindow) {
    window.set_review_reason("".into());
    window.set_review_source("".into());
    // The insert acknowledgement speaks for the script that was on screen;
    // clearing the editor must not leave it referring to code that is gone.
    window.set_template_note("".into());
    window.set_method("GET".into());
    window.set_url("".into());
    window.set_params(slint::ModelRc::new(slint::VecModel::<ParamRow>::default()));
    window.set_headers(slint::ModelRc::new(slint::VecModel::<ParamRow>::default()));
    window.set_body_mode(0);
    window.set_request_body("".into());
    window.set_form_rows(slint::ModelRc::new(slint::VecModel::<ParamRow>::default()));
    window.set_pre_request_script("".into());
    window.set_post_response_script("".into());
    window.set_response_examples(slint::ModelRc::new(
        slint::VecModel::<ResponseExampleItem>::default(),
    ));
    window.set_assertion_rows(slint::ModelRc::new(
        slint::VecModel::<AssertionRowItem>::default(),
    ));
    studio::clear_response(window);
    window.set_has_draft(false);
    window.set_scene_index(0);
    window.set_scene_name("基础请求".into());
    window.set_scene_names(Default::default());
    window.set_scene_rename_name("".into());
    window.set_draft_note("".into());
    window.set_scenario_active(false);
    window.set_draft_changes(Default::default());
    window.set_scenario_fields(Default::default());
}

/// Repaints the environment list from state.
fn refresh_env_list(window: &MainWindow, app: &AppState) {
    let env_names: Vec<SharedString> = app
        .environments
        .iter()
        .map(|environment| SharedString::from(environment.name.as_str()))
        .collect();
    window.set_env_names(slint::ModelRc::new(slint::VecModel::<SharedString>::from(
        env_names.clone(),
    )));
    window.set_env_menu_items(slint::ModelRc::new(slint::VecModel::<SharedString>::from(
        env_menu_items(app),
    )));
    window.set_active_environment_index(app.active_env.map_or(-1, |index| index as i32));
}

/// Wide-window environment menu: switch, create and edit without opening the
/// docked tree. The first entries are the environment names.
fn env_menu_items(app: &AppState) -> Vec<SharedString> {
    let mut items: Vec<SharedString> = app
        .environments
        .iter()
        .map(|environment| SharedString::from(environment.name.as_str()))
        .collect();
    if !app.environments.is_empty() {
        items.push(SharedString::from("编辑当前环境"));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_uses_the_executable_directory_and_never_overwrites_a_blocking_file() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            state::default_workspace_root().unwrap(),
            exe.parent().unwrap().join("workspace")
        );
        let blocked = std::env::temp_dir().join(format!("qing-sun-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(&blocked, b"existing data").unwrap();
        let message = open_startup_workspace(&blocked)
            .err()
            .expect("a file blocks the directory");
        assert!(message.contains(&blocked.display().to_string()));
        assert!(message.contains("写入权限"));
        assert_eq!(std::fs::read(&blocked).unwrap(), b"existing data");
        std::fs::remove_file(blocked).unwrap();
    }

    #[test]
    fn param_rows_carry_the_enabled_flag() {
        let mut row = KeyValue::new("k", "v");
        row.enabled = false;
        let rows = param_rows(&[row]);
        assert!(!rows[0].enabled, "a disabled row must stay disabled");
    }

    #[test]
    fn request_names_skip_folders() {
        let mut collection = apiclient_core::model::Collection::new("c");
        collection
            .items
            .push(apiclient_core::model::CollectionItem::Request(
                apiclient_core::model::Request::new("r1"),
            ));
        collection
            .items
            .push(apiclient_core::model::CollectionItem::Folder(
                apiclient_core::model::Folder::new("f"),
            ));
        collection
            .items
            .push(apiclient_core::model::CollectionItem::Request(
                apiclient_core::model::Request::new("r2"),
            ));
        // The sidebar shows the whole tree now, folder row included: hiding it
        // is what made a folder's requests unreachable.
        let rows = request_rows(&collection, &[], "");
        let names: Vec<String> = rows.iter().map(|row| row.name.to_string()).collect();
        assert_eq!(names, vec!["r1", "f", "r2"]);

        let folder = rows.iter().find(|row| row.name == "f").expect("folder row");
        assert!(folder.is_folder);
        assert_eq!(folder.request_index, -1, "a folder is not a request");

        // A request's index still counts requests only, which is what the click
        // handler resolves.
        let r2 = rows.iter().find(|row| row.name == "r2").expect("r2");
        assert_eq!(r2.request_index, 1);
    }

    #[test]
    fn a_collapsed_folder_hides_its_descendants_but_keeps_its_own_row() {
        let mut collection = apiclient_core::model::Collection::new("c");
        let mut folder = apiclient_core::model::Folder::new("f");
        folder
            .items
            .push(apiclient_core::model::CollectionItem::Request(
                apiclient_core::model::Request::new("inside"),
            ));
        collection
            .items
            .push(apiclient_core::model::CollectionItem::Folder(folder));
        collection
            .items
            .push(apiclient_core::model::CollectionItem::Request(
                apiclient_core::model::Request::new("after"),
            ));

        let folder_id = apiclient_core::model::all_folders(&collection)[0]
            .id
            .to_string();
        let rows = request_rows(&collection, &[folder_id], "");
        let names: Vec<String> = rows.iter().map(|row| row.name.to_string()).collect();

        assert_eq!(
            names,
            vec!["f", "after"],
            "the folder's row stays so its arrow can reopen it"
        );
        let folder_row = rows.iter().find(|row| row.name == "f").expect("f");
        assert!(!folder_row.expanded);
    }

    #[test]
    fn sidebar_search_matches_method_and_url_and_shows_folder_ancestors() {
        let mut collection = apiclient_core::model::Collection::new("项目");
        let mut folder = apiclient_core::model::Folder::new("账户服务");
        let mut request = apiclient_core::model::Request::new("创建账户");
        request.method = "POST".to_string();
        request.url = "https://api.example.com/v1/accounts".to_string();
        folder
            .items
            .push(apiclient_core::model::CollectionItem::Request(request));
        collection
            .items
            .push(apiclient_core::model::CollectionItem::Folder(folder));

        let by_method = request_rows(&collection, &[], "post");
        let names: Vec<String> = by_method.iter().map(|row| row.name.to_string()).collect();
        assert_eq!(names, vec!["账户服务", "创建账户"]);
        assert!(by_method[0].expanded, "search results force folders open");
        assert_eq!(by_method[1].method.as_str(), "POST");

        let by_url = request_rows(&collection, &[], "api.example.com/v1");
        assert_eq!(by_url.len(), 2, "URL matches keep their parent visible");
    }

    #[test]
    fn decide_tab_lands_on_the_assertion_tab_when_something_failed() {
        use apiclient_core::assertion::RunSummary;
        use apiclient_core::model::{Response, ScriptPhase, TestResult, TestSource};

        let mut summary = RunSummary {
            http: Some(Response::default()),
            ..RunSummary::default()
        };
        summary.declarative_results.push(TestResult::failed(
            "状态码",
            ScriptPhase::PostResponse,
            TestSource::Declarative,
            "期望 200，实际 500",
        ));

        assert_eq!(
            apiclient_ui::panels::response_pane::decide_tab(&summary),
            2,
            "a failure is what the user must act on"
        );
    }

    #[test]
    fn decide_tab_stays_on_the_body_when_everything_passed() {
        use apiclient_core::assertion::RunSummary;
        use apiclient_core::model::{Response, ScriptPhase, TestResult, TestSource};

        let mut summary = RunSummary {
            http: Some(Response::default()),
            ..RunSummary::default()
        };
        summary.declarative_results.push(TestResult::passed(
            "状态码",
            ScriptPhase::PostResponse,
            TestSource::Declarative,
        ));

        assert_eq!(apiclient_ui::panels::response_pane::decide_tab(&summary), 0);
    }

    #[test]
    fn a_transport_failure_does_not_move_the_user_to_the_assertion_tab() {
        use apiclient_core::assertion::RunSummary;

        // No response at all: there are no assertions to look at, and the
        // reason lives in the console.
        let summary = RunSummary::default();
        assert_eq!(apiclient_ui::panels::response_pane::decide_tab(&summary), 0);
    }

    #[test]
    fn paint_summary_reports_counts_without_a_response() {
        // Pure state check: the counts helper drives the badge, so verify it
        // directly instead of driving a window in a unit test.
        let summary = apiclient_core::assertion::RunSummary::default();
        assert_eq!(summary.counts(), (0, 0));
        assert!(!summary.passed(), "no response means no pass");
    }
}

/// Integration tests for the wiring itself.
///
/// `tests/` can only reach the library, and the library has no callbacks. The
/// 56 registrations in [`wire`] are the part of the application a user actually
/// touches, so they are exercised here, in the binary, against a real
/// `AppState` on a throwaway workspace.
#[cfg(test)]
mod integration {
    use super::*;

    /// Builds the application the way `main` does, on a temporary workspace.
    ///
    /// The window is the real one with the real wiring, so every test drives the
    /// same code path the shipped executable drives.
    struct Harness {
        window: MainWindow,
        app: Rc<std::cell::RefCell<AppState>>,
        root: std::path::PathBuf,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn harness() -> Harness {
        // Older editor tests exercise a populated fixture, never a production seed.
        harness_with(AppState::seed_first_run)
    }

    fn harness_with(prepare: impl FnOnce(&mut AppState)) -> Harness {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(i_slint_backend_testing::init_no_event_loop);

        let root = std::env::temp_dir().join(format!("apiclient-ui-it-{}", uuid::Uuid::new_v4()));
        let mut app = open_startup_workspace(&root).expect("a fresh workspace must open");
        prepare(&mut app);
        let app = Rc::new(std::cell::RefCell::new(app));

        let window = MainWindow::new().expect("the window must build headless");
        let engines = Arc::new(Engines::with_defaults().expect("engines"));

        // The breakpoints read the window width, which an unmapped window never
        // reports; pin it so the wide layout is the one under test.
        window.set_width_override(1320.0);
        wire(window.as_weak(), app.clone(), engines);
        apiclient_ui::panels::env_editor::connect(
            &window,
            &app,
            std::rc::Rc::new(|window: &MainWindow, app: &AppState| refresh_env_list(window, app)),
        );

        Harness { window, app, root }
    }

    fn an_empty_first_launch_can_create_a_request_and_reopen_without_examples() {
        let h = harness_with(|_| {});
        let window = &h.window;
        assert_eq!(window.get_selected_collection(), -1);
        assert_eq!(window.get_selected_request(), -1);
        assert_eq!(window.get_active_environment_index(), -1);
        assert_eq!(window.get_tabs().row_count(), 0);
        assert_eq!(window.get_collections().row_count(), 0);
        assert_eq!(window.get_env_names().row_count(), 0);
        assert!(
            std::fs::read_dir(&h.root).unwrap().next().is_none(),
            "no sample or probe left behind"
        );
        window.invoke_create_named("request".into(), "查询余额".into());
        assert_eq!(window.get_selected_collection(), 0);
        assert_eq!(window.get_selected_request(), 0);
        assert_eq!(window.get_current_request_name(), "查询余额");
        assert_eq!(window.get_tabs().row_count(), 1);
        let reopened = open_startup_workspace(&h.root).unwrap();
        assert_eq!(reopened.collections.len(), 1);
        assert_eq!(reopened.collections[0].id, h.app.borrow().collections[0].id);
        assert_eq!(reopened.request(0, 0).unwrap().name, "查询余额");
        assert!(reopened.environments.is_empty());
    }

    fn the_initial_tab_and_editor_agree_when_the_first_project_is_empty() {
        let empty = harness_with(|app| {
            app.create_collection("空项目".into()).unwrap();
        });
        assert_eq!(empty.window.get_selected_collection(), 0);
        assert_eq!(empty.window.get_selected_request(), -1);
        assert_eq!(empty.window.get_tabs().row_count(), 0);
        let h = harness_with(|app| {
            app.create_collection("空项目".into()).unwrap();
            let next = app.create_collection("订单".into()).unwrap();
            app.create_request(next, "创建订单".into()).unwrap();
        });
        assert_eq!(h.window.get_selected_collection(), 1);
        assert_eq!(h.window.get_selected_request(), 0);
        assert_eq!(h.window.get_current_project_name(), "订单");
        assert_eq!(h.window.get_current_request_name(), "创建订单");
        assert_eq!(h.window.get_tabs().row_data(0).unwrap().title, "创建订单");
    }

    fn a_populated_workspace_paints_its_existing_project() {
        let h = harness();
        let app = h.app.borrow();

        assert_eq!(app.collections.len(), 1, "one example project");
        assert!(!app.environments.is_empty(), "one example environment");

        assert_eq!(
            h.window.get_current_project_name().as_str(),
            app.collections[0].name.as_str(),
            "the context line names the seeded project"
        );
        assert!(
            !h.window.get_current_request_name().is_empty(),
            "and the seeded request"
        );
        assert_eq!(
            h.window.get_collections().row_count(),
            1,
            "the tree is painted"
        );
    }

    /// Selecting a project in the tree really selects it.
    ///
    /// This is the regression the refactor makes permanent: the callback used
    /// to be registered twice, and Slint keeps one handler per callback, so the
    /// second (confirmation-clearing) registration silently replaced the first.
    fn selecting_a_project_selects_it() {
        let h = harness();
        // A second project, so "selected" cannot be mistaken for "the only one".
        h.app
            .borrow_mut()
            .create_collection("第二个项目".into())
            .expect("create");
        super::refresh_sidebar(&h.window, &h.app.borrow());

        h.window.invoke_collection_selected(1);

        assert_eq!(
            h.window.get_selected_collection(),
            1,
            "the click reached the selection handler"
        );
        assert_eq!(
            h.window.get_current_project_name().as_str(),
            "第二个项目",
            "and the context line followed it"
        );
    }

    /// The first request of a project opens on a click, and its editor content
    /// reaches the view.
    fn selecting_a_request_paints_the_editor() {
        let h = harness();
        h.window.invoke_collection_selected(0);
        h.window.invoke_request_selected(0);

        assert_eq!(h.window.get_selected_request(), 0);
        let url = h.window.get_url().to_string();
        assert!(
            url.starts_with("http") || url.contains("{{"),
            "the URL field shows the request's URL, got {url:?}"
        );
        assert!(
            h.window.get_tabs().row_count() >= 1,
            "opening a request opens a tab"
        );
    }

    /// A new request is created, painted, and persisted.
    fn a_new_request_is_created_and_painted() {
        let h = harness();
        let before = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };

        h.window.invoke_new_request();

        let after = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };
        assert_eq!(after, before + 1, "one request was added");
        assert_eq!(
            h.window.get_requests().row_count(),
            after,
            "and the tree was repainted with it"
        );
        let persisted = std::fs::read_dir(h.root.join("collections"))
            .expect("collections dir")
            .count();
        assert!(persisted >= 1, "the collection file was written");
    }

    /// The two-click delete needs the same object twice and then removes it.
    fn delete_needs_two_clicks_on_the_same_object() {
        let h = harness();
        h.window.invoke_collection_selected(0);
        h.window.invoke_new_request();

        let (id, count_before) = {
            let app = h.app.borrow();
            let requests = apiclient_core::model::all_requests(&app.collections[0]);
            (
                requests.last().expect("a request").id.to_string(),
                requests.len(),
            )
        };

        // First click arms the confirmation and changes nothing.
        h.window.invoke_confirm_delete_request(id.as_str().into());
        let still_there = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };
        assert_eq!(still_there, count_before, "the first click only asks");
        assert_eq!(
            h.window.get_confirm_pending().as_str(),
            format!("r{id}").as_str(),
            "and the pending key names the object"
        );

        // Second click removes exactly that request.
        h.window.invoke_confirm_delete_request(id.as_str().into());
        let after = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };
        assert_eq!(after, count_before - 1, "the second click deletes one");
    }

    /// A delete resolved for an object that no longer exists is a no-op, never a
    /// delete of whatever moved into its place.
    fn a_stale_delete_target_deletes_nothing() {
        let h = harness();
        let before = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };

        // A UUID that belongs to no request in this workspace.
        h.window
            .invoke_confirm_delete_request("00000000-0000-0000-0000-000000000000".into());
        h.window
            .invoke_confirm_delete_request("00000000-0000-0000-0000-000000000000".into());

        let after = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };
        assert_eq!(after, before, "an unknown id cannot delete a neighbour");
    }

    /// Opening another row's menu forgets a pending confirmation.
    fn opening_another_row_menu_forgets_the_pending_delete() {
        let h = harness();
        h.window.set_confirm_pending("r某个对象".into());
        let project_id = h.window.get_current_project_id();
        h.window
            .invoke_row_menu_opened("r".into(), 0, "another-id".into(), project_id);
        assert!(
            h.window.get_confirm_pending().is_empty(),
            "the pending confirmation belongs to the menu that asked"
        );
    }

    /// Closing a request tab removes it from the strip.
    fn closing_a_tab_removes_it() {
        let h = harness();
        h.window.invoke_collection_selected(0);
        h.window.invoke_request_selected(0);
        assert!(h.window.get_tabs().row_count() >= 1);

        h.window.invoke_tab_closed(0);
        assert_eq!(
            h.window.get_tabs().row_count(),
            0,
            "a closed tab is gone from the strip"
        );
    }

    /// Environment switching writes the name the toolbar shows.
    fn switching_environment_updates_the_toolbar() {
        let h = harness();
        h.app
            .borrow_mut()
            .add_environment("测试环境".into())
            .expect("add");
        super::refresh_sidebar(&h.window, &h.app.borrow());
        super::refresh_env_list(&h.window, &h.app.borrow());

        let count = h.window.get_env_names().row_count();
        assert!(count >= 2, "the added environment is listed");
        h.window.invoke_env_changed((count - 1) as i32);

        assert_eq!(
            h.window.get_environment().as_str(),
            "测试环境",
            "the toolbar names the environment the user picked"
        );
    }

    /// Opening the environment manager points it at the active environment
    /// and paints the rows of the layer currently selected.
    fn the_environment_manager_opens_on_the_active_environment() {
        let h = harness();
        let active = h.app.borrow().active_env.expect("seeded environment");
        h.window.invoke_env_manager_opened();
        assert_eq!(
            h.window.get_env_editing_index(),
            active as i32,
            "the manager edits the active environment first"
        );
        assert_eq!(
            h.window.get_env_editing_name().as_str(),
            h.app.borrow().environments[active].name.as_str()
        );
        h.window.set_env_editor_open(true);
        h.window.set_env_layer(2);
        h.window.invoke_env_layer_changed(2);
        assert_eq!(h.window.get_env_layer(), 2, "the secret layer is shown");
        h.window.invoke_env_layer_changed(0);
        assert_eq!(h.window.get_env_layer(), 0);
    }

    /// Creating an environment selects it; deleting needs a second click.
    fn environment_creation_and_two_step_deletion_work_from_the_manager() {
        let h = harness();
        let before = h.app.borrow().environments.len();
        h.window.invoke_new_environment();
        assert_eq!(
            h.app.borrow().environments.len(),
            before + 1,
            "a new environment was added"
        );
        let created = h.app.borrow().environments.len() - 1;
        assert_eq!(
            h.app.borrow().active_env,
            Some(created),
            "the new one is active"
        );
        assert_eq!(h.window.get_env_editing_index(), created as i32);
        assert_eq!(
            h.window.get_env_editing_name().as_str(),
            h.app.borrow().environments[created].name.as_str()
        );
        assert_eq!(
            h.window.get_environment().as_str(),
            h.app.borrow().environments[created].name.as_str(),
            "the toolbar pill follows the new environment"
        );

        // First delete click only arms the confirmation; nothing is removed.
        h.window.invoke_delete_environment();
        assert_eq!(
            h.app.borrow().environments.len(),
            before + 1,
            "first click must not delete"
        );
        assert_eq!(
            h.window.get_confirm_pending().as_str(),
            format!("e{created}").as_str()
        );
        // Second click deletes the editing environment and selects a survivor.
        h.window.invoke_delete_environment();
        assert_eq!(
            h.app.borrow().environments.len(),
            before,
            "second click deletes"
        );
        assert!(h.window.get_confirm_pending().is_empty());
        assert!(h.window.get_env_editing_index() >= 0);
    }

    /// Editing a secret row from the manager keeps the plaintext out of the
    /// environment document and makes it resolvable for sends.
    fn editing_a_secret_row_from_the_manager_is_stored_off_document() {
        let h = harness();
        let index = h.app.borrow().active_env.expect("active");
        h.window.invoke_env_manager_opened();
        h.window.invoke_env_layer_changed(2);
        h.window.invoke_add_env_row();
        assert_eq!(
            h.app.borrow().environments[index].secret.len(),
            1,
            "a secret row was added"
        );
        h.window
            .invoke_env_edited(0, "api_token".into(), "MANAGER-SECRET-123".into());
        let environment = h.app.borrow().environments[index].clone();
        assert_eq!(environment.secret[0].key, "api_token");
        assert!(
            environment.secret[0].value.is_empty(),
            "plaintext stays out of the model"
        );
        let document = h
            .app
            .borrow()
            .environment_document(environment.id)
            .expect("the environment document was saved");
        assert!(
            !document.contains("MANAGER-SECRET-123"),
            "plaintext never reaches the environment file"
        );
        let snapshot = h.app.borrow().snapshot_secrets();
        assert_eq!(
            snapshot.get("api_token").map(String::as_str),
            Some("MANAGER-SECRET-123"),
            "the secret is resolvable for sends in this session"
        );
        assert!(
            h.window
                .get_env_rows()
                .row_data(0)
                .map(|row| row.value.is_empty())
                .unwrap_or(false),
            "the view never receives the plaintext"
        );

        // Removing the row removes it from the model.
        h.window.invoke_env_row_removed(0);
        assert!(h.app.borrow().environments[index].secret.is_empty());
    }

    /// Renaming an environment from the manager updates the list, the pill
    /// and the persisted document; blank names are refused with a note.
    fn renaming_an_environment_updates_every_surface() {
        let h = harness();
        let index = h.app.borrow().active_env.expect("active");
        h.window.invoke_env_manager_opened();
        h.window.invoke_env_renamed("本地调试".into());
        assert_eq!(h.app.borrow().environments[index].name, "本地调试");
        assert_eq!(h.window.get_environment().as_str(), "本地调试");
        assert_eq!(h.window.get_env_editing_name().as_str(), "本地调试");
        let names: Vec<String> = (0..h.window.get_env_names().row_count())
            .filter_map(|i| h.window.get_env_names().row_data(i))
            .map(|value| value.to_string())
            .collect();
        assert!(
            names.contains(&"本地调试".to_string()),
            "the list shows the new name"
        );

        h.window.invoke_env_renamed("   ".into());
        assert_eq!(
            h.app.borrow().environments[index].name,
            "本地调试",
            "blank names are refused"
        );
        assert!(
            !h.window.get_env_note().is_empty(),
            "and the refusal is explained"
        );
    }

    /// Escape closes the environment manager like every other modal layer.
    fn escape_closes_the_environment_manager() {
        let h = harness();
        h.window.invoke_env_manager_opened();
        h.window.set_env_editor_open(true);
        assert!(h.window.get_modal_open(), "the manager is a modal");
        h.window.invoke_dismiss_top_layer();
        assert!(!h.window.get_env_editor_open(), "the manager closed");
    }

    /// The search box filters the tree without changing what is selected.
    fn searching_filters_the_tree_without_moving_the_selection() {
        let h = harness();
        h.app
            .borrow_mut()
            .create_collection("支付网关".into())
            .expect("create");
        super::refresh_sidebar(&h.window, &h.app.borrow());
        let all = h.window.get_collections().row_count();
        assert!(all >= 2);

        h.window.set_sidebar_search("支付".into());
        h.window.invoke_sidebar_search_changed("支付".into());

        assert_eq!(
            h.window.get_collections().row_count(),
            1,
            "only the matching project is listed"
        );
        assert_eq!(
            h.window.get_selected_collection(),
            0,
            "filtering must not move the selection"
        );

        h.window.set_sidebar_search("".into());
        h.window.invoke_sidebar_search_changed("".into());
        assert_eq!(
            h.window.get_collections().row_count(),
            all,
            "clearing the box restores the full list"
        );
    }

    /// The theme switch reaches the palette and is persisted.
    fn the_theme_switch_is_applied_and_saved() {
        let h = harness();

        h.window.invoke_theme_changed(1);
        assert_eq!(h.window.get_theme_mode(), 1, "the view switched to light");
        assert_eq!(
            h.app.borrow().settings().theme,
            apiclient_core::model::ThemeMode::Light,
            "and the choice was written to settings"
        );

        h.window.invoke_theme_changed(0);
        assert_eq!(h.window.get_theme_mode(), 0);
        assert_eq!(
            h.app.borrow().settings().theme,
            apiclient_core::model::ThemeMode::Dark,
            "switching back persists too"
        );
    }

    /// Escape closes one layer through the wiring, not just in the view.
    fn dismissing_a_layer_closes_exactly_one() {
        let h = harness();

        h.window.set_new_menu_open(true);
        h.window.invoke_dismiss_top_layer();
        assert!(!h.window.get_new_menu_open(), "the menu closed");

        h.window.set_settings_open(true);
        h.window.invoke_dismiss_top_layer();
        assert!(!h.window.get_settings_open(), "the panel closed");

        h.window.set_row_menu_open(true);
        h.window.set_confirm_pending("r测试".into());
        h.window.invoke_dismiss_top_layer();
        assert!(!h.window.get_row_menu_open(), "the row menu closed");
        assert!(
            h.window.get_confirm_pending().is_empty(),
            "and the pending confirmation was dropped with it"
        );
    }

    /// The code overlay is generated from the request the editor shows.
    fn the_code_overlay_follows_the_editor() {
        let h = harness();
        h.window.invoke_collection_selected(0);
        h.window.invoke_request_selected(0);

        h.window.invoke_code_opened(0);
        let curl = h.window.get_code_text().to_string();
        assert!(!curl.is_empty(), "the snippet is generated");
        assert!(
            curl.to_lowercase().contains("curl"),
            "the first language is cURL, got {curl:?}"
        );

        h.window.invoke_code_language_changed(1);
        let python = h.window.get_code_text().to_string();
        assert_ne!(python, curl, "switching language regenerates the snippet");
        assert!(
            python.to_lowercase().contains("requests") || python.to_lowercase().contains("import"),
            "Python output looks like Python, got {python:?}"
        );
    }

    /// Exporting a project writes a Postman file into the workspace.
    fn exporting_a_project_writes_a_file() {
        let h = harness();
        h.window.invoke_collection_selected(0);
        h.window.invoke_export_collection_requested();

        let exports = h.root.join("exports");
        let files: Vec<_> = std::fs::read_dir(&exports)
            .map(|dir| dir.filter_map(|entry| entry.ok()).collect())
            .unwrap_or_default();
        assert_eq!(files.len(), 1, "one file was written");

        let text = std::fs::read_to_string(files[0].path()).expect("readable");
        assert!(
            text.contains("schema") || text.contains("info"),
            "the file is a Postman collection"
        );
        assert!(
            !h.window.get_export_summary().is_empty(),
            "the panel reports what it did"
        );
    }

    /// A project duplicate really copies, with fresh ids.
    fn duplicating_a_project_creates_an_independent_copy() {
        let h = harness();
        let id = h.window.get_current_project_id().to_string();

        h.window.invoke_duplicate_collection(id.as_str().into());

        let app = h.app.borrow();
        assert_eq!(app.collections.len(), 2, "a second project exists");
        assert_ne!(
            app.collections[0].id, app.collections[1].id,
            "the copy has its own identity"
        );
    }

    /// Duplicating a request does not deadlock the state it reads.
    ///
    /// Both duplicate handlers used to take `borrow_mut()` in a `match`
    /// scrutinee and then `borrow()` inside the arm, which panics with
    /// "RefCell already mutably borrowed" the moment the user clicks 复制.
    fn duplicating_a_request_does_not_panic() {
        let h = harness();
        let id = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0])[0]
                .id
                .to_string()
        };
        let before = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };

        h.window.invoke_duplicate_request(id.as_str().into());

        let after = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0]).len()
        };
        assert_eq!(after, before + 1, "the copy exists");
    }

    /// A folder can be created, renamed and deleted through the wiring.
    fn folders_round_trip() {
        let h = harness();
        h.window.invoke_collection_selected(0);

        h.window.invoke_new_folder();
        let folder_id = {
            let app = h.app.borrow();
            let folders: Vec<String> = apiclient_core::model::all_requests(&app.collections[0])
                .iter()
                .map(|r| r.id.to_string())
                .collect();
            // The folder itself is in the tree, not in `all_requests`; read it
            // back from the painted rows instead.
            let rows = h.window.get_requests();
            (0..rows.row_count())
                .filter_map(|i| rows.row_data(i))
                .find(|row| row.is_folder)
                .map(|row| row.id.to_string())
                .unwrap_or_else(|| panic!("no folder row was painted (requests: {folders:?})"))
        };
        assert!(
            !folder_id.is_empty(),
            "a folder row exists with a stable id"
        );

        // Rename it.
        h.window.invoke_rename_folder(folder_id.as_str().into());
        assert!(
            h.window.get_rename_open(),
            "the rename bar opened for the folder"
        );
        h.window.set_rename_text("账户服务".into());
        h.window.invoke_rename_committed();
        assert!(!h.window.get_rename_open(), "committing closes the bar");
        let renamed = {
            let app = h.app.borrow();
            app.collections[0].items.iter().any(|item| {
                matches!(item, apiclient_core::model::CollectionItem::Folder(folder)
                    if folder.name == "账户服务")
            })
        };
        assert!(renamed, "the folder carries its new name");

        // Delete it in two clicks.
        h.window
            .invoke_confirm_delete_folder(folder_id.as_str().into());
        h.window
            .invoke_confirm_delete_folder(folder_id.as_str().into());
        let gone = {
            let app = h.app.borrow();
            !app.collections[0].items.iter().any(|item| {
                matches!(item, apiclient_core::model::CollectionItem::Folder(folder)
                    if folder.id.to_string() == folder_id)
            })
        };
        assert!(gone, "the folder is gone after the confirming click");
    }

    /// An empty rename is a cancel, not a blank name in the tree.
    fn an_empty_rename_is_a_cancel() {
        let h = harness();
        h.window.invoke_collection_selected(0);
        h.window.invoke_request_selected(0);
        let before = h.window.get_current_request_name().to_string();

        let id = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0])[0]
                .id
                .to_string()
        };
        h.window.invoke_rename_request(id.as_str().into());
        h.window.set_rename_text("   ".into());
        h.window.invoke_rename_committed();

        let after = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0])[0]
                .name
                .clone()
        };
        assert_eq!(
            after, before,
            "a whitespace-only name leaves the request as it was"
        );
    }

    /// The body mode switch reaches the view, and Form mode offers a table.
    fn the_body_mode_switch_reaches_the_view() {
        let h = harness();
        h.window.invoke_collection_selected(0);
        h.window.invoke_request_selected(0);

        // The switch edits the request's body, it does not move the tab strip:
        // the Body tab is where the user already is when they press these.
        h.window.invoke_body_mode_changed(2);
        assert_eq!(h.window.get_body_mode(), 2, "the editor switched to Form");
        assert!(h.window.get_has_draft());
        h.window.invoke_scene_action("save".into(), "".into());
        let stored = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0])[0]
                .body
                .as_ref()
                .map(|body| body.mode)
        };
        assert_eq!(
            stored,
            Some(apiclient_core::model::BodyMode::UrlEncoded),
            "and the change reached the stored request"
        );

        h.window.invoke_body_mode_changed(0);
        assert_eq!(h.window.get_body_mode(), 0, "and back to JSON");
        h.window.invoke_body_edited("{}".into());
        h.window.invoke_scene_action("save".into(), "".into());
        let stored = {
            let app = h.app.borrow();
            apiclient_core::model::all_requests(&app.collections[0])[0]
                .body
                .as_ref()
                .map(|body| body.mode)
        };
        assert_eq!(
            stored,
            Some(apiclient_core::model::BodyMode::Raw),
            "persisted again"
        );
    }

    fn importing_postman_json_creates_a_project() {
        let h = harness_with(|_| {});
        let before = h.app.borrow().collections.len();
        assert_eq!(before, 0);

        let postman = r#"{
            "info": { "name": "导入的项目", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" },
            "item": [ { "name": "第一个接口", "request": { "method": "GET", "url": "https://example.test/one" } } ]
        }"#;
        h.window.invoke_import_requested();
        assert!(!h.window.get_import_via_text());
        h.window.invoke_import_mode(true);
        h.window.invoke_import_text_submitted(postman.into());
        assert_eq!(h.app.borrow().collections.len(), before);
        assert_eq!(h.window.get_import_ready(), 1);
        h.window.invoke_import_confirmed();
        assert!(h.window.get_import_open());
        assert!(h.window.get_import_summary().contains("导入的项目"));
        assert_eq!(h.window.get_import_rows().row_count(), 0);
        h.window.invoke_import_closed();

        assert_eq!(
            h.app.borrow().collections.len(),
            before + 1,
            "the pasted collection became a project"
        );
        assert_eq!(h.window.get_selected_collection(), 0);
        assert_eq!(h.window.get_selected_request(), 0);
        assert_eq!(h.window.get_current_request_name(), "第一个接口");
        assert_eq!(h.window.get_url(), "https://example.test/one");
        assert_eq!(h.window.get_tabs().row_count(), 1);
        assert!(h.window.get_import_summary().is_empty());
    }

    fn import_preserves_the_previous_tab_and_never_reopens_a_closed_tab_on_failure() {
        let h = harness();
        let w = &h.window;
        w.set_request_tab(3);
        w.set_has_response(true);
        w.set_response_origin("本地回归".into());
        w.set_response_status(207);
        w.set_sidebar_search("排除新项目".into());
        w.invoke_import_requested();
        w.invoke_import_mode(true);
        w.invoke_import_text_submitted(r#"{
            "info":{"name":"导入","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
            "item":[{"name":"新增","request":{"url":"https://example.test/one"}}]
        }"#.into());
        w.invoke_import_confirmed();
        w.invoke_import_closed();
        assert_eq!(w.get_selected_collection(), 1);
        assert!(w.get_sidebar_search().is_empty());
        assert!(!w.get_has_response());
        w.set_url("https://example.test/two".into());
        w.invoke_url_edited(w.get_url());
        w.invoke_tab_selected(0);
        assert_eq!(w.get_request_tab(), 3);
        assert_eq!(w.get_response_status(), 207);
        assert_eq!(w.get_response_origin(), "本地回归");
        w.invoke_tab_selected(1);
        assert!(w.get_has_draft());
        assert_eq!(w.get_url(), "https://example.test/two");
        assert_eq!(
            h.app.borrow().saved_request(1, 0).unwrap().url,
            "https://example.test/one"
        );
        w.invoke_tab_closed(1);
        w.invoke_tab_closed(0);
        w.invoke_import_requested();
        w.invoke_import_mode(true);
        w.invoke_import_text_submitted("{broken".into());
        assert_eq!(w.get_selected_request(), -1);
        assert_eq!(w.get_tabs().row_count(), 0);
    }

    #[cfg(windows)]
    fn incomplete_import_is_held_until_explicit_review_and_never_auto_sends() {
        let h = harness_with(|_| {});
        let w = &h.window;
        w.invoke_import_requested();
        w.invoke_import_mode(true);
        w.invoke_import_text_submitted(r#"{
            "info":{"name":"迁移","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
            "auth":{"type":"oauth2","oauth2":[{"key":"accessToken","value":"sample-opaque-value"}]},
            "item":[
                {"name":"继承上级","request":{"url":"https://example.invalid/one"}},
                {"name":"正常接口","request":{"auth":{"type":"noauth"},"url":"https://example.invalid/two"}},
                {"name":"分组","event":[{"listen":"prerequest","script":{"exec":["pm.sendRequest('mock-hidden');"]}}],
                    "item":[{"name":"子接口","request":{"url":"https://example.invalid/three",
                        "body":{"mode":"graphql","graphql":{"query":"mock-sensitive-body"}}}}]}
            ]
        }"#.into());
        w.invoke_import_confirmed();
        w.invoke_import_closed();
        assert!(
            w.get_review_reason().contains("鉴权"),
            "{}",
            w.get_import_summary()
        );
        assert!(
            w.get_requests()
                .row_data(0)
                .unwrap()
                .name
                .contains("待核对")
        );
        let app = h.app.borrow();
        assert!(app.request(0, 1).unwrap().pending_import().is_none());
        assert!(app.import_source(0, 2).unwrap().contains("mock-hidden"));
        assert!(
            app.import_source(0, 2)
                .unwrap()
                .contains("mock-sensitive-body")
        );
        let saved = serde_json::to_string(&app.collections[0]).unwrap();
        assert!(!saved.contains("sample-opaque-value") && !saved.contains("mock-hidden"));
        assert!(!saved.contains("mock-sensitive-body"));
        drop(app);
        w.invoke_send_clicked();
        assert_eq!(w.get_dialog(), "import-review");
        assert!(!w.get_sending() && w.get_review_source().is_empty());
        w.invoke_review_source_requested();
        assert!(w.get_review_source().contains("sample-opaque-value"));
        w.set_dialog("".into());
        w.invoke_run_scenes();
        assert!(!w.get_run_in_progress());
        assert_eq!(w.get_dialog(), "import-review");
        w.invoke_confirm_import_review();
        assert!(!w.get_sending() && w.get_dialog().is_empty() && w.get_review_source().is_empty());
        let reopened = open_startup_workspace(&h.root).unwrap();
        assert!(reopened.request(0, 0).unwrap().pending_import().is_none());
        assert!(reopened.request(0, 2).unwrap().pending_import().is_some());
        assert!(
            reopened
                .import_source(0, 0)
                .unwrap()
                .contains("sample-opaque-value")
        );
    }

    /// Malformed import text is refused with a message, not silently accepted.
    fn a_broken_import_is_refused() {
        let h = harness();
        let before = h.app.borrow().collections.len();

        h.window.invoke_import_requested();
        h.window.invoke_import_mode(true);
        h.window.invoke_import_text_submitted("{ not json".into());

        assert_eq!(
            h.app.borrow().collections.len(),
            before,
            "nothing was imported"
        );
        assert_eq!(h.window.get_import_ready(), 0);
        let row = h.window.get_import_rows().row_data(0).unwrap();
        assert!(!row.valid && !row.warning.is_empty());
        h.window.invoke_import_confirmed();
        assert!(h.window.get_import_dialog_open());
        assert_eq!(h.app.borrow().collections.len(), before);
    }

    /// Sending with nothing selected is refused rather than firing a blank URL.
    fn a_send_with_no_request_does_nothing() {
        let h = harness();
        h.window.set_selected_request(-1);
        h.window.set_url("".into());

        h.window.invoke_send_clicked();

        assert!(
            !h.window.get_awaiting_response(),
            "no request means no request in flight"
        );
        assert!(!h.window.get_has_response(), "and no response to show");
    }

    fn the_initial_paint_is_coherent() {
        let h = harness();
        assert_eq!(h.window.get_request_tab(), 0, "params tab first");
        assert!(!h.window.get_has_response(), "no response before a send");
        assert!(
            h.app.borrow().active_environment().is_some(),
            "an environment is active"
        );
        assert!(
            h.window.get_env_menu_items().row_count() > 0,
            "the environment menu lists the environments"
        );
    }

    /// The template picker lists the built-ins for the half on screen and only
    /// the user's fragments written for that half, and a pick appends the
    /// template to the editor and persists the script on the request.
    fn picking_a_template_appends_and_persists_it() {
        let h = harness();
        // A custom fragment for each half, so the filter is observable.
        let pre = h
            .app
            .borrow()
            .add_script_snippet(
                "我的请求 ID".into(),
                "pre".into(),
                "pm.environment.set('rid', String(Date.now()));".into(),
            )
            .expect("pre fragment");
        let post = h
            .app
            .borrow()
            .add_script_snippet(
                "我的业务断言".into(),
                "post".into(),
                "pm.test('code is 0', function () { pm.expect(pm.response.json().code).to.eql(0); });".into(),
            )
            .expect("post fragment");

        // 发送前 half.
        h.window.set_request_tab(3);
        h.window.set_script_tab(0);
        h.window.invoke_collection_selected(0);
        h.window.invoke_request_selected(0);
        // Start from an empty pre-request script so the template lands verbatim.
        h.window.set_pre_request_script("".into());
        h.window.invoke_template_menu_opened();
        assert!(h.window.get_template_menu_open(), "the picker opened");
        let rows = h.window.get_template_rows();
        let keys: Vec<String> = (0..slint::Model::row_count(&rows))
            .filter_map(|i| rows.row_data(i))
            .map(|row| row.key.to_string())
            .collect();
        assert!(
            keys.contains(&"pre-set-variable".to_string()),
            "the built-in pre-request template is listed, got {keys:?}"
        );
        assert!(
            !keys.iter().any(|key| key.starts_with("post-")),
            "the post-response built-ins stay out of the 发送前 list: {keys:?}"
        );
        assert!(
            keys.contains(&format!("snippet:{}", pre.id)),
            "the user's pre fragment is listed"
        );
        assert!(
            !keys.contains(&format!("snippet:{}", post.id)),
            "a post fragment must not show up under 发送前"
        );

        h.window.invoke_template_chosen("pre-set-variable".into());
        assert!(
            !h.window.get_template_menu_open(),
            "a pick closes the picker"
        );
        assert_eq!(
            h.window.get_pre_request_script().as_str(),
            "pm.environment.set('变量名', '值');\n",
            "the empty editor receives exactly the template"
        );
        assert!(
            h.window
                .get_template_note()
                .as_str()
                .contains("设置环境变量"),
            "the acknowledgement names what was inserted: {:?}",
            h.window.get_template_note()
        );
        // Persisted on the request on disk, not just painted.
        let stored = h
            .app
            .borrow()
            .request(0, 0)
            .and_then(|r| r.pre_request_script.clone())
            .unwrap_or_default();
        assert!(
            stored.contains("pm.environment.set"),
            "the script reached the model: {stored:?}"
        );

        // A second pick appends after the first instead of overwriting it.
        h.window.invoke_template_menu_opened();
        h.window
            .invoke_template_chosen(format!("snippet:{}", pre.id).into());
        let both = h.window.get_pre_request_script().to_string();
        assert!(
            both.starts_with("pm.environment.set('变量名', '值');"),
            "first template kept: {both:?}"
        );
        assert!(
            both.contains("pm.environment.set('rid'"),
            "custom fragment appended: {both:?}"
        );

        // 收到响应后 half: built-in post templates + the user's post fragment.
        h.window.invoke_template_menu_closed();
        h.window.set_script_tab(1);
        let seeded_post = h.window.get_post_response_script().to_string();
        h.window.invoke_template_menu_opened();
        let rows = h.window.get_template_rows();
        let keys: Vec<String> = (0..slint::Model::row_count(&rows))
            .filter_map(|i| rows.row_data(i))
            .map(|row| row.key.to_string())
            .collect();
        assert!(keys.contains(&"post-status-2xx".to_string()));
        assert!(
            !keys.iter().any(|key| key.starts_with("pre-")),
            "pre built-ins hidden in 收到响应后"
        );
        assert!(keys.contains(&format!("snippet:{}", post.id)));
        assert!(
            !keys.contains(&format!("snippet:{}", pre.id)),
            "a pre fragment stays out of 收到响应后"
        );

        h.window.invoke_template_chosen("post-status-2xx".into());
        let after = h.window.get_post_response_script().to_string();
        assert!(
            after.starts_with(&seeded_post),
            "the seeded script is preserved, not replaced"
        );
        assert!(
            after.contains("pm.test('状态码为 2xx'"),
            "template appended: {after:?}"
        );

        // A key from the other half, or an unknown key, inserts nothing.
        h.window.invoke_template_menu_opened();
        h.window.invoke_template_chosen("pre-timestamp".into());
        assert_eq!(
            h.window.get_post_response_script().to_string(),
            after,
            "a pre-request template key must not insert into the post-response script"
        );
        assert!(h.window.get_template_note().as_str().contains("已不存在"));
        // A snippet key that was deleted (or belongs to the other half) is
        // also refused rather than silently ignored.
        h.window.invoke_template_menu_opened();
        h.window
            .invoke_template_chosen(format!("snippet:{}", pre.id).into());
        assert_eq!(h.window.get_post_response_script().to_string(), after);

        // The inserted post template really runs in the engine.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let engine = apiclient_core::script::ScriptEngine::new();
        let mut vars = apiclient_core::script::ScopeSnapshot::new();
        vars.environment
            .insert("host".into(), "api.example.com".into());
        let mut input = apiclient_core::script::ScriptInput::new(
            apiclient_core::model::ScriptPhase::PostResponse,
            vars,
        );
        input.request = serde_json::json!({
            "method": "GET",
            "url": "https://api.example.com/v1/users",
            "headers": []
        });
        input.response = Some(serde_json::json!({
            "status": 200, "statusText": "OK",
            "headers": [{"key": "Content-Type", "value": "application/json; charset=utf-8"}],
            "bodyText": "{\"code\": 0, \"message\": \"success\"}",
            "truncated": false, "elapsedMs": 128, "sizeBytes": 34
        }));
        // The seeded script itself is illustrative placeholder text (`() => {}`
        // is not ES5), so run the exact block that the pick appended.
        let appended: String = after[seeded_post.len()..].trim().to_string();
        assert!(
            appended.starts_with("pm.test('状态码为 2xx'"),
            "the appended block is the template: {appended:?}"
        );
        let output = runtime
            .block_on(engine.execute(
                &appended,
                input,
                apiclient_core::script::CancellationToken::new(),
            ))
            .expect("the appended template runs");
        assert!(!output.tests.is_empty(), "one assertion recorded");
        assert!(
            output.tests.iter().all(|t| t.passed),
            "it passes on a 200 response"
        );
    }

    fn network_controls_show_saved_state_and_report_write_errors() {
        let h = harness();
        let w = &h.window;
        w.invoke_settings_opened();
        w.invoke_follow_redirects_changed(false);
        assert!(!w.get_settings_follow_redirects());
        assert!(w.get_settings_verify_tls());
        w.invoke_verify_tls_changed(false);
        assert!(!w.get_settings_verify_tls());
        assert!(!h.app.borrow().settings().verify_tls);
        assert!(w.get_settings_note().contains("重启"));

        // Obstruct only this test workspace's atomic write, leaving the saved file readable.
        let draft = h.root.join("settings.json.draft");
        std::fs::create_dir(&draft).unwrap();
        w.invoke_verify_tls_changed(true);
        assert!(w.get_settings_network_error());
        assert!(!w.get_settings_verify_tls());
        assert!(!h.app.borrow().settings().verify_tls);
        std::fs::remove_dir(&draft).unwrap();
        w.invoke_verify_tls_changed(true);
        assert!(w.get_settings_verify_tls());
        assert!(!w.get_settings_network_error());
        w.invoke_settings_closed();
        w.invoke_settings_opened();
        assert!(!w.get_settings_follow_redirects());
        assert!(w.get_settings_verify_tls());
    }

    fn unsaved_snippets_survive_navigation_and_do_not_replace_saved_rows() {
        let h = harness();
        let w = &h.window;
        w.invoke_settings_opened();
        w.invoke_snippet_new_requested();
        w.set_snippet_name("第一段".into());
        w.set_snippet_body("console.log(1);".into());
        assert!(w.get_snippet_dirty());
        w.invoke_snippet_new_requested();
        assert!(w.get_snippet_note_error());
        assert_eq!(w.get_snippet_name(), "第一段");
        w.invoke_snippet_save_requested();
        assert!(!w.get_snippet_dirty());
        let first = w.get_snippet_editing_id();
        w.invoke_snippet_new_requested();
        w.set_snippet_name("第二段".into());
        w.set_snippet_body("console.log(2);".into());
        w.invoke_snippet_save_requested();
        let second = w.get_snippet_editing_id();
        w.set_snippet_phase(1);
        assert!(w.get_snippet_dirty(), "a phase-only change is unsaved");
        w.set_snippet_phase(0);
        assert!(
            !w.get_snippet_dirty(),
            "undoing the edit returns to the saved version"
        );
        w.set_snippet_body("console.log(3);".into());
        w.invoke_snippet_edit_requested(first.clone());
        assert!(w.get_snippet_note_error());
        assert_eq!(w.get_snippet_editing_id(), second);
        w.invoke_snippet_delete_requested(second.clone());
        assert!(w.get_snippet_pending_delete().is_empty());
        w.invoke_dismiss_top_layer();
        assert!(!w.get_settings_open());
        w.invoke_settings_opened();
        assert!(w.get_snippet_dirty());
        assert_eq!(w.get_snippet_editing_id(), second);
        assert_eq!(w.get_snippet_body(), "console.log(3);");
        assert_eq!(h.app.borrow().script_snippets()[1].body, "console.log(2);");
        w.invoke_snippet_cancel_requested();
        assert!(!w.get_snippet_dirty());
        w.invoke_snippet_edit_requested(first.clone());
        assert_eq!(w.get_snippet_editing_id(), first);
    }

    /// The settings panel's fragment manager: add, select, edit, save, delete
    /// with confirmation — and every step reaches settings.json.
    fn custom_snippets_are_managed_from_settings() {
        let h = harness();
        h.window.invoke_settings_opened();
        assert!(h.window.get_settings_open());
        assert_eq!(
            h.window.get_snippet_rows().row_count(),
            0,
            "no fragments at first"
        );
        assert!(h.window.get_snippet_note().is_empty());

        // 新建 clears the form and opens on the pre-request half.
        h.window.invoke_snippet_new_requested();
        assert_eq!(h.window.get_snippet_phase(), 0);
        assert!(h.window.get_snippet_name().is_empty());
        assert!(h.window.get_snippet_body().is_empty());

        // Saving an empty form is refused and says why.
        h.window.invoke_snippet_save_requested();
        assert!(
            h.window.get_snippet_note_error(),
            "the refusal is shown as an error"
        );
        assert!(h.window.get_snippet_note().as_str().contains("名称"));
        assert_eq!(
            h.window.get_snippet_rows().row_count(),
            0,
            "nothing was written"
        );

        // A name with no body is refused too.
        h.window.set_snippet_name("只有名字".into());
        h.window.invoke_snippet_save_requested();
        assert!(h.window.get_snippet_note_error());
        assert!(h.window.get_snippet_note().as_str().contains("内容"));
        assert_eq!(h.window.get_snippet_rows().row_count(), 0);

        // Fill the form as the text inputs do and save: a new fragment.
        h.window.set_snippet_name("带时间戳的请求 ID".into());
        h.window.set_snippet_phase(0);
        h.window
            .set_snippet_body("pm.environment.set('rid', String(Date.now()));".into());
        h.window.invoke_snippet_save_requested();
        assert!(
            !h.window.get_snippet_note_error(),
            "saved cleanly: {:?}",
            h.window.get_snippet_note()
        );
        assert_eq!(
            h.window.get_snippet_rows().row_count(),
            1,
            "the list gained a row"
        );
        let id = h.window.get_snippet_editing_id().to_string();
        assert!(!id.is_empty(), "the form now edits the saved fragment");
        let row = h.window.get_snippet_rows().row_data(0).expect("row");
        assert_eq!(row.name.as_str(), "带时间戳的请求 ID");
        assert_eq!(row.hint.as_str(), "发送前");
        let saved = h.app.borrow().settings();
        assert_eq!(saved.script_snippets.len(), 1, "persisted to settings");
        assert_eq!(saved.script_snippets[0].phase, "pre");
        assert_eq!(
            saved.script_snippets[0].body,
            "pm.environment.set('rid', String(Date.now()));"
        );

        // A second fragment for the other half.
        h.window.invoke_snippet_new_requested();
        assert!(
            h.window.get_snippet_editing_id().is_empty(),
            "新建 cleared the loaded id"
        );
        h.window.set_snippet_name("校验业务码".into());
        h.window.set_snippet_phase(1);
        h.window.set_snippet_body("pm.test('业务码为 0', function () {\n    pm.expect(pm.response.json().code).to.eql(0);\n});\n".into());
        h.window.invoke_snippet_save_requested();
        assert_eq!(h.window.get_snippet_rows().row_count(), 2);
        let second_id = h.window.get_snippet_editing_id().to_string();
        assert_ne!(second_id, id, "a new fragment got its own id");
        assert_eq!(h.app.borrow().settings().script_snippets[1].phase, "post");

        // Selecting the first row loads it into the form.
        h.window.invoke_snippet_edit_requested(id.as_str().into());
        assert_eq!(h.window.get_snippet_editing_id().as_str(), id);
        assert_eq!(h.window.get_snippet_name().as_str(), "带时间戳的请求 ID");
        assert_eq!(h.window.get_snippet_phase(), 0);
        assert!(h.window.get_snippet_body().as_str().contains("rid"));

        // Editing it changes the same entry rather than adding a copy.
        h.window.set_snippet_name("请求 ID（带时间戳）".into());
        h.window.set_snippet_phase(1);
        h.window.set_snippet_body("var id = String(Date.now());\npm.environment.set('rid', id);\npm.test('id exists', function () { pm.expect(id).to.be.a('string'); });".into());
        h.window.invoke_snippet_save_requested();
        assert_eq!(
            h.window.get_snippet_rows().row_count(),
            2,
            "an edit does not add a row"
        );
        let settings = h.app.borrow().settings();
        let edited = settings
            .script_snippets
            .iter()
            .find(|s| s.id == id)
            .expect("original id kept");
        assert_eq!(edited.name, "请求 ID（带时间戳）");
        assert_eq!(edited.phase, "post", "the phase moved with the edit");
        assert!(edited.body.contains("id exists"));
        assert!(h.window.get_snippet_note().as_str().contains("已保存"));

        // 取消 clears the form without touching saved rows.
        h.window
            .invoke_snippet_edit_requested(second_id.as_str().into());
        assert!(!h.window.get_snippet_name().is_empty());
        h.window.invoke_snippet_cancel_requested();
        assert!(h.window.get_snippet_editing_id().is_empty());
        assert!(h.window.get_snippet_name().is_empty());
        assert_eq!(
            h.window.get_snippet_rows().row_count(),
            2,
            "cancel does not delete"
        );

        // Delete needs two clicks on the same row; the first arms it.
        h.window
            .invoke_snippet_delete_requested(second_id.as_str().into());
        assert_eq!(
            h.app.borrow().settings().script_snippets.len(),
            2,
            "one click must not delete"
        );
        assert_eq!(h.window.get_snippet_pending_delete().as_str(), second_id);
        h.window.invoke_snippet_delete_requested(id.as_str().into());
        assert_eq!(
            h.app.borrow().settings().script_snippets.len(),
            2,
            "a different row disarms the first"
        );
        assert_eq!(h.window.get_snippet_pending_delete().as_str(), id);
        // A stale id is refused, not silently treated as success.
        h.window
            .invoke_snippet_delete_requested("00000000-0000-0000-0000-000000000000".into());
        assert!(
            h.window.get_snippet_note_error(),
            "a missing fragment reports an error"
        );
        assert_eq!(h.window.get_snippet_rows().row_count(), 2);

        h.window.invoke_snippet_edit_requested(id.as_str().into());
        h.window.invoke_snippet_delete_requested(id.as_str().into());
        h.window.invoke_snippet_delete_requested(id.as_str().into());
        assert!(
            !h.window.get_snippet_note_error(),
            "deleted cleanly: {:?}",
            h.window.get_snippet_note()
        );
        assert_eq!(h.window.get_snippet_rows().row_count(), 1);
        assert!(
            h.window.get_snippet_editing_id().is_empty(),
            "the form of a deleted fragment is cleared"
        );
        assert!(h.window.get_snippet_name().is_empty());
        assert_eq!(
            h.app.borrow().settings().script_snippets.len(),
            1,
            "survivor kept"
        );
        assert_eq!(h.app.borrow().settings().script_snippets[0].id, second_id);

        // The survivor is persisted across a fresh open of the very workspace.
        let reopened = AppState::open(&h.root).expect("reopen");
        assert_eq!(reopened.script_snippets().len(), 1);
        assert_eq!(reopened.script_snippets()[0].name, "校验业务码");
    }

    /// Escape closes the template picker through the wiring, like every other
    /// menu layer.
    fn escape_closes_the_template_picker() {
        let h = harness();
        h.window.set_request_tab(3);
        h.window.set_script_tab(0);
        h.window.invoke_template_menu_opened();
        assert!(h.window.get_template_menu_open());
        assert!(
            h.window.get_overlay_blocking(),
            "an open picker owns the pointer"
        );
        h.window.invoke_dismiss_top_layer();
        assert!(!h.window.get_template_menu_open(), "the picker closed");
    }

    fn project_actions_are_reachable_with_a_pointer() {
        use slint::platform::{PointerEventButton, WindowEvent};
        let h = harness();
        let w = &h.window;
        w.window().set_size(slint::LogicalSize::new(1320.0, 840.0));
        w.show().unwrap();
        let click = |x, y, button| {
            let position = slint::LogicalPosition::new(x, y);
            w.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            w.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            w.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        // Settings and creation share the left action row, above the search box.
        let settings = || {
            click(180.0, 77.0, PointerEventButton::Left);
            assert!(w.get_settings_open(), "settings in the left sidebar");
            assert_eq!(w.get_settings_page(), 0);
        };
        apiclient_ui::panels::history_panel::connect(
            w,
            &h.app,
            Rc::new(|window: &MainWindow, app: &AppState| {
                refresh_sidebar(window, app);
                refresh_request_editor(window, app);
            }),
        );
        settings();
        click(890.0, 460.0, PointerEventButton::Left);
        assert_eq!(w.get_theme_mode(), 3);
        assert_eq!(h.app.borrow().settings().theme.as_index(), 3);
        click(380.0, 460.0, PointerEventButton::Left);
        assert_eq!(w.get_theme_mode(), 1);
        click(440.0, 265.0, PointerEventButton::Left);
        assert_eq!(w.get_settings_page(), 1, "network settings");
        click(518.0, 265.0, PointerEventButton::Left);
        assert_eq!(w.get_settings_page(), 2, "script snippets");
        w.invoke_settings_closed();
        click(75.0, 77.0, PointerEventButton::Left);
        assert!(w.get_new_menu_open());
        click(90.0, 350.0, PointerEventButton::Left);
        assert!(!w.get_new_menu_open() && w.get_import_dialog_open());
        assert!(!w.get_import_via_text());
        w.invoke_import_mode(true);
        w.set_import_text("curl https://example.test/unsaved".into());
        w.invoke_import_text_submitted(w.get_import_text());
        assert_eq!(w.get_import_ready(), 1);
        w.invoke_import_remove(0);
        assert_eq!(w.get_import_ready(), 0);
        assert!(w.get_import_text().contains("unsaved"));
        w.invoke_dismiss_top_layer();
        assert!(!w.get_import_dialog_open() && w.get_import_text().is_empty());
        assert_eq!(w.get_import_rows().row_count(), 0);
        settings();
        click(440.0, 664.0, PointerEventButton::Left);
        assert!(!w.get_settings_open() && w.get_export_open());
        w.invoke_dismiss_top_layer();
        settings();
        click(540.0, 664.0, PointerEventButton::Left);
        assert!(!w.get_settings_open() && w.get_history_open());
        w.invoke_dismiss_top_layer();
        settings();
        click(685.0, 664.0, PointerEventButton::Left);
        assert_eq!(w.get_dialog(), "run-project", "a batch must be confirmed");
        assert!(!w.get_run_in_progress());
        w.set_dialog("".into());

        click(75.0, 77.0, PointerEventButton::Left);
        assert!(w.get_new_menu_open());
        click(83.0, 252.0, PointerEventButton::Left);
        assert_eq!(w.get_dialog(), "project");
        w.set_dialog_name("新建项目点击测试".into());
        click(947.0, 527.0, PointerEventButton::Left);
        assert_eq!(w.get_current_project_name(), "新建项目点击测试");
        let original = w.get_current_project_id();
        click(222.0, 188.0, PointerEventButton::Left);
        assert!(
            w.get_row_menu_open(),
            "visible dots on an unselected project"
        );
        assert_ne!(w.get_row_menu_id(), original);
        let target = w.get_row_menu_id();
        click(105.0, w.get_row_menu_y() + 57.0, PointerEventButton::Left);
        assert_eq!(w.get_dialog(), "folder");
        assert_eq!(w.get_creation_project(), target);
        assert_eq!(
            w.get_creation_location(),
            h.app.borrow().collections[0].name.as_str()
        );
        assert_eq!(w.get_current_project_id(), original);
        w.set_dialog_name("接口分组".into());
        click(947.0, 527.0, PointerEventButton::Left);
        assert_eq!(w.get_current_project_id(), target);
        click(84.0, 188.0, PointerEventButton::Right);
        assert!(w.get_row_menu_open(), "right click opens project actions");
        assert_eq!(w.get_row_menu_id(), target);
        click(105.0, w.get_row_menu_y() + 91.0, PointerEventButton::Left);
        assert!(w.get_rename_open());
        assert_eq!(w.get_rename_id(), target);
        w.set_rename_text("订单工作台".into());
        w.invoke_rename_committed();
        assert_eq!(w.get_current_project_name(), "订单工作台");

        // The first row after the active project is its child. The following
        // project moves back up when only the branch disclosure is clicked.
        click(84.0, 221.0, PointerEventButton::Right);
        assert_eq!(w.get_row_menu_project_id(), target);
        assert_ne!(w.get_row_menu_kind(), "c");
        w.invoke_dismiss_top_layer();
        let destination = w.get_selected_folder_id();
        click(20.0, 188.0, PointerEventButton::Left);
        assert!(w.get_project_collapsed());
        assert_eq!(w.get_selected_folder_id(), destination);
        click(84.0, 221.0, PointerEventButton::Right);
        assert_eq!(w.get_row_menu_id(), original);
        w.invoke_dismiss_top_layer();
        click(20.0, 188.0, PointerEventButton::Left);
        assert!(!w.get_project_collapsed());

        // The first click opens a confirmation. Cancelling disarms exactly this target.
        let before = h.app.borrow().collections.len();
        for confirm in [false, true] {
            click(222.0, 188.0, PointerEventButton::Left);
            click(105.0, w.get_row_menu_y() + 159.0, PointerEventButton::Left);
            assert_eq!(w.get_dialog(), "remove");
            assert!(w.get_dialog_text().contains("订单工作台"));
            assert_eq!(h.app.borrow().collections.len(), before);
            click(
                if confirm { 947.0 } else { 850.0 },
                527.0,
                PointerEventButton::Left,
            );
            assert!(w.get_dialog().is_empty());
            assert!(w.get_confirm_pending().is_empty());
        }
        assert_eq!(h.app.borrow().collections.len(), before - 1);
        assert!(
            h.app
                .borrow()
                .collection_index_by_id(target.as_str())
                .is_none()
        );
        assert!(
            h.app
                .borrow()
                .collection_index_by_id(original.as_str())
                .is_some()
        );
        w.hide().unwrap();
    }

    fn studio_defaults_and_named_tree_actions() {
        let h = harness();
        let w = &h.window;
        assert!(w.get_side_by_side());
        assert_eq!(w.get_theme_mode(), 1);
        w.invoke_settings_opened();
        w.invoke_layout_changed(true);
        w.invoke_theme_changed(4);
        assert!(!w.get_side_by_side());
        assert!(w.get_fields_view());
        assert!(h.app.borrow().settings().focus_layout);
        assert_eq!(h.app.borrow().settings().theme.as_index(), 4);
        w.invoke_settings_closed();
        w.invoke_layout_changed(false);
        w.invoke_create_named("project".into(), "物流平台".into());
        let c = w.get_selected_collection() as usize;
        assert_eq!(w.get_current_project_name(), "物流平台");
        w.invoke_create_named("folder".into(), "订单".into());
        let parent = w.get_selected_folder_id();
        let initial_project = w.get_current_project_id();
        w.set_dialog("folder".into());
        w.set_creation_project(initial_project);
        w.set_creation_parent(parent.clone());
        w.invoke_create_named("folder".into(), "退款".into());
        let child = w.get_selected_folder_id();
        assert_eq!(
            w.invoke_target_location(w.get_current_project_id(), child.clone()),
            "物流平台 / 订单 / 退款"
        );
        assert_ne!(parent, child);
        w.invoke_create_named("request".into(), "准备退款".into());
        assert_eq!(w.get_current_request_name(), "准备退款");
        w.invoke_rename_folder(child.clone());
        w.set_rename_text("退货退款".into());
        w.invoke_rename_committed();
        w.invoke_row_menu_opened("f".into(), -1, parent.clone(), w.get_current_project_id());
        let warning = w.get_delete_summary();
        assert!(
            warning.contains("准备退款") && warning.contains("1 个子文件夹"),
            "{warning}"
        );
        w.invoke_confirm_delete_folder(parent.clone());
        assert_eq!(
            apiclient_core::model::all_requests(&h.app.borrow().collections[c]).len(),
            1
        );
        w.invoke_dismiss_row_actions();
        w.invoke_confirm_delete_folder(parent.clone());
        assert_eq!(
            apiclient_core::model::all_requests(&h.app.borrow().collections[c]).len(),
            1
        );
        w.invoke_confirm_delete_folder(parent);
        assert!(apiclient_core::model::all_requests(&h.app.borrow().collections[c]).is_empty());
        assert!(w.get_selected_folder_id().is_empty());
    }

    fn studio_drafts_are_independent_of_layout_and_saved_requests() {
        let h = harness();
        let w = &h.window;
        w.invoke_create_named("request".into(), "创建订单".into());
        let (c, r) = studio::active(w);
        w.set_url("http://localhost/orders".into());
        w.invoke_url_edited(w.get_url());
        w.invoke_body_mode_changed(0);
        w.set_request_body(r#"{"quantity":1}"#.into());
        w.invoke_body_edited(w.get_request_body());
        assert!(w.get_has_draft());
        w.invoke_scene_action("save".into(), "".into());
        assert!(!w.get_has_draft(), "{}", w.get_dialog_text());
        assert_eq!(w.get_scene_name(), "基础请求");
        assert!(!w.get_has_test_scenes());
        w.invoke_field_value_edited(0, "12".into());
        w.invoke_scene_action("create".into(), "库存不足".into());
        assert!(w.get_has_test_scenes());
        assert!(w.get_scenario_active());
        assert_eq!(w.get_scene_name(), "库存不足");
        w.set_has_response(true);
        w.invoke_field_value_edited(0, "20".into());
        w.invoke_layout_changed(true);
        assert!(w.get_has_draft() && w.get_response_stale());
        let saved = h.app.borrow().saved_scenarios(c, r);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].name, "基础请求");
        assert!(body::text_of(&saved[1]).contains("12"));
        w.invoke_scene_selected(0);
        assert_eq!(w.get_scene_name(), "基础请求");
        assert!(w.get_has_test_scenes());
        assert!(!w.get_has_response());
        assert!(w.get_request_body().contains("12"));
        w.invoke_scene_selected(1);
        assert!(w.get_request_body().contains("20"));
        w.invoke_scene_reverted(0);
        assert!(w.get_request_body().contains("12"));
        w.invoke_field_restored(0);
        let value: serde_json::Value = serde_json::from_str(w.get_request_body().as_str()).unwrap();
        assert_eq!(value["quantity"], 1);
        w.invoke_scene_action("discard".into(), "".into());
        assert!(w.get_request_body().contains("12"));
        w.invoke_scene_action("delete".into(), "".into());
        assert!(
            !w.get_has_test_scenes(),
            "deleting the last scene restores the simple editor"
        );
        assert_eq!(w.get_scene_name(), "基础请求");
        assert!(w.get_has_draft(), "the base draft survives the test scene");
    }

    /// The single test entry point.
    ///
    /// Slint installs one process-global platform and pins it to the installing
    /// thread, so several `#[test]` functions abort with "initialized in another
    /// thread" before reaching their assertions. The checks are therefore plain
    /// functions, run in sequence here.
    #[test]
    fn the_application_is_wired() {
        an_empty_first_launch_can_create_a_request_and_reopen_without_examples();
        the_initial_tab_and_editor_agree_when_the_first_project_is_empty();
        a_populated_workspace_paints_its_existing_project();
        project_actions_are_reachable_with_a_pointer();
        studio_defaults_and_named_tree_actions();
        studio_drafts_are_independent_of_layout_and_saved_requests();
        selecting_a_project_selects_it();
        selecting_a_request_paints_the_editor();
        a_new_request_is_created_and_painted();
        delete_needs_two_clicks_on_the_same_object();
        a_stale_delete_target_deletes_nothing();
        opening_another_row_menu_forgets_the_pending_delete();
        closing_a_tab_removes_it();
        switching_environment_updates_the_toolbar();
        searching_filters_the_tree_without_moving_the_selection();
        the_theme_switch_is_applied_and_saved();
        dismissing_a_layer_closes_exactly_one();
        the_code_overlay_follows_the_editor();
        exporting_a_project_writes_a_file();
        duplicating_a_project_creates_an_independent_copy();
        the_initial_paint_is_coherent();
        duplicating_a_request_does_not_panic();
        folders_round_trip();
        an_empty_rename_is_a_cancel();
        the_body_mode_switch_reaches_the_view();
        importing_postman_json_creates_a_project();
        import_preserves_the_previous_tab_and_never_reopens_a_closed_tab_on_failure();
        #[cfg(windows)]
        incomplete_import_is_held_until_explicit_review_and_never_auto_sends();
        a_broken_import_is_refused();
        a_send_with_no_request_does_nothing();
        picking_a_template_appends_and_persists_it();
        escape_closes_the_template_picker();
        network_controls_show_saved_state_and_report_write_errors();
        unsaved_snippets_survive_navigation_and_do_not_replace_saved_rows();
        custom_snippets_are_managed_from_settings();
        the_environment_manager_opens_on_the_active_environment();
        environment_creation_and_two_step_deletion_work_from_the_manager();
        editing_a_secret_row_from_the_manager_is_stored_off_document();
        renaming_an_environment_updates_every_surface();
        escape_closes_the_environment_manager();
    }
}
