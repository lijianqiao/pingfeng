//! core 线程：唯一能改运行状态的地方。
//!
//! 收所有线程投来的事件，交给状态机，按状态机的输出执行：
//! - 开始保护：记下最前面的窗口，先让音频线程静音（并行），打开快路径，再批量「写恢复日志 → 隐藏」
//!   桌面图标、现有窗口和名单程序的托盘图标；老板键清场的再切到「清场后切到」的程序。
//! - 快路径隐藏了窗口：补记恢复日志，记进待恢复列表。
//! - 托盘扫描线程报来名单程序的托盘图标：保护中新出现的当场藏，不该藏的放回；保护中每 2 秒再藏一遍
//!   （程序自己删了重加图标、资源管理器重启都会让图标冒出来）。
//! - 结束保护：先关快路径，再让音频线程取消静音，然后按隐藏的逆序恢复窗口，再放回托盘图标，最后桌面图标；
//!   共享中放行过的窗口不挪位置，只显示出来。弹窗、托盘预览、系统通知横幅只藏不恢复。
//!   老板键恢复时，清场那一刻最前面的窗口如果是我们藏的，放回最前面并给焦点。
//! - 窗口和声音都恢复完，归档恢复日志。
//! - 界面改了配置：存盘，能立即生效的开关立即生效；状态变了把快照推给界面。
//! - 清场和恢复不出任何提示（静默原则）；只有「窗口找回」完成后出 S4 屏幕提示，共享中也不出。
//!
//! 定时器（预警超时、共享结束缓冲）靠 recv_timeout 到点喂 Tick。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW};

use super::away::Away;
use super::machine::{Input, Machine, Mode, Output};
use super::{AudioCmd, Event, Shared, Snapshot, UiMsg, WM_CORE};
use crate::guard::window::{self, RestoreResult};
use crate::guard::{desktop, tray};
use crate::muter::{self, media::Media};
use crate::store::config::Config;
use crate::store::journal::{self, Entry, Journal, KEEP_DONE, TrayRecord, WindowKind, WindowRecord};
use crate::store::rules::Rules;
use crate::win::{
    self,
    process::{self, Classifier},
};

/// 往界面线程发消息：先放进 channel，再 PostMessage 叫醒界面的隐藏窗口。
pub struct UiLink {
    pub tx: Sender<UiMsg>,
    pub hwnd: u64,
}

