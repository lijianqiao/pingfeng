//! 进程识别：pid → exe 名，以及它（或往上 4 层父进程）是不是会议软件 / 受保护程序。
//! 微信、飞书都是多进程，窗口和声音常在子进程里，所以要沿父进程往上找。
//! 但找到了也只认同名进程和规则 childExe 里列出的子进程：在 QQ 里点链接打开的 Chrome，
//! 父进程也是 QQ，不能把它当成 QQ 藏掉、静音（系统设计「守护 · 目标识别」）。
//!
//! 勾了「整套一起藏」的程序另算两种（系统设计「守护 · 整套一起藏」）：
//! 1. 和它在同一个安装文件夹（含子文件夹）里的程序；盘符根目录、Program Files、Windows、用户目录这类大文件夹不算
//! 2. 它启动的程序（往上找 4 层），浏览器、命令行和系统程序除外

use std::collections::HashMap;
use std::sync::Arc;

use windows::Win32::Foundation::FILETIME;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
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

/// 进程身份：pid 会被系统复用，加上进程创建时间才唯一（打磨方案 B6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcId {
    pub pid: u32,
    /// 进程创建时间（FILETIME，100 ns）；打不开的进程为 0（未知）
    pub created: u64,
}

/// 进程创建时间（FILETIME，100 ns 单位）。打不开（已退出、权限不够）返回 0。约 10–20 µs。
pub fn created_at(pid: u32) -> u64 {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0 };
        let (mut c, mut e, mut k, mut u) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let r = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
        let _ = CloseHandle(h);
        if r.is_err() {
            return 0;
        }
        (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime)
    }
}

/// 现在的时间（FILETIME，100 ns 单位），和进程创建时间可比。
fn now_filetime() -> u64 {
    let ft = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

/// 进程的 exe 名（不带路径）；打不开返回空串。
pub fn exe_name_of(pid: u32) -> String {
    image_path(pid).and_then(|p| p.rsplit('\\').next().map(str::to_string)).unwrap_or_default()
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

/// 进程是不是以管理员身份运行（提升过权限）。连令牌都打不开的，按提升过算（比我们权限高）。
/// 进程打不开（已退出）返回 false。
pub fn is_elevated(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let r = token_elevated(h);
        let _ = CloseHandle(h);
        r.unwrap_or(true)
    }
}

/// 屏风自己是不是以管理员身份运行。
pub fn self_elevated() -> bool {
    unsafe { token_elevated(GetCurrentProcess()).unwrap_or(false) }
}

/// # Safety
/// `process` 是有 PROCESS_QUERY_LIMITED_INFORMATION 权限的有效进程句柄。
unsafe fn token_elevated(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let r = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut e as *mut TOKEN_ELEVATION as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        r.ok()?;
        Some(e.TokenIsElevated != 0)
    }
}

/// 名单程序（开没开都算）中正在以管理员身份运行、普通权限的屏风藏不了的，按名单顺序返回 id。
/// 屏风自己是管理员身份时为空（系统设计「可靠性与边界情况」）。
pub fn elevated_apps(rules: &Rules) -> Vec<String> {
    if self_elevated() {
        return Vec::new();
    }
    let table = process_table();
    rules
        .protected_apps
        .iter()
        .filter(|a| table.iter().any(|(&pid, (_, exe))| a.owns(exe) && is_elevated(pid)))
        .map(|a| a.id.clone())
        .collect()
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

/// 不算「安装文件夹」的大文件夹（小写、不带结尾的 \）：Program Files、Windows、用户目录，
/// 以及下载、桌面、文档这类「什么都往里放」的文件夹（含被重定向到 OneDrive 的）。盘符根目录另判。
fn banned_dirs() -> Vec<String> {
    let mut v: Vec<String> =
        ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "SystemRoot", "USERPROFILE", "ProgramData", "OneDrive"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .map(|v| norm(&v))
            .filter(|v| !v.is_empty())
            .collect();
    v.extend(known_folders());
    v
}

/// 下载、桌面、文档、音乐、图片、视频的实际位置（可能被重定向）。
fn known_folders() -> Vec<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos,
        KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };
    let ids =
        [FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos];
    ids.iter()
        .filter_map(|id| unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s.map(|s| norm(&s))
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// 屏风自己的 exe 名（小写）：屏风和它的看门狗永远不算任何程序，不藏、不静音（打磨方案 A3）。
fn self_exe() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
            .unwrap_or_else(|| "pingfeng.exe".into())
    })
}

