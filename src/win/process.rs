//! 进程识别：pid → exe 名，以及它（或往上 4 层父进程）是不是会议软件 / 受保护程序。
//! 微信、飞书都是多进程，窗口和声音常在子进程里，所以要沿父进程往上找。
//! 但找到了也只认同名进程和规则 childExe 里列出的子进程：在 QQ 里点链接打开的 Chrome，
//! 父进程也是 QQ，不能把它当成 QQ 藏掉、静音（系统设计「守护 · 目标识别」）。

use std::collections::HashMap;
use std::sync::Arc;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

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

/// 进程 exe 的完整路径（取程序图标用）。进程已退出或没权限就 None。
pub fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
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

    /// 规则更新时替换规则并清空缓存。
    pub fn set_rules(&mut self, rules: Arc<Rules>) {
        self.rules = rules;
        self.cache.clear();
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

    /// 一次快照把当前所有进程都分类好（开始保护时调，之后新会话来时直接查缓存）。
    pub fn prime(&mut self) {
        let table = process_table();
        for &p in table.keys() {
            self.cache.entry(p).or_insert_with(|| Arc::new(classify(&self.rules, p, &table)));
        }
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
    let own = table.get(&pid).map(|(_, e)| e.clone()).unwrap_or_default();
    let mut info = ProcInfo { exe: own.clone(), ..Default::default() };
    let mut cur = pid;
    for _ in 0..5 {
        let Some((parent, exe)) = table.get(&cur) else { break };
        if info.protected.is_none() {
            info.protected = rules.protected_app_of(exe).filter(|a| a.owns(&own)).map(|a| a.id.clone());
        }
        if info.meeting.is_none() {
            info.meeting = rules.meeting_app_of(exe).filter(|a| a.owns(&own)).map(|a| a.id.clone());
        }
        if *parent == 0 || *parent == cur {
            break;
        }
        cur = *parent;
    }
    info.never_mute = rules.is_never_mute(&own) || info.meeting.is_some();
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 进程关系照实机抄的：QQ 里点链接打开了 Chrome，Chrome 又开了子进程。
    fn table() -> HashMap<u32, (u32, String)> {
        [
            (100, (1, "explorer.exe")),
            (3824, (100, "QQ.exe")),
            (3900, (3824, "QQ.exe")),
            (3901, (3824, "QQEX.exe")),
            (40356, (3824, "chrome.exe")),
            (1468, (40356, "chrome.exe")),
            (3902, (3824, "cmd.exe")),
            (29164, (100, "Weixin.exe")),
            (29200, (29164, "WeChatAppEx.exe")),
            (29201, (29200, "WeChatAppEx.exe")),
            (500, (100, "Feishu.exe")),
            (501, (500, "Feishu.exe")),
            (502, (500, "msedge.exe")),
        ]
        .into_iter()
        .map(|(pid, (ppid, exe))| (pid, (ppid, exe.to_string())))
        .collect()
    }

    #[test]
    fn children_only_when_listed() {
        let rules = Rules::builtin();
        let t = table();
        let c = |pid| classify(&rules, pid, &t);
        assert_eq!(c(3824).protected.as_deref(), Some("qq"));
        assert_eq!(c(3900).protected.as_deref(), Some("qq"));
        assert_eq!(c(3901).protected.as_deref(), Some("qq"));
        // 从 QQ 打开的浏览器和命令行不算 QQ
        assert!(c(40356).protected.is_none());
        assert!(c(1468).protected.is_none());
        assert!(c(3902).protected.is_none());
        assert!(!c(1468).never_mute);
        // 微信小程序进程（含它自己的子进程）算微信
        assert_eq!(c(29201).protected.as_deref(), Some("wechat"));
        // 飞书子进程算飞书、不静音；从飞书打开的浏览器两样都不算
        assert_eq!(c(501).meeting.as_deref(), Some("feishu"));
        assert!(c(501).never_mute);
        assert!(c(502).meeting.is_none());
        assert!(!c(502).never_mute);
    }
}