impl UiLink {
    fn send(&self, msg: UiMsg) {
        if self.tx.send(msg).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(win::hwnd_of(self.hwnd)), WM_CORE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// 本轮保护的计数，结束时打一行日志。
#[derive(Default)]
struct Stats {
    windows: usize,
    popups: usize,
    toasts: usize,
    released: usize,
    rehidden: usize,
    /// 本轮快路径每次从事件到隐藏的毫秒数（结束保护时汇总成一行日志，和基线对比用）
    fast_ms: Vec<u32>,
}

impl Stats {
    /// 快路径延迟汇总：次数、中位数、最大。
    fn fast_summary(&self) -> String {
        if self.fast_ms.is_empty() {
            return "快路径没有出手".into();
        }
        let mut v = self.fast_ms.clone();
        v.sort_unstable();
        format!("快路径 {} 次，延迟中位 {} ms、最大 {} ms", v.len(), v[v.len() / 2], v[v.len() - 1])
    }
}

pub struct Runtime {
    shared: Arc<Shared>,
    /// 横幅来源线程：「只藏勾选的程序」时把藏掉的系统通知横幅交给它
    toast: Sender<u64>,
    machine: Machine,
    journal: Journal,
    classifier: Classifier,
    audio: Sender<AudioCmd>,
    /// 待恢复的窗口（含桌面图标层），按隐藏顺序
    hidden: Vec<WindowRecord>,
    /// 本轮放行过的窗口
    released: HashSet<u64>,
    /// 清场那一刻最前面的窗口（老板键恢复时如果是我们藏的，放回最前面）
    focus_hwnd: Option<u64>,
    /// 已让音频线程取消静音，还没收到回执
    audio_pending: bool,
    /// 恢复日志里还有几路声音因对方暂无音频会话而留待下次发声补恢复（> 0 时不归档清空日志）
    audio_deferred: usize,
    stats: Stats,
    /// 启动时读到的基础规则（内置或本地 rules.json，用来套 config 重新生成规则）
    base_rules: Rules,
    /// 共享保护期间改了名单或关键词：本轮不动，等 release 之后再换新规则
    pending_rules: bool,
    config: Config,
    config_path: PathBuf,
    ui: UiLink,
    last_snapshot: Option<Snapshot>,
    away: Away,
    /// 下一次看离开计时的时刻（now_ms）
    away_next: u64,
    /// 离开计时用：有没有正在播放的音视频
    media: Media,
    /// 托盘扫描线程最近报来的名单程序托盘图标
    tray_known: Vec<TrayRecord>,
    /// 本轮藏起来的托盘图标
    tray_hidden: Vec<TrayRecord>,
    /// 本轮要不要藏托盘图标（开始保护时按开关定；已清场中改开关当场改）
    tray_on: bool,
    /// 下一次再藏一遍托盘图标的时刻（now_ms）
    tray_next: Option<u64>,
    /// 恢复时所在程序未响应、这次没动的窗口（仍记在恢复日志里），稍后重试
    hung: Vec<WindowRecord>,
    /// 下一次重试未响应窗口的时刻（now_ms）
    hung_next: Option<u64>,
    /// 共享保护中按老板键的时刻（逃生口：3 秒内连按 3 次强制恢复）
    locked_presses: Vec<u64>,
    /// 下一次给看门狗跳心跳的时刻（now_ms）
    beat_next: u64,
}

/// 多久给看门狗跳一次心跳
const BEAT_MS: u64 = 1_000;

/// 逃生口：多少毫秒内连按几次老板键
const ESCAPE_WINDOW_MS: u64 = 3_000;
const ESCAPE_PRESSES: usize = 3;

/// 「窗口找回」最多用多久以前的归档（打磨方案 B13）
const RECOVER_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

/// 多久重试一次恢复未响应的窗口
const HUNG_RETRY_MS: u64 = 2_000;

/// 保护中多久再藏一遍托盘图标
const TRAY_REASSERT_MS: u64 = 2_000;

/// 离开计时多久看一次
const AWAY_POLL_MS: u64 = 1_000;

impl Runtime {
    /// 打不开恢复日志就不启动：没有日志不能动别人的窗口。
    pub fn new(
        shared: Arc<Shared>,
        base_rules: Rules,
        audio: Sender<AudioCmd>,
        journal_path: &Path,
        config: Config,
        config_path: PathBuf,
        ui: UiLink,
    ) -> std::io::Result<Runtime> {
        let rules = shared.rules();
        let mut machine = Machine::new(rules.timing.clone());
        machine.handle(Input::SetDisabledMeetings(config.disabled_meetings(&rules)), win::now_ms());
        // 横幅来源线程：core 退出丢掉发送端后它自己结束
        let (toast, _) = crate::guard::toast_check::spawn(shared.clone())?;
        Ok(Runtime {
            toast,
            machine,
            journal: Journal::open(journal_path)?,
            classifier: Classifier::new(rules),
            shared,
            base_rules,
            pending_rules: false,
            audio,
            hidden: Vec::new(),
            released: HashSet::new(),
            focus_hwnd: None,
            audio_pending: false,
            audio_deferred: 0,
            stats: Stats::default(),
            config,
            config_path,
            ui,
            last_snapshot: None,
            away: Away::default(),
            away_next: 0,
            media: Media::default(),
            tray_known: Vec::new(),
            tray_hidden: Vec::new(),
            tray_on: false,
            tray_next: None,
            hung: Vec::new(),
            hung_next: None,
            locked_presses: Vec::new(),
            beat_next: 0,
        })
    }

    /// 启动恢复时有暂未能当场取消静音的记录：在对方发声补恢复完之前暂不归档清空日志。
    pub fn with_deferred_audio(mut self, count: usize) -> Self {
        self.audio_deferred = count;
        self
    }

    pub fn run(mut self, rx: Receiver<Event>) {
        // 离开计时要查系统媒体会话（WinRT），本线程用 MTA
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            tracing::warn!("core 线程 COM 初始化失败，离开计时将不看是否正在播放：{e}");
        }
        self.push_snapshot();
        loop {
            let ev = match self.next_deadline() {
                Some(t) => rx.recv_timeout(Duration::from_millis(t.saturating_sub(win::now_ms()))),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match ev {
                Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(ev) => self.on_event(ev),
                Err(RecvTimeoutError::Timeout) => {
                    if self.machine.next_deadline().is_some_and(|t| t <= win::now_ms()) {
                        self.feed(Input::Tick);
                    }
                }
            }
            self.poll_triggers();
        }
        self.shutdown(&rx);
    }

    /// 最近的定时器：状态机的、离开计时的、再藏托盘图标的。
    fn next_deadline(&self) -> Option<u64> {
        let away = self.config.triggers.away.then_some(self.away_next);
        [self.machine.next_deadline(), away, self.tray_next, self.hung_next, Some(self.beat_next)]
            .into_iter()
            .flatten()
            .min()
    }

    /// 离开电脑：到点就清场（只清场，不恢复）。保护中到点再藏一遍托盘图标。
    fn poll_triggers(&mut self) {
        let now = win::now_ms();
        if now >= self.beat_next {
            win::heartbeat::beat(now);
            self.beat_next = now + BEAT_MS;
        }
        if self.hung_next.is_some_and(|t| now >= t) {
            self.retry_hung();
        }
        if self.tray_next.is_some_and(|t| now >= t) {
            if self.machine.protecting() && !self.tray_hidden.is_empty() {
                for t in &self.tray_hidden {
                    tray::set_hidden(t, true);
                }
                self.tray_next = Some(now + TRAY_REASSERT_MS);
            } else {
                self.tray_next = None;
            }
        }
        if self.config.triggers.away && now >= self.away_next {
            self.away_next = now + AWAY_POLL_MS;
            let Some(last) = win::idle::last_input_tick() else { return };
            let idle = win::tick32().wrapping_sub(last);
            let can_clear = !self.machine.protecting() && !self.machine.game();
            let threshold = self.config.triggers.away_ms();
            let media = &mut self.media;
            let busy = || {
                let why = if win::idle::session_locked() {
                    Some("锁屏")
                } else if win::idle::fullscreen_busy() {
                    Some("全屏或演示中")
                } else if media.playing() {
                    Some("正在播放音视频")
                } else {
                    None
                };
                if let Some(w) = why {
                    tracing::debug!("{w}，这次不算离开");
                }
                why.is_some()
            };
            if self.away.check(last, idle, threshold, can_clear, busy) {
                self.clear_by(&format!("离开电脑 {} 分钟", threshold / 60_000));
            }
        }
    }

    /// 重试恢复上次因为程序未响应没动的窗口（保护中不动，等结束保护）。
    fn retry_hung(&mut self) {
        self.hung_next = None;
        if self.machine.protecting() || self.hung.is_empty() {
            return;
        }
        for rec in std::mem::take(&mut self.hung) {
            match window::restore(&rec) {
                RestoreResult::Hung => self.hung.push(rec),
                r => {
                    tracing::info!("{}（0x{:X}）恢复响应了，补恢复：{r:?}", rec.exe, rec.hwnd);
                    self.append(&Entry::RestoredWindow { hwnd: rec.hwnd });
                }
            }
        }
        if self.hung.is_empty() {
            self.clear_journal_if_done();
        } else {
            self.hung_next = Some(win::now_ms() + HUNG_RETRY_MS);
        }
    }

    /// 离开触发的清场。已在保护中、游戏模式中不做任何事。
    fn clear_by(&mut self, why: &str) {
        if self.machine.game() {
            tracing::info!("{why}，游戏模式中不清场");
        } else if self.machine.protecting() {
            tracing::debug!("{why}，已在保护中");
        } else {
            tracing::info!("{why}，清场");
            self.feed(Input::Clear);
        }
    }

    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Input(input) => self.feed(input),
            Event::FastHidden { rec, latency_ms } => {
                tracing::info!(
                    "快路径隐藏 {} \"{}\"（{:?}），事件到隐藏 {latency_ms} ms",
                    rec.exe,
                    rec.class,
                    rec.kind
                );
                self.stats.fast_ms.push(latency_ms);
                self.after_fast_hide(rec);
            }
            Event::Released { hwnd, exe, since_click_ms } => {
                tracing::info!("放行 {exe}（0x{hwnd:X}）：点任务栏/托盘后 {since_click_ms} ms 出现，视为你自己打开");
                self.released.insert(hwnd);
                self.stats.released += 1;
            }
            Event::Rehidden { rec, closed } => {
                if closed {
                    // 放行的窗口被你关掉了：不再恢复它
                    tracing::info!("放行的 {}（0x{:X}）已关闭，恢复保护", rec.exe, rec.hwnd);
                    self.hidden.retain(|r| r.hwnd != rec.hwnd);
                    self.append(&Entry::RestoredWindow { hwnd: rec.hwnd });
                } else {
                    tracing::info!(
                        "放行的 {}（0x{:X}）已最小化或没被你点开（没成为前台），重新隐藏",
                        rec.exe,
                        rec.hwnd
                    );
                    self.released.remove(&rec.hwnd);
                    self.stats.rehidden += 1;
                    self.after_fast_hide(rec);
                }
            }
            Event::AudioRestored { unmuted, pending } => {
                if pending > 0 {
                    tracing::info!("声音已恢复 {unmuted} 路，另有 {pending} 路会话暂不可用，等下次发声时补恢复");
                } else {
                    tracing::info!("声音已恢复 {unmuted} 路");
                }
                self.audio_pending = false;
                self.audio_deferred = pending;
                self.clear_journal_if_done();
            }
            Event::Config(c) => self.set_config(*c),
            Event::Recover => self.recover(),
            Event::MiddleDouble => {
                tracing::info!("双击中键");
                self.feed(Input::ToggleClear);
            }
            Event::TrayIcons(list) => {
                self.tray_known = list;
                if self.machine.protecting() {
                    let (hid, shown) = self.sync_trays();
                    if hid + shown > 0 {
                        tracing::info!("保护中托盘图标有变化：新藏 {hid} 个，放回 {shown} 个");
                    }
                }
            }
            Event::TaskbarCreated => {
                self.shared.mark_tray_dirty();
                if self.machine.protecting() && !self.tray_hidden.is_empty() {
                    tracing::info!("资源管理器重启了，1 秒后把名单程序的托盘图标再藏一遍");
                    self.tray_next = Some(win::now_ms() + 1_000);
                }
            }
            Event::Quit => {}
        }
    }