/// 小写、去掉结尾的 \。
fn norm(p: &str) -> String {
    p.trim().trim_end_matches(['\\', '/']).to_lowercase()
}

/// 这个文件夹能不能当「安装文件夹」：不是盘符根目录，不是大文件夹本身，不在 Windows 文件夹里面，
/// 也不是用户目录下的一级文件夹（下载、桌面这类，打磨方案 A4）。
fn install_dir_ok(dir: &str, banned: &[String]) -> bool {
    let d = norm(dir);
    if d.len() <= 2 || !d.contains('\\') {
        return false;
    }
    let windows = std::env::var("SystemRoot").map(|v| norm(&v)).unwrap_or_else(|_| r"c:\windows".into());
    let user = std::env::var("USERPROFILE").map(|v| norm(&v)).unwrap_or_default();
    let under_user_root = !user.is_empty() && d.rsplit_once('\\').is_some_and(|(parent, _)| parent == user);
    !banned.contains(&d) && d != windows && !d.starts_with(&format!("{windows}\\")) && !under_user_root
}

/// 一次进程快照对应的「整套一起藏」上下文：各程序的安装文件夹，加上按需查的进程路径。
struct Family<'a> {
    rules: &'a Rules,
    /// (程序 id, 安装文件夹，小写不带结尾 \)
    dirs: Vec<(String, String)>,
    paths: HashMap<u32, Option<String>>,
    lookup: &'a dyn Fn(u32) -> Option<String>,
}

impl<'a> Family<'a> {
    fn new(
        rules: &'a Rules,
        table: &HashMap<u32, (u32, String)>,
        lookup: &'a dyn Fn(u32) -> Option<String>,
    ) -> Family<'a> {
        let mut f = Family { rules, dirs: Vec::new(), paths: HashMap::new(), lookup };
        let apps: Vec<_> = rules.protected_apps.iter().filter(|a| a.enabled && a.whole_family()).collect();
        if apps.is_empty() {
            return f;
        }
        let banned = banned_dirs();
        for app in apps {
            let mut cands: Vec<String> = app.install_dir.iter().cloned().collect();
            for (&pid, (_, exe)) in table {
                if app.exe.iter().any(|e| e.eq_ignore_ascii_case(exe))
                    && let Some(p) = f.path(pid)
                    && let Some(dir) = std::path::Path::new(&p).parent()
                {
                    cands.push(dir.to_string_lossy().to_string());
                }
            }
            for d in cands {
                let d = norm(&d);
                if install_dir_ok(&d, &banned) && !f.dirs.iter().any(|(id, x)| id == &app.id && *x == d) {
                    f.dirs.push((app.id.clone(), d));
                }
            }
        }
        f
    }

    fn path(&mut self, pid: u32) -> Option<String> {
        let lookup = self.lookup;
        self.paths.entry(pid).or_insert_with(|| lookup(pid).map(|p| p.to_lowercase())).clone()
    }

    /// 这个进程的 exe 在哪个整套程序的安装文件夹里。
    fn by_dir(&mut self, pid: u32) -> Option<String> {
        if self.dirs.is_empty() {
            return None;
        }
        let p = self.path(pid)?;
        self.dirs.iter().find(|(_, d)| p.starts_with(&format!("{d}\\"))).map(|(id, _)| id.clone())
    }

    /// 这个进程本身算不算某个整套程序（exe 同名，或在它的安装文件夹里）。
    fn member(&mut self, pid: u32, exe: &str) -> Option<String> {
        if let Some(a) = self.rules.protected_app_of(exe).filter(|a| a.whole_family()) {
            return Some(a.id.clone());
        }
        self.by_dir(pid)
    }
}

