//! 原生文件/目录选择窗口：Windows 用系统公共对话框与 Shell 目录浏览。
//!
//! 从旧设置程序 `preferences.rs` 的 `select_layout` / `select_directory` 移植：
//! 资源目录「浏览…」与界面布局文件「选择文件…」都走这里。其它平台没有实现，
//! 直接提示填写路径。

use std::path::PathBuf;

/// `kind`：`file`（选界面布局 JSON）或 `directory`（选资源目录）。
/// `owner` 是父窗口句柄（Windows 下为 HWND；其它平台忽略）。
pub fn pick(kind: &str, owner: *mut std::ffi::c_void) -> Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        match kind {
            "file" => select_file(owner),
            "directory" => select_directory(owner),
            other => Err(format!("不支持的选择类型：{other}")),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (kind, owner);
        Err("文件选择窗口只在 Windows 上可用，请直接填写路径。".to_owned())
    }
}

#[cfg(windows)]
fn select_file(owner: *mut std::ffi::c_void) -> Result<Option<PathBuf>, String> {
    use std::{ffi::OsString, mem::{size_of, zeroed}, os::windows::ffi::OsStringExt};
    use windows_sys::{
        core::w,
        Win32::UI::Controls::Dialogs::{
            CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        },
    };
    let mut file = [0u16; 32_768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: w!("界面布局 (*.json)\0*.json\0"),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: w!("选择界面布局文件"),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..unsafe { zeroed() }
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } != 0 {
        let end = file.iter().position(|&word| word == 0).unwrap_or(file.len());
        return Ok(Some(PathBuf::from(OsString::from_wide(&file[..end]))));
    }
    let error = unsafe { CommDlgExtendedError() };
    if error == 0 {
        Ok(None)
    } else {
        Err(format!("无法打开文件选择窗口（{error:#x}）。"))
    }
}

#[cfg(windows)]
fn select_directory(owner: *mut std::ffi::c_void) -> Result<Option<PathBuf>, String> {
    use std::{ffi::{c_void, OsString}, mem::zeroed, os::windows::ffi::OsStringExt};
    use windows_sys::{
        core::w,
        Win32::{
            Foundation::{BOOL, HWND, LPARAM},
            System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
            UI::Shell::{BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS},
        },
    };

    // 这个绑定版本没有暴露公共 shell PIDL 类型；这些 API 把它当不透明指针，
    // 选择完成后由调用方释放。与旧设置程序里的声明一致。
    #[repr(C)]
    struct BrowseInfo {
        owner: HWND,
        root: *const c_void,
        display_name: *mut u16,
        title: *const u16,
        flags: u32,
        callback: Option<unsafe extern "system" fn(HWND, u32, LPARAM, LPARAM) -> i32>,
        parameter: LPARAM,
        image: i32,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHBrowseForFolderW(info: *const BrowseInfo) -> *mut c_void;
        fn SHGetPathFromIDListEx(
            id_list: *const c_void,
            path: *mut u16,
            capacity: u32,
            flags: u32,
        ) -> BOOL;
    }

    let com = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if com < 0 {
        return Err(format!("无法初始化目录选择窗口（{com:#x}）。"));
    }
    let mut name = [0u16; 260];
    let dialog = BrowseInfo {
        owner,
        display_name: name.as_mut_ptr(),
        title: w!("选择存放字幕资源的文件夹"),
        flags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        ..unsafe { zeroed() }
    };
    let selection = unsafe { SHBrowseForFolderW(&dialog) };
    let mut file = [0u16; 32_768];
    let result = if selection.is_null() {
        Ok(None)
    } else {
        let valid =
            unsafe { SHGetPathFromIDListEx(selection, file.as_mut_ptr(), file.len() as u32, 0) };
        unsafe { CoTaskMemFree(selection.cast()) };
        if valid != 0 {
            let end = file.iter().position(|&word| word == 0).unwrap_or(file.len());
            Ok(Some(PathBuf::from(OsString::from_wide(&file[..end]))))
        } else {
            Err("无法获取所选目录的本地路径。".to_owned())
        }
    };
    unsafe { CoUninitialize() };
    result
}
