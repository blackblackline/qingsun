//! An offscreen screenshot tool for the Qingsun (青隼) window.
//!
//! # Why this exists
//!
//! The UI walkthrough so far has been driven by PowerShell scripts that show a
//! **real** window, steal focus with `SetForegroundWindow` + `AttachThreadInput`,
//! and grab the screen with `PrintWindow`. That works, but it takes the machine
//! away from the user for the duration of every shot: the window appears on
//! top, the cursor is hijacked, and the IME may swallow synthetic keystrokes.
//!
//! This tool does the same job without a window ever existing:
//!
//! * A custom `Platform` hands out a `MinimalSoftwareWindow`, a window adapter
//!   with **no OS window** — no HWND, no focus, no taskbar entry. It is a pure
//!   in-memory surface.
//! * The scene is rasterized by `SoftwareRenderer` into a `SharedPixelBuffer`,
//!   exactly the same renderer the shipped app uses (the software renderer is
//!   deliberate: it never maps the vendor GPU driver into the process).
//! * The buffer is written out as a PNG.
//!
//! So the process runs entirely in the background: the user's screen is never
//! touched, and the app under test is the *real* component, not a mock.
//!
//! # Usage
//!
//! ```text
//! cargo run -p apiclient-shot -- --out shot.png
//! cargo run -p apiclient-shot -- --out shot.png --tab 4
//! cargo run -p apiclient-shot -- --out shot.png --method POST --url https://api.example.com/v1
//! cargo run -p apiclient-shot -- --out-dir shots --tabs 0,3,5
//! apiclient-shot --out wide.png --demo --theme 1
//! apiclient-shot --out drawer.png --demo --width 720 --height 500 --overlay drawer
//! apiclient-shot --out failure.png --state assertion-failed
//! apiclient-shot --out order.png --state order --layout side --theme 1
//! apiclient-shot --out focus.png --state order --layout focus --fields-view --theme 0
//! apiclient-shot --out settings.png --state order --overlay settings
//! apiclient-shot --out folder.png --state order --overlay folder-menu
//! apiclient-shot --out import-preview.png --state order --overlay import-preview
//! ```
//! `--state order|success|waiting|204|network-error|assertion-failed|first-run` selects
//! a synthetic workspace and send outcome. `--demo` alone selects success;
//! `--demo --no-response` shows the same editor before sending. Omit all three
//! for an unselected workspace. Explicit request options override fixtures.
//! `order` opens the JSON body of a draft in the 库存不足 scenario. Use
//! `--fields-view` to inspect its values or `--response-tab 2` to see assertions.
//! `--overlay drawer|new|env-menu|settings|network|snippets|scenes|save|run-scenes|diff|history|import|export|code|env|run`
//! opens one navigation surface or panel (`env` opens the variable editor).
//! `--overlay import` opens the empty file picker area. `import-preview` shows
//! three selected files, `import-paste` a cURL command and `import-report` the result.
//! `settings` opens appearance. The old `theme` and `more` names are aliases for it.
//! Use `--overlay project-menu|folder-menu|create|delete` to inspect project
//! actions, folder actions, folder creation or the deletion confirmation.
//!
//! # What it does *not* do
//!
//! It does not drive the app through `main.rs`: the workspace is not opened and
//! no request is sent. It renders the component with whatever state the caller
//! sets. That is deliberate — the point is a pixel-accurate picture of the
//! view, and the view is what is under test.

use apiclient_ui::ui::{MainWindow, ParamRow};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::rc::Rc;

mod order;

thread_local! {
    /// The one offscreen surface. A custom platform hands this out for every
    /// window the component asks for.
    static SURFACE: Rc<MinimalSoftwareWindow> =
        MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
}

/// A platform whose only job is to hand out the in-memory surface.
///
/// This is the whole trick: because `create_window_adapter` never returns a
/// backend window, nothing is mapped to the screen and no focus is taken.
struct OffscreenPlatform;