    fn feed(&mut self, input: Input) {
        let now = win::now_ms();
        if input != Input::Tick {
            tracing::info!("输入：{input:?}");
        }
        if self.machine.clear_locked(now) {
            // 只写日志，屏幕上什么都不显示（静默原则）
            match input {
                Input::ToggleClear => {
                    self.locked_presses.retain(|&t| now.saturating_sub(t) < ESCAPE_WINDOW_MS);
                    self.locked_presses.push(now);
                    if self.locked_presses.len() >= ESCAPE_PRESSES {
                        self.locked_presses.clear();
                        tracing::warn!("共享保护中 3 秒内连按 3 次老板键：强制结束保护（逃生口）");
                        self.feed(Input::ForceRelease);
                        return;
                    }
                    tracing::info!("共享中已在保护，清场 / 恢复不起作用（3 秒内连按 3 次可强制恢复）");
                }
                Input::SetGameMode(true) => tracing::info!("共享中已在保护，不能打开游戏模式"),
                _ => {}
            }
        } else if input == Input::ToggleClear && self.machine.game() {
            tracing::info!("游戏模式中，清场 / 恢复不起作用");
        }
        let forced = input == Input::ForceRelease;
        for out in self.machine.handle(input, now) {
            match out {
                Output::Protect { silent } => self.protect(silent),
                Output::Release { focus } => self.release(focus),
                Output::SessionStart { app } => tracing::info!("★ 共享开始：{app}"),
                Output::SessionEnd { app, duration_ms, protected } => tracing::info!(
                    "★ 共享结束：{app}，时长 {:.1} 秒{}",
                    duration_ms as f64 / 1000.0,
                    if protected { "" } else { "（全程未清场）" }
                ),
                Output::WarnTimedOut => tracing::info!("预警后没等到共享开始，撤销清场（记一次误触发）"),
                Output::ModeChanged { from, to } => tracing::info!("状态：{} → {}", from.label(), to.label()),
            }
        }
        if forced {
            // 强制恢复做完了（看门狗的应急热键或逃生口）：快路径可以照常工作了
            win::heartbeat::clear_forced();
        }
        // 放行只在共享中（已清场时不放行）
        self.shared.allow_release.store(self.machine.share_like(win::now_ms()), Ordering::Release);
        self.push_snapshot();
    }