/// 缓存里的一项：分类结果、分类时这个 pid 对应的进程（创建时间）、上次确认的时刻。
struct Cached {
    info: Arc<ProcInfo>,
    created: u64,
    checked: std::time::Instant,
}

/// 命中缓存后多久才重新确认一次 pid 没被复用
const RECHECK: std::time::Duration = std::time::Duration::from_secs(2);

/// 带缓存的分类器。每个线程自己持有一个。
///
/// 2026-12-17（v0.1.1，打磨方案 P1 / B6）：原来每个没见过的 pid 都要拍一次完整的进程快照（实测 6 ms），
/// 每轮保护开始还要清空缓存，钩子回调里会排起长队。现在：
/// - 保留最近一次快照表。没见过的 pid 如果在表里、而且进程创建时间早于拍表的时刻，直接用这张表分类；
///   不在表里（新进程）才重拍。
/// - 缓存按 (pid, 创建时间) 认：命中后超过 2 秒才重新看一次创建时间，pid 被复用就重新分类。
///   所以换代时不用再清空缓存。
pub struct Classifier {
    rules: Arc<Rules>,
    cache: HashMap<u32, Cached>,
    /// 最近一次进程快照和拍的时刻（FILETIME）
    table: HashMap<u32, (u32, String)>,
    table_at: u64,
}

impl Classifier {
    pub fn new(rules: Arc<Rules>) -> Classifier {
        Classifier { rules, cache: HashMap::new(), table: HashMap::new(), table_at: 0 }
    }

    /// 拍一张新的进程快照。
    fn refresh_table(&mut self) {
        self.table_at = now_filetime();
        self.table = process_table();
    }

    /// 这个 pid 能不能用现有的快照表分类：在表里，且进程是在拍表之前创建的（不是复用了 pid 的新进程）。
    fn table_has(&self, pid: u32, created: u64) -> bool {
        self.table.contains_key(&pid) && (created == 0 || created <= self.table_at)
    }

    /// 缓存里的这一项还能不能用（pid 没被复用）。超过 2 秒没确认的看一次创建时间。
    fn still_valid(&mut self, pid: u32) -> bool {
        let Some(c) = self.cache.get_mut(&pid) else { return false };
        if c.checked.elapsed() < RECHECK {
            return true;
        }
        let now = created_at(pid);
        if now != 0 && c.created != 0 && now != c.created {
            return false;
        }
        c.checked = std::time::Instant::now();
        true
    }

    /// 分类一批没缓存（或缓存失效）的 pid，必要时只重拍一次快照。
    fn classify_missing(&mut self, pids: &[u32]) {
        let created: Vec<(u32, u64)> = pids.iter().map(|&p| (p, created_at(p))).collect();
        if created.iter().any(|&(p, c)| !self.table_has(p, c)) {
            self.refresh_table();
        }
        let table = std::mem::take(&mut self.table);
        {
            let mut fam = Family::new(&self.rules, &table, &image_path);
            for (p, c) in created {
                let info = Arc::new(classify(&self.rules, p, &table, &mut fam));
                self.cache.insert(p, Cached { info, created: c, checked: std::time::Instant::now() });
            }
        }
        self.table = table;
    }

    /// 规则更新时替换规则并清空缓存。
    pub fn set_rules(&mut self, rules: Arc<Rules>) {
        self.rules = rules;
        self.cache.clear();
    }

    /// 丢掉全部分类结果（规则或「整套」用到的安装文件夹可能变了）。快照表留着。
    pub fn clear(&mut self) {
        self.cache.clear();
    }

    /// pid 被别的程序复用了：丢掉这个 pid 的缓存。
    pub fn forget(&mut self, pid: u32) {
        self.cache.remove(&pid);
    }

    pub fn get(&mut self, pid: u32) -> Arc<ProcInfo> {
        self.get_many(&[pid]).pop().unwrap_or_default()
    }

