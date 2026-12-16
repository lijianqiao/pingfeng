//! 意图线程：低级鼠标钩子。
//! - 记录最近一次点任务栏/托盘的时刻（共享中放行用）；
//! - 识别双击鼠标中键（同老板键）。
//!
//! 单独一个线程：低级钩子有超时，钩子线程如果卡在跨进程 ShowWindow 上，会拖慢全系统鼠标。
//! 回调里只比较时间、坐标，发一条消息，不做别的；不吞点击，中键照样传给下面的程序
//! （系统设计「触发方式 · 双击鼠标中键」）。

use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use crossbeam_channel::Sender;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GA_ROOT, GetAncestor, GetMessageW, GetSystemMetrics, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, PeekMessageW, SM_CXDOUBLECLK, SM_CYDOUBLECLK, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_RBUTTONUP, WM_USER, WindowFromPoint,
};

use crate::core::{Event, Shared};
use crate::win;

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static TX: OnceLock<Sender<Event>> = OnceLock::new();

thread_local! {
    /// 上一次中键按下（时刻, 坐标）；凑成一次双击后清掉，第三次按下要重新数
    static LAST_MIDDLE: Cell<Option<(u32, POINT)>> = const { Cell::new(None) };
}

/// 两次中键按下算不算一次双击：间隔不超过系统双击时间，位置在系统双击范围内。
fn is_double(prev: (u32, POINT), t: u32, pt: POINT, max_ms: u32, cx: i32, cy: i32) -> bool {
    t.wrapping_sub(prev.0) <= max_ms && (pt.x - prev.1.x).abs() <= cx / 2 && (pt.y - prev.1.y).abs() <= cy / 2
}

fn send(ev: Event) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(ev);
    }
}

fn on_middle_down(info: &MSLLHOOKSTRUCT) {
    let prev = LAST_MIDDLE.with(|c| c.get());
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
    let max_ms = unsafe { GetDoubleClickTime() };
    if let Some(p) = prev
        && is_double(p, info.time, info.pt, max_ms, cx, cy)
    {
        LAST_MIDDLE.with(|c| c.set(None));
        send(Event::MiddleDouble);
    } else {
        LAST_MIDDLE.with(|c| c.set(Some((info.time, info.pt))));
    }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let m = wparam.0 as u32;
    if code >= 0
        && let Some(shared) = SHARED.get()
    {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        match m {
            WM_MBUTTONDOWN if shared.middle_double.load(Ordering::Acquire) => on_middle_down(info),
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP => {
                let w = unsafe { WindowFromPoint(POINT { x: info.pt.x, y: info.pt.y }) };
                if !w.0.is_null() {
                    let root = unsafe { GetAncestor(w, GA_ROOT) };
                    if shared.is_shell_class(&win::class_name(root)) {
                        // 0 留作「从没点过」
                        shared.last_shell_click.store(info.time.max(1), Ordering::Release);
                    }
                }
            }
            _ => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 返回线程句柄和线程 id（退出时给它投 WM_QUIT）。
pub fn spawn(shared: Arc<Shared>, tx: Sender<Event>) -> std::io::Result<(JoinHandle<()>, u32)> {
    let _ = SHARED.set(shared);
    let _ = TX.set(tx);
    let (id_tx, id_rx) = std::sync::mpsc::channel();
    let h = std::thread::Builder::new().name("intent".into()).spawn(move || unsafe {
        let mut msg = MSG::default();
        // 先建好消息队列，再把线程 id 交出去，否则早到的 WM_QUIT 会丢
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        let _ = id_tx.send(GetCurrentThreadId());
        let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0) {
            Ok(h) => h,
            Err(e) => {
                tracing::error!("鼠标钩子安装失败，共享中放行和双击中键都不可用：{e}");
                return;
            }
        };
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    })?;
    let tid = id_rx.recv().unwrap_or(0);
    Ok((h, tid))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }

    #[test]
    fn middle_double_click() {
        let first = (1_000, p(100, 100));
        assert!(is_double(first, 1_400, p(101, 102), 500, 4, 4));
        assert!(!is_double(first, 1_600, p(100, 100), 500, 4, 4), "超过双击时间");
        assert!(!is_double(first, 1_200, p(110, 100), 500, 4, 4), "挪得太远");
        assert!(is_double((u32::MAX - 100, p(0, 0)), 200, p(0, 0), 500, 4, 4), "时钟回绕");
    }
}
