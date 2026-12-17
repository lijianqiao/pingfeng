//! 音频线程：按进程静音 / 恢复。
//!
//! 实现流程（Windows Core Audio 会话机制）：
//! 1. 枚举活动输出设备（扬声器、耳机、蓝牙、显示器音频）：`IMMDeviceEnumerator` → 每个设备激活
//!    `IAudioSessionManager2` → 枚举 `IAudioSessionControl2` 取进程 pid → 命中隐藏名单程序则调用
//!    `ISimpleAudioVolume::SetMute(TRUE)`。
//! 2. 持久化静音与会话分组键：Windows Audio 服务会把 `ISimpleAudioVolume::SetMute` 的静音状态按应用的
//!    会话分组标识 `GetSessionIdentifier()`（即系统音量合成器里的应用开关）持久化写入注册表，跨音频流关闭、
//!    应用重启甚至屏风退出一直保留；而 `GetSessionInstanceIdentifier()` 带单次流实例后缀，重建流就会变。
//!    因此账本以 `设备 id | GetSessionIdentifier()` 作为静音分组键，另用实例键区分「用户在音量合成器里手动
//!    取消了同一条流的静音」与「同一程序新建了另一条流」。
//! 3. 会话空闲过期与设备休眠重连的三重恢复保障：
//!    - 聊天软件平时不占着音频流，响完一段时间就会释放流。本线程在保护期间保留被静音会话的
//!      `ISimpleAudioVolume` 接口引用；只要输出设备仍在线，即使流已空闲释放，恢复时通过保留的接口仍能直接把
//!      系统持久化静音改回 `FALSE`。
//!    - 若离开期间显示器熄屏休眠或蓝牙耳机断连，导致恢复那一刻输出设备离线、保留的接口失效，且对方程序尚未建
//!      新流，绝不提前把恢复日志销账，而是转入「待恢复静音（pending）」集合：待命期间监听设备状态变化
//!      （`IMMNotificationClient`）与新会话通知（`IAudioSessionNotification`），一旦设备重连或对方下次发声建流
//!      （在第一声放出来之前），当场 `SetMute(FALSE)` 解开后再补写 `RestoredAudio` 并归档日志。
//!    - 若待恢复期间又开始新一轮清场，直接继承原 `prev_mute = false`，绝不把我们上次留下的持久化静音误判成
//!      「原本就静音」。
//! 4. 其它硬规则：静音前先写恢复日志；原本就静音的会话不碰；会议软件和 `neverMute` 永远不碰；所有调用带固定
//!    事件上下文 GUID。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioSessionControl,
    IAudioSessionControl2, IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl,
    IMMDeviceCollection, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, ISimpleAudioVolume,
    MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, Interface, PCWSTR, PWSTR, Ref};
use windows_core::implement;

pub mod media;

use crate::core::{AudioCmd, Event, Shared};
use crate::store::journal::{AudioRecord, Entry, Journal};
use crate::win::process::Classifier;

/// 屏风自己的事件上下文 GUID（见系统设计「静音模块」）。
const CTX: GUID = GUID::from_u128(0x5a1f9e2b_6c3d_4f10_8e7a_0b1c2d3e4f50);

/// 音量控制抽象：生产环境用 `ISimpleAudioVolume`，单元测试用假对象验证会话过期、设备离线和流重建等全部状态转移。
trait VolCtrl: Clone {
    fn set_mute(&self, mute: bool) -> bool;
    fn get_mute(&self) -> Option<bool>;
}

impl VolCtrl for ISimpleAudioVolume {
    fn set_mute(&self, mute: bool) -> bool {
        unsafe { self.SetMute(mute, &CTX).is_ok() }
    }

    fn get_mute(&self) -> Option<bool> {
        unsafe { self.GetMute().ok().map(|b| b.as_bool()) }
    }
}

#[derive(Clone)]
struct Session<V = ISimpleAudioVolume> {
    /// 持久化会话分组键：设备 id | GetSessionIdentifier()，对应系统音量合成器里的持久化静音状态
    key: String,
    /// 单次流实例键：设备 id | GetSessionInstanceIdentifier()，区分同一程序先后建的不同流，也兼容旧版恢复日志
    inst_key: String,
    dev_id: String,
    pid: u32,
    muted: bool,
    /// 会话是否未过期（非 AudioSessionStateExpired）
    alive: bool,
    vol: V,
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

fn dev_of(key: &str) -> &str {
    key.split_once('|').map_or("", |(d, _)| d)
}

/// 待恢复记录是否对应这个会话：优先精确匹配分组键或实例键（兼容旧版恢复日志），
/// 其次匹配同一输出设备上的同名程序（应对程序重启或旧版实例后缀变化）。
fn record_matches(rec: &AudioRecord, key: &str, inst_key: &str, dev_id: &str, exe: &str) -> bool {
    rec.key == key
        || rec.key == inst_key
        || (!dev_id.is_empty()
            && dev_of(&rec.key) == dev_id
            && !rec.exe.is_empty()
            && rec.exe.eq_ignore_ascii_case(exe))
}

/// 所有活动的输出设备（扬声器、耳机、蓝牙、显示器音频）。调用线程必须已初始化 COM。
fn output_devices() -> windows::core::Result<IMMDeviceCollection> {
    unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .and_then(|en| en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE))
    }
}

/// 枚举所有活动输出设备的设备 ID 集合与当前音频会话。调用线程必须已初始化 COM。
fn scan_with_devices() -> (HashSet<String>, Vec<Session>) {
    let mut devs = HashSet::new();
    let mut out = Vec::new();
    let devices = match output_devices() {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("枚举音频设备失败：{e}");
            return (devs, out);
        }
    };
    let count = unsafe { devices.GetCount() }.unwrap_or(0);
    for i in 0..count {
        if let Err(e) = scan_device(&devices, i, &mut devs, &mut out) {
            tracing::debug!("跳过一个输出设备：{e}");
        }
    }
    (devs, out)
}

