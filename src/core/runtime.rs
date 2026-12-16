//! core 线程：唯一能改运行状态的地方。
//!
//! 收所有线程投来的事件，交给状态机，按状态机的输出执行：
//! - 开始保护：先让音频线程静音（并行），打开快路径，再批量「写恢复日志 → 隐藏」现有窗口。
//! - 快路径隐藏了窗口：补记恢复日志，记进待恢复列表。
//! - 结束保护：先关快路径，再让音频线程取消静音，然后按隐藏的逆序恢复窗口；
//!   共享中放行过的窗口不挪位置，只显示出来。弹窗、托盘预览、系统通知横幅只藏不恢复。
//! - 窗口和声音都恢复完，清空恢复日志。
//! - 界面改了配置：存盘，能立即生效的开关立即生效；状态变了把快照推给界面。
//!
//! 定时器（预警超时、共享结束缓冲、暂停到期）靠 recv_timeout 到点喂 Tick。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::machine::{Input, Machine, Output};
use super::{AudioCmd, Event, Shared, Snapshot, UiMsg, WM_CORE};
use crate::guard::window::{self, RestoreResult};
use crate::store::config::Config;
use crate::store::journal::{Entry, Journal, KEEP_DONE, WindowKind, WindowRecord};
use crate::win::{self, process::Classifier};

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
}

pub struct Runtime {
    shared: Arc<Shared>,
    machine: Machine,
    journal: Journal,
    classifier: Classifier,
    audio: Sender<AudioCmd>,
    /// 待恢复的窗口，按隐藏顺序
    hidden: Vec<WindowRecord>,
    /// 本轮放行过的窗口
    released: HashSet<u64>,
    /// 已让音频线程取消静音，还没收到回执
    audio_pending: bool,
    stats: Stats,
    config: Config,
    config_path: PathBuf,
    ui: UiLink,
    last_snapshot: Option<Snapshot>,
}

impl Runtime {
    /// 打不开恢复日志就不启动：没有日志不能动别人的窗口。
    pub fn new(
        shared: Arc<Shared>,
        audio: Sender<AudioCmd>,
        journal_path: &Path,
        config: Config,
        config_path: PathBuf,
        ui: UiLink,
    ) -> std::io::Result<Runtime> {
        let mut machine = Machine::new(shared.rules.timing.clone());
        machine.handle(Input::SetDisabledMeetings(config.disabled_meetings(&shared.rules)), win::now_ms());
        Ok(Runtime {
            machine,
            journal: Journal::open(journal_path)?,
            classifier: Classifier::new(shared.rules.clone()),
            shared,
            audio,
            hidden: Vec::new(),
            released: HashSet::new(),
            audio_pending: false,
            stats: Stats::default(),
            config,
            config_path,
            ui,
            last_snapshot: None,
        })
    }

