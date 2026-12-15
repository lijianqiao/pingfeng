//! 屏风状态机（纯逻辑，不碰 Win32，可单测）。规格见 docs「屏风 系统设计」的「核心状态机与事件」。
//!
//! 5 个状态：待命、预警、共享中、手动保护、暂停。内部由几个标志推导：
//! - sharing：有会议软件正在共享（多个会议同时共享时，全部结束才算结束）
//! - warning：会议软件刚开始抓屏，2 秒内等「共享开始」，等不到就撤销（记一次误触发）
//! - manual：用户按热键手动清场；手动保护期间开始共享，共享结束后回到手动保护
//! - paused：暂停 1 小时。进入暂停立即完整恢复，暂停期间忽略共享检测事件和热键
//!
//! 是否保护 = sharing 或 warning 或 共享结束缓冲期 或 manual（暂停时这些都已清空）。
//! 共享中、预警中按热键无效，避免误恢复。
//! 共享结束后还要再保护 end_grace 毫秒，等会议软件的边框收干净再恢复。
//! 状态机只输出「开始保护 / 结束保护」等指令，具体怎么藏、怎么静音由 runtime 执行。

use std::collections::BTreeSet;

use crate::store::rules::Timing;

/// 给用户看的状态名（日志、以后的托盘）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 待命：没共享，没手动清场
    Idle,
    /// 预警：开始抓屏，已提前清场，等共享开始
    Warning,
    /// 共享中（静默保护）
    Sharing,
    /// 手动保护：热键清场
    Manual,
    /// 已暂停
    Paused,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Idle => "待命",
            Mode::Warning => "预警",
            Mode::Sharing => "共享中",
            Mode::Manual => "手动保护",
            Mode::Paused => "已暂停",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// 会议软件开始抓屏
    CaptureWarn { app: String },
    /// 共享开始（会议软件显示共享边框）
    ShareStart { app: String },
    /// 共享结束（边框隐藏或销毁）
    ShareEnd { app: String },
    /// Ctrl+Alt+H：待命 ↔ 手动保护；共享中、预警中、暂停中无效
    ToggleClear,
    /// 暂停 1 小时 / 继续
    #[allow(dead_code)] // v0.2 托盘菜单「暂停 1 小时」用，目前只有单测用
    TogglePause,
    /// 定时器到点（预警超时、共享结束缓冲、暂停到期）
    Tick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// 开始保护：批量隐藏窗口、静音、打开快路径。silent=共享相关（不得有任何提示）
    Protect {
        silent: bool,
    },
    /// 结束保护：关快路径、逆序恢复窗口、取消静音
    Release,
    SessionStart {
        app: String,
    },
    SessionEnd {
        app: String,
        duration_ms: u64,
    },
    /// 预警后没等到共享开始：误触发（选共享时取消、截图功能也用了抓屏等）
    WarnTimedOut,
    ModeChanged {
        from: Mode,
        to: Mode,
    },
}

#[derive(Debug)]
pub struct Machine {
    timing: Timing,
    sharing: BTreeSet<String>,
    warn_until: Option<u64>,
    end_grace_until: Option<u64>,
    manual: bool,
    paused_until: Option<u64>,
    protecting: bool,
    session: Option<(String, u64)>,
    mode: Mode,
}

impl Machine {
    pub fn new(timing: Timing) -> Machine {
        Machine {
            timing,
            sharing: BTreeSet::new(),
            warn_until: None,
            end_grace_until: None,
            manual: false,
            paused_until: None,
            protecting: false,
            session: None,
            mode: Mode::Idle,
        }
    }

    pub fn protecting(&self) -> bool {
        self.protecting
    }

    #[allow(dead_code)] // 目前只有单测用，v0.2 托盘显示状态时用
    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn sharing(&self) -> bool {
        !self.sharing.is_empty()
    }

    /// 下一个需要喂 Tick 的时刻（毫秒）。
    pub fn next_deadline(&self) -> Option<u64> {
        [self.warn_until, self.end_grace_until, self.paused_until].into_iter().flatten().min()
    }

    fn paused(&self, now: u64) -> bool {
        self.paused_until.is_some_and(|t| now < t)
    }

    fn warning(&self, now: u64) -> bool {
        self.warn_until.is_some_and(|t| now < t)
    }

    fn in_grace(&self, now: u64) -> bool {
        self.end_grace_until.is_some_and(|t| now < t)
    }

    fn compute_mode(&self, now: u64) -> Mode {
        if self.paused(now) {
            Mode::Paused
        } else if self.sharing() {
            Mode::Sharing
        } else if self.manual {
            Mode::Manual
        } else if self.warning(now) {
            Mode::Warning
        } else {
            Mode::Idle
        }
    }