impl Platform for OffscreenPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(SURFACE.with(|surface| surface.clone()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DemoState {
    Order,
    Success,
    Waiting,
    NoContent,
    NetworkError,
    AssertionFailed,
    FirstRun,
    Unsent, // Legacy --demo --no-response: populated editor, not the first-run seed.
}

impl std::str::FromStr for DemoState {
    type Err = String;
    fn from_str(name: &str) -> Result<Self, String> {
        match name {
            "order" => Ok(Self::Order),
            "success" => Ok(Self::Success),
            "waiting" => Ok(Self::Waiting),
            "204" => Ok(Self::NoContent),
            "network-error" => Ok(Self::NetworkError),
            "assertion-failed" => Ok(Self::AssertionFailed),
            "first-run" => Ok(Self::FirstRun),
            _ => Err(format!(
                "unknown --state `{name}`; use order, success, waiting, 204, network-error, assertion-failed or first-run"
            )),
        }
    }
}

#[derive(Clone, Copy)]
enum Overlay {
    Drawer,
    New,
    EnvMenu,
    Settings,
    SettingsNetwork,
    History,
    Import,
    ImportPreview,
    ImportPaste,
    Export,
    Code,
    Env,
    Run,
    Bulk,
    ImportReport,
    MethodMenu,
    TemplateMenu,
    SettingsSnippets,
    Scenes,
    Save,
    RunScenes,
    Diff,
    ProjectMenu,
    FolderMenu,
    Create,
    Delete,
}

impl std::str::FromStr for Overlay {
    type Err = String;
    fn from_str(name: &str) -> Result<Self, String> {
        match name {
            "drawer" => Ok(Self::Drawer),
            "new" | "new-menu" => Ok(Self::New),
            "env-menu" => Ok(Self::EnvMenu),
            "settings" | "more" | "theme" => Ok(Self::Settings),
            "network" => Ok(Self::SettingsNetwork),
            "snippets" | "settings-snippets" => Ok(Self::SettingsSnippets),
            "project-menu" => Ok(Self::ProjectMenu),
            "folder-menu" => Ok(Self::FolderMenu),
            "create" => Ok(Self::Create),
            "delete" => Ok(Self::Delete),
            "scenes" => Ok(Self::Scenes),
            "save" => Ok(Self::Save),
            "run-scenes" => Ok(Self::RunScenes),
            "diff" => Ok(Self::Diff),
            "history" => Ok(Self::History),
            "import" => Ok(Self::Import),
            "import-preview" => Ok(Self::ImportPreview),
            "import-paste" => Ok(Self::ImportPaste),
            "export" => Ok(Self::Export),
            "code" => Ok(Self::Code),
            "env" => Ok(Self::Env),
            "run" => Ok(Self::Run),
            "bulk" => Ok(Self::Bulk),
            "import-report" => Ok(Self::ImportReport),
            "method-menu" => Ok(Self::MethodMenu),
            "template-menu" => Ok(Self::TemplateMenu),
            _ => Err(format!(
                "unknown --overlay `{name}`; use drawer, new, project-menu, folder-menu, create, delete, env-menu, method-menu, template-menu, settings, network, snippets, scenes, save, run-scenes, diff, history, import, import-preview, import-paste, import-report, bulk, export, code, env or run"
            )),
        }
    }
}

/// The state a shot should show.
#[derive(Default)]
struct Scene {
    url: Option<String>,
    method: Option<String>,
    params: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<String>,
    body_mode: Option<i32>,
    theme_mode: Option<i32>,
    focus_layout: Option<bool>,
    fields_view: bool,
    /// `--demo`: populate a realistic workspace (projects, environments, tabs,
    /// a successful response) so shots show the app the way it is used.
    demo: bool,
    state: Option<DemoState>,
    overlay: Option<Overlay>,
    /// `--no-response`: keep the response pane empty even in demo mode.
    no_response: bool,
    /// `--response-tab N`: which response tab to show (0 body, 1 headers,
    /// 2 assertions, 3 console, 4 cookies).
    response_tab: Option<i32>,
    /// `--search VALUE`: pre-fill the sidebar search box, for the empty state.
    sidebar_search: Option<String>,
    /// `--script-tab 0|1`: which half of the 脚本 tab to show.
    script_tab: Option<i32>,
}

/// What to render, and where to put it.
struct Options {
    /// A single output file.
    out: Option<std::path::PathBuf>,
    /// A directory; each tab gets its own file inside it.
    out_dir: Option<std::path::PathBuf>,
    width: u32,
    height: u32,
    /// Which request-editor tabs to shoot. More than one needs `--out-dir`.
    tabs: Vec<i32>,
    scene: Scene,
}

fn parse_options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut out = None;
    let mut out_dir = None;
    let mut width = 1320u32;
    let mut height = 840u32;
    let mut tabs = Vec::new();
    let mut scene = Scene::default();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                out = Some(
                    args.next()
                        .ok_or_else(|| "--out needs a path".to_owned())?
                        .into(),
                );
            }
            "--out-dir" => {
                out_dir = Some(
                    args.next()
                        .ok_or_else(|| "--out-dir needs a path".to_owned())?
                        .into(),
                );
            }
            "--width" => {
                width = args
                    .next()
                    .ok_or_else(|| "--width needs a number".to_owned())?
                    .parse()
                    .map_err(|_| "--width needs a number".to_owned())?;
            }
            "--height" => {
                height = args
                    .next()
                    .ok_or_else(|| "--height needs a number".to_owned())?
                    .parse()
                    .map_err(|_| "--height needs a number".to_owned())?;
            }
            "--tabs" => {
                let list = args
                    .next()
                    .ok_or_else(|| "--tabs needs a list".to_owned())?;
                tabs = list
                    .split(',')
                    .map(|part| part.trim().parse::<i32>())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "--tabs needs a comma-separated list of numbers".to_owned())?;
            }
            "--tab" => {
                tabs = vec![
                    args.next()
                        .ok_or_else(|| "--tab needs an index".to_owned())?
                        .parse()
                        .map_err(|_| "--tab needs an index".to_owned())?,
                ];
            }
            "--search" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--search needs a value".to_owned())?;
                scene.sidebar_search = Some(value);
            }
            "--script-tab" => {
                let value: i32 = args
                    .next()
                    .ok_or_else(|| "--script-tab needs a number".to_owned())?
                    .parse()
                    .map_err(|_| "--script-tab needs a number".to_owned())?;
                scene.script_tab = Some(value);
            }
            "--response-tab" => {
                let value: i32 = args
                    .next()
                    .ok_or_else(|| "--response-tab needs a number".to_owned())?
                    .parse()
                    .map_err(|_| "--response-tab needs a number".to_owned())?;
                scene.response_tab = Some(value);
            }
            "--url" => {
                scene.url = Some(
                    args.next()
                        .ok_or_else(|| "--url needs a value".to_owned())?,
                )
            }
            "--method" => {
                scene.method = Some(
                    args.next()
                        .ok_or_else(|| "--method needs a value".to_owned())?,
                )
            }
            "--body" => {
                scene.body = Some(
                    args.next()
                        .ok_or_else(|| "--body needs a value".to_owned())?,
                )
            }
            "--body-mode" => {
                scene.body_mode = Some(
                    args.next()
                        .ok_or_else(|| "--body-mode needs an index".to_owned())?
                        .parse()
                        .map_err(|_| "--body-mode needs an index".to_owned())?,
                );
            }
            "--theme" => {
                scene.theme_mode = Some(match args.next().and_then(|s| s.parse().ok()) {
                    Some(mode @ 0..=5) => mode,
                    _ => return Err("--theme needs a number from 0 to 5".into()),
                });
            }
            "--layout" => {
                scene.focus_layout = Some(match args.next().as_deref() {
                    Some("side") => false,
                    Some("focus") => true,
                    _ => return Err("--layout needs side or focus".into()),
                });
            }
            "--fields-view" => scene.fields_view = true,
            "--demo" => {
                scene.demo = true;
            }
            "--state" => {
                scene.state = Some(args.next().ok_or("--state needs a name")?.parse()?);
            }
            "--no-response" => {
                scene.no_response = true;
            }
            "--overlay" => {
                scene.overlay = Some(args.next().ok_or("--overlay needs a name")?.parse()?);
            }
            "--param" => {
                let pair = args
                    .next()
                    .ok_or_else(|| "--param needs key=value".to_owned())?;
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| "--param needs key=value".to_owned())?;
                scene.params.push((key.to_owned(), value.to_owned()));
            }
            "--header" => {
                let pair = args
                    .next()
                    .ok_or_else(|| "--header needs key=value".to_owned())?;
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| "--header needs key=value".to_owned())?;
                scene.headers.push((key.to_owned(), value.to_owned()));
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }

    if scene.state.is_some() && scene.no_response {
        return Err("--state and --no-response are mutually exclusive".to_owned());
    }
    if out.is_none() && out_dir.is_none() {
        return Err("either --out or --out-dir is required".to_owned());
    }
    if out.is_some() && out_dir.is_some() {
        return Err("--out and --out-dir are mutually exclusive".to_owned());
    }
    if tabs.len() > 1 && out_dir.is_none() {
        return Err("several tabs need --out-dir".to_owned());
    }
    if tabs.is_empty() {
        tabs.push(
            if scene.state == Some(DemoState::Order) || scene.fields_view {
                2
            } else {
                0
            },
        );
    }

    Ok(Options {
        out,
        out_dir,
        width,
        height,
        tabs,
        scene,
    })
}

