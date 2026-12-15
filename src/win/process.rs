//! 进程识别：pid → exe 名，以及它（或往上 4 层父进程）是不是会议软件 / 受保护程序。
//! 微信、浏览器、飞书都是多进程，窗口和声音常在子进程里，所以要沿父进程往上找。

use std::collections::HashMap;
use std::sync::Arc;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

use crate::store::rules::Rules;

/// pid -> (父 pid, exe 名)，一次快照。
pub fn process_table() -> HashMap<u32, (u32, String)> {
    let mut map = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                map.insert(e.th32ProcessID, (e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

#[derive(Debug, Clone, Default)]
pub struct ProcInfo {
    /// 进程自己的 exe 名
    pub exe: String,
    /// 命中的受保护程序 id（微信等），含子进程
    pub protected: Option<String>,
    /// 命中的会议软件 id，含子进程
    pub meeting: Option<String>,
    /// 永远不静音
    pub never_mute: bool,
}

impl ProcInfo {
    /// 要藏、要静音的：受保护程序，且不属于会议软件
    pub fn is_target(&self) -> bool {
        self.protected.is_some() && self.meeting.is_none()
    }
}

/// 带缓存的分类器。每个线程自己持有一个，遇到新 pid 才拍进程快照。
pub struct Classifier {
    rules: Arc<Rules>,
    cache: HashMap<u32, Arc<ProcInfo>>,
}

impl Classifier {
    pub fn new(rules: Arc<Rules>) -> Classifier {
        Classifier { rules, cache: HashMap::new() }
    }

    /// pid 会被系统复用，每轮保护开始时清一次。
    pub fn clear(&mut self) {
        self.cache.clear();
    }

    pub fn get(&mut self, pid: u32) -> Arc<ProcInfo> {
        if let Some(v) = self.cache.get(&pid) {
            return v.clone();
        }
        let table = process_table();
        let info = Arc::new(classify(&self.rules, pid, &table));
        self.cache.insert(pid, info.clone());
        info
    }

    /// 一次快照分类多个 pid（批量枚举窗口、扫音频会话时用）。
    pub fn get_many(&mut self, pids: &[u32]) -> Vec<Arc<ProcInfo>> {
        if pids.iter().any(|p| !self.cache.contains_key(p)) {
            let table = process_table();
            for &p in pids {
                self.cache.entry(p).or_insert_with(|| Arc::new(classify(&self.rules, p, &table)));
            }
        }
        pids.iter().map(|p| self.cache[p].clone()).collect()
    }
}

fn classify(rules: &Rules, pid: u32, table: &HashMap<u32, (u32, String)>) -> ProcInfo {
    let mut info = ProcInfo { exe: table.get(&pid).map(|(_, e)| e.clone()).unwrap_or_default(), ..Default::default() };
    let mut cur = pid;
    for _ in 0..5 {
        let Some((parent, exe)) = table.get(&cur) else { break };
        if info.protected.is_none() {
            info.protected = rules.protected_app_of(exe).map(|a| a.id.clone());
        }
        if info.meeting.is_none() {
            info.meeting = rules.meeting_app_of(exe).map(|a| a.id.clone());
        }
        info.never_mute |= rules.is_never_mute(exe);
        if *parent == 0 || *parent == cur {
            break;
        }
        cur = *parent;
    }
    info
}