    /// 发 S4 屏幕提示。共享相关时不发（静默原则）。
    fn toast(&self, title: &str, text: String) {
        if self.machine.share_like(win::now_ms()) {
            return;
        }
        self.ui.send(UiMsg::Toast { title: title.into(), text });
    }

    /// 状态有变化才推给界面（Tick 很多，大多没变化）。
    fn push_snapshot(&mut self) {
        let now = win::now_ms();
        let snap = Snapshot {
            mode: self.machine.mode(),
            protecting: self.machine.protecting(),
            sharing: self.machine.sharing(),
            locked: self.machine.clear_locked(now),
        };
        if self.last_snapshot.as_ref() != Some(&snap) {
            self.last_snapshot = Some(snap.clone());
            self.ui.send(UiMsg::State(snap));
        }
    }

    /// 界面改了配置：存盘，开关立即生效。会议软件和共享自动清场的开关从下一次共享起生效。
    /// 名单、关键词、藏全部浏览器、桌面图标改了：已清场中当场生效；共享中正在保护时等本轮结束。
    fn set_config(&mut self, c: Config) {
        if c == self.config {
            return;
        }
        if let Err(e) = c.save(&self.config_path) {
            tracing::error!("保存配置失败：{e}");
        }
        self.shared.apply_config(&c);
        if c.autostart != self.config.autostart {
            match win::autostart::set(c.autostart) {
                Ok(()) => tracing::info!("开机启动已{}", if c.autostart { "打开" } else { "关闭" }),
                Err(e) => tracing::warn!("设置开机启动失败：{e}"),
            }
        }
        let rules_changed = c.blacklist != self.config.blacklist
            || c.custom_apps != self.config.custom_apps
            || c.family != self.config.family
            || c.keywords != self.config.keywords;
        let browsers_changed = c.hide_all_browsers != self.config.hide_all_browsers;
        let icons_changed = c.features.hide_desktop_icons != self.config.features.hide_desktop_icons;
        let tray_changed = c.features.hide_tray_icons != self.config.features.hide_tray_icons;
        let disabled = c.disabled_meetings(&self.base_rules);
        let t = &c.triggers;
        tracing::info!(
            "配置已更新：通知 {}（系统通知横幅{}），声音 {}，暂停播放 {}，桌面图标 {}，托盘图标 {}；双击中键 {}，离开电脑 {}（{} 分钟），共享自动清场 {}，不自动清场的会议软件 {:?}",
            on_off(c.features.mute_notifications),
            if c.features.toast_only { format!("只藏 {:?}", c.features.toast_apps) } else { "全部藏".to_string() },
            on_off(c.features.mute_apps),
            on_off(c.features.pause_media),
            on_off(c.features.hide_desktop_icons),
            on_off(c.features.hide_tray_icons),
            on_off(t.middle_double),
            on_off(t.away),
            t.away_ms() / 60_000,
            on_off(t.share_auto),
            disabled
        );
        self.config = c;
        let manual = self.machine.mode() == Mode::Manual && self.machine.protecting();
        if rules_changed {
            if self.machine.clear_locked(win::now_ms()) {
                // 共享中正在保护：当前这轮不换，等本轮保护结束后再换（系统设计「S3 设置窗各页 · 隐藏名单」）
                self.pending_rules = true;
                tracing::info!("共享保护中改动名单或关键词，将在本轮保护结束后生效");
            } else {
                self.pending_rules = false;
                self.rebuild_rules();
            }
        }
        if manual && (rules_changed || browsers_changed || icons_changed) {
            self.shared.all_browsers.store(self.config.hide_all_browsers, Ordering::Release);
            self.apply_now(rules_changed);
        }
        if manual && tray_changed {
            // 名单改了的托盘图标由扫描线程重新报来时再同步
            self.tray_on = self.config.features.hide_tray_icons;
            let (hid, shown) = self.sync_trays();
            tracing::info!("清场中托盘图标开关改动，当场生效：藏 {hid} 个，放回 {shown} 个");
        }
        self.feed(Input::SetDisabledMeetings(disabled));
    }

    /// 用基础规则 + 当前配置重新生成规则并换进 Shared。
    fn rebuild_rules(&mut self) {
        let mut r = self.base_rules.clone();
        self.config.apply(&mut r);
        self.shared.set_rules(r);
        self.classifier.set_rules(self.shared.rules());
        tracing::info!("名单和关键词规则已更新");
    }