fn scan() -> Vec<Session> {
    scan_with_devices().1
}

fn scan_device(
    devices: &IMMDeviceCollection,
    i: u32,
    devs: &mut HashSet<String>,
    out: &mut Vec<Session>,
) -> windows::core::Result<()> {
    unsafe {
        let dev = devices.Item(i)?;
        let dev_id = pwstr_take(dev.GetId()?);
        devs.insert(dev_id.clone());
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
        let sid = pwstr_take(ctl2.GetSessionIdentifier().unwrap_or(PWSTR::null()));
        let inst = pwstr_take(ctl2.GetSessionInstanceIdentifier().unwrap_or(PWSTR::null()));
        let key_part = if sid.is_empty() { &inst } else { &sid };
        let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        let alive = ctl.GetState().map(|st| st != AudioSessionStateExpired).unwrap_or(true);
        Some(Session {
            key: format!("{dev_id}|{key_part}"),
            inst_key: format!("{dev_id}|{inst}"),
            dev_id: dev_id.to_string(),
            pid,
            muted,
            alive,
            vol,
        })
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

/// 输出设备插拔 / 显示器休眠唤醒时的端点状态变化通知：纯事件驱动叫醒音频线程重挂会话监听，平时零轮询。
#[implement(IMMNotificationClient)]
struct DeviceSink {
    tx: Sender<()>,
}

impl IMMNotificationClient_Impl for DeviceSink_Impl {
    fn OnDeviceStateChanged(&self, _pwstrdeviceid: &PCWSTR, _dwnewstate: DEVICE_STATE) -> windows::core::Result<()> {
        let _ = self.tx.try_send(());
        Ok(())
    }

    fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
        let _ = self.tx.try_send(());
        Ok(())
    }

    fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        _role: ERole,
        _pwstrdefaultdeviceid: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender {
            let _ = self.tx.try_send(());
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _pwstrdeviceid: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

struct DeviceWatch {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl DeviceWatch {
    fn register(tx: Sender<()>) -> Option<DeviceWatch> {
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let client: IMMNotificationClient = DeviceSink { tx }.into();
            enumerator.RegisterEndpointNotificationCallback(&client).ok()?;
            Some(DeviceWatch { enumerator, client })
        }
    }
}

impl Drop for DeviceWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

/// 在每个活动输出设备上挂着的新会话通知；丢掉时注销。
#[derive(Default)]
struct Watch {
    regs: Vec<(IAudioSessionManager2, IAudioSessionNotification)>,
}

impl Watch {
    /// 重新在所有活动输出设备上注册（开始保护、或输出设备唤醒重连时调）。
    fn refresh(&mut self, tx: &Sender<NewSession>) {
        self.clear();
        let Ok(devices) = output_devices() else { return };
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

/// 本轮碰过的一个会话分组。
struct Touched<V> {
    prev_mute: bool,
    pid: u32,
    exe: String,
    /// 对应写进 recovery.journal 的 key（正常恢复后逐一写 RestoredAudio 销账）
    journal_keys: Vec<String>,
    /// 保留的音量控制接口：对方空闲释放音频流后，只要输出设备仍在线，靠它仍能直接恢复系统持久化静音
    vol: Option<V>,
}

struct Round<V> {
    touched: HashMap<String, Touched<V>>,
    /// 本轮已经由我们确认/设为静音的具体流实例 inst_key
    muted_insts: HashSet<String>,
    /// 用户在音量合成器里手动取消了静音的分组 key，本轮不再强制
    overridden: HashSet<String>,
}

impl<V> Default for Round<V> {
    fn default() -> Self {
        Round { touched: HashMap::new(), muted_insts: HashSet::new(), overridden: HashSet::new() }
    }
}

/// 恢复那一刻因音频设备离线或对方暂无活跃流、尚未能取消静音的记录。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingAudio {
    rec: AudioRecord,
    /// 是否在当前未归档的 recovery.journal 中（解开后需写 RestoredAudio 并通知 core 归档）
    in_journal: bool,
}

/// 纯逻辑音频账本：管理本轮静音状态与跨轮待恢复静音列表。
struct Book<V> {
    round: Round<V>,
    pending: Vec<PendingAudio>,
}

impl<V: VolCtrl> Book<V> {
    fn new(initial_pending: Vec<AudioRecord>) -> Self {
        let pending = initial_pending
            .into_iter()
            .filter(|r| !r.prev_mute)
            .map(|rec| PendingAudio { rec, in_journal: true })
            .collect();
        Book { round: Round::default(), pending }
    }

    fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// 仍留在当前 recovery.journal 中未销账的待恢复路数。
    fn journal_pending_count(&self) -> usize {
        self.pending.iter().filter(|p| p.in_journal).count()
    }

    fn add_pending(&mut self, records: Vec<AudioRecord>, in_journal: bool) {
        for rec in records {
            if rec.prev_mute {
                continue;
            }
            if let Some(existing) = self.pending.iter_mut().find(|p| p.rec.key == rec.key) {
                existing.in_journal |= in_journal;
            } else {
                self.pending.push(PendingAudio { rec, in_journal });
            }
        }
    }

    /// 保护期间评估一个目标会话是否需要静音。
    /// `log_entry`：写恢复日志的回调（写失败返回 false，此时绝不动该会话）。
    fn consider(
        &mut self,
        s: &Session<V>,
        exe: &str,
        from_notify: Option<Instant>,
        mut log_entry: impl FnMut(&Entry) -> bool,
    ) {
        if !s.alive {
            return;
        }
        // 1. 先检查是不是上一轮遗留在 pending 里尚未解开的会话：
        //    它的 s.muted == true 是我们上次留下的持久化静音，必须继承 prev_mute = false，不能误判为「原本就静音」。
        let mut inherited_keys = Vec::new();
        let mut had_pending = false;
        self.pending.retain(|p| {
            if record_matches(&p.rec, &s.key, &s.inst_key, &s.dev_id, exe) {
                had_pending = true;
                if p.in_journal {
                    inherited_keys.push(p.rec.key.clone());
                }
                false
            } else {
                true
            }
        });
        if had_pending {
            if inherited_keys.is_empty() {
                let rec = AudioRecord { key: s.key.clone(), pid: s.pid, exe: exe.to_string(), prev_mute: false };
                if !log_entry(&Entry::Audio(rec)) {
                    return;
                }
                inherited_keys.push(s.key.clone());
            }
            if !s.muted && !s.vol.set_mute(true) {
                tracing::warn!("静音失败 {exe}（pid {}）", s.pid);
            }
            self.round.muted_insts.insert(s.inst_key.clone());
            let entry = self.round.touched.entry(s.key.clone()).or_insert_with(|| Touched {
                prev_mute: false,
                pid: s.pid,
                exe: exe.to_string(),
                journal_keys: Vec::new(),
                vol: None,
            });
            entry.prev_mute = false;
            entry.pid = s.pid;
            entry.vol = Some(s.vol.clone());
            for k in inherited_keys {
                if !entry.journal_keys.contains(&k) {
                    entry.journal_keys.push(k);
                }
            }
            return;
        }

        // 2. 本轮已经记录过的会话分组
        if let Some(t) = self.round.touched.get_mut(&s.key) {
            if t.prev_mute {
                return;
            }
            t.pid = s.pid;
            t.vol = Some(s.vol.clone());
            if self.round.overridden.contains(&s.key) {
                return;
            }
            if !s.muted {
                if self.round.muted_insts.contains(&s.inst_key) {
                    if self.round.overridden.insert(s.key.clone()) {
                        tracing::info!("{}（pid {}）被手动取消静音，本次共享不再强制", t.exe, s.pid);
                    }
                } else if s.vol.set_mute(true) {
                    self.round.muted_insts.insert(s.inst_key.clone());
                    tracing::info!("已静音 {} 的新音频流（pid {}）", t.exe, s.pid);
                }
            } else {
                // 新流继承了 Windows 持久化静音，记下它的实例 id，恢复时照常按 prev_mute = false 取消静音
                self.round.muted_insts.insert(s.inst_key.clone());
            }
            return;
        }

        // 3. 本轮第一次见到的会话分组
        if s.muted {
            tracing::info!("{exe}（pid {}）原本就静音，保持", s.pid);
            self.round.touched.insert(
                s.key.clone(),
                Touched { prev_mute: true, pid: s.pid, exe: exe.to_string(), journal_keys: Vec::new(), vol: None },
            );
            return;
        }

        let rec = AudioRecord { key: s.key.clone(), pid: s.pid, exe: exe.to_string(), prev_mute: false };
        if !log_entry(&Entry::Audio(rec)) {
            // 写不进恢复日志就不碰它，记成「原本静音」避免本轮反复重试或恢复时误取消
            self.round.touched.insert(
                s.key.clone(),
                Touched { prev_mute: true, pid: s.pid, exe: exe.to_string(), journal_keys: Vec::new(), vol: None },
            );
            return;
        }

        if s.vol.set_mute(true) {
            self.round.muted_insts.insert(s.inst_key.clone());
            self.round.touched.insert(
                s.key.clone(),
                Touched {
                    prev_mute: false,
                    pid: s.pid,
                    exe: exe.to_string(),
                    journal_keys: vec![s.key.clone()],
                    vol: Some(s.vol.clone()),
                },
            );
            match from_notify {
                Some(t) => {
                    tracing::info!("已静音 {exe}（pid {}，新会话，通知到静音 {} ms）", s.pid, t.elapsed().as_millis())
                }
                None => tracing::info!("已静音 {exe}（pid {}）", s.pid),
            }
        } else {
            tracing::warn!("静音失败 {exe}（pid {}）", s.pid);
            let _ = log_entry(&Entry::RestoredAudio { key: s.key.clone() });
        }
    }

    /// 尝试解开单个分组的静音：先用当前扫描到的活跃流，其次在输出设备仍在线时用保留的接口指针。
    fn unmute_touched(
        key: &str,
        t: &Touched<V>,
        scanned: &[(Session<V>, String)],
        active_devs: &HashSet<String>,
    ) -> bool {
        let dev = dev_of(key);
        let mut ok = false;
        for (s, exe) in scanned {
            if !s.alive {
                continue;
            }
            let same = s.key == key
                || s.inst_key == key
                || (!dev.is_empty() && s.dev_id == dev && !t.exe.is_empty() && t.exe.eq_ignore_ascii_case(exe));
            if same && s.vol.set_mute(false) {
                ok = true;
            }
        }
        if ok {
            return true;
        }
        if active_devs.contains(dev)
            && let Some(vol) = &t.vol
            && vol.set_mute(false)
            && vol.get_mute() != Some(true)
        {
            return true;
        }
        false
    }

    /// 把没能当场解开的项放进 pending，绝不提前销账。
    fn defer_touched(&mut self, key: String, t: Touched<V>) {
        if t.journal_keys.is_empty() {
            self.add_pending(vec![AudioRecord { key, pid: t.pid, exe: t.exe, prev_mute: false }], false);
        } else {
            let recs = t
                .journal_keys
                .into_iter()
                .map(|k| AudioRecord { key: k, pid: t.pid, exe: t.exe.clone(), prev_mute: false })
                .collect();
            self.add_pending(recs, true);
        }
    }

    /// 结束保护：取消本轮静音过的会话（顺带重试之前挂着的 pending），返回 `(本次取消路数, 仍在恢复日志里待恢复的路数)`。
    fn unmute_all(
        &mut self,
        scanned: &[(Session<V>, String)],
        active_devs: &HashSet<String>,
        mut log_entry: impl FnMut(&Entry),
    ) -> (usize, usize) {
        let round = std::mem::take(&mut self.round);
        let mut n = 0;
        for (key, t) in round.touched {
            if t.prev_mute {
                continue;
            }
            if Self::unmute_touched(&key, &t, scanned, active_devs) {
                n += 1;
                tracing::info!("已取消静音 {}（pid {}）", t.exe, t.pid);
                for jk in t.journal_keys {
                    log_entry(&Entry::RestoredAudio { key: jk });
                }
            } else {
                tracing::info!(
                    "{}（pid {}）当前音频会话不可用，保留待恢复记录，等下次发声或设备就绪时补恢复",
                    t.exe,
                    t.pid
                );
                self.defer_touched(key, t);
            }
        }
        n += self.restore_pending_with_scan(scanned, &mut log_entry);
        (n, self.journal_pending_count())
    }

    /// 清场期间黑名单改动：不再属于目标的当场取消静音（会话不可用时同样转入 pending）。
    fn unmute_removed(
        &mut self,
        scanned: &[(Session<V>, String)],
        active_devs: &HashSet<String>,
        mut still_target: impl FnMut(u32, &str) -> bool,
        mut log_entry: impl FnMut(&Entry),
    ) {
        let keys: Vec<String> =
            self.round.touched.iter().filter(|(_, t)| !still_target(t.pid, &t.exe)).map(|(k, _)| k.clone()).collect();
        for key in keys {
            self.round.overridden.remove(&key);
            let Some(t) = self.round.touched.remove(&key) else { continue };
            if t.prev_mute {
                continue;
            }
            if Self::unmute_touched(&key, &t, scanned, active_devs) {
                tracing::info!("黑名单去掉了 {}，已取消静音（pid {}）", t.exe, t.pid);
                for jk in t.journal_keys {
                    log_entry(&Entry::RestoredAudio { key: jk });
                }
            } else {
                tracing::info!("黑名单去掉了 {}，当前会话不可用，等下次发声时补取消静音", t.exe);
                self.defer_touched(key, t);
            }
        }
    }

    /// 待命期间新会话建立：若命中待恢复列表，在第一声播放出来前当场取消静音。
    /// 返回 `(取消了几路, 之前是否有 in_journal 项被销账)`。
    fn restore_pending_session(
        &mut self,
        s: &Session<V>,
        exe: &str,
        mut log_entry: impl FnMut(&Entry),
    ) -> (usize, bool) {
        if !s.alive || self.pending.is_empty() {
            return (0, false);
        }
        let hit = self.pending.iter().any(|p| record_matches(&p.rec, &s.key, &s.inst_key, &s.dev_id, exe));
        if !hit || !s.vol.set_mute(false) {
            return (0, false);
        }
        let mut journal_changed = false;
        let mut matched_exe = String::new();
        self.pending.retain(|p| {
            if record_matches(&p.rec, &s.key, &s.inst_key, &s.dev_id, exe) {
                if matched_exe.is_empty() {
                    matched_exe = p.rec.exe.clone();
                }
                if p.in_journal {
                    journal_changed = true;
                    log_entry(&Entry::RestoredAudio { key: p.rec.key.clone() });
                }
                false
            } else {
                true
            }
        });
        let label = if !exe.is_empty() { exe } else { &matched_exe };
        tracing::info!("已补恢复静音 {label}（pid {}）", s.pid);
        (1, journal_changed)
    }

    /// 用一次完整扫描尝试解开 pending 中的记录，返回解开了几路。
    fn restore_pending_with_scan(
        &mut self,
        scanned: &[(Session<V>, String)],
        mut log_entry: impl FnMut(&Entry),
    ) -> usize {
        if self.pending.is_empty() {
            return 0;
        }
        let mut n = 0;
        for (s, exe) in scanned {
            let (cnt, _) = self.restore_pending_session(s, exe, &mut log_entry);
            n += cnt;
            if self.pending.is_empty() {
                break;
            }
        }
        n
    }
}

struct Muter {
    shared: Arc<Shared>,
    rules_gen: u64,
    classifier: Classifier,
    journal: Option<Journal>,
    book: Book<ISimpleAudioVolume>,
    active: bool,
    watch: Watch,
    _dev_watch: Option<DeviceWatch>,
    new_tx: Sender<NewSession>,
    events: Sender<Event>,
    /// 暂停播放（本轮暂停了哪些）
    media: media::Media,
}

impl Muter {
    /// 黑名单更新时同步最新规则并清进程缓存。
    fn sync_rules(&mut self) {
        let g = self.shared.rules_gen();
        if g != self.rules_gen {
            self.rules_gen = g;
            self.classifier.set_rules(self.shared.rules());
        }
    }

    fn write_journal(journal: &mut Option<Journal>, entry: &Entry, exe_for_err: Option<&str>) -> bool {
        match journal.as_mut().map(|j| j.append(entry)) {
            Some(Ok(())) => true,
            Some(Err(e)) => {
                if let Some(exe) = exe_for_err {
                    tracing::error!("写恢复日志失败，不静音 {exe}：{e}");
                } else {
                    tracing::warn!("写恢复日志失败：{e}");
                }
                false
            }
            None => false,
        }
    }

    fn scanned_with_exe(&mut self) -> (HashSet<String>, Vec<(Session, String)>) {
        let (devs, sessions) = scan_with_devices();
        let pids: Vec<u32> = sessions.iter().map(|s| s.pid).collect();
        let infos = self.classifier.get_many(&pids);
        let pairs = sessions.into_iter().zip(infos).map(|(s, info)| (s, info.exe.clone())).collect();
        (devs, pairs)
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
        let journal = &mut self.journal;
        for (s, info) in sessions.iter().zip(infos) {
            if s.pid == 0 || !info.is_target() || info.never_mute {
                continue;
            }
            self.book.consider(s, &info.exe, None, |e| {
                let exe = if matches!(e, Entry::Audio(_)) { Some(info.exe.as_str()) } else { None };
                Self::write_journal(journal, e, exe)
            });
        }
    }

    /// 新会话通知送来的会话：保护中当场判断静音；待命中有待恢复项时在第一声前当场取消静音。
    fn on_new_session(&mut self, n: NewSession) {
        if self.active {
            if !self.shared.mute_apps() || n.session.pid == 0 {
                return;
            }
            self.sync_rules();
            let info = self.classifier.get(n.session.pid);
            if !info.is_target() || info.never_mute {
                return;
            }
            let journal = &mut self.journal;
            self.book.consider(&n.session, &info.exe, Some(n.at), |e| {
                let exe = if matches!(e, Entry::Audio(_)) { Some(info.exe.as_str()) } else { None };
                Self::write_journal(journal, e, exe)
            });
        } else if self.book.has_pending() {
            let exe = if n.session.pid != 0 { self.classifier.get(n.session.pid).exe.clone() } else { String::new() };
            let journal = &mut self.journal;
            let (unmuted, journal_changed) = self.book.restore_pending_session(&n.session, &exe, |e| {
                Self::write_journal(journal, e, None);
            });
            if unmuted > 0 && journal_changed {
                let _ = self.events.send(Event::AudioRestored { unmuted, pending: self.book.journal_pending_count() });
            }
        }
    }

    /// 输出设备变化（显示器休眠唤醒、插拔耳机）：重挂会话通知，按当前状态补静音或补恢复。
    fn on_device_changed(&mut self) {
        self.watch.refresh(&self.new_tx);
        if self.active {
            self.mute_new();
        } else if self.book.has_pending() {
            self.flush_pending();
        }
    }

    /// 主动扫一次当前会话，尝试解开挂着的 pending 记录。
    fn flush_pending(&mut self) {
        if !self.book.has_pending() {
            return;
        }
        let before = self.book.journal_pending_count();
        let (_, scanned) = self.scanned_with_exe();
        let journal = &mut self.journal;
        let unmuted = self.book.restore_pending_with_scan(&scanned, |e| {
            Self::write_journal(journal, e, None);
        });
        let after = self.book.journal_pending_count();
        if unmuted > 0 && after != before {
            let _ = self.events.send(Event::AudioRestored { unmuted, pending: after });
        }
    }

    /// 手动清场中黑名单改了：已不在名单里的程序取消静音（只动本轮静音的），新进名单的当场补静音。
    fn apply_rules(&mut self) {
        self.sync_rules();
        self.classifier.clear();
        let rules = self.shared.rules();
        let (devs, scanned) = self.scanned_with_exe();
        let classifier = &mut self.classifier;
        let journal = &mut self.journal;
        self.book.unmute_removed(
            &scanned,
            &devs,
            |pid, exe| {
                let info = classifier.get(pid);
                if !info.exe.is_empty() { info.is_target() } else { rules.protected_app_of(exe).is_some() }
            },
            |e| {
                Self::write_journal(journal, e, None);
            },
        );
        self.mute_new();
    }

    /// 取消本轮静音过的会话，返回 `(取消了几路, 仍待恢复的日志路数)`。
    fn unmute_all(&mut self) -> (usize, usize) {
        let (devs, scanned) = self.scanned_with_exe();
        let journal = &mut self.journal;
        self.book.unmute_all(&scanned, &devs, |e| {
            Self::write_journal(journal, e, None);
        })
    }

    fn run(&mut self, rx: Receiver<AudioCmd>, new_rx: Receiver<NewSession>, dev_rx: Receiver<()>) {
        let rescan = Duration::from_millis(self.shared.rules().timing.audio_rescan_ms.max(100));
        // 启动即挂上新会话通知，开始保护或设备变化时重挂
        self.watch.refresh(&self.new_tx);
        if self.book.has_pending() {
            self.flush_pending();
        }
        loop {
            // None：保护中定时补扫；Some(None)：通道断了
            let cmd: Option<Option<AudioCmd>> = if self.active {
                select! {
                    recv(rx) -> c => Some(c.ok()),
                    recv(new_rx) -> n => {
                        if let Ok(n) = n {
                            self.on_new_session(n);
                        }
                        continue;
                    }
                    recv(dev_rx) -> _ => {
                        self.on_device_changed();
                        continue;
                    }
                    default(rescan) => None,
                }
            } else {
                select! {
                    recv(rx) -> c => Some(c.ok()),
                    recv(new_rx) -> n => {
                        if let Ok(n) = n {
                            self.on_new_session(n);
                        }
                        continue;
                    }
                    recv(dev_rx) -> _ => {
                        self.on_device_changed();
                        continue;
                    }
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
                }
                Some(Some(AudioCmd::Rules)) => {
                    if self.active {
                        self.apply_rules();
                    }
                }
                Some(Some(AudioCmd::Unmute)) => {
                    let (unmuted, pending) = if self.active {
                        self.unmute_all()
                    } else {
                        self.flush_pending();
                        (0, self.book.journal_pending_count())
                    };
                    self.active = false;
                    let _ = self.events.send(Event::AudioRestored { unmuted, pending });
                    // 最后继续播放（只让被我们暂停的继续）
                    self.media.resume();
                }
                Some(Some(AudioCmd::RestorePending { records, in_journal })) => {
                    self.book.add_pending(records, in_journal);
                    self.watch.refresh(&self.new_tx);
                    self.flush_pending();
                }
                None => {
                    self.mute_new();
                }
                Some(Some(AudioCmd::Quit)) | Some(None) => {
                    if self.active {
                        self.unmute_all();
                        self.media.resume();
                    } else if self.book.has_pending() {
                        self.flush_pending();
                    }
                    break;
                }
            }
        }
    }
}

/// 起音频线程。`initial_pending` 是启动恢复时因对方暂无音频会话而留下来继续守着的待恢复记录。
pub fn spawn(
    shared: Arc<Shared>,
    rx: Receiver<AudioCmd>,
    tx: Sender<Event>,
    journal_path: PathBuf,
    initial_pending: Vec<AudioRecord>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("audio".into()).spawn(move || {
        let init_pending_len = initial_pending.iter().filter(|r| !r.prev_mute).count();
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            tracing::error!("COM 初始化失败，静音不可用：{e}");
            // 照样响应指令，core 不会卡在等待恢复上
            for cmd in rx {
                match cmd {
                    AudioCmd::Unmute => {
                        let _ = tx.send(Event::AudioRestored { unmuted: 0, pending: init_pending_len });
                    }
                    AudioCmd::Quit => break,
                    AudioCmd::Rules | AudioCmd::Mute | AudioCmd::RestorePending { .. } => {}
                }
            }
            return;
        }
        let journal = Journal::open(&journal_path)
            .inspect_err(|e| tracing::error!("音频线程打不开恢复日志，本次不静音：{e}"))
            .ok();
        let (new_tx, new_rx) = crossbeam_channel::unbounded();
        let (dev_tx, dev_rx) = crossbeam_channel::bounded(1);
        let dev_watch = DeviceWatch::register(dev_tx);
        let mut m = Muter {
            rules_gen: shared.rules_gen(),
            classifier: Classifier::new(shared.rules()),
            shared,
            journal,
            book: Book::new(initial_pending),
            active: false,
            watch: Watch::default(),
            _dev_watch: dev_watch,
            new_tx,
            events: tx,
            media: media::Media::default(),
        };
        m.run(rx, new_rx, dev_rx);
        drop(m);
        unsafe { CoUninitialize() };
    })
}

/// 崩溃恢复与「窗口找回」用：按恢复日志记录取消静音，返回 `(已取消静音路数, 当前没扫到活跃会话的未完记录)`。
/// 在一个临时线程里初始化 COM，不影响调用线程的 COM 模式。
pub fn restore_records(records: &[AudioRecord]) -> (usize, Vec<AudioRecord>) {
    let targets: Vec<&AudioRecord> = records.iter().filter(|r| !r.prev_mute).collect();
    if targets.is_empty() {
        return (0, Vec::new());
    }
    std::thread::scope(|s| {
        s.spawn(|| {
            if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                tracing::error!("COM 初始化失败，无法恢复声音");
                return (0, targets.iter().map(|&r| r.clone()).collect());
            }
            let sessions = scan();
            let mut classifier = Classifier::new(Arc::new(crate::store::rules::Rules::builtin()));
            let pids: Vec<u32> = sessions.iter().map(|sess| sess.pid).collect();
            let infos = classifier.get_many(&pids);
            let mut done = vec![false; targets.len()];
            let mut n = 0;
            for (sess, info) in sessions.iter().zip(infos) {
                if !sess.alive {
                    continue;
                }
                let matched: Vec<usize> = targets
                    .iter()
                    .enumerate()
                    .filter(|(_, rec)| record_matches(rec, &sess.key, &sess.inst_key, &sess.dev_id, &info.exe))
                    .map(|(idx, _)| idx)
                    .collect();
                if !matched.is_empty() && sess.vol.set_mute(false) {
                    n += 1;
                    for idx in matched {
                        done[idx] = true;
                    }
                }
            }
            unsafe { CoUninitialize() };
            let leftover = targets.into_iter().zip(done).filter(|&(_, ok)| !ok).map(|(r, _)| r.clone()).collect();
            (n, leftover)
        })
        .join()
        .unwrap_or_else(|_| (0, records.iter().filter(|r| !r.prev_mute).cloned().collect()))
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    /// 模拟 Windows 音量接口：`muted` 模拟系统持久化静音状态，`valid` 模拟输出设备是否仍有效。
    #[derive(Clone)]
    struct MockVol {
        muted: Rc<Cell<bool>>,
        valid: Rc<Cell<bool>>,
    }

    impl MockVol {
        fn new(muted: bool) -> Self {
            MockVol { muted: Rc::new(Cell::new(muted)), valid: Rc::new(Cell::new(true)) }
        }

        fn is_muted(&self) -> bool {
            self.muted.get()
        }

        fn invalidate(&self) {
            self.valid.set(false);
        }
    }

    impl VolCtrl for MockVol {
        fn set_mute(&self, mute: bool) -> bool {
            if !self.valid.get() {
                return false;
            }
            self.muted.set(mute);
            true
        }

        fn get_mute(&self) -> Option<bool> {
            self.valid.get().then(|| self.muted.get())
        }
    }

    fn sess(dev: &str, sid: &str, inst: &str, pid: u32, vol: MockVol) -> Session<MockVol> {
        let muted = vol.is_muted();
        Session {
            key: format!("{dev}|{sid}"),
            inst_key: format!("{dev}|{sid}|{inst}"),
            dev_id: dev.to_string(),
            pid,
            muted,
            alive: true,
            vol,
        }
    }

    fn devs(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// 离开期间聊天软件空闲释放了音频流（枚举器里扫不到），只要输出设备仍在线，靠保留的接口引用就能当场恢复持久化静音。
    #[test]
    fn idle_stream_disappeared_unmutes_via_held_volume() {
        let mut book = Book::new(Vec::new());
        let mut logs = Vec::new();
        let wx_vol = MockVol::new(false);
        let s1 = sess("dev1", "wx_sid", "inst1", 34976, wx_vol.clone());

        book.consider(&s1, "Weixin.exe", None, |e| {
            logs.push(e.clone());
            true
        });
        assert!(wx_vol.is_muted());
        assert_eq!(logs.len(), 1);

        // 20 分钟后回来恢复：当前 scan() 为空，但输出设备 dev1 仍在线
        let (unmuted, pending) = book.unmute_all(&[], &devs(&["dev1"]), |e| logs.push(e.clone()));
        assert_eq!((unmuted, pending), (1, 0));
        assert!(!wx_vol.is_muted(), "持久化静音应通过保留接口直接恢复");
        assert!(matches!(logs.last(), Some(Entry::RestoredAudio { key }) if key == "dev1|wx_sid"));
    }

    /// 离开期间显示器熄屏休眠导致音频设备断连、旧接口失效且恢复那一刻对方没开流：
    /// 不得提前写 RestoredAudio 销账，等对方下次发声建新流时在第一声前当场取消静音。
    #[test]
    fn device_disconnected_defers_unmute_until_next_session() {
        let mut book = Book::new(Vec::new());
        let mut logs = Vec::new();
        let old_vol = MockVol::new(false);
        let s1 = sess("hdmi1", "wx_sid", "inst1", 34976, old_vol.clone());

        book.consider(&s1, "Weixin.exe", None, |e| {
            logs.push(e.clone());
            true
        });
        assert!(old_vol.is_muted());

        // 显示器休眠刚按老板键唤醒：设备暂不在线且旧 COM 接口已失效
        old_vol.invalidate();
        let (unmuted, pending) = book.unmute_all(&[], &HashSet::new(), |e| logs.push(e.clone()));
        assert_eq!((unmuted, pending), (0, 1));
        assert_eq!(logs.len(), 1, "未真正解开前不能写 RestoredAudio");

        // 随后显示器唤醒，微信来消息建新流（Windows 因持久化配置给新流赋了 muted = true）
        let new_vol = MockVol::new(true);
        let s2 = sess("hdmi1", "wx_sid", "inst2", 34976, new_vol.clone());
        let (restored, journal_changed) = book.restore_pending_session(&s2, "Weixin.exe", |e| logs.push(e.clone()));
        assert_eq!((restored, journal_changed), (1, true));
        assert!(!new_vol.is_muted(), "新流建立瞬间应立即取消静音");
        assert_eq!(book.journal_pending_count(), 0);
        assert!(matches!(logs.last(), Some(Entry::RestoredAudio { key }) if key == "hdmi1|wx_sid"));
    }

    /// 待恢复记录还没等到微信发声，用户又开始了下一轮清场：
    /// 新一轮看到微信因上次遗留而处于静音时，必须继承 prev_mute = false，不能误判为「原本就静音」。
    #[test]
    fn next_round_inherits_deferred_unmute_instead_of_treating_as_pre_muted() {
        let mut book = Book::new(Vec::new());
        let mut logs = Vec::new();
        let v1 = MockVol::new(false);
        book.consider(&sess("dev1", "wx_sid", "inst1", 100, v1.clone()), "Weixin.exe", None, |e| {
            logs.push(e.clone());
            true
        });
        v1.invalidate();
        let (unmuted, pending) = book.unmute_all(&[], &HashSet::new(), |e| logs.push(e.clone()));
        assert_eq!((unmuted, pending), (0, 1));

        // 第二轮清场期间微信建了新流（带着上次未解开的持久化静音 muted = true）
        let v2 = MockVol::new(true);
        let s2 = sess("dev1", "wx_sid", "inst2", 100, v2.clone());
        book.consider(&s2, "Weixin.exe", None, |e| {
            logs.push(e.clone());
            true
        });
        assert_eq!(book.journal_pending_count(), 0, "已被第二轮接管");

        // 第二轮结束恢复：应把微信彻底取消静音并销掉最初那条日志
        let (unmuted2, pending2) =
            book.unmute_all(&[(s2, "Weixin.exe".into())], &devs(&["dev1"]), |e| logs.push(e.clone()));
        assert_eq!((unmuted2, pending2), (1, 0));
        assert!(!v2.is_muted());
        assert!(matches!(logs.last(), Some(Entry::RestoredAudio { key }) if key == "dev1|wx_sid"));
    }

    /// 同一轮保护期间：旧音频流销毁后重建新流（实例 id 改变）：
    /// 1. 带持久化静音的新流（muted = true）不得被误判为「原本就静音」；
    /// 2. 未静音的新流（NOPERSIST，muted = false）不得被误判为「用户手动取消了静音」，应继续静音；
    /// 3. 同一条已静音的流实例变成未静音，才算用户手动取消静音，本轮不再强制。
    #[test]
    fn stream_recreation_and_manual_override_distinguished_by_instance() {
        let mut book = Book::new(Vec::new());
        let shared_state = MockVol::new(false);
        let s1 = sess("dev1", "wx_sid", "inst1", 100, shared_state.clone());
        book.consider(&s1, "Weixin.exe", None, |_| true);
        assert!(shared_state.is_muted());

        // 情况 1：inst1 销毁，inst2 新建且继承了持久化静音（muted = true）
        let s2 = sess("dev1", "wx_sid", "inst2", 100, shared_state.clone());
        book.consider(&s2, "Weixin.exe", None, |_| true);

        // 情况 2：同一分组另起了一条 NOPERSIST 未静音流 inst3（muted = false），应照常静音而非当成手动取消
        let nopersist = MockVol::new(false);
        let s3 = sess("dev1", "wx_sid", "inst3", 100, nopersist.clone());
        book.consider(&s3, "Weixin.exe", None, |_| true);
        assert!(nopersist.is_muted(), "新实例未静音应被静音，不能误判为手动取消");

        // 情况 3：用户在音量合成器里把已静音的 inst2 手动取消了静音
        shared_state.set_mute(false);
        let s2_unmuted = sess("dev1", "wx_sid", "inst2", 100, shared_state.clone());
        book.consider(&s2_unmuted, "Weixin.exe", None, |_| true);
        assert!(!shared_state.is_muted(), "用户手动取消后本轮不再强制");

        // 再扫一遍也不会重新静音
        book.consider(&s2_unmuted, "Weixin.exe", None, |_| true);
        assert!(!shared_state.is_muted());

        // 结束保护：正常清理
        let (_, pending) = book.unmute_all(&[(s2_unmuted, "Weixin.exe".into())], &devs(&["dev1"]), |_| {});
        assert_eq!(pending, 0);
    }

    /// 原本就被用户自己静音的程序：保护时不写恢复日志，结束保护时也绝不取消它的静音。
    #[test]
    fn pre_muted_app_stays_muted() {
        let mut book = Book::new(Vec::new());
        let mut logs = Vec::new();
        let vol = MockVol::new(true);
        let s = sess("dev1", "qq_sid", "inst1", 200, vol.clone());

        book.consider(&s, "QQ.exe", None, |e| {
            logs.push(e.clone());
            true
        });
        assert!(logs.is_empty());

        let (unmuted, pending) = book.unmute_all(&[(s, "QQ.exe".into())], &devs(&["dev1"]), |e| logs.push(e.clone()));
        assert_eq!((unmuted, pending), (0, 0));
        assert!(vol.is_muted());
        assert!(logs.is_empty());
    }

    /// 兼容旧版（按实例键记录）恢复日志或重启后 pid 变化的程序：同输出设备 + 同 exe 名能正确匹配补恢复。
    #[test]
    fn startup_pending_matches_same_device_and_exe() {
        let legacy = AudioRecord {
            key: "dev1|legacy_session_instance_1".into(),
            pid: 111,
            exe: "Weixin.exe".into(),
            prev_mute: false,
        };
        let mut book = Book::new(vec![legacy]);
        let mut logs = Vec::new();
        let vol = MockVol::new(true);
        let new_sess = sess("dev1", "new_wx_sid", "inst99", 999, vol.clone());

        let (unmuted, changed) = book.restore_pending_session(&new_sess, "weixin.exe", |e| logs.push(e.clone()));
        assert_eq!((unmuted, changed), (1, true));
        assert!(!vol.is_muted());
        assert_eq!(book.journal_pending_count(), 0);
        assert!(matches!(logs.last(), Some(Entry::RestoredAudio { key }) if key == "dev1|legacy_session_instance_1"));
    }

    /// 清场期间把程序移出黑名单：流已消失时靠保留接口恢复，设备离线时转入 pending。
    #[test]
    fn unmute_removed_handles_idle_and_offline_sessions() {
        let mut book = Book::new(Vec::new());
        let mut logs = Vec::new();
        let wx = MockVol::new(false);
        let qq = MockVol::new(false);
        book.consider(&sess("dev1", "wx_sid", "i1", 10, wx.clone()), "Weixin.exe", None, |e| {
            logs.push(e.clone());
            true
        });
        book.consider(&sess("hdmi1", "qq_sid", "i1", 20, qq.clone()), "QQ.exe", None, |e| {
            logs.push(e.clone());
            true
        });
        qq.invalidate();

        // 两个都移出黑名单：dev1 在线靠保留接口直接恢复，hdmi1 离线转入 pending
        book.unmute_removed(&[], &devs(&["dev1"]), |_, _| false, |e| logs.push(e.clone()));
        assert!(!wx.is_muted());
        assert_eq!(book.journal_pending_count(), 1);
    }

    /// 实机验证（默认忽略，CI 无音频设备不跑）：流关闭后通过保留的 ISimpleAudioVolume 恢复持久化静音。
    #[test]
    #[ignore]
    fn probe_expired_session_unmute_persistence() {
        use windows::Win32::Media::Audio::{AUDCLNT_SHAREMODE_SHARED, IAudioClient, eConsole};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
            let test_guid = GUID::from_u128(0x5a1f9e2b_6c3d_4f10_8e7a_999988887777);
            let me = std::process::id();

            let open_stream = || -> IAudioClient {
                let c: IAudioClient = dev.Activate(CLSCTX_ALL, None).unwrap();
                let fmt = c.GetMixFormat().unwrap();
                c.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, fmt, Some(&test_guid)).unwrap();
                CoTaskMemFree(Some(fmt as *const _));
                c
            };

            let stream1 = open_stream();
            let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None).unwrap();
            let list = mgr.GetSessionEnumerator().unwrap();
            let mut held: Option<(String, ISimpleAudioVolume)> = None;
            for i in 0..list.GetCount().unwrap() {
                let ctl = list.GetSession(i).unwrap();
                let ctl2: IAudioSessionControl2 = ctl.cast().unwrap();
                if ctl2.GetProcessId().unwrap_or(0) == me {
                    let sid = pwstr_take(ctl2.GetSessionIdentifier().unwrap());
                    if sid.to_lowercase().contains("999988887777") {
                        let vol: ISimpleAudioVolume = ctl.cast().unwrap();
                        vol.SetMute(true, &CTX).unwrap();
                        held = Some((sid, vol));
                        break;
                    }
                }
            }
            drop(list);
            let (sid1, held_vol) = held.expect("找到测试音频会话");

            drop(stream1);
            std::thread::sleep(Duration::from_millis(200));
            held_vol.SetMute(false, &CTX).unwrap();
            drop(held_vol);
            std::thread::sleep(Duration::from_millis(200));

            let stream2 = open_stream();
            let list3 = mgr.GetSessionEnumerator().unwrap();
            let mut stream2_muted = None;
            for i in 0..list3.GetCount().unwrap() {
                let ctl = list3.GetSession(i).unwrap();
                let ctl2: IAudioSessionControl2 = ctl.cast().unwrap();
                if ctl2.GetProcessId().unwrap_or(0) == me {
                    let sid2 = pwstr_take(ctl2.GetSessionIdentifier().unwrap());
                    if sid2 == sid1 {
                        let vol: ISimpleAudioVolume = ctl.cast().unwrap();
                        let m = vol.GetMute().unwrap().as_bool();
                        let _ = vol.SetMute(false, &CTX);
                        stream2_muted = Some(m);
                        break;
                    }
                }
            }
            drop(list3);
            drop(stream2);
            assert_eq!(stream2_muted, Some(false));
        }
    }
}
