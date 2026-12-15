//! 主线程：Win32 消息循环 + 全局热键 + 控制台关闭处理。v0.1 没有窗口和托盘。
//!
//! - Ctrl+Alt+H：待命 ↔ 手动保护（共享中、预警中、暂停中无效，由状态机判断）
//! - 暂停 1 小时由 v0.2 的托盘菜单触发，系统设计里没有暂停热键
//! - Ctrl+C 或关掉控制台窗口：通知 core 恢复全部再退出。关窗口时系统只给几秒，
//!   处理函数返回后进程就会被结束，所以要在处理函数里等 core 做完。

use std::sync::OnceLock;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PostThreadMessageW, WM_HOTKEY, WM_QUIT};
use windows::core::BOOL;

use crate::core::Event;
use crate::core::machine::Input;

const HOTKEY_CLEAR: i32 = 1;

/// 控制台处理函数要用的：投事件、等 core 退出、叫醒主线程
struct QuitCtx {
    tx: Sender<Event>,
    core_done: Receiver<()>,
    main_tid: u32,
}

static QUIT: OnceLock<QuitCtx> = OnceLock::new();

unsafe extern "system" fn on_ctrl(_kind: u32) -> BOOL {
    if let Some(q) = QUIT.get() {
        let _ = q.tx.send(Event::Quit);
        post_quit(q.main_tid);
        // core 退出时丢掉发送端，这里立刻返回 Disconnected
        let _ = q.core_done.recv_timeout(Duration::from_secs(4));
    }
    BOOL(1)
}

/// 给某个线程的消息循环投 WM_QUIT。
pub fn post_quit(tid: u32) {
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

fn register(id: i32, key: char, name: &str) {
    let mods: HOT_KEY_MODIFIERS = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
    match unsafe { RegisterHotKey(None, id, mods, key as u32) } {
        Ok(()) => tracing::info!("热键 {name} 已注册"),
        Err(e) => tracing::warn!("热键 {name} 注册失败（可能被别的软件占用）：{e}"),
    }
}

/// 跑主线程消息循环，收到 WM_QUIT 返回。
pub fn run(tx: Sender<Event>, core_done: Receiver<()>) {
    let main_tid = unsafe { GetCurrentThreadId() };
    let _ = QUIT.set(QuitCtx { tx: tx.clone(), core_done, main_tid });
    unsafe {
        if let Err(e) = SetConsoleCtrlHandler(Some(on_ctrl), true) {
            tracing::warn!("控制台关闭处理安装失败：{e}");
        }
    }
    register(HOTKEY_CLEAR, 'H', "Ctrl+Alt+H");

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_CLEAR {
            let _ = tx.send(Event::Input(Input::ToggleClear));
        }
    }
    unsafe {
        let _ = UnregisterHotKey(None, HOTKEY_CLEAR);
    }
}
