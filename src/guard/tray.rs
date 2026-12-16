//! 名单程序的托盘图标（系统设计「守护 · 托盘图标一起藏」）。
//!
//! 托盘图标由「所属窗口 + uID」标识。Windows 不提供列出别的程序托盘图标的接口，所以反过来找：
//! 枚举名单程序进程的顶层窗口和消息窗口，逐个试 uID，Shell_NotifyIconGetRect 成功就是找到了。
//! 藏用 Shell_NotifyIcon(NIM_MODIFY, NIF_STATE, NIS_HIDDEN)，放回把 NIS_HIDDEN 去掉。
//! 藏起来的图标照样查得到，所以扫描线程能一直确认它还在。
//!
//! 找一个程序的图标要 1–2 秒，放在单独的托盘扫描线程：每 5 秒看一次名单程序的进程和窗口，
//! 只扫没扫过的窗口；结果有变化就整份发给 core。扫描线程只读不改，藏和放回由 core 做。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::Sender;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::UI::Shell::{
    NIF_STATE, NIM_MODIFY, NIS_HIDDEN, NOTIFY_ICON_STATE, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
    Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, FindWindowExW, HWND_MESSAGE};
use windows::core::BOOL;

use crate::core::{Event, Shared};
use crate::store::journal::TrayRecord;
use crate::win::{self, process};

/// 每个窗口试到多大的 uID
const MAX_UID: u32 = 2047;
/// 多久看一次名单程序
const SCAN_MS: u64 = 5_000;
/// 两次看之间多久醒一次（看规则和开关有没有变）
const NAP_MS: u64 = 500;

/// 托盘里有没有这个图标（藏起来的也算有）。
pub fn exists(hwnd: u64, uid: u32) -> bool {
    let ident = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: win::hwnd_of(hwnd),
        uID: uid,
        ..Default::default()
    };
    unsafe { Shell_NotifyIconGetRect(&ident).is_ok() }
}

/// 藏起 / 放回一个托盘图标。图标不在了返回 false。
pub fn set_hidden(rec: &TrayRecord, hidden: bool) -> bool {
    let d = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: win::hwnd_of(rec.hwnd),
        uID: rec.uid,
        uFlags: NIF_STATE,
        dwState: if hidden { NIS_HIDDEN } else { NOTIFY_ICON_STATE(0) },
        dwStateMask: NIS_HIDDEN,
        ..Default::default()
    };
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() }
}

/// 按恢复日志放回（崩溃恢复、窗口找回）：所属窗口还在、还是同一个进程才动。返回放回了几个。
pub fn restore_records(recs: &[TrayRecord]) -> usize {
    recs.iter()
        .filter(|r| {
            let h = win::hwnd_of(r.hwnd);
            win::is_window(h) && win::window_pid(h) == r.pid
        })
        .filter(|r| set_hidden(r, false))
        .count()
}

/// 顶层窗口和消息窗口（托盘图标常挂在隐藏窗口或消息窗口上）。
fn all_windows() -> Vec<HWND> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        v.push(h);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut Vec<HWND> as isize));
        let mut prev = None;
        while let Ok(h) = FindWindowExW(Some(HWND_MESSAGE), prev, None, None) {
            if h.is_invalid() {
                break;
            }
            all.push(h);
            prev = Some(h);
        }
    }
    all
}

pub fn spawn(shared: Arc<Shared>, tx: Sender<Event>) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("tray".into()).spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        let mut s = Scanner::new(shared.clone());
        loop {
            if !s.tick(&tx) {
                break;
            }
        }
    })
}

struct Scanner {
    shared: Arc<Shared>,
    classifier: process::Classifier,
    rules_gen: u64,
    /// 上次看到的进程 pid → exe，用来发现 pid 被别的程序复用
    procs: HashMap<u32, String>,
    /// 扫过的窗口（窗口 + pid）
    scanned: HashSet<(u64, u32)>,
    icons: Vec<TrayRecord>,
    /// 上次发给 core 的
    sent: Option<Vec<TrayRecord>>,
    /// 已经说过「找不到托盘图标」的程序 id
    told: HashSet<String>,
    next: u64,
}

