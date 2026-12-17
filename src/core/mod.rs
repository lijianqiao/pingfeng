//! core：状态机 + core 线程 + 线程间共享状态。

pub mod away;
pub mod machine;
#[cfg(windows)]
pub mod runtime;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use crate::store::config::Config;
use crate::store::journal::{AudioRecord, TrayRecord, WindowRecord};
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
    /// 现在可以放行：只在共享中（core 每处理完一批输入更新）。已清场时不放行
    pub allow_release: AtomicBool,
    /// 本轮清场藏起所有浏览器窗口（老板键清场且开了「藏全部浏览器」）
    pub all_browsers: AtomicBool,
    /// 清场前暂停正在播放的音视频（音频线程读）
    pub pause_media: AtomicBool,
    /// 双击鼠标中键清场 / 恢复（意图线程读）
    pub middle_double: AtomicBool,
    /// 隐藏名单程序的托盘图标（托盘扫描线程读，关着就不扫）
    pub hide_tray: AtomicBool,
    /// 名单程序有新窗口了（钩子线程置位），托盘扫描线程据此重扫，平时不轮询
    tray_dirty: AtomicBool,
    /// 系统通知横幅只藏勾选的程序（横幅来源线程读）
    toast_only: AtomicBool,
    /// 勾选的程序名（小写）
    toast_apps: RwLock<Arc<Vec<String>>>,
    /// 横幅来源线程刚放回的横幅窗口和放行截止时刻（tick32）：快路径看到就不再藏它
    toast_pass_hwnd: AtomicU64,
    toast_pass_until: AtomicU32,
    /// 横幅来源线程正盯着的、放回去的横幅窗口（0 是没有）；它的位置一变（叠进来新通知会变高），
    /// 钩子线程置 toast_moved，横幅来源线程马上重读来源（打磨方案 B10）
    toast_watch: AtomicU64,
    toast_moved: AtomicBool,
    /// 规则快照（黑名单改动时由 core 替换；热路径靠 rules_gen 判断是否需要克隆新 Arc）
    rules: RwLock<Arc<Rules>>,
    /// 规则代次号：每次黑名单更新加一，钩子和音频线程据此刷新本地缓存
    pub rules_gen: AtomicU64,
    /// 任务栏/托盘类名（启动时定好，意图线程低级鼠标钩子无锁读取）
    shell_classes: Vec<String>,
}

impl Shared {
    pub fn new(rules: Rules, config: &Config) -> Arc<Shared> {
        let shell_classes = rules.shell_classes.clone();
        let s = Arc::new(Shared {
            guard_active: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            last_shell_click: AtomicU32::new(0),
            hide_popups: AtomicBool::new(true),
            mute_apps: AtomicBool::new(true),
            strict: AtomicBool::new(false),
            allow_release: AtomicBool::new(false),
            all_browsers: AtomicBool::new(false),
            pause_media: AtomicBool::new(true),
            middle_double: AtomicBool::new(false),
            hide_tray: AtomicBool::new(true),
            tray_dirty: AtomicBool::new(true),
            toast_only: AtomicBool::new(false),
            toast_apps: RwLock::new(Arc::new(Vec::new())),
            toast_pass_hwnd: AtomicU64::new(0),
            toast_pass_until: AtomicU32::new(0),
            toast_watch: AtomicU64::new(0),
            toast_moved: AtomicBool::new(false),
            rules: RwLock::new(Arc::new(rules)),
            rules_gen: AtomicU64::new(0),
            shell_classes,
        });
        s.apply_config(config);
        s
    }