    /// 一次把当前所有进程都分类好（开始静音时调，之后新会话来时直接查缓存）。
    pub fn prime(&mut self) {
        self.refresh_table();
        let pids: Vec<u32> = self.table.keys().copied().filter(|p| !self.cache.contains_key(p)).collect();
        self.classify_missing(&pids);
    }

    /// 分类多个 pid：缓存有效的直接用，其余最多重拍一次快照（批量枚举窗口、扫音频会话时用）。
    pub fn get_many(&mut self, pids: &[u32]) -> Vec<Arc<ProcInfo>> {
        let mut missing: Vec<u32> = Vec::new();
        for &p in pids {
            if !self.still_valid(p) && !missing.contains(&p) {
                missing.push(p);
            }
        }
        if !missing.is_empty() {
            self.classify_missing(&missing);
        }
        pids.iter().map(|p| self.cache.get(p).map(|c| c.info.clone()).unwrap_or_default()).collect()
    }

    /// 这个 pid 当前的进程身份。
    #[allow(dead_code)] // 托盘、恢复日志以后也按它认
    pub fn id_of(pid: u32) -> ProcId {
        ProcId { pid, created: created_at(pid) }
    }
}

fn classify(rules: &Rules, pid: u32, table: &HashMap<u32, (u32, String)>, fam: &mut Family<'_>) -> ProcInfo {
    let own = table.get(&pid).map(|(_, e)| e.clone()).unwrap_or_default();
    let mut info = ProcInfo { exe: own.clone(), ..Default::default() };
    // 屏风自己（含看门狗）：不管放在哪个文件夹、被谁启动，都不算任何程序
    if pid == std::process::id() || own.to_lowercase() == self_exe() {
        info.never_mute = true;
        return info;
    }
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
    if info.protected.is_none() && info.meeting.is_none() && has_family(rules) {
        info.protected = family_of(rules, pid, &own, table, fam);
    }
    info.never_mute = rules.is_never_mute(&own) || info.meeting.is_some();
    info
}

fn has_family(rules: &Rules) -> bool {
    rules.protected_apps.iter().any(|a| a.enabled && a.whole_family())
}

