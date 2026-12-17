//! 横幅来源线程（系统设计「守护 · 系统通知横幅 · 按程序藏横幅」）。
//!
//! 系统通知横幅窗口本身不带来源程序，但横幅里 AutomationId 为 SenderName 的文字就是来源程序的显示名，
//! 用 UI Automation 能读到（examples/toast_source_probe.rs 实测露头后 20–40 ms）。
//! 「只藏勾选的程序」时：快路径照旧先藏，core 把藏掉的横幅交给这里；来源都不是勾选的程序就用 SW_SHOWNA 放回，
//! 放回前在 Shared 里记放行标记，快路径看到就不再藏。放回后横幅还开着时每 0.1 秒再读一遍，
//! 又叠进来勾选程序的通知就当场藏起。读不到来源就不放回，宁可多藏。
//!
//! 只读来源程序名，不读通知标题和正文；日志只记程序名。

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomation2, IUIAutomationCondition, TreeScope_Descendants,
    UIA_AutomationIdPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNA, ShowWindow};
use windows::core::{BSTR, Interface};

use crate::core::Shared;
use crate::win;

/// 露头后最多等多久读到来源。实测普通通知 20–40 ms 就能读到；托盘气泡通知第一次出现时
/// 130 ms 还只有空的滚动容器，所以多等一会儿（读不到照样保持隐藏）
const READ_WAIT_MS: u64 = 400;
/// 放回后多久再读一遍（兜底；横幅位置一变会马上读）
const WATCH_EVERY_MS: u64 = 100;
/// 放回后多久看一次「横幅位置变了」的记号
const WATCH_TICK_MS: u64 = 10;
/// 放回后最多看多久
const WATCH_MAX_MS: u64 = 30_000;
/// 放回时给快路径的放行时长
const PASS_MS: u32 = 400;
/// 跨进程读无障碍信息的超时（对方卡住时不一直等）
const UIA_TIMEOUT_MS: u32 = 500;

/// 起横幅来源线程，返回投递「刚藏掉的横幅窗口」的通道。
pub fn spawn(shared: Arc<Shared>) -> std::io::Result<(Sender<u64>, JoinHandle<()>)> {
    let (tx, rx) = crossbeam_channel::unbounded::<u64>();
    let h = std::thread::Builder::new().name("toast".into()).spawn(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&shared, &rx)));
    })?;
    Ok((tx, h))
}

struct Reader {
    ua: IUIAutomation,
    cond: IUIAutomationCondition,
}

impl Reader {
    fn new() -> windows::core::Result<Reader> {
        unsafe {
            let ua: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(ua2) = ua.cast::<IUIAutomation2>() {
                let _ = ua2.SetConnectionTimeout(UIA_TIMEOUT_MS);
                let _ = ua2.SetTransactionTimeout(UIA_TIMEOUT_MS);
            }
            let id = VARIANT::from(BSTR::from("SenderName"));
            let cond = ua.CreatePropertyCondition(UIA_AutomationIdPropertyId, &id)?;
            Ok(Reader { ua, cond })
        }
    }

    /// 横幅里所有通知的来源程序名（叠着几条就有几个）。
    fn senders(&self, hwnd: u64) -> Vec<String> {
        let r: windows::core::Result<Vec<String>> = (|| unsafe {
            let el = self.ua.ElementFromHandle(win::hwnd_of(hwnd))?;
            let all = el.FindAll(TreeScope_Descendants, &self.cond)?;
            let mut v = Vec::new();
            for i in 0..all.Length()? {
                let name = String::from_utf16_lossy(&all.GetElement(i)?.CurrentName()?);
                if !name.trim().is_empty() {
                    v.push(name.trim().to_string());
                }
            }
            Ok(v)
        })();
        r.unwrap_or_default()
    }

