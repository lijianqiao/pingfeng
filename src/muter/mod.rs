//! 音频线程：按进程静音 / 恢复。来自验证程序 mute_app（第 2 轮实测：Weixin.exe 静音、恢复都成功）。
//!
//! 做法：Core Audio 会话 API。枚举所有输出设备（扬声器、耳机、蓝牙都算）→ 每个设备的
//! IAudioSessionManager2 → 每个会话 IAudioSessionControl2 拿 pid → 属于受保护程序就
//! ISimpleAudioVolume::SetMute(TRUE)。
//!
//! 要点：
//! - 静音前先写恢复日志（本线程自己开一个追加句柄），再动手。
//! - 原本就静音的会话不碰，恢复时也不取消静音。
//! - 会议软件和 neverMute 里的进程永远不碰。
//! - 聊天软件平时没有音频会话，来消息要响时才新建一个，所以开始保护时往往扫不到它。每个输出设备都注册
//!   IAudioSessionNotification，新会话一建立（声音还没真正放出来）就当场静音，防住第一声提示音。
//!   保护期间再每 audio_rescan_ms 补扫一次兜底（比如中途插上的新耳机）。
//! - 用户在音量合成器里手动取消了我们的静音，本轮不再强制。
//! - 单个设备或会话出错就跳过，不让整轮失败。
//! - 所有调用带固定的事件上下文 GUID，以后可据此区分是我们改的还是用户改的。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select};
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2, IAudioSessionNotification,
    IAudioSessionNotification_Impl, IMMDeviceCollection, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, Interface, PWSTR, Ref};
use windows_core::implement;

pub mod media;

use crate::core::{AudioCmd, Event, Shared};
use crate::store::journal::{AudioRecord, Entry, Journal};
use crate::win::process::Classifier;

/// 屏风自己的事件上下文 GUID（见系统设计「静音模块」）。
const CTX: GUID = GUID::from_u128(0x5a1f9e2b_6c3d_4f10_8e7a_0b1c2d3e4f50);

struct Session {
    /// 设备 id | 会话实例 id
    key: String,
    pid: u32,
    muted: bool,
    vol: ISimpleAudioVolume,
}

fn pwstr_take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// 枚举所有活动输出设备上的音频会话。调用线程必须已初始化 COM。
fn scan() -> Vec<Session> {
    let mut out = Vec::new();
    let devices = unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .and_then(|en| en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE))
    };
    let devices = match devices {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("枚举音频设备失败：{e}");
            return out;
        }
    };
    let count = unsafe { devices.GetCount() }.unwrap_or(0);
    for i in 0..count {
        if let Err(e) = scan_device(&devices, i, &mut out) {
            tracing::debug!("跳过一个输出设备：{e}");
        }
    }
    out
}

fn scan_device(devices: &IMMDeviceCollection, i: u32, out: &mut Vec<Session>) -> windows::core::Result<()> {
    unsafe {
        let dev = devices.Item(i)?;
        let dev_id = pwstr_take(dev.GetId()?);
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
        let list = mgr.GetSessionEnumerator()?;
        for j in 0..list.GetCount()? {
            let Ok(ctl) = list.GetSession(j) else { continue };
            if let Some(s) = session_of(&dev_id, &ctl) {
                out.push(s);
            }
        }
    }
    Ok(())
}

fn session_of(dev_id: &str, ctl: &IAudioSessionControl) -> Option<Session> {
    unsafe {
        let ctl2 = ctl.cast::<IAudioSessionControl2>().ok()?;
        let vol = ctl.cast::<ISimpleAudioVolume>().ok()?;
        let pid = ctl2.GetProcessId().unwrap_or(0);
        let inst = pwstr_take(ctl2.GetSessionInstanceIdentifier().unwrap_or(PWSTR::null()));
        let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        Some(Session { key: format!("{dev_id}|{inst}"), pid, muted, vol })
    }
}

/// 回调线程交给音频线程的新会话。
struct NewSession {
    session: Session,
    at: Instant,
}

// SAFETY: 回调线程和音频线程都在 COM 多线程套间（MTA），MTA 里的接口指针可以跨线程使用。
unsafe impl Send for NewSession {}

/// 新会话通知：系统在自己的工作线程上回调。这里只取出会话交给音频线程，不写盘、不打日志。
#[implement(IAudioSessionNotification)]
struct NewSessionSink {
    dev_id: String,
    tx: Sender<NewSession>,
}

