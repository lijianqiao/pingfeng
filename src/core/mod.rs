//! core：状态机 + core 线程 + 线程间共享状态。

pub mod machine;
#[cfg(windows)]
pub mod runtime;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::store::config::Config;
use crate::store::journal::WindowRecord;
use crate::store::rules::Rules;
use machine::{Input, Mode};

/// 各线程都能读的共享状态。只有 core 线程改 guard_active / generation。
pub struct Shared {
    /// 快路径开关：true 时钩子线程看到目标程序新窗口就立即隐藏
    pub guard_active: AtomicBool,
    /// 每次开始/结束保护加一，钩子线程据此清掉上一轮的放行表和进程缓存
    pub generation: AtomicU64,
    /// 最近一次点任务栏/托盘的时刻（GetTickCount，和 WinEvent 的时间戳同一时钟）
    pub last_shell_click: AtomicU32,
    /// 托盘「通知」：保护期间藏消息弹窗、托盘预览、系统通知横幅
    pub hide_popups: AtomicBool,
    /// 托盘「声音」：保护期间静音黑名单程序
    pub mute_apps: AtomicBool,
    /// 严格模式：共享中任何情况都不放行
    pub strict: AtomicBool,
    /// 只读规则快照
    pub rules: Arc<Rules>,
}

impl Shared {
    pub fn new(rules: Rules, config: &Config) -> Arc<Shared> {
        let s = Arc::new(Shared {
            guard_active: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            last_shell_click: AtomicU32::new(0),
            hide_popups: AtomicBool::new(true),
            mute_apps: AtomicBool::new(true),
            strict: AtomicBool::new(false),
            rules: Arc::new(rules),
        });
        s.apply_config(config);
        s
    }

    /// 配置里能立即生效的开关（只有 core 线程在启动后调用）。
    pub fn apply_config(&self, c: &Config) {
        self.hide_popups.store(c.features.mute_notifications, Ordering::Release);
        self.mute_apps.store(c.features.mute_apps, Ordering::Release);
        self.strict.store(c.strict_mode, Ordering::Release);
    }

    pub fn guard_active(&self) -> bool {
        self.guard_active.load(Ordering::Acquire)
    }

    pub fn hide_popups(&self) -> bool {
        self.hide_popups.load(Ordering::Acquire)
    }

    pub fn mute_apps(&self) -> bool {
        self.mute_apps.load(Ordering::Acquire)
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
    /// 界面改了配置（core 负责存盘、生效）
    Config(Box<Config>),
    /// 退出：恢复全部后结束
    Quit,
}

/// core 推给界面的状态快照（托盘状态词、图标颜色、菜单文字）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub mode: Mode,
    pub protecting: bool,
    /// 暂停还剩多少毫秒
    pub paused_left_ms: Option<u64>,
}

impl Snapshot {
    /// 原型的托盘状态词。
    pub fn status_word(&self) -> &'static str {
        match self.mode {
            Mode::Idle => "守护中",
            Mode::Manual => "已清场",
            Mode::Warning | Mode::Sharing => "静默保护中",
            Mode::Unguarded => "未清场",
            Mode::Paused => "已暂停",
        }
    }

    pub fn paused(&self) -> bool {
        self.paused_left_ms.is_some()
    }
}

/// core 发给界面线程的消息。发完 PostMessage(WM_CORE) 叫醒界面。
#[derive(Debug)]
pub enum UiMsg {
    State(Snapshot),
}

/// 界面隐藏窗口收的「core 有消息」通知（WM_APP + 1）。
pub const WM_CORE: u32 = 0x8000 + 1;

/// 发给音频线程的指令。
#[derive(Debug)]
pub enum AudioCmd {
    Mute,
    Unmute,
    Quit,
}