    /// 露头后等来源读出来（内容可能还没排好）。
    fn senders_wait(&self, hwnd: u64) -> Vec<String> {
        let end = Instant::now() + Duration::from_millis(READ_WAIT_MS);
        loop {
            let v = self.senders(hwnd);
            if !v.is_empty() || Instant::now() >= end {
                return v;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn run(shared: &Shared, rx: &Receiver<u64>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut reader: Option<Reader> = None;
    while let Ok(hwnd) = rx.recv() {
        if !shared.toast_only() || !shared.guard_active() {
            continue;
        }
        if reader.is_none() {
            match Reader::new() {
                Ok(r) => reader = Some(r),
                Err(e) => {
                    tracing::warn!("横幅来源读不了（UI Automation 起不来：{e}），横幅全部藏");
                    continue;
                }
            }
        }
        let Some(r) = reader.as_ref() else { continue };
        let senders = r.senders_wait(hwnd);
        if senders.is_empty() {
            tracing::debug!("没读到横幅来源，保持隐藏");
            continue;
        }
        if let Some(s) = senders.iter().find(|s| shared.toast_app_selected(s)) {
            tracing::debug!("横幅来源 {s} 是勾选的程序，保持隐藏");
            continue;
        }
        tracing::debug!("横幅来源 {senders:?} 不是勾选的程序，放回");
        show_back(shared, hwnd);
        watch(shared, r, rx, hwnd);
    }
}

/// 把横幅放回去：先给快路径记放行标记，免得它一露头又被藏掉。
fn show_back(shared: &Shared, hwnd: u64) {
    shared.pass_toast(hwnd, PASS_MS);
    unsafe {
        let _ = ShowWindow(win::hwnd_of(hwnd), SW_SHOWNA);
    }
}

/// 放回的横幅还开着时盯着：又叠进来勾选程序的通知就藏起。期间新投来的横幅留给外层处理。
fn watch(shared: &Shared, r: &Reader, rx: &Receiver<u64>, hwnd: u64) {
    shared.watch_toast(hwnd);
    watch_inner(shared, r, rx, hwnd);
    shared.watch_toast(0);
}

fn watch_inner(shared: &Shared, r: &Reader, rx: &Receiver<u64>, hwnd: u64) {
    let end = Instant::now() + Duration::from_millis(WATCH_MAX_MS);
    while Instant::now() < end {
        // 每 10 ms 看一次位置变化的记号，最多等 100 ms 兜底重读
        let wait_end = Instant::now() + Duration::from_millis(WATCH_EVERY_MS);
        while Instant::now() < wait_end && !shared.take_toast_moved() {
            std::thread::sleep(Duration::from_millis(WATCH_TICK_MS));
        }
        match rx.try_recv() {
            // 快路径又藏了一次（新通知让它重新露头）：交回外层重新判断
            Ok(next) if next == hwnd => {
                let senders = r.senders_wait(hwnd);
                if senders.is_empty() || senders.iter().any(|s| shared.toast_app_selected(s)) {
                    return;
                }
                show_back(shared, hwnd);
                continue;
            }
            Ok(_) | Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return,
        }
        let h = win::hwnd_of(hwnd);
        if !shared.guard_active() || !shared.toast_only() || !win::visible(h) || win::cloaked(h) {
            return;
        }
        if let Some(s) = r.senders(hwnd).iter().find(|s| shared.toast_app_selected(s)) {
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
            tracing::debug!("放回的横幅里叠进来 {s} 的通知，藏起");
            return;
        }
    }
}

/// 通知中心里现有通知的来源程序名（去重、按名字排）。查一次约 1 秒，不要在界面线程和钩子线程里调。
pub fn recent_senders() -> Vec<String> {
    use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
    use windows::UI::Notifications::NotificationKinds;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let r: windows::core::Result<Vec<String>> = (|| {
        let l = UserNotificationListener::Current()?;
        if l.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
            return Ok(Vec::new());
        }
        let mut v: Vec<String> = Vec::new();
        for n in l.GetNotificationsAsync(NotificationKinds::Toast)?.join()? {
            if let Ok(name) = n.AppInfo().and_then(|a| a.DisplayInfo()).and_then(|d| d.DisplayName()) {
                let name = name.to_string_lossy().trim().to_string();
                if !name.is_empty() && !v.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
                    v.push(name);
                }
            }
        }
        v.sort_by_key(|s| s.to_lowercase());
        Ok(v)
    })();
    r.unwrap_or_else(|e| {
        tracing::debug!("读通知中心失败：{e}");
        Vec::new()
    })
}