impl IAudioSessionNotification_Impl for NewSessionSink_Impl {
    fn OnSessionCreated(&self, newsession: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(ctl) = newsession.as_ref()
                && let Some(session) = session_of(&self.dev_id, ctl)
            {
                let _ = self.tx.send(NewSession { session, at: Instant::now() });
            }
        }));
        Ok(())
    }
}

/// 在每个活动输出设备上挂着的新会话通知；丢掉时注销。
#[derive(Default)]
struct Watch {
    regs: Vec<(IAudioSessionManager2, IAudioSessionNotification)>,
}

impl Watch {
    /// 重新在所有活动输出设备上注册（开始保护时调，顺便覆盖新插上的设备）。
    fn refresh(&mut self, tx: &Sender<NewSession>) {
        self.clear();
        let devices = unsafe {
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .and_then(|en| en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE))
        };
        let Ok(devices) = devices else { return };
        let count = unsafe { devices.GetCount() }.unwrap_or(0);
        for i in 0..count {
            let r: windows::core::Result<()> = unsafe {
                (|| {
                    let dev = devices.Item(i)?;
                    let dev_id = pwstr_take(dev.GetId()?);
                    let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
                    let sink: IAudioSessionNotification = NewSessionSink { dev_id, tx: tx.clone() }.into();
                    mgr.RegisterSessionNotification(&sink)?;
                    // 系统的规矩：注册后要取一次会话枚举器，之后才会发通知
                    let _ = mgr.GetSessionEnumerator();
                    self.regs.push((mgr, sink));
                    Ok(())
                })()
            };
            if let Err(e) = r {
                tracing::debug!("一个输出设备没挂上新会话通知：{e}");
            }
        }
    }

    fn clear(&mut self) {
        for (mgr, sink) in self.regs.drain(..) {
            unsafe {
                let _ = mgr.UnregisterSessionNotification(&sink);
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.clear();
    }
}

fn set_mute(s: &Session, mute: bool) -> bool {
    unsafe { s.vol.SetMute(mute, &CTX).is_ok() }
}

/// 本轮动过的会话：key -> (原来是否静音, exe)
#[derive(Default)]
struct Round {
    touched: HashMap<String, (bool, String)>,
    /// 用户手动取消了静音的会话，本轮不再强制
    overridden: HashSet<String>,
}

struct Muter {
    shared: Arc<Shared>,
    rules_gen: u64,
    classifier: Classifier,
    journal: Option<Journal>,
    round: Round,
    active: bool,
    watch: Watch,
    new_tx: Sender<NewSession>,
    events: Sender<Event>,
    /// 上次报给 core 的本轮静音程序数
    reported: usize,
    /// 暂停播放（本轮暂停了哪些）
    media: media::Media,
}

impl Muter {
    /// 本轮静音了哪些程序（exe 名，去重）。
    fn muted_programs(&self) -> Vec<String> {
        let set: std::collections::BTreeSet<&String> =
            self.round.touched.values().filter(|(prev, _)| !*prev).map(|(_, exe)| exe).collect();
        set.into_iter().cloned().collect()
    }

    /// 把本轮静音的程序报给 core（提示和战报里的「N 静音」）。force：数目没变也报。
    fn report_muted(&mut self, force: bool) {
        let programs = self.muted_programs();
        if force || programs.len() != self.reported {
            self.reported = programs.len();
            let _ = self.events.send(Event::AudioMuted { programs });
        }
    }

    /// 黑名单更新时同步最新规则并清进程缓存。
    fn sync_rules(&mut self) {
        let g = self.shared.rules_gen();
        if g != self.rules_gen {
            self.rules_gen = g;
            self.classifier.set_rules(self.shared.rules());
        }
    }

    fn mute_new(&mut self) {
        // 托盘「声音」关着：不静音新会话（已经静音的照常在结束时恢复）
        if !self.shared.mute_apps() {
            return;
        }
        self.sync_rules();
        let sessions = scan();
        let pids: Vec<u32> = sessions.iter().map(|s| s.pid).collect();
        let infos = self.classifier.get_many(&pids);
        for (s, info) in sessions.iter().zip(infos) {
            self.consider(s, &info, None);
        }
    }

    /// 新会话通知送来的会话：当场判断、静音。
    fn on_new_session(&mut self, n: NewSession) {
        if !self.active || !self.shared.mute_apps() || n.session.pid == 0 {
            return;
        }
        self.sync_rules();
        let info = self.classifier.get(n.session.pid);
        self.consider(&n.session, &info, Some(n.at));
        self.report_muted(false);
    }

    /// 一个会话该不该静音、静音它。from_notify：新会话通知送来的时刻（日志里记从通知到静音用了多久）。
    fn consider(&mut self, s: &Session, info: &crate::win::process::ProcInfo, from_notify: Option<Instant>) {
        if s.pid == 0 || !info.is_target() || info.never_mute {
            return;
        }
        if let Some((prev, exe)) = self.round.touched.get(&s.key) {
            if !*prev && !s.muted && self.round.overridden.insert(s.key.clone()) {
                tracing::info!("{exe}（pid {}）被手动取消静音，本次共享不再强制", s.pid);
            }
            return;
        }
        if s.muted {
            tracing::info!("{}（pid {}）原本就静音，保持", info.exe, s.pid);
            self.round.touched.insert(s.key.clone(), (true, info.exe.clone()));
            return;
        }
        // 先写恢复日志，再静音；日志写不进去就不碰这个会话
        let rec = AudioRecord { key: s.key.clone(), pid: s.pid, exe: info.exe.clone(), prev_mute: false };
        let logged = match self.journal.as_mut().map(|j| j.append(&Entry::Audio(rec))) {
            Some(Ok(())) => true,
            Some(Err(e)) => {
                tracing::error!("写恢复日志失败，不静音 {}：{e}", info.exe);
                false
            }
            None => false,
        };
        if !logged {
            // 记成「原本静音」，本轮不再尝试，也不会去取消静音
            self.round.touched.insert(s.key.clone(), (true, info.exe.clone()));
            return;
        }
        let ok = set_mute(s, true);
        self.round.touched.insert(s.key.clone(), (false, info.exe.clone()));
        if ok {
            match from_notify {
                Some(t) => tracing::info!(
                    "已静音 {}（pid {}，新会话，通知到静音 {} ms）",
                    info.exe,
                    s.pid,
                    t.elapsed().as_millis()
                ),
                None => tracing::info!("已静音 {}（pid {}）", info.exe, s.pid),
            }
        } else {
            tracing::warn!("静音失败 {}（pid {}）", info.exe, s.pid);
        }
    }

    /// 手动清场中黑名单改了：已不在名单里的程序取消静音（只动本轮静音的），新进名单的当场补静音。
    fn apply_rules(&mut self) {
        self.sync_rules();
        self.classifier.clear();
        for s in scan() {
            let Some((prev, exe)) = self.round.touched.get(&s.key).cloned() else { continue };
            if self.classifier.get(s.pid).is_target() {
                continue;
            }
            self.round.touched.remove(&s.key);
            self.round.overridden.remove(&s.key);
            if prev {
                continue;
            }
            if set_mute(&s, false) {
                tracing::info!("黑名单去掉了 {exe}，已取消静音（pid {}）", s.pid);
            } else {
                tracing::warn!("取消静音失败 {exe}（pid {}）", s.pid);
            }
            if let Some(j) = self.journal.as_mut()
                && let Err(e) = j.append(&Entry::RestoredAudio { key: s.key.clone() })
            {
                tracing::warn!("写恢复日志失败：{e}");
            }
        }
        self.mute_new();
        self.report_muted(false);
    }

    /// 取消本轮静音过的会话，返回取消了几路。
    fn unmute_all(&mut self) -> usize {
        let round = std::mem::take(&mut self.round);
        let mut n = 0;
        for s in scan() {
            let Some((prev, exe)) = round.touched.get(&s.key) else { continue };
            if *prev {
                continue;
            }
            if set_mute(&s, false) {
                n += 1;
                tracing::info!("已取消静音 {exe}（pid {}）", s.pid);
            } else {
                tracing::warn!("取消静音失败 {exe}（pid {}）", s.pid);
            }
        }
        // 已经不存在的会话也算恢复完了
        if let Some(j) = self.journal.as_mut() {
            for (key, (prev, _)) in round.touched {
                if !prev && let Err(e) = j.append(&Entry::RestoredAudio { key }) {
                    tracing::warn!("写恢复日志失败：{e}");
                }
            }
        }
        n
    }

    fn run(&mut self, rx: Receiver<AudioCmd>, new_rx: Receiver<NewSession>) {
        let rescan = Duration::from_millis(self.shared.rules().timing.audio_rescan_ms.max(100));
        // 不在保护时也挂着通知（新会话直接丢掉），开始保护时再按当时的设备重挂一次
        self.watch.refresh(&self.new_tx);
        loop {
            // None：超时补扫；Some(None)：通道断了
            let cmd: Option<Option<AudioCmd>> = if self.active {
                select! {
                    recv(rx) -> c => Some(c.ok()),
                    recv(new_rx) -> n => {
                        if let Ok(n) = n {
                            self.on_new_session(n);
                        }
                        continue;
                    }
                    default(rescan) => None,
                }
            } else {
                select! {
                    recv(rx) -> c => Some(c.ok()),
                    recv(new_rx) -> _ => continue,
                }
            };
            match cmd {
                Some(Some(AudioCmd::Mute)) => {
                    if !self.active {
                        // 先暂停正在播放的，再静音（系统设计「静音与暂停播放」）
                        if self.shared.pause_media() {
                            let paused = self.media.pause_all();
                            if !paused.is_empty() {
                                tracing::info!("已暂停 {} 个正在播放的媒体：{}", paused.len(), paused.join("、"));
                            }
                        }
                        self.active = true;
                        self.sync_rules();
                        self.classifier.clear();
                        // 先把所有进程分类好，新会话来时不用再拍进程快照，静音更快
                        self.classifier.prime();
                        self.watch.refresh(&self.new_tx);
                        self.mute_new();
                    }
                    // 每次开始保护都回一次（core 等它出「已清场」提示）
                    self.report_muted(true);
                }
                Some(Some(AudioCmd::Rules)) => {
                    if self.active {
                        self.apply_rules();
                    }
                }
                Some(Some(AudioCmd::Unmute)) => {
                    let unmuted = if self.active { self.unmute_all() } else { 0 };
                    self.active = false;
                    self.reported = 0;
                    let _ = self.events.send(Event::AudioRestored { unmuted });
                    // 最后继续播放（只让被我们暂停的继续）
                    self.media.resume();
                }
                None => {
                    self.mute_new();
                    self.report_muted(false);
                }
                Some(Some(AudioCmd::Quit)) | Some(None) => {
                    if self.active {
                        self.unmute_all();
                        self.media.resume();
                    }
                    break;
                }
            }
        }
    }
}

/// 起音频线程。
pub fn spawn(
    shared: Arc<Shared>,
    rx: Receiver<AudioCmd>,
    tx: Sender<Event>,
    journal_path: PathBuf,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("audio".into()).spawn(move || {
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            tracing::error!("COM 初始化失败，静音不可用：{e}");
            // 照样响应指令，core 不会卡在等待恢复上
            for cmd in rx {
                match cmd {
                    AudioCmd::Unmute => {
                        let _ = tx.send(Event::AudioRestored { unmuted: 0 });
                    }
                    AudioCmd::Quit => break,
                    AudioCmd::Rules => {}
                    AudioCmd::Mute => {
                        let _ = tx.send(Event::AudioMuted { programs: Vec::new() });
                    }
                }
            }
            return;
        }
        let journal = Journal::open(&journal_path)
            .inspect_err(|e| tracing::error!("音频线程打不开恢复日志，本次不静音：{e}"))
            .ok();
        let (new_tx, new_rx) = crossbeam_channel::unbounded();
        let mut m = Muter {
            rules_gen: shared.rules_gen(),
            classifier: Classifier::new(shared.rules()),
            shared,
            journal,
            round: Round::default(),
            active: false,
            watch: Watch::default(),
            new_tx,
            events: tx,
            reported: 0,
            media: media::Media::default(),
        };
        m.run(rx, new_rx);
        drop(m);
        unsafe { CoUninitialize() };
    })
}

/// 崩溃恢复用：按恢复日志里的记录取消静音，返回取消了几路。
/// 在一个临时线程里初始化 COM，不影响调用线程的 COM 模式。
pub fn restore_records(records: &[AudioRecord]) -> usize {
    let keys: HashSet<&str> = records.iter().filter(|r| !r.prev_mute).map(|r| r.key.as_str()).collect();
    if keys.is_empty() {
        return 0;
    }
    std::thread::scope(|s| {
        s.spawn(|| {
            if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                tracing::error!("COM 初始化失败，无法恢复声音");
                return 0;
            }
            let mut n = 0;
            for sess in scan() {
                if keys.contains(sess.key.as_str()) && set_mute(&sess, false) {
                    n += 1;
                }
            }
            unsafe { CoUninitialize() };
            n
        })
        .join()
        .unwrap_or(0)
    })
}