    fn end_session(&mut self, now: u64, out: &mut Vec<Output>) {
        if let Some((first, start)) = self.session.take() {
            out.push(Output::SessionEnd { app: first, duration_ms: now.saturating_sub(start) });
        }
    }

    pub fn handle(&mut self, input: Input, now: u64) -> Vec<Output> {
        let mut out = Vec::new();
        let paused = self.paused(now);
        match input {
            // 暂停期间忽略检测事件
            Input::CaptureWarn { .. } | Input::ShareStart { .. } | Input::ShareEnd { .. } if paused => {}
            Input::CaptureWarn { .. } => {
                if !self.sharing() {
                    self.warn_until = Some(now + self.timing.warn_timeout_ms);
                }
            }
            Input::ShareStart { app } => {
                self.warn_until = None;
                self.end_grace_until = None;
                if self.sharing.insert(app.clone()) && self.session.is_none() {
                    self.session = Some((app.clone(), now));
                    out.push(Output::SessionStart { app });
                }
            }
            Input::ShareEnd { app } => {
                if self.sharing.remove(&app) && self.sharing.is_empty() {
                    if self.protecting {
                        self.end_grace_until = Some(now + self.timing.end_grace_ms);
                    }
                    self.end_session(now, &mut out);
                }
            }
            Input::ToggleClear => {
                // 共享中、预警中、缓冲期、暂停中按热键无效，避免误恢复
                if !paused && !self.sharing() && !self.warning(now) && !self.in_grace(now) {
                    self.manual = !self.manual;
                }
            }
            Input::TogglePause => {
                if paused {
                    self.paused_until = None;
                } else {
                    // 进入暂停：立即完整恢复，丢掉当前的共享、预警和手动保护
                    self.paused_until = Some(now + self.timing.pause_minutes * 60_000);
                    self.manual = false;
                    self.warn_until = None;
                    self.end_grace_until = None;
                    self.sharing.clear();
                    self.end_session(now, &mut out);
                }
            }
            Input::Tick => {}
        }
        // 清掉过期的定时器
        if self.warn_until.is_some_and(|t| now >= t) {
            self.warn_until = None;
            out.push(Output::WarnTimedOut);
        }
        if self.end_grace_until.is_some_and(|t| now >= t) {
            self.end_grace_until = None;
        }
        if self.paused_until.is_some_and(|t| now >= t) {
            self.paused_until = None;
        }

        let share_like = self.sharing() || self.warning(now) || self.in_grace(now);
        let want = share_like || self.manual;
        if want != self.protecting {
            self.protecting = want;
            out.push(if want { Output::Protect { silent: share_like } } else { Output::Release });
        }
        let mode = self.compute_mode(now);
        if mode != self.mode {
            out.push(Output::ModeChanged { from: self.mode, to: mode });
            self.mode = mode;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m() -> Machine {
        Machine::new(Timing::default())
    }
    fn warn() -> Input {
        Input::CaptureWarn { app: "feishu".into() }
    }
    fn start() -> Input {
        Input::ShareStart { app: "feishu".into() }
    }
    fn end() -> Input {
        Input::ShareEnd { app: "feishu".into() }
    }
    fn has(out: &[Output], o: &Output) -> bool {
        out.contains(o)
    }
    const HOUR: u64 = 60 * 60_000;

    #[test]
    fn warn_then_start_then_end_restores_after_grace() {
        let mut s = m();
        let o = s.handle(warn(), 0);
        assert!(has(&o, &Output::Protect { silent: true }));
        assert_eq!(s.mode(), Mode::Warning);
        let o = s.handle(start(), 150);
        assert!(!o.iter().any(|x| matches!(x, Output::Protect { .. })), "预警时已保护，不再重复");
        assert!(has(&o, &Output::SessionStart { app: "feishu".into() }));
        assert_eq!(s.mode(), Mode::Sharing);
        // 远超预警超时，共享仍在，不撤销
        assert!(s.handle(Input::Tick, 5_000).is_empty());
        let o = s.handle(end(), 10_000);
        assert!(has(&o, &Output::SessionEnd { app: "feishu".into(), duration_ms: 9_850 }));
        assert!(s.protecting(), "缓冲期内还保护着");
        assert_eq!(s.next_deadline(), Some(10_150));
        let o = s.handle(Input::Tick, 10_150);
        assert!(has(&o, &Output::Release));
        assert!(!s.protecting());
        assert_eq!(s.mode(), Mode::Idle);
    }

    #[test]
    fn warn_without_start_times_out_as_false_alarm() {
        let mut s = m();
        s.handle(warn(), 0);
        assert_eq!(s.next_deadline(), Some(2_000));
        assert!(s.handle(Input::Tick, 1_999).is_empty());
        let o = s.handle(Input::Tick, 2_000);
        assert!(has(&o, &Output::Release));
        assert!(has(&o, &Output::WarnTimedOut));
    }

    #[test]
    fn start_without_warn_protects() {
        let mut s = m();
        let o = s.handle(start(), 0);
        assert!(has(&o, &Output::Protect { silent: true }));
    }

    #[test]
    fn restart_during_grace_keeps_protecting() {
        let mut s = m();
        s.handle(start(), 0);
        s.handle(end(), 1_000);
        let o = s.handle(start(), 1_050);
        assert!(!o.iter().any(|x| matches!(x, Output::Release | Output::Protect { .. })));
        assert!(s.handle(Input::Tick, 1_200).is_empty());
        assert!(s.protecting());
    }

    #[test]
    fn two_meetings_end_only_when_both_end() {
        let mut s = m();
        s.handle(start(), 0);
        s.handle(Input::ShareStart { app: "zoom".into() }, 10);
        s.handle(end(), 100);
        assert!(s.sharing());
        assert!(s.next_deadline().is_none());
        s.handle(Input::ShareEnd { app: "zoom".into() }, 200);
        assert!(has(&s.handle(Input::Tick, 350), &Output::Release));
    }

    #[test]
    fn pause_during_share_restores_immediately() {
        let mut s = m();
        s.handle(start(), 0);
        let o = s.handle(Input::TogglePause, 1_000);
        assert!(has(&o, &Output::Release), "进入暂停立即完整恢复");
        assert!(has(&o, &Output::SessionEnd { app: "feishu".into(), duration_ms: 1_000 }));
        assert_eq!(s.mode(), Mode::Paused);
        assert!(!s.sharing());
    }

    #[test]
    fn pause_ignores_detection_and_lasts_one_hour() {
        let mut s = m();
        s.handle(Input::TogglePause, 0);
        assert_eq!(s.next_deadline(), Some(HOUR));
        assert!(!s.handle(warn(), 10).iter().any(|x| matches!(x, Output::Protect { .. })));
        assert!(!s.handle(start(), 20).iter().any(|x| matches!(x, Output::Protect { .. })));
        assert_eq!(s.mode(), Mode::Paused);
        // 到期回到待命；暂停期间的共享已被忽略，不会补保护
        let o = s.handle(Input::Tick, HOUR);
        assert!(has(&o, &Output::ModeChanged { from: Mode::Paused, to: Mode::Idle }));
        assert!(!s.protecting());
        // 之后新的共享照常保护
        assert!(has(&s.handle(start(), HOUR + 10), &Output::Protect { silent: true }));
    }

    #[test]
    fn pause_clears_manual_and_resume_works() {
        let mut s = m();
        s.handle(Input::ToggleClear, 0);
        assert!(has(&s.handle(Input::TogglePause, 10), &Output::Release));
        assert!(s.handle(Input::ToggleClear, 20).is_empty(), "暂停中热键无效");
        let o = s.handle(Input::TogglePause, 30);
        assert!(has(&o, &Output::ModeChanged { from: Mode::Paused, to: Mode::Idle }));
        assert!(!s.protecting());
    }

    #[test]
    fn hotkey_outside_share_is_manual_clear() {
        let mut s = m();
        assert!(has(&s.handle(Input::ToggleClear, 0), &Output::Protect { silent: false }));
        assert_eq!(s.mode(), Mode::Manual);
        assert!(has(&s.handle(Input::ToggleClear, 10), &Output::Release));
    }

    #[test]
    fn hotkey_during_share_or_warn_is_ignored() {
        let mut s = m();
        s.handle(warn(), 0);
        assert!(s.handle(Input::ToggleClear, 10).is_empty());
        s.handle(start(), 20);
        assert!(s.handle(Input::ToggleClear, 30).is_empty());
        assert!(s.protecting());
        s.handle(end(), 40);
        assert!(s.handle(Input::ToggleClear, 50).is_empty(), "缓冲期也无效");
    }

    #[test]
    fn manual_clear_survives_share_end() {
        let mut s = m();
        s.handle(Input::ToggleClear, 0);
        s.handle(start(), 10);
        s.handle(end(), 20);
        assert!(s.handle(Input::Tick, 500).is_empty());
        assert!(s.protecting());
        assert_eq!(s.mode(), Mode::Manual);
    }

    #[test]
    fn duplicate_start_is_one_session() {
        let mut s = m();
        let a = s.handle(start(), 0);
        let b = s.handle(start(), 10);
        assert!(has(&a, &Output::SessionStart { app: "feishu".into() }));
        assert!(b.is_empty());
    }
}