    /// 这个已经藏着的东西按现在的规则和开关还该不该藏。
    fn still_wanted(&mut self, rec: &WindowRecord, rules: &Rules) -> bool {
        match rec.kind {
            WindowKind::DesktopIcons => self.config.features.hide_desktop_icons,
            _ => {
                let info = self.classifier.get(rec.pid);
                info.is_target()
                    || (info.meeting.is_none()
                        && window::keyword_hit(rules, win::hwnd_of(rec.hwnd), &rec.exe, self.shared.all_browsers()))
            }
        }
    }

    /// 已清场中名单、关键词、藏全部浏览器或桌面图标改了，当场生效（系统设计「S3 设置窗各页 · 隐藏名单」）：
    /// 不该再藏的恢复，新该藏的藏起来；名单改了声音交给音频线程同样处理。
    /// 调用前规则已换好（快路径也已按新规则判断，不会把刚恢复的窗口再藏回去）。
    fn apply_now(&mut self, rules_changed: bool) {
        if rules_changed {
            let _ = self.audio.send(AudioCmd::Rules);
        }
        self.classifier.clear();
        let rules = self.shared.rules();
        let mut restored = 0;
        let hidden = std::mem::take(&mut self.hidden);
        for rec in hidden {
            if self.still_wanted(&rec, &rules) {
                self.hidden.push(rec);
                continue;
            }
            let r = if self.released.remove(&rec.hwnd) { window::show_as_is(&rec) } else { window::restore(&rec) };
            if r == RestoreResult::Hung {
                tracing::warn!("{}（0x{:X}）未响应，结束保护后再恢复", rec.exe, rec.hwnd);
                self.hung.push(rec);
                continue;
            }
            if r == RestoreResult::Restored {
                restored += 1;
            }
            tracing::info!("不再需要藏 {}（0x{:X}），恢复", rec.exe, rec.hwnd);
            self.append(&Entry::RestoredWindow { hwnd: rec.hwnd });
        }
        let icons = self.config.features.hide_desktop_icons && self.hide_desktop_icons();
        let hid = self.hide_targets();
        tracing::info!(
            "清场中设置改动，当场生效：新藏 {hid} 个窗口{}，恢复 {restored} 个",
            if icons { "和桌面图标" } else { "" }
        );
    }

    /// 藏起桌面图标层（已经藏着、找不到或本来就不可见的跳过）。先写恢复日志再动手。
    fn hide_desktop_icons(&mut self) -> bool {
        if self.hidden.iter().any(|r| r.kind == WindowKind::DesktopIcons) {
            return false;
        }
        let Some(lv) = desktop::icons_view() else {
            tracing::warn!("没找到桌面图标层，这次不藏桌面图标");
            return false;
        };
        if !win::visible(lv) {
            return false;
        }
        let rec = window::capture(lv, win::window_pid(lv), "explorer.exe", WindowKind::DesktopIcons);
        if !self.append(&Entry::Window(rec.clone())) {
            return false;
        }
        window::hide(lv);
        tracing::info!("隐藏桌面图标 {}", win::describe(lv));
        // 放在最前面：结束保护时逆序恢复，桌面图标最后回来
        self.hidden.insert(0, rec);
        true
    }

    /// 按当前规则藏起所有目标窗口（已经藏着的跳过），返回这次新藏了几个。
    /// 铺满整个显示器的窗口（全屏游戏）先最小化再藏。
    fn hide_targets(&mut self) -> usize {
        let popups = self.shared.hide_popups();
        let rules = self.shared.rules();
        let mut recs: Vec<WindowRecord> = Vec::new();
        for (hwnd, pid, exe, kind) in window::collect_targets(&mut self.classifier, &rules, self.shared.all_browsers())
        {
            if !popups && kind != WindowKind::Window {
                continue;
            }
            if self.hidden.iter().any(|r| r.hwnd == win::raw_of(hwnd)) {
                continue;
            }
            let mut rec = window::capture(hwnd, pid, &exe, kind);
            rec.fullscreen = kind == WindowKind::Window && window::covers_monitor(hwnd);
            recs.push(rec);
        }
        // 先整批写恢复日志（只 flush 一次），再隐藏；写不进去就一个都不碰
        let entries: Vec<Entry> =
            recs.iter().filter(|r| r.kind == WindowKind::Window).map(|r| Entry::Window(r.clone())).collect();
        if let Err(e) = self.journal.append_many(&entries) {
            tracing::error!("写恢复日志失败，这次不藏主窗口：{e}");
            recs.retain(|r| r.kind != WindowKind::Window);
        }
        for rec in &recs {
            let hwnd = win::hwnd_of(rec.hwnd);
            if rec.fullscreen {
                window::hide_fullscreen(hwnd);
            } else {
                window::hide(hwnd);
            }
            tracing::info!(
                "隐藏 {} {}{}",
                rec.exe,
                win::describe(hwnd),
                if rec.fullscreen { "（全屏，先最小化）" } else { "" }
            );
        }
        // 异步隐藏：等一小会儿再复核
        let hwnds: Vec<_> = recs.iter().map(|r| win::hwnd_of(r.hwnd)).collect();
        for (rec, vis) in recs.iter().zip(window::settle(&hwnds, false, 150)) {
            if !vis {
                continue;
            }
            if process::is_elevated(rec.pid) && !process::self_elevated() {
                tracing::warn!(
                    "{} 以管理员身份运行，普通权限的屏风藏不了它（Windows 限制），以管理员身份运行屏风才行",
                    rec.exe
                );
            } else if window::hung(win::hwnd_of(rec.hwnd)) {
                tracing::warn!("{} 未响应，隐藏请求已投递，等它恢复响应后生效", rec.exe);
            } else {
                tracing::warn!("{} 的窗口隐藏后仍可见", rec.exe);
            }
        }
        let n = recs.len();
        for rec in recs {
            self.remember(rec);
        }
        n
    }

