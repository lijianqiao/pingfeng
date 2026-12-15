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
//! - 保护期间每 audio_rescan_ms 补扫一次，聊天软件新开的会话（第一次响铃）也静音。
//! - 用户在音量合成器里手动取消了我们的静音，本轮不再强制。
//! - 单个设备或会话出错就跳过，不让整轮失败。
//! - 所有调用带固定的事件上下文 GUID，以后可据此区分是我们改的还是用户改的。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceCollection, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, Interface, PWSTR};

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
            let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
            let Ok(vol) = ctl.cast::<ISimpleAudioVolume>() else { continue };
            let pid = ctl2.GetProcessId().unwrap_or(0);
            let inst = pwstr_take(ctl2.GetSessionInstanceIdentifier().unwrap_or(PWSTR::null()));
            let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            out.push(Session { key: format!("{dev_id}|{inst}"), pid, muted, vol });
        }
    }
    Ok(())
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
    classifier: Classifier,
    journal: Option<Journal>,
    round: Round,
    active: bool,
}

impl Muter {
    fn mute_new(&mut self) {
        let sessions = scan();
        let pids: Vec<u32> = sessions.iter().map(|s| s.pid).collect();
        let infos = self.classifier.get_many(&pids);
        for (s, info) in sessions.iter().zip(infos) {
            if s.pid == 0 || !info.is_target() || info.never_mute {
                continue;
            }
            if let Some((prev, exe)) = self.round.touched.get(&s.key) {
                if !*prev && !s.muted && self.round.overridden.insert(s.key.clone()) {
                    tracing::info!("{exe}（pid {}）被手动取消静音，本次共享不再强制", s.pid);
                }
                continue;
            }
            if s.muted {
                tracing::info!("{}（pid {}）原本就静音，保持", info.exe, s.pid);
                self.round.touched.insert(s.key.clone(), (true, info.exe.clone()));
                continue;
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
                continue;
            }
            let ok = set_mute(s, true);
            self.round.touched.insert(s.key.clone(), (false, info.exe.clone()));
            if ok {
                tracing::info!("已静音 {}（pid {}）", info.exe, s.pid);
            } else {
                tracing::warn!("静音失败 {}（pid {}）", info.exe, s.pid);
            }
        }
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

    fn run(&mut self, rx: Receiver<AudioCmd>, tx: Sender<Event>) {
        let rescan = Duration::from_millis(self.shared.rules.timing.audio_rescan_ms.max(100));
        loop {
            let cmd = if self.active {
                rx.recv_timeout(rescan)
            } else {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match cmd {
                Ok(AudioCmd::Mute) => {
                    if !self.active {
                        self.active = true;
                        self.classifier.clear();
                        self.mute_new();
                    }
                }
                Ok(AudioCmd::Unmute) => {
                    let unmuted = if self.active { self.unmute_all() } else { 0 };
                    self.active = false;
                    let _ = tx.send(Event::AudioRestored { unmuted });
                }
                Err(RecvTimeoutError::Timeout) => self.mute_new(),
                Ok(AudioCmd::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    if self.active {
                        self.unmute_all();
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
                    AudioCmd::Mute => {}
                }
            }
            return;
        }
        let journal = Journal::open(&journal_path)
            .inspect_err(|e| tracing::error!("音频线程打不开恢复日志，本次不静音：{e}"))
            .ok();
        let mut m = Muter {
            classifier: Classifier::new(shared.rules.clone()),
            shared,
            journal,
            round: Round::default(),
            active: false,
        };
        m.run(rx, tx);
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
