//! 窗口的隐藏与恢复。来自验证程序 wechat_hide / popup_hide。

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowPlacement, HWND_TOP, SW_HIDE, SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNA,
    SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPlacement, SetWindowPos,
    ShowWindow, WINDOWPLACEMENT, WINDOWPLACEMENT_FLAGS, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use windows::core::BOOL;

use crate::store::journal::{Placement, WindowKind, WindowRecord};
use crate::store::rules::{PopupRule, Rect, Rules};
use crate::win::{self, process::Classifier};

/// 工具窗：托盘悬停预览、新消息弹窗的特征（系统设计「守护」）。这类窗口只藏不恢复、不放行。
/// 只看 WS_EX_TOOLWINDOW，不看置顶：你把聊天主窗口设成置顶时，它仍算普通窗口，共享结束照常恢复。
pub fn is_tool_window(ex_style: u32) -> bool {
    ex_style & WS_EX_TOOLWINDOW.0 != 0
}

/// 置顶、工具窗或不抢焦点：会议软件通知弹窗规则 requireTopmostOrTool 用。
pub fn is_tool(ex_style: u32) -> bool {
    ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0) != 0
}

pub fn placement(hwnd: HWND) -> Placement {
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe {
        let _ = GetWindowPlacement(hwnd, &mut wp);
    }
    let r = wp.rcNormalPosition;
    Placement {
        flags: wp.flags.0,
        show_cmd: wp.showCmd,
        min: (wp.ptMinPosition.x, wp.ptMinPosition.y),
        max: (wp.ptMaxPosition.x, wp.ptMaxPosition.y),
        normal: (r.left, r.top, r.right, r.bottom),
    }
}

fn to_win(p: &Placement) -> WINDOWPLACEMENT {
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    wp.flags = WINDOWPLACEMENT_FLAGS(p.flags);
    wp.showCmd = p.show_cmd;
    wp.ptMinPosition.x = p.min.0;
    wp.ptMinPosition.y = p.min.1;
    wp.ptMaxPosition.x = p.max.0;
    wp.ptMaxPosition.y = p.max.1;
    wp.rcNormalPosition = RECT { left: p.normal.0, top: p.normal.1, right: p.normal.2, bottom: p.normal.3 };
    wp
}

/// 隐藏前先记下窗口的样子。
pub fn capture(hwnd: HWND, pid: u32, exe: &str, kind: WindowKind) -> WindowRecord {
    WindowRecord {
        hwnd: win::raw_of(hwnd),
        pid,
        exe: exe.to_string(),
        class: win::class_name(hwnd),
        kind,
        placement: placement(hwnd),
        at_ms: win::now_ms(),
    }
}

