//! The taskbar button and notification area have separate lifetimes on Windows.

use apiclient_ui::ui::MainWindow;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
use slint::winit_030::winit::window::Icon;
use slint::{ComponentHandle, PlatformError};

slint::slint! {
    #[edition = "1.19"]
    export component WorkbenchTray inherits SystemTrayIcon {
        icon: @image-url("assets/qingsun.png");
        tooltip: "青隼 Qingsun";
        callback restore();
        callback exit-app();
        clicked => { root.restore(); }
        Menu {
            MenuItem { title: "打开青隼"; activated => { root.restore(); } }
            MenuSeparator {}
            MenuItem { title: "退出青隼"; activated => { root.exit-app(); } }
        }
    }
}

pub fn configure() -> Result<(), PlatformError> {
    // Before the HWND exists, Slint's window icon sets only ICON_SMALL.
    // Populate ICON_BIG at creation from the multi-size resource in qingsun.rc.
    let icon = Icon::from_resource(1, None)
        .map_err(|error| PlatformError::from(format!("无法读取青隼图标。{error}")))?;
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(move |attributes| {
            attributes.with_taskbar_icon(Some(icon.clone()))
        })
        .select()
}

/// Keep the tray alive for exactly one run of the main event loop. Minimize
/// leaves the window on the taskbar. Closing it always ends the application.
pub fn attach(window: &MainWindow) -> Result<WorkbenchTray, PlatformError> {
    let tray = WorkbenchTray::new()?;
    let weak = window.as_weak();
    tray.on_restore(move || {
        if let Some(window) = weak.upgrade() {
            window.window().set_minimized(false);
            window
                .window()
                .with_winit_window(|native| native.focus_window());
        }
    });
    let weak = window.as_weak();
    tray.on_exit_app(move || {
        if let Some(window) = weak.upgrade() {
            window.invoke_close_requested();
        }
    });
    // Alt+F4 and "Close window" on the taskbar bypass the custom close button.
    // A visible SystemTrayIcon would otherwise keep the event loop alive.
    window.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    tray.show()?;
    Ok(tray)
}