    pub fn rules(&self) -> Arc<Rules> {
        self.rules.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn rules_gen(&self) -> u64 {
        self.rules_gen.load(Ordering::Acquire)
    }

    /// core 线程替换规则快照，并递增代次号让钩子/音频线程刷新本地缓存。
    pub fn set_rules(&self, rules: Rules) {
        *self.rules.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(rules);
        self.rules_gen.fetch_add(1, Ordering::Release);
    }

    pub fn is_shell_class(&self, class: &str) -> bool {
        self.shell_classes.iter().any(|c| crate::store::rules::class_matches(c, class))
    }

    /// 配置里能立即生效的开关（只有 core 线程在启动后调用）。
    pub fn apply_config(&self, c: &Config) {
        self.hide_popups.store(c.features.mute_notifications, Ordering::Release);
        self.mute_apps.store(c.features.mute_apps, Ordering::Release);
        self.strict.store(c.strict_mode, Ordering::Release);
        self.pause_media.store(c.features.pause_media, Ordering::Release);
        self.middle_double.store(c.triggers.middle_double, Ordering::Release);
        self.hide_tray.store(c.features.hide_tray_icons, Ordering::Release);
        let apps: Vec<String> = c.features.toast_apps.iter().map(|s| s.trim().to_lowercase()).collect();
        if let Ok(mut w) = self.toast_apps.write() {
            *w = Arc::new(apps);
        }
        self.toast_only.store(c.features.toast_only, Ordering::Release);
    }

    pub fn toast_only(&self) -> bool {
        self.toast_only.load(Ordering::Acquire)
    }

    /// 横幅来源是不是勾选的程序（不区分大小写）。
    pub fn toast_app_selected(&self, sender: &str) -> bool {
        let s = sender.trim().to_lowercase();
        self.toast_apps.read().is_ok_and(|a| a.contains(&s))
    }

    /// 给刚放回的横幅窗口记放行标记，ms 毫秒内快路径不再藏它。
    pub fn pass_toast(&self, hwnd: u64, ms: u32) {
        self.toast_pass_until.store(crate::win::tick32().wrapping_add(ms), Ordering::Release);
        self.toast_pass_hwnd.store(hwnd, Ordering::Release);
    }

    /// 横幅来源线程开始 / 结束盯一个放回去的横幅（0 是结束）。
    pub fn watch_toast(&self, hwnd: u64) {
        self.toast_moved.store(false, Ordering::Release);
        self.toast_watch.store(hwnd, Ordering::Release);
    }

    /// 钩子回调：这个窗口位置变了，是盯着的横幅就做个记号。
    pub fn toast_location_changed(&self, hwnd: u64) {
        if hwnd != 0 && self.toast_watch.load(Ordering::Acquire) == hwnd {
            self.toast_moved.store(true, Ordering::Release);
        }
    }

    /// 横幅来源线程取走「横幅位置变了」的记号。
    pub fn take_toast_moved(&self) -> bool {
        self.toast_moved.swap(false, Ordering::AcqRel)
    }

    /// 快路径：这个横幅窗口现在有放行标记吗。
    pub fn toast_passed(&self, hwnd: u64) -> bool {
        self.toast_pass_hwnd.load(Ordering::Acquire) == hwnd
            && (self.toast_pass_until.load(Ordering::Acquire).wrapping_sub(crate::win::tick32()) as i32) > 0
    }

    pub fn hide_tray(&self) -> bool {
        self.hide_tray.load(Ordering::Acquire)
    }

    /// 请托盘扫描线程重扫（名单程序建了新窗口、资源管理器重启）。
    pub fn mark_tray_dirty(&self) {
        self.tray_dirty.store(true, Ordering::Release);
    }

    /// 托盘扫描线程取走「要重扫」标记。
    pub fn take_tray_dirty(&self) -> bool {
        self.tray_dirty.swap(false, Ordering::AcqRel)
    }

    pub fn pause_media(&self) -> bool {
        self.pause_media.load(Ordering::Acquire)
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

    pub fn allow_release(&self) -> bool {
        self.allow_release.load(Ordering::Acquire)
    }

    pub fn all_browsers(&self) -> bool {
        self.all_browsers.load(Ordering::Acquire)
    }
}

/// 投给 core 线程的事件。
#[derive(Debug)]
pub enum Event {
    /// 交给状态机的输入（共享信号、老板键、游戏模式）
    Input(Input),
    /// 快路径已隐藏一个窗口（钩子线程隐藏后才发，core 负责补记恢复日志）
    FastHidden { rec: WindowRecord, latency_ms: u32 },
    /// 共享中你自己点开的窗口，已放行
    Released { hwnd: u64, exe: String, since_click_ms: u32 },
    /// 放行的窗口被最小化或关闭，已重新隐藏 / 恢复保护
    Rehidden { rec: WindowRecord, closed: bool },
    /// 音频线程完成一轮恢复（或补恢复了之前挂着的待恢复会话）。
    /// pending 是仍留在恢复日志里、等对方程序下次发声建会话时补恢复的路数。
    AudioRestored { unmuted: usize, pending: usize },
    /// 界面改了配置（core 负责存盘、生效）
    Config(Box<Config>),
    /// 托盘右键菜单 / 弹窗「窗口找回」
    Recover,
    /// 意图线程：双击了鼠标中键（同老板键）
    MiddleDouble,
    /// 托盘扫描线程：名单程序现在的托盘图标（有变化才发，整份）
    TrayIcons(Vec<TrayRecord>),
    /// 界面线程：资源管理器重启了（程序会重新加托盘图标）
    TaskbarCreated,
    /// 退出：恢复全部后结束
    Quit,
}

/// core 推给界面的状态快照（托盘状态词、图标颜色、菜单和按钮能不能点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub mode: Mode,
    pub protecting: bool,
    /// 正在共享（含游戏模式下记着的共享）
    pub sharing: bool,
    /// 共享中正在保护：老板键、立即清场、游戏模式都不可用
    pub locked: bool,
}

impl Snapshot {
    pub fn idle() -> Snapshot {
        Snapshot { mode: Mode::Idle, protecting: false, sharing: false, locked: false }
    }