pub fn hide(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreResult {
    Restored,
    /// 窗口已关闭，或句柄已经换成别的进程的窗口
    Gone,
    /// 调了恢复但窗口还是不可见（对方程序自己又藏了）
    StillHidden,
}

/// 按原位置、原最大化/最小化状态恢复，不抢焦点，放到最上层。
/// 逆序调用（最早隐藏的最后恢复）可以还原原来的前后顺序。
pub fn restore(rec: &WindowRecord) -> RestoreResult {
    let hwnd = win::hwnd_of(rec.hwnd);
    if !win::is_window(hwnd) || win::window_pid(hwnd) != rec.pid {
        return RestoreResult::Gone;
    }
    let mut wp = to_win(&rec.placement);
    // 恢复时不抢焦点：普通→不激活显示，最小化→最小化不激活。最大化没有不激活的版本，保持原样。
    wp.showCmd = match wp.showCmd {
        x if x == SW_HIDE.0 as u32 || x == SW_SHOWNORMAL.0 as u32 => SW_SHOWNOACTIVATE.0 as u32,
        x if x == SW_SHOWMINIMIZED.0 as u32 => SW_SHOWMINNOACTIVE.0 as u32,
        x => x,
    };
    unsafe {
        let _ = SetWindowPlacement(hwnd, &wp);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    if win::visible(hwnd) { RestoreResult::Restored } else { RestoreResult::StillHidden }
}

/// 共享中放行过的窗口：你可能挪过它，不按原位置摆，只把它显示出来（不抢焦点）。
pub fn show_as_is(rec: &WindowRecord) -> RestoreResult {
    let hwnd = win::hwnd_of(rec.hwnd);
    if !win::is_window(hwnd) || win::window_pid(hwnd) != rec.pid {
        return RestoreResult::Gone;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNA);
    }
    if win::visible(hwnd) { RestoreResult::Restored } else { RestoreResult::StillHidden }
}

/// 枚举所有要藏的顶层窗口，按 z 序从上到下：可见、没被 DWM 隐藏、尺寸不为 0，
/// 属于受保护程序，或者是正在显示的系统通知横幅。
pub fn collect_targets(classifier: &mut Classifier, rules: &Rules) -> Vec<(HWND, u32, String, WindowKind)> {
    let mut all: Vec<HWND> = Vec::new();
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        v.push(hwnd);
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut Vec<HWND> as isize));
    }
    let cands: Vec<HWND> = all
        .into_iter()
        .filter(|&h| {
            let r = win::rect(h);
            win::visible(h) && !win::cloaked(h) && r.right > r.left && r.bottom > r.top
        })
        .collect();
    let pids: Vec<u32> = cands.iter().map(|&h| win::window_pid(h)).collect();
    let infos = classifier.get_many(&pids);
    cands
        .into_iter()
        .zip(pids)
        .zip(infos)
        .filter_map(|((h, pid), info)| {
            let kind = if info.is_target() {
                if is_tool_window(win::styles(h).1) { WindowKind::Popup } else { WindowKind::Window }
            } else if is_system_toast(rules, h, &info.exe) {
                WindowKind::Toast
            } else {
                return None;
            };
            Some((h, pid, info.exe.clone(), kind))
        })
        .collect()
}

fn rect_of(hwnd: HWND) -> Rect {
    let r = win::rect(hwnd);
    (r.left, r.top, r.right, r.bottom)
}

/// 窗口所在屏幕的工作区（去掉任务栏）。
fn work_area(hwnd: HWND) -> Option<Rect> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return None;
        }
    }
    let w = mi.rcWork;
    Some((w.left, w.top, w.right, w.bottom))
}

/// Windows 系统通知横幅（系统设计「守护 · 系统通知横幅」）：系统进程 + 类名 + 置顶 + 右下角 + 尺寸上限。
/// 可见即可，不要求已去掉云隐：横幅从云隐里出来之前藏掉更早。
pub fn is_system_toast(rules: &Rules, hwnd: HWND, exe: &str) -> bool {
    if rules.system_toasts.is_empty() || !rules.system_toasts.iter().any(|r| r.matches_exe(exe)) {
        return false;
    }
    if !win::visible(hwnd) {
        return false;
    }
    let class = win::class_name(hwnd);
    let mut rules = rules.toast_rules_for(exe, &class).peekable();
    if rules.peek().is_none() {
        return false;
    }
    let Some(work) = work_area(hwnd) else { return false };
    let r = rect_of(hwnd);
    let topmost = win::styles(hwnd).1 & WS_EX_TOPMOST.0 != 0;
    rules.any(|rule| rule.fits(r, work, topmost))
}

/// 会议软件自己的消息通知：类名、无标题、小尺寸、在所在屏幕的指定角落、置顶或工具窗。
pub fn matches_popup(rule: &PopupRule, hwnd: HWND, class: &str) -> bool {
    if !crate::store::rules::class_matches(&rule.class, class) {
        return false;
    }
    if rule.title_empty && !win::title(hwnd).is_empty() {
        return false;
    }
    let r = rect_of(hwnd);
    let (w, h) = (r.2 - r.0, r.3 - r.1);
    if w <= 0 || h <= 0 || w > rule.max_width || h > rule.max_height {
        return false;
    }
    if rule.require_topmost_or_tool && !is_tool(win::styles(hwnd).1) {
        return false;
    }
    let Some(work) = work_area(hwnd) else { return false };
    rule.corner.contains(r, work)
}
