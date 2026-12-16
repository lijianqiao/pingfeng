//! 桌面图标：资源管理器桌面窗口里的图标层（SHELLDLL_DefView 下的 SysListView32）。
//! 清场时隐藏，恢复时原样显示（系统设计「守护 · 桌面图标」）。
//!
//! 图标层一般在 Progman 下面；换过壁纸、开过 Win+Tab 之后可能被挪到某个 WorkerW 下面，两处都找。
//! 只对这一个子窗口 ShowWindow，不改用户的「显示桌面图标」设置，崩溃后按恢复日志再显示一次即可。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW};
use windows::core::w;

use super::window::top_windows;
use crate::win;

fn list_in(parent: HWND) -> Option<HWND> {
    unsafe {
        let view = FindWindowExW(Some(parent), None, w!("SHELLDLL_DefView"), None).ok()?;
        FindWindowExW(Some(view), None, w!("SysListView32"), None).ok()
    }
}

/// 桌面图标层窗口。找不到（资源管理器没在跑、系统结构变了）就 None。
pub fn icons_view() -> Option<HWND> {
    if let Ok(progman) = unsafe { FindWindowW(w!("Progman"), None) }
        && let Some(lv) = list_in(progman)
    {
        return Some(lv);
    }
    top_windows().into_iter().filter(|&h| win::class_name(h) == "WorkerW").find_map(list_in)
}

#[cfg(test)]
mod tests {
    /// 实机看一眼能不能找到桌面图标层（不藏）。手动跑：cargo test desktop_icons_view -- --ignored
    #[test]
    #[ignore]
    fn desktop_icons_view() {
        let lv = super::icons_view().expect("没找到桌面图标层");
        assert!(crate::win::visible(lv));
        println!("{}", crate::win::describe(lv));
    }
}