    pub fn run(mut self, rx: Receiver<Event>) {
        self.push_snapshot();
        loop {
            let ev = match self.machine.next_deadline() {
                Some(t) => rx.recv_timeout(Duration::from_millis(t.saturating_sub(win::now_ms()))),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match ev {
                Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(ev) => self.on_event(ev),
                Err(RecvTimeoutError::Timeout) => self.feed(Input::Tick),
            }
        }
        self.shutdown(&rx);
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
                    tracing::info!("放行的 {}（0x{:X}）已最小化，重新隐藏", rec.exe, rec.hwnd);
                    self.stats.rehidden += 1;
                    self.after_fast_hide(rec);
                }
            }
            Event::AudioRestored { unmuted } => {
                tracing::info!("声音已恢复 {unmuted} 路");
                self.audio_pending = false;
                self.clear_journal_if_done();
            }
            Event::Config(c) => self.set_config(*c),
            Event::Quit => {}
        }
    }

    fn feed(&mut self, input: Input) {
        let now = win::now_ms();
        if input != Input::Tick {
            tracing::info!("输入：{input:?}");
        }
        if input == Input::ToggleClear && self.machine.clear_locked(now) {
            // 只写日志，屏幕上什么都不显示（静默原则）
            tracing::info!("共享中已在保护，热键不起作用");
        }
        for out in self.machine.handle(input, now) {
            match out {
                Output::Protect { silent } => self.protect(silent),
                Output::Release => self.release(),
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
        self.push_snapshot();
    }

    /// 状态有变化才推给界面（Tick 很多，大多没变化）。
    fn push_snapshot(&mut self) {
        let now = win::now_ms();
        let snap = Snapshot {
            mode: self.machine.mode(),
            protecting: self.machine.protecting(),
            // 只精确到分钟，免得每次 Tick 都算「变了」
            paused_left_ms: self.machine.paused_until().map(|t| t.saturating_sub(now).div_ceil(60_000) * 60_000),
        };
        if self.last_snapshot.as_ref() != Some(&snap) {
            self.last_snapshot = Some(snap.clone());
            self.ui.send(UiMsg::State(snap));
        }
    }

    /// 界面改了配置：存盘，开关立即生效（不回头补藏或补恢复），会议软件开关从下一次共享起生效。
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
        if c.blacklist != self.config.blacklist || c.custom_apps != self.config.custom_apps {
            tracing::info!("黑名单改动下次启动生效");
        }
        let disabled = c.disabled_meetings(&self.shared.rules);
        tracing::info!(
            "配置已更新：通知 {}，声音 {}，关掉的会议软件 {:?}",
            on_off(c.features.mute_notifications),
            on_off(c.features.mute_apps),
            disabled
        );
        self.config = c;
        self.feed(Input::SetDisabledMeetings(disabled));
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
            WindowKind::Window => {
                if !self.hidden.iter().any(|r| r.hwnd == rec.hwnd) {
                    self.hidden.push(rec);
                }
                self.stats.windows += 1;
            }
            WindowKind::Popup => self.stats.popups += 1,
            WindowKind::Toast => self.stats.toasts += 1,
        }
    }

    /// 快路径隐藏之后：补记恢复日志，记进待恢复列表。
    fn after_fast_hide(&mut self, rec: WindowRecord) {
        if rec.kind == WindowKind::Window {
            if !self.machine.protecting() {
                // 刚结束保护时快路径还在途：直接还回去
                window::restore(&rec);
                return;
            }
            self.append(&Entry::Window(rec.clone()));
        }
        self.remember(rec);
    }

    fn protect(&mut self, silent: bool) {
        let t0 = Instant::now();
        self.stats = Stats::default();
        self.released.clear();
        // 静音和藏窗口同时进行，不互相等
        let _ = self.audio.send(AudioCmd::Mute);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        self.shared.guard_active.store(true, Ordering::Release);

        self.classifier.clear();
        let popups = self.shared.hide_popups();
        for (hwnd, pid, exe, kind) in window::collect_targets(&mut self.classifier, &self.shared.rules) {
            if !popups && kind != WindowKind::Window {
                continue;
            }
            let rec = window::capture(hwnd, pid, &exe, kind);
            // 先写恢复日志，再隐藏；写不进去就不碰这个窗口
            if kind == WindowKind::Window && !self.append(&Entry::Window(rec.clone())) {
                continue;
            }
            window::hide(hwnd);
            tracing::info!("隐藏 {exe} {}", win::describe(hwnd));
            self.remember(rec);
        }
        tracing::info!(
            "开始保护（{}）：隐藏 {} 个窗口，用时 {} ms",
            if silent { "共享" } else { "手动" },
            self.stats.windows + self.stats.popups + self.stats.toasts,
            t0.elapsed().as_millis()
        );
    }

    fn release(&mut self) {
        let t0 = Instant::now();
        // 先关快路径，否则刚恢复的窗口会被藏回去
        self.shared.guard_active.store(false, Ordering::Release);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        self.audio_pending = self.audio.send(AudioCmd::Unmute).is_ok();

        let (mut ok, mut gone, mut still) = (0, 0, 0);
        let hidden = std::mem::take(&mut self.hidden);
        for rec in hidden.iter().rev() {
            let r = if self.released.contains(&rec.hwnd) { window::show_as_is(rec) } else { window::restore(rec) };
            match r {
                RestoreResult::Restored => ok += 1,
                RestoreResult::Gone => gone += 1,
                RestoreResult::StillHidden => {
                    still += 1;
                    tracing::warn!("{}（0x{:X}）恢复后仍不可见", rec.exe, rec.hwnd);
                }
            }
            self.append(&Entry::RestoredWindow { hwnd: rec.hwnd });
        }
        let s = &self.stats;
        tracing::info!(
            "结束保护：恢复 {ok} 个窗口（已关闭 {gone}，仍不可见 {still}），用时 {} ms；本轮共藏窗口 {} 次、弹窗 {} 个、系统通知横幅 {} 次，放行 {} 次，重新隐藏 {} 次",
            t0.elapsed().as_millis(),
            s.windows,
            s.popups,
            s.toasts,
            s.released,
            s.rehidden
        );
        self.released.clear();
        self.clear_journal_if_done();
    }

    fn clear_journal_if_done(&mut self) {
        if !self.machine.protecting()
            && self.hidden.is_empty()
            && !self.audio_pending
            && let Err(e) = self.journal.archive(&win::file_stamp(), KEEP_DONE)
        {
            tracing::warn!("归档恢复日志失败：{e}");
        }
    }

    /// 退出：保护中就完整恢复一遍，等音频线程回执（最多 2 秒），再让它退出。
    fn shutdown(mut self, rx: &Receiver<Event>) {
        if self.machine.protecting() || !self.hidden.is_empty() {
            self.release();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.audio_pending {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Event::AudioRestored { unmuted }) => {
                    tracing::info!("声音已恢复 {unmuted} 路");
                    self.audio_pending = false;
                }
                Ok(_) => {}
                Err(_) => {
                    tracing::warn!("等音频线程恢复超时，下次启动会按恢复日志补上");
                    break;
                }
            }
        }
        let _ = self.audio.send(AudioCmd::Quit);
        if !self.audio_pending
            && self.hidden.is_empty()
            && let Err(e) = self.journal.archive(&win::file_stamp(), KEEP_DONE)
        {
            tracing::warn!("归档恢复日志失败：{e}");
        }
    }
}

fn on_off(b: bool) -> &'static str {
    if b { "开" } else { "关" }
}
