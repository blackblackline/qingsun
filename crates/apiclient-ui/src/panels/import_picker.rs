//! Select import files on the UI thread. Reading and importing happen after
//! the native dialog has closed, without holding any application state here.

use std::path::PathBuf;

use crate::ui::MainWindow;

#[cfg(not(windows))]
pub(super) fn choose(_window: &MainWindow) -> Result<Vec<PathBuf>, String> {
    Err("当前系统不支持文件选择，请拖入文件或粘贴内容。".into())
}

#[cfg(windows)]
pub(super) fn choose(window: &MainWindow) -> Result<Vec<PathBuf>, String> {
    use slint::ComponentHandle;
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, FNERR_BUFFERTOOSMALL, FNERR_INVALIDFILENAME, GetOpenFileNameW,
        OFN_ALLOWMULTISELECT, OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
        OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows_sys::core::w;

    const NO_OWNER: &str = "无法取得工作台窗口，请稍后重试或拖入文件。";
    window
        .window()
        .with_winit_window(|native| {
            let handle = native.window_handle().map_err(|_| NO_OWNER)?;
            let RawWindowHandle::Win32(owner) = handle.as_raw() else {
                return Err(NO_OWNER.into());
            };
            let mut buffer = vec![0u16; 64 * 1024];
            let mut dialog = OPENFILENAMEW {
                lStructSize: size_of::<OPENFILENAMEW>() as u32,
                hwndOwner: owner.hwnd.get() as HWND,
                lpstrTitle: w!("选择要导入的文件（可多选）"),
                lpstrFilter: w!("JSON 文件 (*.json)\0*.json\0所有文件 (*.*)\0*.*\0"),
                nFilterIndex: 1,
                lpstrFile: buffer.as_mut_ptr(),
                nMaxFile: buffer.len() as u32,
                Flags: OFN_EXPLORER
                    | OFN_ALLOWMULTISELECT
                    | OFN_FILEMUSTEXIST
                    | OFN_PATHMUSTEXIST
                    | OFN_HIDEREADONLY
                    | OFN_NOCHANGEDIR
                    | OFN_DONTADDTORECENT,
                ..Default::default()
            };
            // SAFETY: The borrowed HWND, static UTF-16 strings and writable
            // buffer (length in UTF-16 units) outlive the synchronous call.
            if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
                // SAFETY: Query the failed call immediately on the same thread.
                return match unsafe { CommDlgExtendedError() } {
                    0 => Ok(Vec::new()),
                    FNERR_BUFFERTOOSMALL => {
                        Err("所选文件过多或路径过长，请分批选择或缩短路径。".into())
                    }
                    FNERR_INVALIDFILENAME => Err("文件名或路径无效，请检查后重新选择。".into()),
                    code => Err(format!(
                        "无法打开文件选择窗口（Windows 错误 {code}），请重试或拖入文件。"
                    )),
                };
            }
            parse_selection(&buffer, usize::from(dialog.nFileOffset))
        })
        .ok_or(NO_OWNER)?
}

#[cfg(windows)]
fn parse_selection(buffer: &[u16], offset: usize) -> Result<Vec<PathBuf>, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::Path;

    const INVALID: &str = "未能读取完整的文件路径，请重新选择。";
    const TOO_LONG: &str = "文件路径过长，请缩短文件夹或文件名后重试。";
    let end = buffer.iter().position(|&c| c == 0).ok_or(INVALID)?;
    if end >= 32_767 {
        return Err(TOO_LONG.into());
    }
    let first = PathBuf::from(OsString::from_wide(&buffer[..end]));
    if !first.is_absolute() {
        return Err(INVALID.into());
    }
    // Explorer returns a full path for one selection. For multiple files the
    // offset points just past the directory's NUL, at the first leaf name.
    if offset < end {
        return Ok(vec![first]);
    }
    if offset != end + 1 {
        return Err(INVALID.into());
    }
    let mut rest = &buffer[offset..];
    let mut paths = Vec::new();
    loop {
        let len = rest.iter().position(|&c| c == 0).ok_or(INVALID)?;
        if len == 0 {
            return if paths.is_empty() {
                Err(INVALID.into())
            } else {
                Ok(paths)
            };
        }
        if end + 1 + len >= 32_767 {
            return Err(TOO_LONG.into());
        }
        let name = OsString::from_wide(&rest[..len]);
        if Path::new(&name).file_name() != Some(name.as_os_str()) {
            return Err(INVALID.into());
        }
        paths.push(first.join(name));
        rest = &rest[len + 1..];
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::Path;

    fn parse(text: &str, prefix: &str) -> Result<Vec<PathBuf>, String> {
        parse_selection(
            &text.encode_utf16().collect::<Vec<_>>(),
            prefix.encode_utf16().count(),
        )
    }

    #[test]
    fn single_path_keeps_spaces_and_stops_at_the_first_nul() {
        let path = r"C:\青隼 示例\开发 环境.json";
        assert_eq!(
            parse(&format!("{path}\0ignored\0"), "C:\\青隼 示例\\").unwrap(),
            vec![PathBuf::from(path)]
        );
    }

    #[test]
    fn multiple_names_share_the_unicode_directory_and_keep_their_order() {
        let dir = r"D:\项目 🧪";
        let prefix = format!("{dir}\0");
        assert_eq!(
            parse(&format!("{prefix}用户 接口.json\0订单.txt\0\0"), &prefix).unwrap(),
            vec![
                Path::new(dir).join("用户 接口.json"),
                Path::new(dir).join("订单.txt"),
            ]
        );
    }

    #[test]
    fn malformed_lists_and_excessive_paths_never_return_partial_results() {
        let dir = "C:\\example\0";
        for tail in ["\0", "a.json\0b.json", "a.json\0..\\other.json\0\0"] {
            assert!(parse(&format!("{dir}{tail}"), dir).is_err());
        }
        let long = format!("{dir}{}\0\0", "a".repeat(32_767));
        assert!(parse(&long, dir).unwrap_err().contains("路径过长"));
    }
}
