//! 屏风状态机（纯逻辑，不碰 Win32，可单测）。规格见 docs「屏风 系统设计」的「核心状态机与事件」。
//!
//! 4 个状态：待命、已清场（手动清场）、预警、共享中（含「未清场」），另有一个游戏模式开关。内部由几个标志推导：
//! - sharing：正在共享的会议软件，以及开始时它算不算「受保护」（共享自动清场开着、会议软件开关开着）。
//!   多个会议同时共享时，全部结束才算结束。开关改了只影响之后开始的共享
//! - warning：受保护的会议软件刚开始抓屏，2 秒内等「共享开始」，等不到就撤销（记一次误触发）
//! - manual：老板键 / 托盘「立即清场」清场；已清场期间开始共享，共享结束后回到已清场
//! - game：游戏模式。打开时正在清场就先完整恢复；之后所有触发都不处理，但照样记下共享。
//!   共享中正在保护时不接受打开
//!
//! 是否保护 = 受保护的共享 或 warning 或 共享结束缓冲期 或 manual。
//! 共享中正在保护时按老板键无效（避免误恢复）；「未清场」时按老板键只能清场。
//! 共享结束后还要再保护 end_grace 毫秒，等会议软件的边框收干净再恢复。
//! 状态机只输出「开始保护 / 结束保护」等指令，具体怎么藏、怎么静音由 runtime 执行。

use std::collections::{BTreeMap, BTreeSet};

use crate::store::rules::Timing;

/// 给用户看的状态（日志、托盘状态词）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 待命：没共享，没清场
    Idle,
    /// 预警：开始抓屏，已提前清场，等共享开始
    Warning,
    /// 共享中，正在保护
    Sharing,
    /// 共享中但没在保护：共享自动清场或这个会议软件被关掉
    Unguarded,
    /// 已清场：老板键清场，没在共享
    Manual,
    /// 游戏模式：所有触发都不处理
    Game,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Idle => "待命",
            Mode::Warning => "预警",
            Mode::Sharing => "共享中",
            Mode::Unguarded => "未清场",
            Mode::Manual => "已清场",
            Mode::Game => "游戏模式",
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
    /// 老板键 / 双击中键 / 托盘「立即清场」：待命 ↔ 已清场；共享中正在保护时无效，「未清场」时只能清场
    ToggleClear,
    /// 离开电脑：只清场，不恢复；已在保护中不做任何事
    Clear,
    /// 托盘「游戏模式」勾上 / 去掉
    SetGameMode(bool),
    /// 不自动清场的会议软件（只影响之后开始的共享）
    SetDisabledMeetings(BTreeSet<String>),
    /// 定时器到点（预警超时、共享结束缓冲）
    Tick,
    /// 逃生口：共享中正在保护时 3 秒内连按 3 次老板键，或看门狗的应急热键。
    /// 不管现在什么状态，丢掉共享、预警、缓冲和已清场，立即结束保护（系统设计「可靠性与边界情况 · 逃生口」）
    ForceRelease,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// 开始保护：批量隐藏窗口、静音、打开快路径。silent=共享触发的（不切程序、不出任何提示）
    Protect {
        silent: bool,
    },
    /// 结束保护：关快路径、逆序恢复窗口、取消静音。focus=老板键恢复（把清场前最前面的窗口放回最前面）
    Release {
        focus: bool,
    },
    SessionStart {
        app: String,
    },
    /// 一次共享结束。protected：这次共享期间有没有保护过
    SessionEnd {
        app: String,
        duration_ms: u64,
        protected: bool,
    },
    /// 预警后没等到共享开始：误触发（选共享时取消、截图功能也用了抓屏等）
    WarnTimedOut,
    ModeChanged {
        from: Mode,
        to: Mode,
    },
}

#[derive(Debug)]
struct Session {
    app: String,
    start: u64,
    protected: bool,
}

#[derive(Debug)]
pub struct Machine {
    timing: Timing,
    /// 正在共享的会议软件 -> 开始时是否受保护（会议软件开关开着）
    sharing: BTreeMap<String, bool>,
    disabled: BTreeSet<String>,
    warn_until: Option<u64>,
    end_grace_until: Option<u64>,
    manual: bool,
    game: bool,
    protecting: bool,
    session: Option<Session>,
    mode: Mode,
}

impl Machine {
    pub fn new(timing: Timing) -> Machine {
        Machine {
            timing,
            sharing: BTreeMap::new(),
            disabled: BTreeSet::new(),
            warn_until: None,
            end_grace_until: None,
            manual: false,
            game: false,
            protecting: false,
            session: None,
            mode: Mode::Idle,
        }
    }

