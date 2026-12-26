//! Native window chrome.
//!
//! Slint does not expose the title bar, so on a light-themed Windows install the
//! OS paints a cream title bar above an almost-black client area. There is no
//! Slint API for this, and no way to avoid the Win32 call: `DwmSetWindowAttribute`
//! with `DWMWA_USE_IMMERSIVE_DARK_MODE` is the only mechanism.
//!
//! This is the crate's only `unsafe` block. It is confined to a single FFI call
//! whose arguments are a window handle the OS just gave us and a plain integer, so
//! there is nothing to corrupt. `apiclient-core` keeps `#![forbid(unsafe_code)]`.

#[cfg(windows)]
pub fn use_dark_title_bar(window: &slint::Window) {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};

    let Some(handle) = raw_window_handle(window) else {
        eprintln!("[chrome] no raw window handle");
        return;
    };
    eprintln!("[chrome] hwnd={handle:?}");

    // Windows 11 22H2+ reads attribute 20; older builds only honoured 19. Set
    // both: an unsupported attribute simply returns a failure code, which is
    // harmless here.
    let enabled: i32 = 1;
    // SAFETY: `handle` came from `raw-window-handle` on this same window, so it is
    // a live HWND. The attribute call only reads the four bytes at `&enabled`.
    unsafe {
        for attribute in [DWMWA_USE_IMMERSIVE_DARK_MODE, 19] {
            let rc = DwmSetWindowAttribute(
                handle,
                attribute as u32,
                &enabled as *const i32 as *const core::ffi::c_void,
                core::mem::size_of::<i32>() as u32,
            );
            eprintln!("[chrome] attr {attribute} -> {rc}");
        }
    }
}

#[cfg(not(windows))]
pub fn use_dark_title_bar(_window: &slint::Window) {}

/// Extracts the Win32 handle Slint created for this window.
#[cfg(windows)]
fn raw_window_handle(window: &slint::Window) -> Option<*mut core::ffi::c_void> {
    use raw_window_handle_06::{HasWindowHandle, RawWindowHandle};

    // `Window::window_handle()` returns a persistent handle that itself
    // implements `HasWindowHandle`; the raw value comes from a second call.
    let persistent = window.window_handle();
    let handle = persistent.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as *mut core::ffi::c_void),
        _ => None,
    }
}
