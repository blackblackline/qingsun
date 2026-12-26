//! Clipboard writes for the overlay actions (copy snippet / copy export JSON).
//!
//! This is a library module because the panels that call it live in the
//! library, while `chrome.rs` is a binary module for window decoration. The
//! Win32 calls stay in this file, which is the library's only `unsafe` block;
//! `apiclient-core` keeps `#![forbid(unsafe_code)]`.

/// Copies `text` to the Windows clipboard (`CF_UNICODETEXT`).
///
/// Slint keeps its clipboard behind the platform trait, and the crate's UI has
/// no public wrapper for writing arbitrary text; rather than depend on private
/// re-exports, the three Win32 calls are made directly. This file is the
/// library's single home for `unsafe`, and every caller gets the same checked
/// implementation.
///
/// Returns `Err` with a short reason when the clipboard cannot be opened (for
/// example another process holds it); callers surface that instead of
/// pretending the copy succeeded.
#[cfg(windows)]
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    // UTF-16 with a terminating NUL, which is what CF_UNICODETEXT requires.
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    // SAFETY: every handle is checked for null before use and paired with its
    // release call on all paths after acquisition. The UTF-16 buffer is valid
    // for `bytes` and is copied into memory owned by the clipboard before it
    // is unlocked, so the clipboard does not alias our stack or heap.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err("无法打开剪贴板，可能有其他程序正在占用".to_string());
        }
        // On every path below the clipboard is closed before returning.
        let result = (|| -> Result<(), String> {
            if EmptyClipboard() == 0 {
                return Err("清空剪贴板失败".to_string());
            }
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if handle.is_null() {
                return Err("分配剪贴板内存失败".to_string());
            }
            let locked = GlobalLock(handle) as *mut u16;
            if locked.is_null() {
                // The memory was allocated but never handed to the clipboard,
                // so it must be freed to avoid leaking on every failed copy.
                windows_sys::Win32::Foundation::GlobalFree(handle);
                return Err("锁定剪贴板内存失败".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), locked, wide.len());
            GlobalUnlock(handle);
            if SetClipboardData(CF_UNICODETEXT as u32, handle).is_null() {
                windows_sys::Win32::Foundation::GlobalFree(handle);
                return Err("写入剪贴板失败".to_string());
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub fn copy_to_clipboard(_text: &str) -> Result<(), String> {
    Err("当前平台不支持复制到剪贴板".to_string())
}
