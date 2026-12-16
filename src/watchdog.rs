//! 看门狗进程（系统设计「可靠性与边界情况 · 看门狗」，2026-12-17 v0.1.1）。
//!
//! 主进程启动后用同一个 exe 加参数 `--watchdog <主进程 pid>` 拉起它。它很小，只做三件事：
//! 1. 主进程退出了：心跳块里是「正常退出」就跟着退；不是（崩溃、被任务管理器结束）就按恢复日志把窗口、
//!    声音、托盘图标还回去再退。
//! 2. 主进程卡住了（core 连续 20 次没跳心跳，按看门狗自己醒来的次数数，电脑睡眠不算）：强制恢复一次。
//! 3. 应急热键 Ctrl+Alt+Shift+H：不管主进程处于什么状态，强制恢复。
//!
//! 强制恢复：先在心跳块里置 forced（主进程的快路径看到就停手），再给主进程发专用消息，让它自己结束保护；
//! 等 1.5 秒，恢复日志里还有没恢复的（主进程卡住了），就由看门狗直接按日志恢复，但不归档日志
//! （主进程缓过来后还要接着写）。
//!
//! 看门狗不拿单实例锁、不建托盘、不装钩子；屏风自己永远不算任何程序（win::process），所以它也不会被藏。

use std::os::windows::process::CommandExt;
use std::sync::atomic::Ordering;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT,
    RegisterWindowMessageW, WM_HOTKEY,
};
use windows::core::w;

use crate::guard::{tray, window};
use crate::store::{journal, paths};
use crate::win::heartbeat::{self, Heartbeat};

/// 主进程处理「强制恢复」的专用消息名（RegisterWindowMessage）。
pub const FORCE_RELEASE_MSG: windows::core::PCWSTR = w!("Pingfeng.ForceRelease.v1");

/// core 连续多少次（看门狗每秒醒一次）没跳心跳算卡住
const HANG_TICKS: u32 = 20;
/// 应急热键 id
const HOTKEY_ID: i32 = 1;

/// 主进程：拉起看门狗。失败只打日志，屏风照常运行。
pub fn spawn_for_self() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(exe) = std::env::current_exe() else { return };
    match std::process::Command::new(exe)
        .arg("--watchdog")
        .arg(std::process::id().to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => tracing::info!("看门狗已启动（pid {}）", c.id()),
        Err(e) => tracing::warn!("看门狗启动失败，屏风照常运行：{e}"),
    }
}

/// 看门狗进程的入口。
pub fn run(main_pid: u32) -> anyhow::Result<()> {
    // 主进程先建心跳块再拉起看门狗，这里稍微重试几次
    let hb = (0..20)
        .find_map(|_| {
            Heartbeat::open(main_pid).ok().or_else(|| {
                std::thread::sleep(Duration::from_millis(100));
                None
            })
        })
        .ok_or_else(|| anyhow::anyhow!("打不开主进程 {main_pid} 的心跳块"))?;
    let proc = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, main_pid) }?;
    let hotkey = unsafe {
        RegisterHotKey(None, HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, u32::from(b'H')).is_ok()
    };
    tracing::info!(
        "看门狗开始守着主进程 {main_pid}；应急热键 Ctrl+Alt+Shift+H {}",
        if hotkey { "已注册" } else { "注册失败（被别的程序占了）" }
    );
    let r = watch(&hb, proc);
    unsafe {
        let _ = CloseHandle(proc);
    }
    r
}

fn watch(hb: &Heartbeat, proc: HANDLE) -> anyhow::Result<()> {
    let block = hb.block();
    let mut last_beat = block.beat.load(Ordering::Acquire);
    let mut still = 0u32;
    let mut hang_handled = false;
    loop {
        let r = unsafe { MsgWaitForMultipleObjects(Some(&[proc]), false, 1_000, QS_ALLINPUT) };
        if r == WAIT_OBJECT_0 {
            if block.state.load(Ordering::Acquire) == heartbeat::CLEAN_EXIT {
                tracing::info!("主进程正常退出，看门狗也退出");
            } else {
                tracing::warn!("主进程异常退出（崩溃或被结束），按恢复日志恢复");
                if let Err(e) = crate::restorer::recover(&paths::journal_file()) {
                    tracing::error!("看门狗按恢复日志恢复失败：{e:#}");
                }
            }
            return Ok(());
        }
        if r.0 == WAIT_OBJECT_0.0 + 1 {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID {
                    tracing::warn!("按了应急热键 Ctrl+Alt+Shift+H：强制恢复");
                    force_release(hb);
                }
            }
            continue;
        }
        // 每秒醒一次：数 core 有没有跳心跳（电脑睡眠时看门狗也不醒，所以不会误判）
        let beat = block.beat.load(Ordering::Acquire);
        if beat != last_beat {
            last_beat = beat;
            still = 0;
            hang_handled = false;
        } else if block.state.load(Ordering::Acquire) == heartbeat::RUNNING {
            still += 1;
            if still >= HANG_TICKS && !hang_handled {
                hang_handled = true;
                tracing::warn!("主进程 {HANG_TICKS} 秒没有心跳，可能卡住了：强制恢复");
                force_release(hb);
            }
        }
    }
}

/// 强制恢复：先让主进程的快路径停手、请它自己结束保护；它没反应就按恢复日志直接恢复（不归档）。
fn force_release(hb: &Heartbeat) {
    hb.block().forced.store(1, Ordering::Release);
    unsafe {
        if let Ok(main) = FindWindowW(w!("PingfengMain"), None) {
            let msg = RegisterWindowMessageW(FORCE_RELEASE_MSG);
            if msg != 0 {
                let _ = PostMessageW(Some(main), msg, WPARAM(0), LPARAM(0));
            }
        }
    }
    std::thread::sleep(Duration::from_millis(1_500));
    let pending = match journal::read_pending(&paths::journal_file()) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("读恢复日志失败：{e}");
            return;
        }
    };
    if pending.is_empty() {
        tracing::info!("主进程已经自己恢复完了");
        return;
    }
    let unmuted = crate::muter::restore_records(&pending.audio);
    let mut shown = 0;
    for rec in pending.windows.iter().rev().filter(|r| r.kind.restorable()) {
        if window::restore(rec) == window::RestoreResult::Restored {
            shown += 1;
        }
    }
    let trays = tray::restore_records(&pending.trays);
    tracing::warn!("主进程没有响应，看门狗按恢复日志恢复了 {shown} 个窗口、{unmuted} 路声音、{trays} 个托盘图标");
}
