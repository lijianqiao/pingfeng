//! core：状态机 + core 线程 + 线程间共享状态。

pub mod machine;
#[cfg(windows)]
pub mod runtime;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::store::journal::WindowRecord;
use crate::store::rules::Rules;
use machine::Input;

/// 各线程都能读的共享状态。只有 core 线程改 guard_active / generation。
pub struct Shared {
    /// 快路径开关：true 时钩子线程看到目标程序新窗口就立即隐藏
    pub guard_active: AtomicBool,
    /// 每次开始/结束保护加一，钩子线程据此清掉上一轮的放行表和进程缓存
    pub generation: AtomicU64,
    /// 最近一次点任务栏/托盘的时刻（GetTickCount，和 WinEvent 的时间戳同一时钟）
    pub last_shell_click: AtomicU32,
    /// 只读规则快照
    pub rules: Arc<Rules>,
}

impl Shared {
    pub fn new(rules: Rules) -> Arc<Shared> {
        Arc::new(Shared {
            guard_active: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            last_shell_click: AtomicU32::new(0),
            rules: Arc::new(rules),
        })
    }

    pub fn guard_active(&self) -> bool {
        self.guard_active.load(Ordering::Acquire)
    }
}

/// 投给 core 线程的事件。
#[derive(Debug)]
pub enum Event {
    /// 交给状态机的输入（共享信号、热键）
    Input(Input),
    /// 快路径已隐藏一个窗口（钩子线程隐藏后才发，core 负责补记恢复日志）
    FastHidden { rec: WindowRecord, latency_ms: u32 },
    /// 共享中你自己点开的窗口，已放行
    Released { hwnd: u64, exe: String, since_click_ms: u32 },
    /// 放行的窗口被最小化或关闭，已重新隐藏 / 恢复保护
    Rehidden { rec: WindowRecord, closed: bool },
    /// 音频线程完成一轮恢复
    AudioRestored { unmuted: usize },
    /// 退出：恢复全部后结束
    Quit,
}

/// 发给音频线程的指令。
#[derive(Debug)]
pub enum AudioCmd {
    Mute,
    Unmute,
    Quit,
}
