//! 窗口的隐藏与恢复。来自验证程序 wechat_hide / popup_hide。
//!
//! 执行器（2026-12-17，打磨方案 A1）：跨线程的 ShowWindow / SetWindowPos 是同步的，目标程序「未响应」时
//! 调用方会一直等，core 和钩子线程跟着卡死。所以：隐藏一律 ShowWindowAsync；恢复前先看 IsHungAppWindow，
//! 未响应的先不动（返回 Hung，由 core 稍后重试）；恢复用异步显示和 SWP_ASYNCWINDOWPOS；
//! 异步之后用 settle() 短暂等一下再复核可见性。

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GetForegroundWindow, GetWindow, GetWindowPlacement,
    GetWindowThreadProcessId, HWND_TOP, IsHungAppWindow, IsIconic, MSG, PM_NOREMOVE, PeekMessageW, SW_HIDE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNA, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow, SetWindowPlacement, SetWindowPos,
    ShowWindow, ShowWindowAsync, WINDOWPLACEMENT, WINDOWPLACEMENT_FLAGS, WM_USER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST,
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
        fullscreen: false,
    }
}

/// 隐藏：投递给目标线程，不等它处理完（对方未响应也不会卡住调用方）。
pub fn hide(hwnd: HWND) {
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }
}

/// 目标窗口所在线程是不是「未响应」（5 秒没处理消息）。
pub fn hung(hwnd: HWND) -> bool {
    unsafe { IsHungAppWindow(hwnd).as_bool() }
}

/// 异步隐藏 / 显示之后，最多等 max_ms 让窗口状态落定；返回每个窗口最后是否可见。
pub fn settle(hwnds: &[HWND], want_visible: bool, max_ms: u64) -> Vec<bool> {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(max_ms);
    loop {
        let vis: Vec<bool> = hwnds.iter().map(|&h| win::visible(h)).collect();
        if vis.iter().all(|&v| v == want_visible) || std::time::Instant::now() >= end {
            return vis;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// 窗口铺满了它所在的整个显示器（全屏游戏、F11 全屏）。最大化的普通窗口留着任务栏，不算。
pub fn covers_monitor(hwnd: HWND) -> bool {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
    }
    let r = win::rect(hwnd);
    let m = mi.rcMonitor;
    r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

/// 藏全屏窗口：先最小化让它退出独占全屏，再藏（系统设计「守护 · 整套一起藏 · 全屏游戏」）。
pub fn hide_fullscreen(hwnd: HWND) {
    // 两条都投递到目标线程的队列里，按顺序执行
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_MINIMIZE);
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }
}

/// 放到最前面并给焦点（最小化的先还原）。恢复焦点、清场后切到指定程序用。
pub fn bring_to_front(hwnd: HWND) -> bool {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd).as_bool() {
            return true;
        }
        // 前台锁：挂到当前前台窗口的输入队列上再试一次（AttachThreadInput 要求本线程有消息队列）
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let me = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != me && AttachThreadInput(me, fg_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let ok = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_tid, false);
        }
        ok
    }
}

/// 有主人的窗口（对话框、菜单之类）不算主窗口。
fn has_owner(hwnd: HWND) -> bool {
    unsafe { GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.0.is_null()) }
}

/// 看标题的主窗口：没有主人、不是工具窗、有标题（浏览器的标题就是当前标签的标题）。
pub fn is_titled_main(hwnd: HWND) -> bool {
    !has_owner(hwnd) && !is_tool_window(win::styles(hwnd).1) && !win::title(hwnd).is_empty()
}

/// 按标题关键词要不要藏（系统设计「守护 · 标题关键词」）。调用方先排除会议软件和名单程序。
/// 浏览器：「藏全部浏览器」时全藏，否则看当前标签标题；其它程序：主窗口标题命中关键词，屏风自己和系统外壳窗口除外。
/// 只看标题、不记标题（系统设计「数据与存储 · 隐私边界」）。
pub fn keyword_hit(rules: &Rules, hwnd: HWND, exe: &str, all_browsers: bool) -> bool {
    let browser = rules.is_browser(exe);
    if !browser && rules.keywords.is_empty() || !is_titled_main(hwnd) {
        return false;
    }
    if browser {
        return all_browsers || rules.title_hit(&win::title(hwnd));
    }
    rules.title_hit(&win::title(hwnd))
        && win::window_pid(hwnd) != std::process::id()
        && !rules.is_shell_class(&win::class_name(hwnd))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreResult {
    Restored,
    /// 窗口已关闭，或句柄已经换成别的进程的窗口
    Gone,
    /// 调了恢复但窗口还是不可见（对方程序自己又藏了）
    StillHidden,
    /// 窗口所在程序未响应：这次没动它，稍后重试
    Hung,
}

/// 按原位置、原最大化/最小化状态恢复，不抢焦点，放到最上层。
/// 逆序调用（最早隐藏的最后恢复）可以还原原来的前后顺序。
pub fn restore(rec: &WindowRecord) -> RestoreResult {
    if rec.kind == WindowKind::DesktopIcons {
        return show_as_is(rec);
    }
    let hwnd = win::hwnd_of(rec.hwnd);
    if !win::is_window(hwnd) || win::window_pid(hwnd) != rec.pid {
        return RestoreResult::Gone;
    }
    if hung(hwnd) {
        return RestoreResult::Hung;
    }
    let mut wp = to_win(&rec.placement);
    // 恢复时不抢焦点：普通→不激活显示，最小化→最小化不激活。最大化没有不激活的版本，保持原样。
    wp.showCmd = match wp.showCmd {
        x if x == SW_HIDE.0 as u32 || x == SW_SHOWNORMAL.0 as u32 => SW_SHOWNOACTIVATE.0 as u32,
        x if x == SW_SHOWMINIMIZED.0 as u32 => SW_SHOWMINNOACTIVE.0 as u32,
        x => x,
    };
    unsafe {
        // 刚确认过没有未响应，SetWindowPlacement 同步做；显示和置顶投递过去不等
        let _ = SetWindowPlacement(hwnd, &wp);
        let _ = ShowWindowAsync(hwnd, SW_SHOWNA);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
    RestoreResult::Restored
}

/// 共享中放行过的窗口：你可能挪过它，不按原位置摆，只把它显示出来（不抢焦点）。
pub fn show_as_is(rec: &WindowRecord) -> RestoreResult {
    let hwnd = win::hwnd_of(rec.hwnd);
    if !win::is_window(hwnd) || win::window_pid(hwnd) != rec.pid {
        return RestoreResult::Gone;
    }
    if hung(hwnd) {
        return RestoreResult::Hung;
    }
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_SHOWNA);
    }
    RestoreResult::Restored
}