    /// 和共享有关（预警、共享中、未清场）：这时不能主动出任何界面
    pub fn share_like(&self) -> bool {
        self.sharing || matches!(self.mode, Mode::Warning | Mode::Sharing | Mode::Unguarded)
    }

    pub fn game(&self) -> bool {
        self.mode == Mode::Game
    }

    /// 托盘状态词（系统设计「界面层 · 托盘状态词」）。
    pub fn status_word(&self) -> &'static str {
        match self.mode {
            Mode::Idle => "待命",
            Mode::Manual => "已清场",
            Mode::Warning | Mode::Sharing => "共享保护中",
            Mode::Unguarded => "未清场",
            Mode::Game => "游戏模式",
        }
    }
}

/// core 发给界面线程的消息。发完 PostMessage(WM_CORE) 叫醒界面。
#[derive(Debug)]
pub enum UiMsg {
    State(Snapshot),
    /// S4 屏幕提示（只在「窗口找回」完成后，且不在共享中）
    Toast {
        title: String,
        text: String,
    },
}

/// 界面隐藏窗口收的「core 有消息」通知（WM_APP + 1）。
pub const WM_CORE: u32 = 0x8000 + 1;

/// 发给音频线程的指令。
#[derive(Debug)]
pub enum AudioCmd {
    Mute,
    Unmute,
    /// 已清场中名单改了：按新规则当场补静音、取消已不在名单里的程序的静音
    Rules,
    /// 「窗口找回」里有当前没扫到活跃会话的记录：交给音频线程挂着，对方下次发声建会话时当场取消静音
    RestorePending {
        records: Vec<AudioRecord>,
        in_journal: bool,
    },
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_rules_hot_reload_bumps_generation() {
        let cfg = Config::default();
        let mut base = Rules::builtin();
        cfg.apply(&mut base);
        let shared = Shared::new(base.clone(), &cfg);
        assert_eq!(shared.rules_gen(), 0);
        assert!(shared.rules().protected_app_of("QQ.exe").is_some());

        let mut next_cfg = cfg.clone();
        next_cfg.blacklist.insert("qq".into(), false);
        let mut updated = Rules::builtin();
        next_cfg.apply(&mut updated);
        shared.set_rules(updated);

        assert_eq!(shared.rules_gen(), 1);
        assert!(shared.rules().protected_app_of("QQ.exe").is_none());
        assert!(shared.rules().protected_app_of("Weixin.exe").is_some());
    }
}