    /// 「清场后切到」：这个程序开着窗口就切到最前面（最小化的先还原），没开着就不切。
    fn switch_to(&mut self) {
        let Some(target) = self.config.switch_to.clone() else { return };
        match window::main_window_of(&target.exe) {
            Some(h) if !self.hidden.iter().any(|r| r.hwnd == win::raw_of(h)) => {
                let ok = window::bring_to_front(h);
                tracing::info!("清场后切到 {}{}", target.exe, if ok { "" } else { "（没能拿到前台）" });
            }
            _ => tracing::info!("清场后切到 {}：它没开着窗口，不切", target.exe),
        }
    }

    /// 托盘「窗口找回」（系统设计「恢复与崩溃恢复」）：
    /// - 已清场中：等同于恢复（ToggleClear）
    /// - 其它正在保护中（预警、共享中、结束宽限期）：忽略，避免和即将执行的 release 打架
    /// - 平时：按最近一份恢复日志（优先未完成的 recovery.journal，否则 24 小时内最近一份 .done）
    ///   把还存在且仍不可见的窗口 SW_SHOWNA 一次，声音照日志恢复，最后发 S4 提示。
    fn recover(&mut self) {
        if self.machine.mode() == Mode::Manual {
            self.feed(Input::ToggleClear);
            return;
        }
        if self.machine.protecting() {
            tracing::info!("正在保护中，忽略窗口找回");
            return;
        }
        let pending = match self.journal.read_pending() {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("读恢复日志失败：{e}");
                journal::Pending::default()
            }
        };
        let (records, from_current) = if !pending.is_empty() {
            (pending, true)
        } else {
            let done = journal::recent_done(self.journal.path(), RECOVER_MAX_AGE)
                .ok()
                .flatten()
                .and_then(|p| journal::read_all_records(&p).ok())
                .unwrap_or_default();
            (done, false)
        };
        let (unmuted, leftover_audio) = muter::restore_records(&records.audio);
        let trays = tray::restore_records(&records.trays);
        let mut recovered = 0usize;
        for rec in records.windows.iter().rev().filter(|r| r.kind.restorable()) {
            let hwnd = win::hwnd_of(rec.hwnd);
            if !win::is_window(hwnd) || win::window_pid(hwnd) != rec.pid || win::visible(hwnd) {
                continue;
            }
            if window::show_as_is(rec) == RestoreResult::Restored && rec.kind == WindowKind::Window {
                recovered += 1;
            }
        }
        if from_current {
            if leftover_audio.is_empty() {
                self.audio_deferred = 0;
                if let Err(e) = self.journal.archive(&win::file_stamp(), KEEP_DONE) {
                    tracing::warn!("找回后归档恢复日志失败：{e}");
                }
            } else {
                let left_keys: HashSet<&str> = leftover_audio.iter().map(|r| r.key.as_str()).collect();
                for w in &records.windows {
                    self.append(&Entry::RestoredWindow { hwnd: w.hwnd });
                }
                for t in &records.trays {
                    self.append(&Entry::RestoredTray { hwnd: t.hwnd, uid: t.uid });
                }
                for a in &records.audio {
                    if !left_keys.contains(a.key.as_str()) {
                        self.append(&Entry::RestoredAudio { key: a.key.clone() });
                    }
                }
                self.audio_deferred = leftover_audio.len();
            }
        }
        if !leftover_audio.is_empty() {
            let _ = self.audio.send(AudioCmd::RestorePending { records: leftover_audio, in_journal: from_current });
        }
        tracing::info!("窗口找回完成：找回 {recovered} 个窗口，恢复 {unmuted} 路声音，放回 {trays} 个托盘图标");
        if recovered > 0 && unmuted > 0 {
            self.toast("已找回", format!("{recovered} 个窗口 · {unmuted} 路声音"));
        } else if recovered > 0 {
            self.toast("已找回", format!("{recovered} 个窗口"));
        } else if unmuted > 0 {
            self.toast("已找回", format!("{unmuted} 路声音"));
        } else {
            self.toast("窗口找回", "没有要找回的窗口".into());
        }
    }

    /// 让藏着的托盘图标和扫描线程报来的、本轮开关对上：不该藏的（关了开关、程序退出、不在名单了）放回，
    /// 新出现的先写恢复日志再藏。返回（新藏几个，放回几个）。
    fn sync_trays(&mut self) -> (usize, usize) {
        let mut shown = 0;
        for t in std::mem::take(&mut self.tray_hidden) {
            if self.tray_on && self.tray_known.iter().any(|k| k.same_icon(&t) && k.pid == t.pid) {
                self.tray_hidden.push(t);
                continue;
            }
            if tray::set_hidden(&t, false) {
                tracing::info!("放回 {} 的托盘图标", t.exe);
                shown += 1;
            }
            self.append(&Entry::RestoredTray { hwnd: t.hwnd, uid: t.uid });
        }
        let mut hid = 0;
        if self.tray_on {
            let new: Vec<TrayRecord> =
                self.tray_known.iter().filter(|k| !self.tray_hidden.iter().any(|h| h.same_icon(k))).cloned().collect();
            for t in new {
                // 先写恢复日志，再藏；写不进去就不碰
                if !tray::exists(t.hwnd, t.uid) || !self.append(&Entry::Tray(t.clone())) {
                    continue;
                }
                if tray::set_hidden(&t, true) {
                    tracing::info!("隐藏 {} 的托盘图标", t.exe);
                    hid += 1;
                    self.tray_hidden.push(t);
                } else {
                    tracing::warn!("{} 的托盘图标没藏住", t.exe);
                    self.append(&Entry::RestoredTray { hwnd: t.hwnd, uid: t.uid });
                }
            }
        }
        self.tray_next = (!self.tray_hidden.is_empty()).then(|| win::now_ms() + TRAY_REASSERT_MS);
        (hid, shown)
    }

    /// 放回本轮藏起来的全部托盘图标，返回放回了几个。
    fn restore_trays(&mut self) -> usize {
        self.tray_next = None;
        let mut n = 0;
        for t in std::mem::take(&mut self.tray_hidden).iter().rev() {
            if tray::set_hidden(t, false) {
                n += 1;
            }
            self.append(&Entry::RestoredTray { hwnd: t.hwnd, uid: t.uid });
        }
        n
    }

    fn append(&mut self, e: &Entry) -> bool {
        match self.journal.append(e) {
            Ok(()) => true,
            Err(err) => {
                tracing::error!("写恢复日志失败：{err}");
                false
            }
        }
    }

    fn remember(&mut self, rec: WindowRecord) {
        match rec.kind {
            WindowKind::Window | WindowKind::DesktopIcons => {
                if !self.hidden.iter().any(|r| r.hwnd == rec.hwnd) {
                    self.hidden.push(rec);
                }
                self.stats.windows += 1;
            }
            WindowKind::Popup => self.stats.popups += 1,
            WindowKind::Toast => {
                self.stats.toasts += 1;
                if self.shared.toast_only() {
                    let _ = self.toast.send(rec.hwnd);
                }
            }
        }
    }

    /// 快路径隐藏之后：补记恢复日志，记进待恢复列表。
    /// 补记失败（磁盘满、文件被锁）时立即把窗口还回去：没记进日志的窗口崩溃后就找不回来了（打磨方案 B2）。
    fn after_fast_hide(&mut self, rec: WindowRecord) {
        if rec.kind == WindowKind::Window {
            if !self.machine.protecting() {
                // 刚结束保护时快路径还在途：直接还回去
                window::restore(&rec);
                return;
            }
            if !self.append(&Entry::Window(rec.clone())) {
                tracing::error!("{}（0x{:X}）补记恢复日志失败，先把它还回去", rec.exe, rec.hwnd);
                window::show_as_is(&rec);
                return;
            }
        }
        self.remember(rec);
    }

    fn protect(&mut self, silent: bool) {
        let t0 = Instant::now();
        self.stats = Stats::default();
        self.released.clear();
        let fg = unsafe { GetForegroundWindow() };
        self.focus_hwnd = (!fg.0.is_null()).then(|| win::raw_of(fg));
        // 老板键清场才藏全部浏览器；共享触发的只按关键词，否则正在共享的网页也没了
        self.shared.all_browsers.store(!silent && self.config.hide_all_browsers, Ordering::Release);
        // 静音和藏窗口同时进行，不互相等
        let _ = self.audio.send(AudioCmd::Mute);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        self.shared.guard_active.store(true, Ordering::Release);

        // 分类缓存不用清：按 (pid, 创建时间) 认，pid 被复用会自己发现
        // 上次没恢复成的（程序未响应）还藏着、还在日志里：并回待恢复列表
        self.hung_next = None;
        let hung = std::mem::take(&mut self.hung);
        for rec in hung {
            if !self.hidden.iter().any(|r| r.hwnd == rec.hwnd) {
                self.hidden.push(rec);
            }
        }
        if self.config.features.hide_desktop_icons {
            self.hide_desktop_icons();
        }
        self.hide_targets();
        self.tray_on = self.config.features.hide_tray_icons;
        let (trays, _) = self.sync_trays();
        tracing::info!(
            "开始保护（{}）：隐藏 {} 个窗口、{trays} 个托盘图标，用时 {} ms",
            if silent { "共享" } else { "清场" },
            self.stats.windows + self.stats.popups + self.stats.toasts,
            t0.elapsed().as_millis()
        );
        let rules = self.shared.rules();
        let shown = window::shown_browser_windows(&rules);
        let hidden = self.hidden.iter().filter(|r| r.kind == WindowKind::Window && rules.is_browser(&r.exe)).count();
        if hidden + shown > 0 {
            tracing::info!("浏览器窗口：藏了 {hidden} 个，当前标签没命中关键词、留着 {shown} 个");
        }
        if !silent {
            self.switch_to();
        }
    }

    /// focus：老板键恢复，把清场那一刻最前面的窗口（如果是我们藏的）放回最前面并给焦点。
    fn release(&mut self, focus: bool) {
        let t0 = Instant::now();
        // 先关快路径，否则刚恢复的窗口会被藏回去
        self.shared.guard_active.store(false, Ordering::Release);
        self.shared.all_browsers.store(false, Ordering::Release);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        self.audio_pending = self.audio.send(AudioCmd::Unmute).is_ok();

        let focus_hwnd = if focus { self.focus_hwnd.take() } else { None };
        self.focus_hwnd = None;
        let mut focus_rec: Option<WindowRecord> = None;
        let (mut ok, mut gone, mut still) = (0, 0, 0);
        let mut trays: Option<usize> = None;
        let hidden = std::mem::take(&mut self.hidden);
        let order: Vec<&WindowRecord> = hidden.iter().rev().collect();
        let mut results = Vec::with_capacity(order.len());
        for &rec in &order {
            // 托盘图标在窗口之后、桌面图标之前放回
            if rec.kind == WindowKind::DesktopIcons && trays.is_none() {
                trays = Some(self.restore_trays());
            }
            let r = if self.released.contains(&rec.hwnd) {
                window::show_as_is(rec)
            } else if Some(rec.hwnd) == focus_hwnd && rec.kind == WindowKind::Window {
                focus_rec = Some(rec.clone());
                if rec.fullscreen { window::restore_active(rec) } else { window::restore(rec) }
            } else {
                window::restore(rec)
            };
            results.push(r);
        }
        // 异步显示：等一小会儿再复核
        window::verify_restored(&order, &mut results);
        let mut hung = 0;
        for (&rec, r) in order.iter().zip(results) {
            match r {
                RestoreResult::Restored => ok += 1,
                RestoreResult::Gone => gone += 1,
                RestoreResult::StillHidden => {
                    still += 1;
                    tracing::warn!("{}（0x{:X}）恢复后仍不可见", rec.exe, rec.hwnd);
                }
                RestoreResult::Hung => {
                    // 还在日志里：稍后重试，重试成功才记「已恢复」
                    hung += 1;
                    tracing::warn!("{}（0x{:X}）未响应，等它恢复响应后再恢复", rec.exe, rec.hwnd);
                    self.hung.push(rec.clone());
                    continue;
                }
            }
            self.append(&Entry::RestoredWindow { hwnd: rec.hwnd });
        }
        if hung > 0 {
            self.hung_next = Some(win::now_ms() + HUNG_RETRY_MS);
        }
        let trays = match trays {
            Some(n) => n,
            None => self.restore_trays(),
        };
        if let Some(rec) = focus_rec {
            let h = win::hwnd_of(rec.hwnd);
            if win::is_window(h) && win::visible(h) {
                let got = window::bring_to_front(h);
                tracing::info!("恢复焦点到 {}{}", rec.exe, if got { "" } else { "（没能拿到前台）" });
            }
        }
        let s = &self.stats;
        tracing::info!(
            "结束保护：恢复 {ok} 个（已关闭 {gone}，仍不可见 {still}），放回托盘图标 {trays} 个，用时 {} ms；本轮共藏窗口 {} 次、弹窗 {} 个、系统通知横幅 {} 次，放行 {} 次，重新隐藏 {} 次；{}",
            t0.elapsed().as_millis(),
            s.windows,
            s.popups,
            s.toasts,
            s.released,
            s.rehidden,
            s.fast_summary()
        );
        self.released.clear();
        self.clear_journal_if_done();
        if std::mem::take(&mut self.pending_rules) {
            self.rebuild_rules();
        }
    }

    fn clear_journal_if_done(&mut self) {
        if !self.machine.protecting()
            && self.hidden.is_empty()
            && self.hung.is_empty()
            && self.tray_hidden.is_empty()
            && !self.audio_pending
            && self.audio_deferred == 0
            && let Err(e) = self.journal.archive(&win::file_stamp(), KEEP_DONE)
        {
            tracing::warn!("归档恢复日志失败：{e}");
        }
    }

    /// 退出：保护中就完整恢复一遍，等音频线程回执（最多 2 秒），再让它退出。
    fn shutdown(mut self, rx: &Receiver<Event>) {
        if self.machine.protecting() || !self.hidden.is_empty() || !self.tray_hidden.is_empty() {
            self.release(false);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.audio_pending {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Event::AudioRestored { unmuted, pending }) => {
                    tracing::info!("声音已恢复 {unmuted} 路");
                    self.audio_pending = false;
                    self.audio_deferred = pending;
                }
                Ok(_) => {}
                Err(_) => {
                    tracing::warn!("等音频线程恢复超时，下次启动会按恢复日志补上");
                    break;
                }
            }
        }
        let _ = self.audio.send(AudioCmd::Quit);
        if !self.hung.is_empty() {
            tracing::warn!("{} 个窗口所在程序未响应，没能恢复，下次启动会按恢复日志补上", self.hung.len());
        }
        if self.audio_deferred > 0 {
            tracing::info!("{} 路声音所在程序暂无音频会话，保留在恢复日志里，下次启动后补恢复", self.audio_deferred);
        }
        if !self.audio_pending
            && self.audio_deferred == 0
            && self.hidden.is_empty()
            && self.hung.is_empty()
            && let Err(e) = self.journal.archive(&win::file_stamp(), KEEP_DONE)
        {
            tracing::warn!("归档恢复日志失败：{e}");
        }
    }
}

fn on_off(b: bool) -> &'static str {
    if b { "开" } else { "关" }
}