fn main() {
    if let Err(message) = run() {
        eprintln!("apiclient-shot: {message}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let options = parse_options(std::env::args().skip(1))?;

    // Install the platform *before* the component is built: the component asks
    // the platform for its window when it is created.
    slint::platform::set_platform(Box::new(OffscreenPlatform))
        .map_err(|_| "the platform was already installed".to_owned())?;

    let surface = SURFACE.with(|surface| surface.clone());
    surface.set_size(PhysicalSize::new(options.width, options.height));

    let window = MainWindow::new().map_err(|error| format!("the window must build: {error}"))?;
    window
        .window()
        .set_size(PhysicalSize::new(options.width, options.height));

    apply_scene(&window, &options.scene);
    if std::env::var_os("APICLIENT_SHOT_DEBUG").is_some() {
        eprintln!(
            "state: has_response={} awaiting={} tabs={} request_height={} request_pane_height={}",
            window.get_has_response(),
            window.get_awaiting_response(),
            slint::Model::row_count(&window.get_tabs()),
            window.get_request_height(),
            window.get_request_pane_height()
        );
    }

    if let Some(out_dir) = &options.out_dir {
        std::fs::create_dir_all(out_dir)
            .map_err(|error| format!("cannot create {}: {error}", out_dir.display()))?;
    }

    for tab in &options.tabs {
        window.set_request_tab(*tab);

        let pixels = render(&surface, options.width, options.height)?;

        let path = match (&options.out, &options.out_dir) {
            (Some(out), _) => out.clone(),
            (None, Some(dir)) => dir.join(format!("tab-{tab}.png")),
            // `parse_options` refuses to build options without one of the two.
            (None, None) => unreachable!("either --out or --out-dir is required"),
        };
        write_png(&path, &pixels)?;
        eprintln!(
            "apiclient-shot: wrote {} ({}x{}, tab {tab})",
            path.display(),
            pixels.width(),
            pixels.height()
        );
    }

    Ok(())
}

fn apply_user_request(window: &MainWindow, scene: &Scene) {
    use apiclient_ui::ui::{AssertionRowItem, CollectionRow, SidebarRow, TabInfo};

    let row = |name: &str,
               id: &str,
               method: &str,
               url: &str,
               depth: i32,
               folder: bool,
               req: i32,
               expanded: bool,
               children: bool| SidebarRow {
        name: name.into(),
        id: id.into(),
        method: method.into(),
        url: url.into(),
        depth,
        is_folder: folder,
        request_index: req,
        expanded,
        has_children: children,
    };

    window.set_collections(ModelRc::new(VecModel::from(vec![
        CollectionRow {
            name: "电商平台 API".into(),
            id: "c-1".into(),
            collection_index: 0,
        },
        CollectionRow {
            name: "用户中心".into(),
            id: "c-2".into(),
            collection_index: 1,
        },
        CollectionRow {
            name: "支付网关".into(),
            id: "c-3".into(),
            collection_index: 2,
        },
    ])));
    window.set_selected_request(0);
    window.set_current_request_name("获取用户列表".into());

    window.set_requests(ModelRc::new(VecModel::from(vec![
        row("用户服务", "f1", "", "", 0, true, -1, true, true),
        row(
            "获取用户列表",
            "r0",
            "GET",
            "https://api.example.com/v1/users",
            1,
            false,
            0,
            true,
            false,
        ),
        row(
            "创建用户",
            "r1",
            "POST",
            "https://api.example.com/v1/users",
            1,
            false,
            1,
            true,
            false,
        ),
        row(
            "获取用户详情",
            "r2",
            "GET",
            "https://api.example.com/v1/users/42",
            1,
            false,
            2,
            true,
            false,
        ),
        row(
            "更新用户",
            "r3",
            "PUT",
            "https://api.example.com/v1/users/42",
            1,
            false,
            3,
            true,
            false,
        ),
        row(
            "删除用户",
            "r4",
            "DELETE",
            "https://api.example.com/v1/users/42",
            1,
            false,
            4,
            true,
            false,
        ),
        row("订单服务", "f2", "", "", 0, true, -1, true, true),
        row(
            "创建订单",
            "r5",
            "POST",
            "https://api.example.com/v1/orders",
            1,
            false,
            5,
            true,
            false,
        ),
        row(
            "订单列表",
            "r6",
            "GET",
            "https://api.example.com/v1/orders",
            1,
            false,
            6,
            true,
            false,
        ),
    ])));

    // The editor is a request editor: a demo without a method and a URL shows
    // an empty bar, which is not what the app looks like in use. An explicit
    // `--url`/`--method` still wins, so a caller can pin the request line.
    if scene.method.is_none() {
        window.set_method("GET".into());
    }
    if scene.url.is_none() {
        window.set_url("https://api.example.com/v1/users?page=1&size=20".into());
    }

    window.set_tabs(ModelRc::new(VecModel::from(vec![
        TabInfo {
            title: "获取用户列表".into(),
            active: true,
            index: 0,
        },
        TabInfo {
            title: "创建用户".into(),
            active: false,
            index: 1,
        },
        TabInfo {
            title: "创建订单".into(),
            active: false,
            index: 2,
        },
    ])));

    window.set_assertion_rows(ModelRc::new(VecModel::from(vec![
        AssertionRowItem {
            id: "a1".into(),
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
            id: "a2".into(),
            target: "header".into(),
            path: "content-type".into(),
            operator: "contains".into(),
            expected: "application/json".into(),
            enabled: true,
            error: "".into(),
            target_index: 1,
            operator_index: 8,
        },
        AssertionRowItem {
            id: "a3".into(),
            target: "body".into(),
            path: "data.items.length".into(),
            operator: "gte".into(),
            expected: "1".into(),
            enabled: true,
            error: "".into(),
            target_index: 2,
            operator_index: 3,
        },
    ])));

    if scene.params.is_empty() {
        window.set_params(ModelRc::new(VecModel::from(vec![
            ParamRow {
                key: "page".into(),
                value: "1".into(),
                enabled: true,
            },
            ParamRow {
                key: "size".into(),
                value: "20".into(),
                enabled: true,
            },
            ParamRow {
                key: "status".into(),
                value: "active".into(),
                enabled: false,
            },
        ])));
    }
    if scene.headers.is_empty() {
        window.set_headers(ModelRc::new(VecModel::from(vec![
            ParamRow {
                key: "Accept".into(),
                value: "application/json".into(),
                enabled: true,
            },
            ParamRow {
                key: "Authorization".into(),
                value: "Bearer {{token}}".into(),
                enabled: true,
            },
            ParamRow {
                key: "X-Request-Id".into(),
                value: "{{$guid}}".into(),
                enabled: false,
            },
        ])));
    }
    window.set_form_rows(ModelRc::new(VecModel::from(vec![
        ParamRow {
            key: "username".into(),
            value: "zhangwei".into(),
            enabled: true,
        },
        ParamRow {
            key: "remember".into(),
            value: "true".into(),
            enabled: true,
        },
    ])));
    window.set_response_examples(ModelRc::new(VecModel::from(vec![
        apiclient_ui::ui::ResponseExampleItem {
            name: "成功响应".into(),
            status: 200,
            status_text: "OK".into(),
            body_text: "{\n  \"code\": 0,\n  \"message\": \"success\"\n}".into(),
            truncated: false,
        },
    ])));
}

/// Fills the window with a believable workspace for visual review.
fn apply_demo(window: &MainWindow, scene: &Scene) {
    use apiclient_ui::ui::{BodyLine, ConsoleItem, HeaderItem, ResultItem};
    use slint::SharedString;

    window.set_current_project_id("c-1".into());
    window.set_current_project_name("电商平台 API".into());
    window.set_env_names(ModelRc::new(VecModel::from(vec![
        SharedString::from("开发环境"),
        SharedString::from("预发布"),
        SharedString::from("生产环境"),
    ])));
    window.set_environment("开发环境".into());
    window.set_active_environment_index(0);

    let state = scene.state.unwrap_or(DemoState::Success);
    let state = if scene.no_response {
        DemoState::Unsent
    } else {
        state
    };
    if state != DemoState::Order {
        apply_user_request(window, scene);
    }
    match state {
        DemoState::Order => order::apply(window, scene),
        DemoState::Waiting => {
            // The scene is applied to a component that may already hold the
            // previous state's response, so every field is written, not just
            // the ones this state happens to care about.
            window.set_has_response(false);
            window.set_awaiting_response(true);
            window.set_response_status(0);
            window.set_response_status_text("".into());
            window.set_response_time(0);
            window.set_response_size(0);
            window.set_passed_count(0);
            window.set_failed_count(0);
            window.set_body_lines(ModelRc::new(VecModel::from(Vec::<BodyLine>::new())));
            window.set_response_headers(ModelRc::new(VecModel::from(Vec::<HeaderItem>::new())));
            window.set_results(ModelRc::new(VecModel::from(Vec::<ResultItem>::new())));
            window.set_run_in_progress(true);
            window.set_run_progress("正在发送 GET https://api.example.com/v1/users".into());
        }
        DemoState::NetworkError => {
            window.set_has_response(true);
            window.set_body_lines(ModelRc::new(VecModel::from(Vec::<BodyLine>::new())));
            window.set_response_headers(ModelRc::new(VecModel::from(Vec::<HeaderItem>::new())));
            window.set_results(ModelRc::new(VecModel::from(Vec::<ResultItem>::new())));
            window.set_awaiting_response(false);
            window.set_response_status(0);
            window.set_response_status_text("".into());
            window.set_response_time(0);
            window.set_response_size(0);
            window.set_passed_count(0);
            window.set_failed_count(0);
            window.set_console_items(ModelRc::new(VecModel::from(vec![
                ConsoleItem {
                    text: "请求失败：dns error: failed to lookup address information: 域名解析失败（https://api.example.invalid/v1/users）"
                        .into(),
                    level: 2,
                },
                ConsoleItem { text: "耗时 0 ms（未建立连接）".into(), level: 1 },
            ])));
        }
        DemoState::NoContent => {
            window.set_has_response(true);
            window.set_awaiting_response(false);
            window.set_response_status(204);
            window.set_response_status_text("No Content".into());
            window.set_response_time(46);
            window.set_response_size(0);
            window.set_passed_count(1);
            window.set_failed_count(0);
            window.set_response_headers(ModelRc::new(VecModel::from(vec![
                HeaderItem {
                    key: "cache-control".into(),
                    value: "no-store".into(),
                },
                HeaderItem {
                    key: "x-request-id".into(),
                    value: "5d0b8a44-1c2f-4d77-9a61-8f3e2b7c4d10".into(),
                },
                HeaderItem {
                    key: "date".into(),
                    value: "2026-12-22T07:12:44 GMT".into(),
                },
            ])));
            window.set_body_lines(ModelRc::new(VecModel::from(Vec::<BodyLine>::new())));
            window.set_results(ModelRc::new(VecModel::from(vec![ResultItem {
                name: "状态码为 204".into(),
                passed: true,
                detail: "状态码为 204".into(),
            }])));
            window.set_console_items(ModelRc::new(VecModel::from(vec![ConsoleItem {
                text: "脚本执行完成，耗时 1 ms".into(),
                level: 0,
            }])));
        }
        DemoState::AssertionFailed => {
            window.set_response_tab(2);
            window.set_has_response(true);
            window.set_awaiting_response(false);
            window.set_response_status(404);
            window.set_response_status_text("Not Found".into());
            window.set_response_time(96);
            window.set_response_size(74);
            window.set_passed_count(1);
            window.set_failed_count(2);
            window.set_response_headers(ModelRc::new(VecModel::from(vec![
                HeaderItem {
                    key: "content-type".into(),
                    value: "application/json; charset=utf-8".into(),
                },
                HeaderItem {
                    key: "content-length".into(),
                    value: "74".into(),
                },
                HeaderItem {
                    key: "x-request-id".into(),
                    value: "c1f9d2a8-4e03-4b1d-9f52-7a6e0c3b8d24".into(),
                },
            ])));
            window.set_body_lines(ModelRc::new(VecModel::from(vec![
                BodyLine {
                    text: "{".into(),
                    kind: 0,
                },
                BodyLine {
                    text: "  \"code\": 40401,".into(),
                    kind: 1,
                },
                BodyLine {
                    text: "  \"message\": \"user not found\"".into(),
                    kind: 2,
                },
                BodyLine {
                    text: "}".into(),
                    kind: 0,
                },
            ])));
            window.set_results(ModelRc::new(VecModel::from(vec![
                ResultItem {
                    name: "状态码为 2xx".into(),
                    passed: false,
                    detail: "实际为 404".into(),
                },
                ResultItem {
                    name: "响应时间低于 500ms".into(),
                    passed: true,
                    detail: "96 ms".into(),
                },
                ResultItem {
                    name: "body.code 为 0".into(),
                    passed: false,
                    detail: "实际为 40401".into(),
                },
            ])));
            window.set_console_items(ModelRc::new(VecModel::from(vec![
                ConsoleItem {
                    text: "post-response 脚本断言失败：状态码为 2xx".into(),
                    level: 2,
                },
                ConsoleItem {
                    text: "post-response 脚本断言失败：body.code 为 0".into(),
                    level: 2,
                },
            ])));
        }
        DemoState::FirstRun | DemoState::Unsent => {
            window.set_has_response(false);
            window.set_awaiting_response(false);
            window.set_run_in_progress(false);
            window.set_response_status(0);
            window.set_response_status_text("".into());
            window.set_response_time(0);
            window.set_response_size(0);
            window.set_passed_count(0);
            window.set_failed_count(0);
            window.set_body_lines(ModelRc::new(VecModel::from(Vec::<BodyLine>::new())));
            window.set_response_headers(ModelRc::new(VecModel::from(Vec::<HeaderItem>::new())));
            window.set_results(ModelRc::new(VecModel::from(Vec::<ResultItem>::new())));
            window.set_console_items(ModelRc::new(VecModel::from(Vec::<ConsoleItem>::new())));
            // Nothing has been sent yet: the first-run seed shows a ready
            // editor, and the response area stays a single hint line.
        }
        DemoState::Success => {}
    }
    if state == DemoState::Success {
        window.set_has_response(true);
        window.set_awaiting_response(false);
        window.set_response_status(200);
        window.set_response_status_text("OK".into());
        window.set_response_time(128);
        window.set_response_size(1842);
        window.set_passed_count(3);
        window.set_failed_count(0);
        window.set_response_headers(ModelRc::new(VecModel::from(vec![
            HeaderItem {
                key: "content-type".into(),
                value: "application/json; charset=utf-8".into(),
            },
            HeaderItem {
                key: "content-length".into(),
                value: "1842".into(),
            },
            HeaderItem {
                key: "server".into(),
                value: "nginx/1.25.3".into(),
            },
            HeaderItem {
                key: "x-request-id".into(),
                value: "a8f3c2e1-7b9d-4f6a-9c3e-2d1b5a8e4f7c".into(),
            },
            HeaderItem {
                key: "x-ratelimit-remaining".into(),
                value: "98".into(),
            },
            HeaderItem {
                key: "cache-control".into(),
                value: "no-store".into(),
            },
            HeaderItem {
                key: "date".into(),
                value: "2026-12-22T07:12:44 GMT".into(),
            },
        ])));
        window.set_body_lines(ModelRc::new(VecModel::from(vec![
            BodyLine {
                text: "{".into(),
                kind: 0,
            },
            BodyLine {
                text: "  \"code\": 0,".into(),
                kind: 1,
            },
            BodyLine {
                text: "  \"message\": \"success\",".into(),
                kind: 2,
            },
            BodyLine {
                text: "  \"data\": {".into(),
                kind: 0,
            },
            BodyLine {
                text: "    \"total\": 128,".into(),
                kind: 1,
            },
            BodyLine {
                text: "    \"page\": 1,".into(),
                kind: 1,
            },
            BodyLine {
                text: "    \"items\": [".into(),
                kind: 0,
            },
            BodyLine {
                text: "      {".into(),
                kind: 0,
            },
            BodyLine {
                text: "        \"id\": 42,".into(),
                kind: 1,
            },
            BodyLine {
                text: "        \"name\": \"张伟\",".into(),
                kind: 2,
            },
            BodyLine {
                text: "        \"email\": \"zhangwei@example.com\",".into(),
                kind: 2,
            },
            BodyLine {
                text: "        \"role\": \"admin\",".into(),
                kind: 2,
            },
            BodyLine {
                text: "        \"active\": true".into(),
                kind: 3,
            },
            BodyLine {
                text: "      },".into(),
                kind: 0,
            },
            BodyLine {
                text: "      {".into(),
                kind: 0,
            },
            BodyLine {
                text: "        \"id\": 43,".into(),
                kind: 1,
            },
            BodyLine {
                text: "        \"name\": \"李娜\",".into(),
                kind: 2,
            },
            BodyLine {
                text: "        \"email\": \"lina@example.com\",".into(),
                kind: 2,
            },
            BodyLine {
                text: "        \"role\": \"editor\",".into(),
                kind: 2,
            },
            BodyLine {
                text: "        \"active\": true".into(),
                kind: 3,
            },
            BodyLine {
                text: "      }".into(),
                kind: 0,
            },
            BodyLine {
                text: "    ]".into(),
                kind: 0,
            },
            BodyLine {
                text: "  }".into(),
                kind: 0,
            },
            BodyLine {
                text: "}".into(),
                kind: 0,
            },
        ])));
        window.set_results(ModelRc::new(VecModel::from(vec![
            ResultItem {
                name: "状态码为 2xx".into(),
                passed: true,
                detail: "状态码为 200".into(),
            },
            ResultItem {
                name: "响应时间低于 500ms".into(),
                passed: true,
                detail: "128 ms".into(),
            },
            ResultItem {
                name: "返回的是 JSON".into(),
                passed: true,
                detail: "content-type 包含 json".into(),
            },
        ])));
        window.set_console_items(ModelRc::new(VecModel::from(vec![ConsoleItem {
            text: "脚本执行完成，耗时 3 ms".into(),
            level: 0,
        }])));
    }
}

fn apply_overlay(window: &MainWindow, scene: &Scene) {
    use slint::SharedString;

    match scene.overlay {
        Some(Overlay::Settings) => {
            window.set_settings_open(true);
            window.set_settings_page(0);
        }
        Some(Overlay::SettingsNetwork) => {
            window.set_settings_open(true);
            window.set_settings_page(1);
        }
        Some(overlay @ (Overlay::ProjectMenu | Overlay::FolderMenu | Overlay::Delete)) => {
            let project = matches!(overlay, Overlay::ProjectMenu);
            window.set_row_menu_kind(if project { "c" } else { "f" }.into());
            window.set_row_menu_index(if project { 0 } else { -1 });
            window.set_row_menu_project_id(window.get_current_project_id());
            window.set_row_menu_id(if project {
                window.get_current_project_id()
            } else {
                "f1".into()
            });
            window.set_row_menu_x(40.0);
            // The sidebar action row precedes search and the tree. Open the
            // menu below the first project or its first folder, respectively.
            window.set_row_menu_y(if project { 205.0 } else { 237.0 });
            if matches!(overlay, Overlay::Delete) {
                let message = if scene.state == Some(DemoState::Order) {
                    "将删除文件夹「订单服务」及其中的 3 个接口（创建订单、查询订单等）。"
                } else {
                    "将删除文件夹「用户服务」及其中的 5 个接口（获取用户列表、创建用户等）。"
                };
                window.set_delete_summary(message.into());
                window.set_dialog_text(message.into());
                window.set_dialog("remove".into());
            } else {
                if !window.get_show_sidebar() {
                    window.set_drawer_open(true);
                }
                window.set_row_menu_open(true);
            }
        }
        Some(Overlay::Create) => {
            window.set_selected_folder_id("f1".into());
            let folder = if scene.state == Some(DemoState::Order) {
                "订单服务"
            } else {
                "用户服务"
            };
            window.set_creation_location(
                format!("{} / {folder}", window.get_current_project_name()).into(),
            );
            window.set_dialog_text("新建文件夹".into());
            window.set_dialog_name("售后订单".into());
            window.set_dialog("folder".into());
        }
        Some(Overlay::Scenes) => window.set_popup("scenes".into()),
        Some(Overlay::Save) => window.set_popup("save".into()),
        Some(Overlay::RunScenes) => {
            window.set_dialog_text(
                format!("运行「{}」的全部场景？", window.get_current_request_name()).into(),
            );
            window.set_dialog("run-scenes".into());
        }
        Some(Overlay::Diff) => {
            window.set_dialog_text("草稿修改".into());
            window.set_dialog("diff".into());
        }
        Some(Overlay::History) => {
            window.set_history_open(true);
        }
        Some(mode @ (Overlay::Import | Overlay::ImportPreview | Overlay::ImportPaste)) => {
            use apiclient_ui::ui::ImportRow;

            let rows = if matches!(mode, Overlay::ImportPreview) {
                vec![
                    ImportRow {
                        title: "项目  ·  订单服务".into(),
                        details: "3 个文件夹 · 12 个请求 · 2 个项目变量  ·  订单服务.postman_collection.json".into(),
                        warning: "1 个请求待核对，确认前无法发送。".into(),
                        valid: true,
                    },
                    ImportRow {
                        title: "环境  ·  开发环境".into(),
                        details: "5 个环境变量 · 其中 1 个密钥  ·  开发环境.postman_environment.json".into(),
                        warning: SharedString::default(),
                        valid: true,
                    },
                    ImportRow {
                        title: "订单响应示例.json".into(),
                        details: SharedString::default(),
                        warning: "无法识别导入内容，请检查集合、环境或 cURL 格式".into(),
                        valid: false,
                    },
                ]
            } else {
                Vec::new()
            };
            let paste = matches!(mode, Overlay::ImportPaste);
            window.set_import_via_text(paste);
            window.set_import_text(if paste {
                "curl 'https://api.example.com/v1/orders?page=1&size=20' \\\n  -H 'Accept: application/json'".into()
            } else {
                SharedString::default()
            });
            window.set_import_ready(rows.iter().filter(|row| row.valid).count() as i32);
            window.set_import_rows(ModelRc::new(VecModel::from(rows)));
            window.set_import_dialog_open(true);
        }
        Some(Overlay::Export) => {
            window.set_export_open(true);
            window.set_export_summary("已导出并复制到剪贴板：workspace/exports/电商平台 API-20261222-071244.postman_collection.json".into());
            window.set_export_note(
                "凭据（令牌 / 密码 / API Key 值）不会写入导出文件，请在 Postman 中重新填写。"
                    .into(),
            );
        }
        Some(Overlay::Code) => {
            window.set_snippet_open(true);
            let snippet = [
                "curl --location --request GET 'https://api.example.com/v1/users?page=1&size=20' \\",
                "  --header 'Accept: application/json' \\",
                "  --header 'Authorization: Bearer {{token}}'",
            ]
            .join("\n");
            window.set_code_text(snippet.into());
        }
        Some(Overlay::Env) => {
            window.set_env_names(ModelRc::new(VecModel::from(vec![
                SharedString::from("开发环境"),
                SharedString::from("预发布"),
                SharedString::from("生产环境"),
            ])));
            window.set_environment("开发环境".into());
            window.set_active_environment_index(0);
            window.set_env_editing_index(0);
            window.set_env_editing_name("开发环境".into());
            window.set_env_current_count(5);
            window.set_env_initial_count(3);
            window.set_env_secret_count(2);
            window.set_env_rows(ModelRc::new(VecModel::from(vec![
                ParamRow {
                    key: "base_url".into(),
                    value: "https://api.example.com/v1".into(),
                    enabled: true,
                },
                ParamRow {
                    key: "username".into(),
                    value: "zhangwei".into(),
                    enabled: true,
                },
                ParamRow {
                    key: "tenant".into(),
                    value: "ecommerce-prod".into(),
                    enabled: true,
                },
                ParamRow {
                    key: "timeout_ms".into(),
                    value: "5000".into(),
                    enabled: true,
                },
                ParamRow {
                    key: "legacy_token".into(),
                    value: "".into(),
                    enabled: false,
                },
            ])));
            window.set_env_note("".into());
            window.set_env_editor_open(true);
        }
        Some(Overlay::Run) => {
            window.set_run_panel_open(true);
            window.set_run_in_progress(false);
            window.set_run_progress("运行完成：8 通过 / 0 失败".into());
            window.set_run_rows(ModelRc::new(VecModel::from(vec![
                apiclient_ui::ui::RunRow {
                    name: "获取用户列表".into(),
                    passed: true,
                    detail: "200 OK · 128 ms".into(),
                },
                apiclient_ui::ui::RunRow {
                    name: "创建用户".into(),
                    passed: true,
                    detail: "201 Created · 96 ms".into(),
                },
                apiclient_ui::ui::RunRow {
                    name: "获取用户详情".into(),
                    passed: true,
                    detail: "200 OK · 41 ms".into(),
                },
                apiclient_ui::ui::RunRow {
                    name: "更新用户".into(),
                    passed: true,
                    detail: "200 OK · 88 ms".into(),
                },
                apiclient_ui::ui::RunRow {
                    name: "删除用户".into(),
                    passed: true,
                    detail: "204 No Content · 52 ms".into(),
                },
                apiclient_ui::ui::RunRow {
                    name: "创建订单".into(),
                    passed: true,
                    detail: "201 Created · 154 ms".into(),
                },
                apiclient_ui::ui::RunRow {
                    name: "订单列表".into(),
                    passed: true,
                    detail: "200 OK · 73 ms".into(),
                },
                apiclient_ui::ui::RunRow {
                    name: "取消订单".into(),
                    passed: true,
                    detail: "200 OK · 65 ms".into(),
                },
            ])));
            window.set_run_passed(8);
            window.set_run_failed(0);
        }
        Some(Overlay::Drawer) => {
            // The narrow window's navigation is the same tree, drawn over the
            // editor.
            window.set_drawer_open(true);
        }
        Some(Overlay::New) => {
            window.set_new_menu_open(true);
        }
        Some(Overlay::EnvMenu) => {
            window.set_env_menu_items(ModelRc::new(slint::VecModel::<SharedString>::from(vec![
                SharedString::from("编辑当前环境"),
                SharedString::from("开发环境"),
                SharedString::from("预发布"),
                SharedString::from("生产环境"),
            ])));
            window.set_env_menu_open(true);
        }
        Some(Overlay::Bulk) => {
            window.set_bulk_open(true);
            window.set_bulk_target(0);
            window.set_bulk_text(
                "page=1
size=20
status=active"
                    .into(),
            );
        }
        Some(Overlay::ImportReport) => {
            window.set_import_open(true);
            window.set_import_summary("导入完成：1 个项目，3 个接口，1 个环境".into());
            window.set_import_skipped(ModelRc::new(VecModel::from(vec![SharedString::from(
                "跳过：未识别的 schemaVersion 99",
            )])));
        }
        Some(Overlay::MethodMenu) => {
            window.set_method_menu_open(true);
        }
        Some(Overlay::TemplateMenu) => {
            // The picker is normally filled by the Rust callback; the shot
            // builds the bare component, so paint the rows the callback would
            // produce for the half on screen.
            let pre = scene.script_tab.unwrap_or(0) == 0;
            let built_ins: &[(&str, &str, &str)] = if pre {
                &[
                    (
                        "设置环境变量",
                        "把值写入当前环境，后续请求可用 {{name}} 引用",
                        "pre-set-variable",
                    ),
                    (
                        "读取变量到变量",
                        "从环境读取值并复制到本次请求的局部变量",
                        "pre-read-variable",
                    ),
                    (
                        "写入时间戳",
                        "把当前毫秒时间戳存到环境变量 {{timestamp}}",
                        "pre-timestamp",
                    ),
                    (
                        "打印请求信息",
                        "把方法和 URL 打到控制台，排查请求是否按预期构造",
                        "pre-log",
                    ),
                ]
            } else {
                &[
                    (
                        "状态码为 2xx",
                        "断言响应状态在 200–299 之间",
                        "post-status-2xx",
                    ),
                    (
                        "响应时间低于 2s",
                        "断言耗时小于 2000 毫秒",
                        "post-response-time",
                    ),
                    (
                        "响应是 JSON",
                        "断言 Content-Type 头包含 json",
                        "post-json-body",
                    ),
                ]
            };
            let mut rows: Vec<apiclient_ui::ui::ScriptTemplateRow> = built_ins
                .iter()
                .map(|&(name, hint, key)| apiclient_ui::ui::ScriptTemplateRow {
                    name: name.into(),
                    hint: hint.into(),
                    key: key.into(),
                    origin: 0,
                })
                .collect();
            // The user's own fragments for the same half trail the built-ins,
            // marked 自定义 so they are distinguishable at a glance.
            if pre {
                rows.push(apiclient_ui::ui::ScriptTemplateRow {
                    name: "带时间戳的请求 ID".into(),
                    hint: "pm.variables.set('requestId', Date.now() + '-' + …".into(),
                    key: "snippet-demo-1".into(),
                    origin: 1,
                });
            }
            window.set_request_tab(3);
            window.set_script_tab(if pre { 0 } else { 1 });
            window.set_template_rows(ModelRc::new(VecModel::from(rows)));
            window.set_template_menu_open(true);
        }
        Some(Overlay::SettingsSnippets) => {
            window.set_settings_open(true);
            window.set_settings_page(2);
            window.set_snippet_rows(ModelRc::new(VecModel::from(vec![
                apiclient_ui::ui::ScriptTemplateRow {
                    name: "带时间戳的请求 ID".into(),
                    hint: "发送前".into(),
                    key: "s1".into(),
                    origin: 1,
                },
                apiclient_ui::ui::ScriptTemplateRow {
                    name: "校验业务码".into(),
                    hint: "收到响应后".into(),
                    key: "s2".into(),
                    origin: 1,
                },
                apiclient_ui::ui::ScriptTemplateRow {
                    name: "提取分页游标".into(),
                    hint: "收到响应后".into(),
                    key: "s3".into(),
                    origin: 1,
                },
                apiclient_ui::ui::ScriptTemplateRow {
                    name: "打印慢请求".into(),
                    hint: "发送前".into(),
                    key: "s4".into(),
                    origin: 1,
                },
            ])));
            window.set_snippet_editing_id("s2".into());
            window.set_snippet_name("校验业务码".into());
            window.set_snippet_phase(1);
            window.set_snippet_body(
                "pm.test('业务码为 0', function () {\n    var data = pm.response.json();\n    pm.expect(data.code).to.eql(0);\n});\n"
                    .into(),
            );
            window.set_snippet_note("已保存".into());
        }
        None => {}
    }
}

/// Puts the scene into the component.
fn apply_scene(window: &MainWindow, scene: &Scene) {
    if let Some(url) = &scene.url {
        window.set_url(url.into());
    }
    if let Some(method) = &scene.method {
        window.set_method(method.into());
    }
    if let Some(body) = &scene.body {
        window.set_request_body(body.into());
    }
    if let Some(mode) = scene.body_mode {
        window.set_body_mode(mode);
    }
    if let Some(theme) = scene.theme_mode {
        window.set_theme_mode(theme);
    }
    if let Some(focus) = scene.focus_layout {
        window.set_focus_layout(focus);
    }
    window.set_fields_view(scene.fields_view || scene.focus_layout == Some(true));
    if !scene.params.is_empty() {
        let rows: Vec<ParamRow> = scene
            .params
            .iter()
            .map(|(key, value)| ParamRow {
                key: key.as_str().into(),
                value: value.as_str().into(),
                enabled: true,
            })
            .collect();
        window.set_params(ModelRc::new(VecModel::from(rows)));
    }
    if !scene.headers.is_empty() {
        let rows: Vec<ParamRow> = scene
            .headers
            .iter()
            .map(|(key, value)| ParamRow {
                key: key.as_str().into(),
                value: value.as_str().into(),
                enabled: true,
            })
            .collect();
        window.set_headers(ModelRc::new(VecModel::from(rows)));
    }
    if scene.demo || scene.state.is_some() {
        apply_demo(window, scene);
    }
    apply_overlay(window, scene);
    if let Some(tab) = scene.response_tab {
        window.set_response_tab(tab);
    }
    if let Some(tab) = scene.script_tab {
        window.set_script_tab(tab);
    }
    if let Some(query) = &scene.sidebar_search {
        window.set_sidebar_search(query.as_str().into());
        // The shot tool builds the bare component: no wiring, so the search
        // handler that would filter the models does not exist. A fixture paints
        // the state, so paint the filtered-away state directly.
        window.set_collections(ModelRc::new(
            VecModel::<apiclient_ui::ui::CollectionRow>::from(Vec::new()),
        ));
        window.set_requests(ModelRc::new(
            VecModel::<apiclient_ui::ui::SidebarRow>::from(Vec::new()),
        ));
    }
}

/// Rasterizes the surface and reads the pixels back.
///
/// Two rounds: the first pass computes the layout and marks a dirty region,
/// the second paints it. A single pass can leave the first frame empty.
///
/// The buffer type is `PremultipliedRgbaColor` because that is what implements
/// `TargetPixel`, the trait `SoftwareRenderer::render` asks for. The real
/// image comes from `take_snapshot`, which returns straight (un-premultiplied)
/// RGBA, which is what PNG wants.
fn render(
    surface: &Rc<MinimalSoftwareWindow>,
    width: u32,
    height: u32,
) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    // Flush any property changes queued by the component before asking for a
    // frame. In a real event loop this happens at the next iteration; offscreen
    // tests drive it explicitly so a theme switch repaints on the very next
    // render instead of showing the previous palette.
    slint::platform::update_timers_and_animations();
    for _ in 0..3 {
        surface.window().request_redraw();
        surface.draw_if_needed(|renderer| {
            let mut buffer = SharedPixelBuffer::<
                slint::platform::software_renderer::PremultipliedRgbaColor,
            >::new(width, height);
            renderer.render(buffer.make_mut_slice(), width as usize);
        });
        // Animations and queued property updates may mark another region dirty;
        // a second draw_if_needed inside the loop repaints only that region.
        slint::platform::update_timers_and_animations();
    }

    surface
        .window()
        .take_snapshot()
        .map_err(|error| format!("the snapshot failed: {error}"))
}

/// Writes the pixel buffer as a PNG.
fn write_png(path: &std::path::Path, pixels: &SharedPixelBuffer<Rgba8Pixel>) -> Result<(), String> {
    let width = pixels.width();
    let height = pixels.height();

    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for row in pixels.as_slice().chunks(pixels.width() as usize) {
        for pixel in row {
            // `Rgba8Pixel` is straight (non-premultiplied) RGBA, which is what
            // PNG wants.
            bytes.push(pixel.r);
            bytes.push(pixel.g);
            bytes.push(pixel.b);
            bytes.push(pixel.a);
        }
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }

    let file = std::fs::File::create(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|error| format!("cannot write the PNG header: {error}"))?;
    writer
        .write_image_data(&bytes)
        .map_err(|error| format!("cannot write the PNG data: {error}"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    //! Pixel-level UI tests that run offscreen, so they exercise the *rendered*
    //! pixels rather than property values.
    //!
    //! `window_behaviour.rs` already proves the properties reach the view, but
    //! a palette that does not follow `Theme.mode` would still pass every one of
    //! those assertions. Reading the pixels back is what catches a theme that
    //! repaints only part of the window, and it does so without a real window.

    use super::*;

    /// The offscreen platform is process-global, so every check shares one
    /// window. `window_behaviour.rs` documents why a second event loop cannot
    /// be built, and the same constraint applies here: all checks run in
    /// sequence inside the single `#[test]`.
    fn window(width: u32, height: u32) -> Rc<MinimalSoftwareWindow> {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = slint::platform::set_platform(Box::new(OffscreenPlatform));
        });
        let surface = SURFACE.with(|surface| surface.clone());
        surface.set_size(PhysicalSize::new(width, height));
        surface
    }

    /// Builds the real component on the offscreen surface.
    fn build(width: u32, height: u32) -> (Rc<MinimalSoftwareWindow>, MainWindow) {
        let surface = window(width, height);
        let component = MainWindow::new().expect("the window builds offscreen");
        component
            .window()
            .set_size(PhysicalSize::new(width, height));
        (surface, component)
    }

    /// The colour of one pixel.
    fn pixel(pixels: &SharedPixelBuffer<Rgba8Pixel>, x: u32, y: u32) -> (u8, u8, u8) {
        let row = (y * pixels.width()) as usize;
        let pixel = &pixels.as_slice()[row + x as usize];
        (pixel.r, pixel.g, pixel.b)
    }

    /// How many pixels in the buffer are not the same colour as the first one.
    fn distinct_pixels(pixels: &SharedPixelBuffer<Rgba8Pixel>) -> usize {
        let first = pixel(pixels, 0, 0);
        pixels
            .as_slice()
            .iter()
            .filter(|p| (p.r, p.g, p.b) != first)
            .count()
    }

    /// The default view renders real content, not a blank surface.
    fn the_window_renders_pixels() {
        let (surface, component) = build(1320, 840);
        assert_eq!(
            component.get_theme_mode(),
            1,
            "素白薄荷 must be the default"
        );
        assert!(!component.get_focus_layout());
        assert!(component.get_side_by_side());
        let pixels = render(&surface, 1320, 840).expect("the snapshot succeeds");
        assert_eq!((pixels.width(), pixels.height()), (1320, 840));
        assert!(
            distinct_pixels(&pixels) > 1000,
            "the UI must draw something, got {} distinct pixels",
            distinct_pixels(&pixels)
        );
    }

    /// A blank patch in the toolbar can move as controls are rearranged.
    /// Sample a wide strip so individual text pixels cannot flip the result.
    fn the_light_theme_repaints_the_toolbar() {
        let (surface, component) = build(1320, 840);
        for (theme, light) in [(0, false), (1, true)] {
            component.set_theme_mode(theme);
            let shot = render(&surface, 1320, 840).expect("toolbar snapshot");
            let bright = (100..1220)
                .flat_map(|x| (5..40).map(move |y| (x, y)))
                .filter(|&(x, y)| {
                    let (r, g, b) = pixel(&shot, x, y);
                    r as u16 + g as u16 + b as u16 > 600
                })
                .count();
            assert_eq!(bright > 1120 * 35 / 2, light, "toolbar in theme {theme}");
        }
    }

    /// Only the falcon itself is coloured. A solid accent tile would fill
    /// most of its bounding box, whereas a missing glyph would leave no ink.
    fn the_brand_mark_follows_the_theme() {
        let (surface, component) = build(1320, 840);
        for (theme, (red, green, blue)) in [
            (0, (0x73, 0xbd, 0xa8)),
            (1, (0x5c, 0xb6, 0x9e)),
            (2, (0x2f, 0x9d, 0xa5)),
            (3, (0x6a, 0x92, 0xcb)),
            (4, (0xdc, 0x92, 0x39)),
            (5, (0xbe, 0x70, 0x57)),
        ] {
            component.set_theme_mode(theme);
            let shot = render(&surface, 1320, 840).expect("brand snapshot");
            let ink = (6..48)
                .flat_map(|x| (2..44).map(move |y| (x, y)))
                .filter(|&(x, y)| {
                    let (r, g, b) = pixel(&shot, x, y);
                    r.abs_diff(red) <= 3 && g.abs_diff(green) <= 3 && b.abs_diff(blue) <= 3
                })
                .count();
            assert!(
                (15..350).contains(&ink),
                "theme {theme} has {ink} brand pixels"
            );
        }
    }

    /// Count changed pixels in one region without pinning the test to a font,
    /// one badge colour or the old toolbar coordinates.
    fn changed_in(
        before: &SharedPixelBuffer<Rgba8Pixel>,
        after: &SharedPixelBuffer<Rgba8Pixel>,
        xs: std::ops::Range<u32>,
        ys: std::ops::Range<u32>,
    ) -> usize {
        ys.map(|y| {
            xs.clone()
                .filter(|&x| pixel(before, x, y) != pixel(after, x, y))
                .count()
        })
        .sum()
    }

    /// Only a visible navigation tree should paint the request labels.
    fn the_sidebar_follows_the_breakpoint() {
        for (w, h, drawer, visible) in [
            (720, 500, false, false),
            (720, 500, true, true),
            (900, 768, false, false),
            (1024, 768, true, true),
            (1053, 768, false, false),
            (1054, 768, false, true),
            (1320, 840, false, true),
        ] {
            let (surface, component) = build(w, h);
            apply_scene(
                &component,
                &scene(&["--state", "order", "--layout", "side"]),
            );
            component.set_drawer_open(drawer);
            let shot = |name: &str| {
                component.set_requests(ModelRc::new(VecModel::from(vec![
                    apiclient_ui::ui::SidebarRow {
                        name: name.into(),
                        id: "r-probe".into(),
                        method: "GET".into(),
                        request_index: 0,
                        ..Default::default()
                    },
                ])));
                render(&surface, w, h).expect("navigation snapshot")
            };
            let changes = changed_in(&shot("AAAAAA"), &shot("WWWWWW"), 10..230, 46..h);
            assert_eq!(
                changes > 20,
                visible,
                "request text at {w}px, drawer={drawer}, changed pixels={changes}"
            );
        }
    }

    /// A shot with request content renders the method badge and the URL.
    fn the_request_content_is_painted() {
        let (surface, component) = build(1320, 840);
        apply_scene(&component, &scene(&["--demo"]));
        let get = render(&surface, 1320, 840).expect("GET snapshot");
        component.set_method("POST".into());
        let post = render(&surface, 1320, 840).expect("POST snapshot");
        component.set_url("https://api.example.test/v1/users".into());
        let with_url = render(&surface, 1320, 840).expect("URL snapshot");
        assert!(
            changed_in(&get, &post, 230..1320, 40..180) > 20,
            "method is visible"
        );
        assert!(
            changed_in(&post, &with_url, 230..1320, 40..180) > 40,
            "URL is visible"
        );
    }

    fn scene(args: &[&str]) -> Scene {
        let args = ["--out", "unused.png"]
            .into_iter()
            .chain(args.iter().copied());
        parse_options(args.map(str::to_owned))
            .expect("valid scene")
            .scene
    }

    #[test]
    fn contradictory_or_misspelled_scenes_are_not_silently_rendered_as_success() {
        for args in [
            vec!["--state", "404"],
            vec!["--overlay", "mroe"],
            vec!["--layout", "sied"],
            vec!["--theme", "6"],
            vec!["--no-response", "--state", "success"],
        ] {
            let cli = ["--out", "unused.png"]
                .into_iter()
                .chain(args.iter().copied());
            assert!(parse_options(cli.map(str::to_owned)).is_err(), "{args:?}");
        }
    }

    fn the_fixtures_distinguish_completed_runs_from_http_responses() {
        use slint::Model;
        let (_surface, component) = build(1320, 840);
        // Plain component: the view supplies its "未选择接口" fallback rather
        // than receiving a synthetic name or reporting a previous result.
        apply_scene(&component, &scene(&[]));
        assert_eq!(component.get_selected_request(), -1);
        assert!(component.get_current_request_name().is_empty());
        assert!(component.get_current_project_name().is_empty());
        assert!(component.get_url().is_empty());
        assert!(!component.get_has_response());
        // `waiting` is a send in flight, not a completed response: nothing has
        // arrived, so `has-response` is false even though the run started.
        // `first-run` seeds a ready editor with no send at all.
        for (state, waiting, completed, status, failed) in [
            ("success", false, true, 200, 0),
            ("waiting", true, false, 0, 0),
            ("204", false, true, 204, 0),
            ("assertion-failed", false, true, 404, 2),
            ("network-error", false, true, 0, 0),
            ("first-run", false, false, 0, 0),
        ] {
            apply_scene(&component, &scene(&["--demo", "--state", state]));
            assert_eq!(component.get_awaiting_response(), waiting, "{state}");
            // `sending` drives the send button; `awaiting-response` is the
            // response pane's own flag. The fixture drives the pane, and the
            // toolbar shows the run strip while a send is in flight.
            if waiting {
                assert!(component.get_run_in_progress(), "{state}");
            }
            assert_eq!(component.get_has_response(), completed, "{state}");
            assert_eq!(component.get_response_status(), status, "{state}");
            assert_eq!(component.get_failed_count(), failed, "{state}");
            if status == 0 || status == 204 {
                assert_eq!(component.get_body_lines().row_count(), 0, "{state}");
                assert_eq!(component.get_response_size(), 0, "{state}");
            }
            if status == 404 {
                // An error body is still a body: the user needs to read the
                // server's reason, so the fixture must not blank it.
                assert!(component.get_body_lines().row_count() > 0, "{state}");
                assert!(component.get_response_size() > 0, "{state}");
            }
            if status == 0 {
                assert_eq!(component.get_response_headers().row_count(), 0, "{state}");
                assert_eq!(component.get_results().row_count(), 0, "{state}");
                assert_eq!(component.get_response_time(), 0, "{state}");
            }
            match state {
                "success" => {
                    assert_eq!(
                        component.get_current_project_name().as_str(),
                        "电商平台 API"
                    );
                    assert_eq!(
                        component.get_current_request_name().as_str(),
                        "获取用户列表"
                    );
                    // The demo carries the query string the params table would
                    // produce, so the shot shows a realistic request line.
                    assert_eq!(
                        component.get_url().as_str(),
                        "https://api.example.com/v1/users?page=1&size=20"
                    );
                    assert_eq!(component.get_env_names().row_count(), 3);
                    assert_eq!(component.get_response_time(), 128);
                }
                "network-error" => {
                    // A transport failure has no status text: the bar says
                    // "请求失败" from `response-status == 0`, and the reason
                    // lives in the console the user can read.
                    assert!(component.get_response_status_text().is_empty());
                    assert!(
                        component
                            .get_console_items()
                            .iter()
                            .any(|row| row.level == 2 && !row.text.is_empty())
                    );
                }
                "assertion-failed" => {
                    assert_eq!(component.get_response_tab(), 2);
                    assert!(
                        component
                            .get_results()
                            .iter()
                            .any(|row| !row.passed && !row.detail.is_empty())
                    );
                }
                "first-run" => {
                    // The demo workspace is populated in every state, so the
                    // first-run shot shows the seed the app itself creates on
                    // launch rather than an empty shell.
                    assert!(!component.get_current_project_name().is_empty());
                    assert_eq!(component.get_env_names().row_count(), 3);
                    assert_eq!(component.get_console_items().row_count(), 0);
                }
                _ => {}
            }
        }
        apply_scene(
            &component,
            &scene(&[
                "--url",
                "https://override.test/path",
                "--demo",
                "--no-response",
            ]),
        );
        assert_eq!(component.get_url().as_str(), "https://override.test/path");
        assert!(!component.get_has_response());
    }

    /// Change only one value. This catches an empty-state layer covering the
    /// response even when all the model properties are correct.
    fn the_order_response_is_actually_painted() {
        use slint::Model;
        for (theme, layout, x, y) in [("1", "side", 730, 100), ("0", "focus", 48, 400)] {
            let (surface, component) = build(1320, 840);
            let args = [
                "--out",
                "unused.png",
                "--state",
                "order",
                "--theme",
                theme,
                "--layout",
                layout,
            ];
            let opts = parse_options(args.into_iter().map(str::to_owned)).expect("order scene");
            assert_eq!(opts.tabs, [2]);
            apply_scene(&component, &opts.scene);
            component.set_request_tab(opts.tabs[0]);
            assert_eq!(component.get_focus_layout(), layout == "focus");
            assert_eq!(component.get_scene_name().as_str(), "库存不足");
            assert_eq!(component.get_draft_changes().row_count(), 2);
            assert_eq!(component.get_scenario_fields().row_count(), 6);
            assert_eq!(component.get_passed_count(), 2);
            let before = render(&surface, 1320, 840).expect("order snapshot");
            let mut lines: Vec<_> = component.get_body_lines().iter().collect();
            let message = lines
                .iter_mut()
                .find(|line| line.text.contains("商品库存不足"))
                .expect("message line");
            message.text = message.text.replace("商品库存不足", "            ").into();
            component.set_body_lines(ModelRc::new(VecModel::from(lines)));
            let after = render(&surface, 1320, 840).expect("masked value snapshot");
            assert!(
                changed_in(&before, &after, x..1320, y..840) > 20,
                "visible response in {layout}"
            );
        }
    }

    fn settings_open_over_the_workspace() {
        let (surface, component) = build(1320, 840);
        apply_scene(&component, &scene(&["--state", "order", "--fields-view"]));
        component.set_request_tab(2);
        assert!(component.get_fields_view());
        let closed = render(&surface, 1320, 840).expect("workspace snapshot");
        apply_overlay(&component, &scene(&["--overlay", "settings"]));
        assert!(component.get_settings_open());
        assert_eq!(component.get_settings_page(), 0);
        let open = render(&surface, 1320, 840).expect("settings snapshot");
        assert!(
            changed_in(&closed, &open, 230..1320, 46..840) > 3000,
            "settings visible"
        );
        for (name, page) in [
            ("network", 1),
            ("theme", 0),
            ("snippets", 2),
            ("more", 0),
            ("settings-snippets", 2),
        ] {
            component.set_settings_open(false);
            apply_overlay(&component, &scene(&["--overlay", name]));
            assert!(component.get_settings_open(), "{name} opens settings");
            assert_eq!(component.get_settings_page(), page, "{name}");
            assert!(
                component.get_popup().is_empty(),
                "{name} has no secondary popup"
            );
            let shot = render(&surface, 1320, 840).expect("settings page snapshot");
            if page != 0 {
                assert!(
                    changed_in(&open, &shot, 230..1320, 46..840) > 3000,
                    "{name} page visible"
                );
            }
        }
    }

    #[test]
    fn the_offscreen_ui_behaves() {
        the_window_renders_pixels();
        the_light_theme_repaints_the_toolbar();
        the_brand_mark_follows_the_theme();
        the_sidebar_follows_the_breakpoint();
        the_request_content_is_painted();
        the_fixtures_distinguish_completed_runs_from_http_responses();
        the_order_response_is_actually_painted();
        settings_open_over_the_workspace();
        assertion_rows_stack_tightly();
    }

    /// Locate each checkbox by toggling that row, so this works in both
    /// inline and stacked forms without baking in old toolbar coordinates.
    fn assertion_rows_stack_tightly() {
        use slint::Model;

        for layout in ["side", "focus"] {
            let (surface, component) = build(1320, 840);
            apply_scene(
                &component,
                &scene(&["--state", "order", "--layout", layout]),
            );
            component.set_request_tab(4);
            let enabled = render(&surface, 1320, 840).expect("enabled assertions");
            let rows: Vec<_> = component.get_assertion_rows().iter().collect();
            let row_top = |index: usize| {
                let mut mask = rows.clone();
                mask[index].enabled = false;
                component.set_assertion_rows(ModelRc::new(VecModel::from(mask)));
                let disabled = render(&surface, 1320, 840).expect("disabled assertion");
                (100..800)
                    .find(|&y| changed_in(&enabled, &disabled, 50..760, y..y + 1) > 4)
                    .expect("the assertion checkbox must be visible")
            };
            let first = row_top(0);
            let second = row_top(1);
            assert!(
                (35..=100).contains(&second.saturating_sub(first)),
                "assertion rows in {layout} at {first}px and {second}px"
            );
        }
    }
}