impl Scanner {
    fn new(shared: Arc<Shared>) -> Scanner {
        let rules_gen = shared.rules_gen();
        Scanner {
            classifier: process::Classifier::new(shared.rules()),
            shared,
            rules_gen,
            procs: HashMap::new(),
            scanned: HashSet::new(),
            icons: Vec::new(),
            sent: None,
            told: HashSet::new(),
            next: 0,
        }
    }

    /// 睡一小会儿，到点就看一遍。core 已经退出返回 false。
    fn tick(&mut self, tx: &Sender<Event>) -> bool {
        std::thread::sleep(Duration::from_millis(NAP_MS));
        let rg = self.shared.rules_gen();
        if rg != self.rules_gen {
            // 名单改了：按新名单从头找
            self.rules_gen = rg;
            self.classifier.set_rules(self.shared.rules());
            self.procs.clear();
            self.scanned.clear();
            self.icons.clear();
            self.told.clear();
            self.next = 0;
        }
        if !self.shared.hide_tray() || win::now_ms() < self.next {
            return true;
        }
        self.next = win::now_ms() + SCAN_MS;
        self.scan();
        if self.sent.as_ref() != Some(&self.icons) {
            self.sent = Some(self.icons.clone());
            return tx.send(Event::TrayIcons(self.icons.clone())).is_ok();
        }
        true
    }

    fn scan(&mut self) {
        let table = process::process_table();
        for (&pid, (_, exe)) in &table {
            if self.procs.get(&pid).is_some_and(|old| old != exe) {
                self.classifier.forget(pid);
            }
        }
        self.procs = table.iter().map(|(&pid, (_, exe))| (pid, exe.clone())).collect();
        let pids: Vec<u32> = table.keys().copied().collect();
        let infos = self.classifier.get_many(&pids);
        // pid → 程序 id
        let targets: HashMap<u32, (String, String)> = pids
            .iter()
            .zip(infos)
            .filter(|(_, i)| i.is_target())
            .map(|(&p, i)| (p, (i.protected.clone().unwrap_or_default(), i.exe.clone())))
            .collect();

        // 进程没了、图标没了的去掉；那个窗口下次重扫（程序可能换了 uID 重新加图标）
        let before = self.icons.len();
        let mut lost = Vec::new();
        self.icons.retain(|i| {
            let keep = targets.contains_key(&i.pid) && exists(i.hwnd, i.uid);
            if !keep {
                lost.push((i.hwnd, i.pid));
            }
            keep
        });
        for k in lost {
            self.scanned.remove(&k);
        }
        self.scanned.retain(|(_, pid)| targets.contains_key(pid));

        let t0 = std::time::Instant::now();
        let mut tried = 0;
        for h in all_windows() {
            let pid = win::window_pid(h);
            let Some((_, exe)) = targets.get(&pid) else { continue };
            let raw = win::raw_of(h);
            if !self.scanned.insert((raw, pid)) {
                continue;
            }
            tried += 1;
            for uid in 0..=MAX_UID {
                if exists(raw, uid) {
                    tracing::info!("找到 {exe} 的托盘图标（窗口 0x{raw:X}，uID {uid}）");
                    self.icons.push(TrayRecord { hwnd: raw, uid, pid, exe: exe.clone() });
                }
            }
        }
        if tried > 0 {
            tracing::debug!("托盘扫描：新扫 {tried} 个窗口，用时 {} ms", t0.elapsed().as_millis());
        }
        if self.icons.len() < before {
            tracing::debug!("托盘图标少了 {} 个（程序退出或去掉了图标）", before - self.icons.len());
        }

        // 程序在运行却一个图标都没找到：说一次
        let with_icon: HashSet<&String> =
            self.icons.iter().filter_map(|i| targets.get(&i.pid).map(|(id, _)| id)).collect();
        let running: HashSet<&(String, String)> = targets.values().collect();
        for (id, exe) in running {
            if !with_icon.contains(id) && tried > 0 && self.told.insert(id.clone()) {
                tracing::info!("{exe} 在运行，没找到它的托盘图标（可能没有图标，或用了屏风认不出的方式）");
            }
        }
    }
}