/// 整套一起藏：同一安装文件夹里的程序，或者它启动的程序（浏览器、命令行和系统程序除外）。
fn family_of(
    rules: &Rules,
    pid: u32,
    own: &str,
    table: &HashMap<u32, (u32, String)>,
    fam: &mut Family<'_>,
) -> Option<String> {
    if own.is_empty() || rules.family_excluded(own) || rules.is_never_mute(own) {
        return None;
    }
    if let Some(id) = fam.by_dir(pid) {
        return Some(id);
    }
    let mut cur = pid;
    for _ in 0..4 {
        let (parent, _) = table.get(&cur)?;
        if *parent == 0 || *parent == cur {
            return None;
        }
        cur = *parent;
        let (_, exe) = table.get(&cur)?;
        // 经浏览器、命令行、资源管理器开出来的不算它启动的（它们自己在名单里也不往下传）
        if rules.family_excluded(exe) {
            return None;
        }
        if let Some(id) = fam.member(cur, exe) {
            return Some(id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::rules::ProtectedApp;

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
        let none = |_: u32| None;
        let c = |pid| classify(&rules, pid, &t, &mut Family::new(&rules, &t, &none));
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

    /// 游戏中心 → 启动器 → 游戏本体：启动器拉起游戏后自己退出了，游戏照样靠安装文件夹认出来；
    /// 从游戏中心打开的浏览器、命令行不算。
    #[test]
    fn whole_family() {
        let mut rules = Rules::builtin();
        rules.protected_apps.push(ProtectedApp {
            id: "custom:gamecenter.exe".into(),
            name: "游戏中心".into(),
            exe: vec!["GameCenter.exe".into()],
            child_exe: Vec::new(),
            enabled: true,
            family: Some(true),
            install_dir: Some(r"D:\Games\Center".into()),
        });
        rules.protected_apps.push(ProtectedApp {
            id: "custom:tool.exe".into(),
            name: "放在大文件夹里的工具".into(),
            exe: vec!["tool.exe".into()],
            child_exe: Vec::new(),
            enabled: true,
            family: Some(true),
            install_dir: Some(r"D:\".into()),
        });
        let t: HashMap<u32, (u32, String)> = [
            (100, (1, "explorer.exe")),
            (200, (100, "GameCenter.exe")),
            (201, (200, "Launcher.exe")),
            (202, (200, "chrome.exe")),
            (203, (200, "cmd.exe")),
            (204, (203, "helper.exe")),
            // 启动器已退出，游戏的父进程不在了
            (300, (9999, "Game.exe")),
            (400, (100, "tool.exe")),
            (401, (100, "other.exe")),
            (500, (100, "notepad.exe")),
        ]
        .into_iter()
        .map(|(pid, (ppid, exe))| (pid, (ppid, exe.to_string())))
        .collect();
        let paths: HashMap<u32, &str> = [
            (200, r"D:\Games\Center\GameCenter.exe"),
            (201, r"D:\Games\Center\Launcher.exe"),
            (202, r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            (203, r"C:\Windows\System32\cmd.exe"),
            (204, r"E:\x\helper.exe"),
            (300, r"D:\Games\Center\Games\Foo\Game.exe"),
            (400, r"D:\tool.exe"),
            (401, r"D:\other.exe"),
            (500, r"C:\Windows\notepad.exe"),
        ]
        .into_iter()
        .collect();
        let lookup = |pid: u32| paths.get(&pid).map(|s| s.to_string());
        let mut fam = Family::new(&rules, &t, &lookup);
        let mut c = |pid| classify(&rules, pid, &t, &mut fam).protected;
        let gc = Some("custom:gamecenter.exe".to_string());
        assert_eq!(c(200), gc);
        assert_eq!(c(201), gc, "同一安装文件夹");
        assert_eq!(c(300), gc, "子文件夹，启动器已退出也认得出");
        assert_eq!(c(202), None, "从游戏中心打开的浏览器不算");
        assert_eq!(c(203), None, "命令行不算");
        assert_eq!(c(204), None, "经命令行开出来的也不算：中间隔着浏览器、命令行就断开");
        assert_eq!(c(400), Some("custom:tool.exe".to_string()));
        assert_eq!(c(401), None, "盘符根目录不算安装文件夹");
        assert_eq!(c(500), None);
    }

    /// 用户目录下的一级文件夹（下载、桌面等）不算安装文件夹，再往下一层可以。
    #[test]
    fn user_root_children_are_not_install_dirs() {
        let Ok(user) = std::env::var("USERPROFILE") else { return };
        assert!(!install_dir_ok(&format!(r"{user}\Downloads"), &[]));
        assert!(!install_dir_ok(&format!(r"{user}\Desktop"), &[]));
        assert!(install_dir_ok(&format!(r"{user}\Games\Foo"), &[]));
        assert!(!install_dir_ok(&user, &banned_dirs()));
    }

    /// 快照表复用：pid 在表里、且进程创建得比拍表早才能用；创建时间未知（0）按能用算。
    #[test]
    fn snapshot_reuse_rules() {
        let mut c = Classifier::new(Arc::new(Rules::builtin()));
        c.table = [(10, (1, "QQ.exe".to_string()))].into_iter().collect();
        c.table_at = 1_000;
        assert!(c.table_has(10, 500));
        assert!(c.table_has(10, 0));
        assert!(!c.table_has(10, 2_000), "拍表之后才创建的进程复用了这个 pid");
        assert!(!c.table_has(11, 500), "新进程不在表里");
    }

    /// 屏风自己永远不算任何程序。
    #[test]
    fn self_is_never_a_target() {
        let rules = Rules::builtin();
        let me = std::process::id();
        let t: HashMap<u32, (u32, String)> = [(me, (1, "QQ.exe".to_string()))].into_iter().collect();
        let none = |_: u32| None;
        let info = classify(&rules, me, &t, &mut Family::new(&rules, &t, &none));
        assert!(info.protected.is_none() && info.never_mute);
    }
}