/// 全屏窗口恢复并给焦点：SW_RESTORE 让游戏回到全屏。
pub fn restore_active(rec: &WindowRecord) -> RestoreResult {
    let hwnd = win::hwnd_of(rec.hwnd);
    if !win::is_window(hwnd) || win::window_pid(hwnd) != rec.pid {
        return RestoreResult::Gone;
    }
    if hung(hwnd) {
        return RestoreResult::Hung;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    }
    bring_to_front(hwnd);
    RestoreResult::Restored
}

/// 按恢复日志逆序恢复一批窗口（崩溃恢复、看门狗共用），复核后返回（恢复了，已关闭，仍不可见或未响应）。
pub fn restore_logged(recs: &[WindowRecord]) -> (usize, usize, usize) {
    let order: Vec<&WindowRecord> = recs.iter().rev().filter(|r| r.kind.restorable()).collect();
    let mut results: Vec<RestoreResult> = order.iter().map(|r| restore(r)).collect();
    verify_restored(&order, &mut results);
    let (mut ok, mut gone, mut still) = (0, 0, 0);
    for (rec, r) in order.iter().zip(results) {
        match r {
            RestoreResult::Restored => ok += 1,
            RestoreResult::Gone => gone += 1,
            RestoreResult::StillHidden | RestoreResult::Hung => {
                still += 1;
                tracing::warn!("{}（0x{:X}）没能恢复：{r:?}", rec.exe, rec.hwnd);
            }
        }
    }
    (ok, gone, still)
}

/// 一批恢复之后复核：标成 Restored 的，等一会儿还不可见的改成 StillHidden。
pub fn verify_restored(recs: &[&WindowRecord], results: &mut [RestoreResult]) {
    let idx: Vec<usize> = (0..results.len()).filter(|&i| results[i] == RestoreResult::Restored).collect();
    let hwnds: Vec<HWND> = idx.iter().map(|&i| win::hwnd_of(recs[i].hwnd)).collect();
    for (k, vis) in settle(&hwnds, true, 200).into_iter().enumerate() {
        if !vis {
            results[idx[k]] = RestoreResult::StillHidden;
        }
    }
}

/// 所有顶层窗口，按 z 序从上到下。
pub fn top_windows() -> Vec<HWND> {
    let mut all: Vec<HWND> = Vec::new();
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        v.push(hwnd);
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut Vec<HWND> as isize));
    }
    all
}

/// 用户看得见的主窗口：可见（或最小化）、没被 DWM 隐藏、没有主人、不是工具窗、有标题。
/// 「从打开的窗口里选」和「清场后切到」用。
pub fn is_app_window(hwnd: HWND) -> bool {
    win::visible(hwnd)
        && !win::cloaked(hwnd)
        && !has_owner(hwnd)
        && !is_tool_window(win::styles(hwnd).1)
        && {
            let r = win::rect(hwnd);
            r.right > r.left && r.bottom > r.top
        }
        && !win::title(hwnd).is_empty()
}

/// 现在看得见的浏览器主窗口有几个（只数不看标题，排查关键词没命中用）。
pub fn shown_browser_windows(rules: &Rules) -> usize {
    let table = crate::win::process::process_table();
    top_windows()
        .into_iter()
        .filter(|&h| win::visible(h) && !win::cloaked(h) && is_titled_main(h))
        .filter(|&h| table.get(&win::window_pid(h)).is_some_and(|(_, exe)| rules.is_browser(exe)))
        .count()
}

/// 「清场后切到」：这个程序最上面的主窗口（没有就 None，不替你启动）。
pub fn main_window_of(exe: &str) -> Option<HWND> {
    let table = crate::win::process::process_table();
    top_windows()
        .into_iter()
        .find(|&h| is_app_window(h) && table.get(&win::window_pid(h)).is_some_and(|(_, e)| e.eq_ignore_ascii_case(exe)))
}

/// 枚举所有要藏的顶层窗口，按 z 序从上到下：可见、没被 DWM 隐藏、尺寸不为 0，
/// 属于受保护程序，或者是正在显示的系统通知横幅，或者标题命中关键词（all_browsers：藏全部浏览器）。
pub fn collect_targets(
    classifier: &mut Classifier,
    rules: &Rules,
    all_browsers: bool,
) -> Vec<(HWND, u32, String, WindowKind)> {
    let cands: Vec<HWND> = top_windows()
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
            } else if info.meeting.is_none() && keyword_hit(rules, h, &info.exe, all_browsers) {
                WindowKind::Window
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
