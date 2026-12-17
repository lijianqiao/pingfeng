//! 快路径：在钩子线程的 WinEvent 回调里直接决定藏不藏，不经过 core。
//!
//! 规则（2026-12-15 定，见 docs 原型包 02 恢复规则）：
//! - 保护中，受保护程序新显示的窗口立即隐藏。
//! - 只在共享中：你刚点了任务栏/托盘（1 秒内），随后出现的普通窗口放行；托盘预览、弹窗（置顶/工具窗）一律藏。
//!   已清场（老板键清场）时不放行：按了就是藏（2026-12-16 定）。
//! - 标题关键词：任何程序的主窗口标题命中关键词（浏览器看当前标签，或本轮「藏全部浏览器」）按主窗口处理；
//!   标题变化（NAMECHANGE，比如切标签、打开另一个文件）命中时当场补藏。
//! - 放行要确认（2026-12-17，v0.1.1，打磨方案 B5）：点了任务栏 / 托盘之后 1 秒内冒出来的窗口先放行，
//!   但它（或同一进程的窗口）0.8 秒内要成为前台窗口才算你点开的；没有就是程序自己弹出来的，重新藏起。
//! - 放行的窗口一最小化，立即重新隐藏；被关掉（隐藏或销毁）就不再恢复它。
//! - 会议软件自己的消息通知按 popups 规则藏。
//! - Windows 系统通知横幅（QQ 等）按 systemToasts 规则藏：一显示或一去掉云隐就藏，不放行、不恢复。
//!   横幅窗口分不出是哪个程序的通知，先全部藏；「只藏勾选的程序」时由横幅来源线程读来源，不是的放回，
//!   放回时带放行标记，这里看到标记就不再藏（系统设计「守护 · 系统通知横幅」）。
//! - 托盘「通知」关掉时，弹窗、托盘预览、系统通知横幅都不藏（主窗口照藏）；严格模式下不放行。
//!
//! 这里不写盘、不打日志，结果作为 Event 交给 core。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
};

use super::window::{capture, hide, is_system_toast, is_tool_window, keyword_hit, matches_popup};
use crate::core::{Event, Shared};
use crate::store::journal::WindowKind;
use crate::store::rules::Rules;
use crate::win::{self, process::ProcInfo};

/// 放行后多久内要成为前台窗口
const CONFIRM_MS: u32 = 800;

#[derive(Default)]
pub struct FastGuard {
    released: HashSet<u64>,
    generation: u64,
    /// 刚放行、还没确认是你点开的：窗口 -> (pid, 截止时刻 tick32)
    unconfirmed: HashMap<u64, (u32, u32)>,
    /// 最近一次前台窗口变化：(pid, 时刻 tick32)
    last_fg: (u32, u32),
}

impl FastGuard {
    /// 新一轮保护开始或结束时清掉放行表。返回 true 表示换代了（调用方顺便清进程缓存）。
    pub fn sync(&mut self, shared: &Shared) -> bool {
        let g = shared.generation.load(Ordering::Acquire);
        if g != self.generation {
            self.generation = g;
            self.released.clear();
            self.unconfirmed.clear();
            return true;
        }
        false
    }

    /// 前台窗口变了（EVENT_SYSTEM_FOREGROUND）：同一进程的放行就算确认了。
    pub fn on_foreground(&mut self, hwnd: HWND, now: u32) {
        let pid = win::window_pid(hwnd);
        self.last_fg = (pid, now);
        self.unconfirmed.retain(|&raw, &mut (p, _)| raw != win::raw_of(hwnd) && p != pid);
    }

    /// 有没有等确认的放行（有就要开定时器）。
    pub fn has_unconfirmed(&self) -> bool {
        !self.unconfirmed.is_empty()
    }

    /// 到点还没成为前台的放行：是程序自己弹出来的，重新藏起。
    pub fn expire(&mut self, shared: &Shared, now: u32) -> Vec<Event> {
        let due: Vec<(u64, u32)> = self
            .unconfirmed
            .iter()
            .filter(|&(_, &(_, deadline))| (now.wrapping_sub(deadline) as i32) >= 0)
            .map(|(&raw, &(pid, _))| (raw, pid))
            .collect();
        let mut out = Vec::new();
        for (raw, pid) in due {
            self.unconfirmed.remove(&raw);
            if !shared.guard_active() || !self.released.remove(&raw) {
                continue;
            }
            let h = win::hwnd_of(raw);
            if !win::is_window(h) || win::window_pid(h) != pid || !win::visible(h) {
                continue;
            }
            let exe = crate::win::process::exe_name_of(pid);
            let rec = capture(h, pid, &exe, WindowKind::Window);
            hide(h);
            out.push(Event::Rehidden { rec, closed: false });
        }
        out
    }

