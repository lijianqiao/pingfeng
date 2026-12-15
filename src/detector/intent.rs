//! 意图线程：低级鼠标钩子，记录最近一次点任务栏/托盘的时刻。
//! 单独一个线程：低级钩子有超时，钩子线程如果卡在跨进程 ShowWindow 上，会拖慢全系统鼠标。

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GA_ROOT, GetAncestor, GetMessageW, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    PeekMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONUP,
    WM_USER, WindowFromPoint,
};

use crate::core::Shared;
use crate::win;

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let m = wparam.0 as u32;
    if code >= 0
        && (m == WM_LBUTTONDOWN || m == WM_LBUTTONUP || m == WM_RBUTTONUP)
        && let Some(shared) = SHARED.get()
    {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let w = unsafe { WindowFromPoint(POINT { x: info.pt.x, y: info.pt.y }) };
        if !w.0.is_null() {
            let root = unsafe { GetAncestor(w, GA_ROOT) };
            if shared.rules.is_shell_class(&win::class_name(root)) {
                // 0 留作「从没点过」
                shared.last_shell_click.store(info.time.max(1), Ordering::Release);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 返回线程句柄和线程 id（退出时给它投 WM_QUIT）。
pub fn spawn(shared: Arc<Shared>) -> std::io::Result<(JoinHandle<()>, u32)> {
    let _ = SHARED.set(shared);
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::Builder::new().name("intent".into()).spawn(move || unsafe {
        let mut msg = MSG::default();
        // 先建好消息队列，再把线程 id 交出去，否则早到的 WM_QUIT 会丢
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        let _ = tx.send(GetCurrentThreadId());
        let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0) {
            Ok(h) => h,
            Err(e) => {
                tracing::error!("鼠标钩子安装失败，共享中自己点开的窗口将无法放行：{e}");
                return;
            }
        };
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    })?;
    let tid = rx.recv().unwrap_or(0);
    Ok((h, tid))
}
