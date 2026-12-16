//! 应用信息与系统对话框小工具（设置窗 S3 / 引导 S6 用）：
//! - 查找已安装程序的 exe 路径（先找正在运行的进程，再查注册表 App Paths）
//! - 弹系统文件选择框选 *.exe（IFileOpenDialog）
//! - 读 exe 版本信息里的 ProductName / FileDescription（用于添加自定义程序时的显示名）
//! - 用默认浏览器打开外部链接（关于页「检查更新」「意见反馈」）

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_PATHMUSTEXIST, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use super::process;

/// 在正在运行的进程表和注册表 App Paths 里查找 exe 完整路径（用于展示程序图标）。
/// 传入预先拍好的 running（小写 exe -> 完整路径），避免对每个程序重复拍快照。
pub fn find_exe_path(exes: &[String], running: &HashMap<String, String>) -> Option<String> {
    for exe in exes {
        if let Some(p) = running.get(&exe.to_ascii_lowercase()) {
            return Some(p.clone());
        }
    }
    for exe in exes {
        if let Some(p) = query_app_paths(exe) {
            return Some(p);
        }
    }
    None
}

/// 扫描当前所有正在运行的进程，建立「小写 exe 名 -> 完整路径」映射。
pub fn running_exe_paths() -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (pid, (_, exe)) in process::process_table() {
        let key = exe.to_ascii_lowercase();
        if out.contains_key(&key) {
            continue;
        }
        if let Some(path) = process::image_path(pid) {
            out.insert(key, path);
        }
    }
    out
}

fn query_app_paths(exe: &str) -> Option<String> {
    let subkey = HSTRING::from(format!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe}"));
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(p) = reg_default_sz(root, &subkey)
            && Path::new(&p).exists()
        {
            return Some(p);
        }
    }
    None
}

fn reg_default_sz(root: HKEY, subkey: &HSTRING) -> Option<String> {
    let mut size: u32 = 0;
    let err = unsafe { RegGetValueW(root, subkey, PCWSTR::null(), RRF_RT_REG_SZ, None, None, Some(&mut size)) };
    if err.is_err() || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let err = unsafe {
        RegGetValueW(
            root,
            subkey,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if err.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]).trim().trim_matches('"').to_string();
    (!s.is_empty()).then_some(s)
}

/// 弹系统文件选择框选一个 .exe。调用前必须放掉所有 RefCell 借用（对话框会跑嵌套消息循环）。
pub fn pick_exe(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter = [COMDLG_FILTERSPEC { pszName: w!("程序 (*.exe)"), pszSpec: w!("*.exe") }];
        let _ = dlg.SetFileTypes(&filter);
        let _ = dlg.SetTitle(w!("选择要加入黑名单的程序"));
        if let Ok(opts) = dlg.GetOptions() {
            let _ = dlg.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST);
        }
        dlg.Show(Some(owner)).ok()?;
        let item = dlg.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// 读 exe 版本信息里的 ProductName 或 FileDescription；取不到就用不带后缀的文件名。
pub fn exe_display_name(path: &Path) -> String {
    if let Some(name) = version_string(path, "ProductName").or_else(|| version_string(path, "FileDescription")) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .or_else(|| path.file_name().and_then(|s| s.to_str()))
        .unwrap_or("未知程序")
        .to_string()
}

fn version_string(path: &Path, field: &str) -> Option<String> {
    let wide = HSTRING::from(path.as_os_str());
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(&wide, Some(&mut handle)) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    unsafe {
        GetFileVersionInfoW(&wide, Some(handle), size, buf.as_mut_ptr() as *mut _).ok()?;
    }
    // 先查语言与代码页列表，默认回退到 080404b0 / 040904b0
    let mut langs: Vec<(u16, u16)> = Vec::new();
    let mut trans_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut trans_len = 0u32;
    if unsafe {
        VerQueryValueW(buf.as_ptr() as *const _, w!("\\VarFileInfo\\Translation"), &mut trans_ptr, &mut trans_len)
    }
    .as_bool()
        && !trans_ptr.is_null()
        && trans_len >= 4
    {
        let pairs = unsafe { std::slice::from_raw_parts(trans_ptr as *const (u16, u16), (trans_len / 4) as usize) };
        langs.extend_from_slice(pairs);
    }
    langs.push((0x0804, 0x04B0));
    langs.push((0x0409, 0x04B0));

    for (lang, cp) in langs {
        let sub = HSTRING::from(format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{field}"));
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if unsafe { VerQueryValueW(buf.as_ptr() as *const _, &sub, &mut ptr, &mut len) }.as_bool()
            && !ptr.is_null()
            && len > 0
        {
            let slice = unsafe { std::slice::from_raw_parts(ptr as *const u16, len as usize) };
            let n = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..n]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// 用系统默认浏览器打开链接（仅关于页用户点击时调用，屏风自身不联网）。
pub fn open_url(url: &str) {
    let u = HSTRING::from(url);
    unsafe {
        ShellExecuteW(None, w!("open"), &u, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}