    pub fn on_event(
        &mut self,
        shared: &Shared,
        rules: &Rules,
        event: u32,
        hwnd: HWND,
        info: Option<&ProcInfo>,
        event_time: u32,
    ) -> Option<Event> {
        // 看门狗要求强制恢复时停手：它按恢复日志放出来的窗口不能又被藏回去
        if !shared.guard_active() || crate::win::heartbeat::forced() {
            return None;
        }
        let raw = win::raw_of(hwnd);

        // 放行的窗口被关掉：DESTROY 时可能已经取不到 pid，所以先按句柄判断
        if (event == EVENT_OBJECT_HIDE || event == EVENT_OBJECT_DESTROY) && self.released.remove(&raw) {
            let exe = info.map(|i| i.exe.clone()).unwrap_or_default();
            let rec = capture(hwnd, win::window_pid(hwnd), &exe, WindowKind::Window);
            return Some(Event::Rehidden { rec, closed: true });
        }

        let info = info?;
        let appear = event == EVENT_OBJECT_SHOW || event == EVENT_OBJECT_UNCLOAKED;
        let popups = shared.hide_popups();
        if appear && popups && is_system_toast(rules, hwnd, &info.exe) {
            if shared.toast_passed(raw) {
                // 横幅来源线程刚放回的（不是勾选程序的通知）
                return None;
            }
            let rec = capture(hwnd, win::window_pid(hwnd), &info.exe, WindowKind::Toast);
            hide(hwnd);
            return Some(Event::FastHidden { rec, latency_ms: win::tick32().wrapping_sub(event_time) });
        }
        if info.is_target() {
            return self.on_target(shared, rules, event, hwnd, info, event_time);
        }
        if info.meeting.is_none() {
            if self.released.contains(&raw) {
                // 放行的按关键词藏的窗口：最小化时重新隐藏，其它不管
                return self.on_target(shared, rules, event, hwnd, info, event_time);
            }
            if !win::visible(hwnd) || !keyword_hit(rules, hwnd, &info.exe, shared.all_browsers()) {
                return None;
            }
            if event == EVENT_OBJECT_NAMECHANGE {
                // 标题变成命中关键词（切了标签、打开了另一个文件）：当场补藏（不是新露头的窗口，不放行）
                let rec = capture(hwnd, win::window_pid(hwnd), &info.exe, WindowKind::Window);
                hide(hwnd);
                return Some(Event::FastHidden { rec, latency_ms: win::tick32().wrapping_sub(event_time) });
            }
            return self.on_target(shared, rules, event, hwnd, info, event_time);
        }
        if let Some(app) = &info.meeting
            && event == EVENT_OBJECT_SHOW
            && popups
        {
            return meeting_popup(rules, hwnd, app, info, event_time);
        }
        None
    }

    fn on_target(
        &mut self,
        shared: &Shared,
        rules: &Rules,
        event: u32,
        hwnd: HWND,
        info: &ProcInfo,
        event_time: u32,
    ) -> Option<Event> {
        let raw = win::raw_of(hwnd);
        let pid = win::window_pid(hwnd);
        if event == EVENT_SYSTEM_MINIMIZESTART {
            if !self.released.remove(&raw) {
                return None;
            }
            let rec = capture(hwnd, pid, &info.exe, WindowKind::Window);
            hide(hwnd);
            return Some(Event::Rehidden { rec, closed: false });
        }
        // 去掉云隐也算露头：比如窗口原本在别的虚拟桌面上，切过来就出现了
        if event != EVENT_OBJECT_SHOW && event != EVENT_OBJECT_UNCLOAKED && event != EVENT_SYSTEM_MINIMIZEEND {
            return None;
        }
        if self.released.contains(&raw) || !win::visible(hwnd) {
            return None;
        }
        let tool = is_tool_window(win::styles(hwnd).1);
        if tool && !shared.hide_popups() {
            return None;
        }
        let click = shared.last_shell_click.load(Ordering::Acquire);
        let since = event_time.wrapping_sub(click);
        let strict = shared.strict.load(Ordering::Acquire);
        if !tool && !strict && shared.allow_release() && click != 0 && since <= rules.timing.intent_ms {
            self.released.insert(raw);
            // 刚才前台已经切到这个进程了就不用再等确认
            let (fg_pid, fg_at) = self.last_fg;
            if !(fg_pid == pid && event_time.wrapping_sub(fg_at) <= rules.timing.intent_ms) {
                self.unconfirmed.insert(raw, (pid, event_time.wrapping_add(CONFIRM_MS)));
            }
            return Some(Event::Released { hwnd: raw, exe: info.exe.clone(), since_click_ms: since });
        }
        let kind = if tool { WindowKind::Popup } else { WindowKind::Window };
        let rec = capture(hwnd, pid, &info.exe, kind);
        hide(hwnd);
        let latency_ms = win::tick32().wrapping_sub(event_time);
        Some(Event::FastHidden { rec, latency_ms })
    }
}

fn meeting_popup(rules: &Rules, hwnd: HWND, app: &str, info: &ProcInfo, event_time: u32) -> Option<Event> {
    let rules = rules.meeting_apps.iter().find(|a| a.id == app)?;
    if rules.popups.is_empty() {
        return None;
    }
    let class = win::class_name(hwnd);
    if !rules.popups.iter().any(|r| matches_popup(r, hwnd, &class)) {
        return None;
    }
    let rec = capture(hwnd, win::window_pid(hwnd), &info.exe, WindowKind::Popup);
    hide(hwnd);
    Some(Event::FastHidden { rec, latency_ms: win::tick32().wrapping_sub(event_time) })
}