    pub fn protecting(&self) -> bool {
        self.protecting
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn sharing(&self) -> bool {
        !self.sharing.is_empty()
    }

    pub fn game(&self) -> bool {
        self.game
    }

    /// 下一个需要喂 Tick 的时刻（毫秒）。
    pub fn next_deadline(&self) -> Option<u64> {
        [self.warn_until, self.end_grace_until].into_iter().flatten().min()
    }

    fn warning(&self, now: u64) -> bool {
        self.warn_until.is_some_and(|t| now < t)
    }

    fn in_grace(&self, now: u64) -> bool {
        self.end_grace_until.is_some_and(|t| now < t)
    }

    /// 和共享有关（共享中、预警中、共享结束缓冲中）
    pub fn share_like(&self, now: u64) -> bool {
        self.sharing() || self.warning(now) || self.in_grace(now)
    }

    /// 共享中正在保护：这时按老板键不起作用（避免误恢复），也不能打开游戏模式
    pub fn clear_locked(&self, now: u64) -> bool {
        self.share_like(now) && self.protecting
    }

    /// 有受保护的共享：不在游戏模式，且至少一个正在共享的会议软件开始时开关是开的。
    fn guarded(&self) -> bool {
        !self.game && self.sharing.values().any(|&g| g)
    }

    fn compute_mode(&self, now: u64) -> Mode {
        if self.game {
            Mode::Game
        } else if self.sharing() {
            if self.protecting { Mode::Sharing } else { Mode::Unguarded }
        } else if self.manual {
            Mode::Manual
        } else if self.warning(now) {
            Mode::Warning
        } else {
            Mode::Idle
        }
    }

    fn end_session(&mut self, now: u64, out: &mut Vec<Output>) {
        if let Some(s) = self.session.take() {
            out.push(Output::SessionEnd {
                app: s.app,
                duration_ms: now.saturating_sub(s.start),
                protected: s.protected,
            });
        }
    }

    pub fn handle(&mut self, input: Input, now: u64) -> Vec<Output> {
        let mut out = Vec::new();
        let was_guarded = self.guarded();
        let by_toggle = input == Input::ToggleClear;
        match input {
            Input::CaptureWarn { app } => {
                if !self.game && !self.disabled.contains(&app) && !was_guarded {
                    self.warn_until = Some(now + self.timing.warn_timeout_ms);
                }
            }
            Input::ShareStart { app } => {
                let guarded = !self.disabled.contains(&app);
                if guarded && !self.game {
                    self.warn_until = None;
                    self.end_grace_until = None;
                }
                if !self.sharing.contains_key(&app) {
                    self.sharing.insert(app.clone(), guarded);
                    if self.session.is_none() {
                        self.session = Some(Session { app: app.clone(), start: now, protected: false });
                        out.push(Output::SessionStart { app });
                    }
                }
            }
            Input::ShareEnd { app } => {
                if self.sharing.remove(&app).is_some() {
                    if was_guarded && !self.guarded() && self.protecting {
                        self.end_grace_until = Some(now + self.timing.end_grace_ms);
                    }
                    if self.sharing.is_empty() {
                        self.end_session(now, &mut out);
                    }
                }
            }
            Input::ToggleClear => {
                if self.game {
                    // 游戏模式：所有触发都不处理
                } else if !self.share_like(now) {
                    self.manual = !self.manual;
                } else if !self.protecting {
                    // 「未清场」：只能清场，共享结束后按已清场处理
                    self.manual = true;
                }
                // 共享中正在保护：无效，避免误恢复
            }
            Input::Clear => {
                if !self.game && !self.protecting {
                    self.manual = true;
                }
            }
            Input::SetGameMode(on) => {
                if on && !self.game && !self.clear_locked(now) {
                    // 打开游戏模式：正在清场就完整恢复，丢掉预警和缓冲；共享照样记着
                    self.game = true;
                    self.manual = false;
                    self.warn_until = None;
                    self.end_grace_until = None;
                } else if !on {
                    self.game = false;
                }
            }
            Input::SetDisabledMeetings(set) => self.disabled = set,
            Input::Tick => {}
            Input::ForceRelease => {
                self.sharing.clear();
                self.warn_until = None;
                self.end_grace_until = None;
                self.manual = false;
                self.end_session(now, &mut out);
            }
        }
        // 清掉过期的定时器
        if self.warn_until.is_some_and(|t| now >= t) {
            self.warn_until = None;
            out.push(Output::WarnTimedOut);
        }
        if self.end_grace_until.is_some_and(|t| now >= t) {
            self.end_grace_until = None;
        }

        let share_like = self.share_like(now);
        let want = self.guarded() || self.warning(now) || self.in_grace(now) || self.manual;
        if want != self.protecting {
            self.protecting = want;
            out.push(if want { Output::Protect { silent: share_like } } else { Output::Release { focus: by_toggle } });
        }
        if self.protecting
            && let Some(s) = self.session.as_mut()
        {
            s.protected = true;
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
    fn protects(out: &[Output]) -> bool {
        out.iter().any(|x| matches!(x, Output::Protect { .. }))
    }
    #[test]
    fn force_release_ends_everything() {
        let mut s = m();
        s.handle(start(), 0);
        assert!(s.clear_locked(10));
        let o = s.handle(Input::ToggleClear, 10);
        assert!(!o.iter().any(|x| matches!(x, Output::Release { .. })), "共享保护中老板键无效");
        let o = s.handle(Input::ForceRelease, 20);
        assert!(o.iter().any(|x| matches!(x, Output::Release { .. })));
        assert!(o.iter().any(|x| matches!(x, Output::SessionEnd { .. })));
        assert!(!s.protecting() && !s.sharing());
        assert_eq!(s.mode(), Mode::Idle);
        // 之后边框的结束事件对不上任何共享，忽略
        assert!(s.handle(end(), 30).is_empty());
    }

    const AUTO: Output = Output::Release { focus: false };
    const BY_KEY: Output = Output::Release { focus: true };

    #[test]
    fn warn_then_start_then_end_restores_after_grace() {
        let mut s = m();
        let o = s.handle(warn(), 0);
        assert!(has(&o, &Output::Protect { silent: true }));
        assert_eq!(s.mode(), Mode::Warning);
        let o = s.handle(start(), 150);
        assert!(!protects(&o), "预警时已保护，不再重复");
        assert!(has(&o, &Output::SessionStart { app: "feishu".into() }));
        assert_eq!(s.mode(), Mode::Sharing);
        // 远超预警超时，共享仍在，不撤销
        assert!(s.handle(Input::Tick, 5_000).is_empty());
        let o = s.handle(end(), 10_000);
        assert!(has(&o, &Output::SessionEnd { app: "feishu".into(), duration_ms: 9_850, protected: true }));
        assert!(s.protecting(), "缓冲期内还保护着");
        assert_eq!(s.next_deadline(), Some(10_150));
        let o = s.handle(Input::Tick, 10_150);
        assert!(has(&o, &AUTO), "共享结束的恢复不抢焦点");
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
        assert!(has(&o, &AUTO));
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
        assert!(!o.iter().any(|x| matches!(x, Output::Release { .. } | Output::Protect { .. })));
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
        assert!(has(&s.handle(Input::Tick, 350), &AUTO));
    }

    #[test]
    fn unguarded_share_hotkey_only_clears() {
        let mut s = m();
        s.handle(Input::SetDisabledMeetings(["feishu".to_string()].into()), 0);
        s.handle(start(), 10);
        assert_eq!(s.mode(), Mode::Unguarded);
        let o = s.handle(Input::ToggleClear, 20);
        assert!(has(&o, &Output::Protect { silent: true }), "未清场时按老板键开始保护，不切程序");
        assert_eq!(s.mode(), Mode::Sharing);
        assert!(s.clear_locked(30));
        assert!(s.handle(Input::ToggleClear, 30).is_empty(), "开始保护后按老板键无效");
        s.handle(end(), 40);
        assert_eq!(s.mode(), Mode::Manual, "共享结束后按已清场处理");
        assert!(s.protecting());
        assert!(has(&s.handle(Input::ToggleClear, 50), &BY_KEY));
    }

    #[test]
    fn away_only_clears() {
        let mut s = m();
        let o = s.handle(Input::Clear, 0);
        assert!(has(&o, &Output::Protect { silent: false }), "待命时清场，按老板键清场处理（会切程序）");
        assert_eq!(s.mode(), Mode::Manual);
        assert!(s.handle(Input::Clear, 10).is_empty(), "已清场时再触发不做任何事，也不恢复");
        assert!(s.protecting());
        // 共享中正在保护：不做任何事
        let mut s = m();
        s.handle(warn(), 0);
        s.handle(start(), 100);
        assert!(s.handle(Input::Clear, 200).is_empty());
        s.handle(end(), 300);
        s.handle(Input::Tick, 1_000);
        assert_eq!(s.mode(), Mode::Idle, "离开没有把共享的保护变成已清场");
        // 「未清场」：清场
        let mut s = m();
        s.handle(Input::SetDisabledMeetings(["feishu".to_string()].into()), 0);
        s.handle(start(), 10);
        assert!(has(&s.handle(Input::Clear, 20), &Output::Protect { silent: true }));
        // 游戏模式：不处理
        let mut s = m();
        s.handle(Input::SetGameMode(true), 0);
        assert!(s.handle(Input::Clear, 10).is_empty());
        assert!(!s.protecting());
    }

    #[test]
    fn disabled_meeting_is_unguarded() {
        let mut s = m();
        s.handle(Input::SetDisabledMeetings(["feishu".to_string()].into()), 0);
        assert!(!protects(&s.handle(warn(), 10)));
        s.handle(start(), 20);
        assert_eq!(s.mode(), Mode::Unguarded);
        assert!(!s.protecting());
        // 共享中把开关打开，不影响这次共享
        s.handle(Input::SetDisabledMeetings(BTreeSet::new()), 30);
        assert!(!s.protecting());
        let o = s.handle(end(), 40);
        assert!(has(&o, &Output::SessionEnd { app: "feishu".into(), duration_ms: 20, protected: false }));
        // 下一次共享照常保护
        assert!(has(&s.handle(start(), 50), &Output::Protect { silent: true }));
    }

    #[test]
    fn hotkey_outside_share_is_manual_clear() {
        let mut s = m();
        assert!(has(&s.handle(Input::ToggleClear, 0), &Output::Protect { silent: false }));
        assert_eq!(s.mode(), Mode::Manual);
        assert!(has(&s.handle(Input::ToggleClear, 10), &BY_KEY), "老板键恢复要放回焦点");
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

    #[test]
    fn game_mode_ignores_all_triggers() {
        let mut s = m();
        let o = s.handle(Input::SetGameMode(true), 0);
        assert!(has(&o, &Output::ModeChanged { from: Mode::Idle, to: Mode::Game }));
        assert!(s.handle(Input::ToggleClear, 10).iter().all(|x| !matches!(x, Output::Protect { .. })));
        assert!(!protects(&s.handle(warn(), 20)));
        assert!(!protects(&s.handle(start(), 30)));
        assert_eq!(s.mode(), Mode::Game);
        assert!(!s.protecting());
        let o = s.handle(end(), 40);
        assert!(has(&o, &Output::SessionEnd { app: "feishu".into(), duration_ms: 10, protected: false }));
        // 关掉游戏模式回到待命，老板键照常
        let o = s.handle(Input::SetGameMode(false), 50);
        assert!(has(&o, &Output::ModeChanged { from: Mode::Game, to: Mode::Idle }));
        assert!(has(&s.handle(Input::ToggleClear, 60), &Output::Protect { silent: false }));
    }

    #[test]
    fn game_mode_restores_manual_clear_first() {
        let mut s = m();
        s.handle(Input::ToggleClear, 0);
        let o = s.handle(Input::SetGameMode(true), 10);
        assert!(has(&o, &AUTO), "勾上时正在清场，先完整恢复");
        assert_eq!(s.mode(), Mode::Game);
        // 关掉后不会自己回到已清场
        s.handle(Input::SetGameMode(false), 20);
        assert!(!s.protecting());
        assert_eq!(s.mode(), Mode::Idle);
    }

    #[test]
    fn game_mode_refused_while_share_protecting() {
        let mut s = m();
        s.handle(start(), 0);
        assert!(s.handle(Input::SetGameMode(true), 10).is_empty());
        assert!(!s.game());
        assert!(s.protecting());
        // 「未清场」的共享里可以打开，共享照样记着
        let mut s = m();
        s.handle(Input::SetDisabledMeetings(["feishu".to_string()].into()), 0);
        s.handle(start(), 10);
        s.handle(Input::SetGameMode(true), 20);
        assert_eq!(s.mode(), Mode::Game);
        assert!(s.sharing());
    }

    #[test]
    fn leaving_game_mode_during_guarded_share_protects() {
        let mut s = m();
        s.handle(Input::SetGameMode(true), 0);
        s.handle(start(), 10);
        let o = s.handle(Input::SetGameMode(false), 20);
        assert!(has(&o, &Output::Protect { silent: true }), "回到原来的状态：受保护的共享照常清场");
        assert_eq!(s.mode(), Mode::Sharing);
    }
}
