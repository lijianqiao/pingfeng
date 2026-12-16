//! 开机启动：HKCU\Software\Microsoft\Windows\CurrentVersion\Run 下的「Pingfeng」值。
//! 只动当前用户，不需要管理员权限。上架商店后改用 MSIX 的 StartupTask。

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::w;

const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: windows::core::PCWSTR = w!("Pingfeng");

fn check(e: WIN32_ERROR) -> windows::core::Result<()> {
    e.ok()
}

/// 打开或关闭开机启动。打开时写入当前 exe 的完整路径（带引号）。
pub fn set(on: bool) -> windows::core::Result<()> {
    let mut key = HKEY::default();
    unsafe {
        check(RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE, &mut key))?;
        let r = if on {
            let exe = std::env::current_exe()
                .map_err(|e| windows::core::Error::new(windows::core::HRESULT(-1), e.to_string()))?;
            let cmd = format!("\"{}\"", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            check(RegSetValueExW(key, VALUE, None, REG_SZ, Some(bytes)))
        } else {
            match RegDeleteValueW(key, VALUE) {
                e if e == ERROR_FILE_NOT_FOUND => Ok(()),
                e => check(e),
            }
        };
        let _ = RegCloseKey(key);
        r
    }
}
