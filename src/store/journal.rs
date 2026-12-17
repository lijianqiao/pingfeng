//! 恢复日志 recovery.journal（JSON Lines）。
//!
//! 每次隐藏窗口、托盘图标、静音之前追加一条记录；恢复后追加一条 restored；
//! 整轮恢复完归档成 .done（保留最近 5 份）并清空当前日志。
//! 程序崩溃或被杀后，下次启动读这个文件，把没恢复的逆序恢复。

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 归档的 .done 恢复日志保留几份（系统设计「恢复与崩溃恢复」）
pub const KEEP_DONE: usize = 5;

/// 恢复日志格式版本（2026-12-17，v0.1.1）。每份日志第一行是 {"op":"meta","version":N}；
/// 没有这一行的是第 1 版（v0.1.0 及以前），格式相同，照常读。
pub const JOURNAL_VERSION: u32 = 2;

/// 窗口位置，对应 Win32 WINDOWPLACEMENT，存成平台无关的结构。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Placement {
    pub flags: u32,
    pub show_cmd: u32,
    pub min: (i32, i32),
    pub max: (i32, i32),
    /// left, top, right, bottom
    pub normal: (i32, i32, i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    /// 普通窗口：共享结束要恢复
    Window,
    /// 消息弹窗、托盘预览：只藏不恢复（过时的弹窗再弹出来反而奇怪）
    Popup,
    /// Windows 系统通知横幅：只藏不恢复，不写恢复日志；下一条通知来时系统自己会再显示它
    Toast,
    /// 桌面图标层（资源管理器的 SysListView32）：清场时藏，恢复时原样显示
    DesktopIcons,
}

impl WindowKind {
    /// 结束保护、崩溃恢复时要还原的
    pub fn restorable(self) -> bool {
        matches!(self, WindowKind::Window | WindowKind::DesktopIcons)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRecord {
    pub hwnd: u64,
    pub pid: u32,
    pub exe: String,
    pub class: String,
    pub kind: WindowKind,
    pub placement: Placement,
    /// 记录时距开机的毫秒数
    pub at_ms: u64,
    /// 铺满整个显示器（全屏游戏）：藏之前先最小化，恢复时 SW_RESTORE
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fullscreen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecord {
    /// 设备 id | 会话实例 id，进程活着时稳定
    pub key: String,
    pub pid: u32,
    pub exe: String,
    pub prev_mute: bool,
}

/// 名单程序的托盘图标（系统设计「守护 · 托盘图标一起藏」）：由所属窗口 + uID 标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TrayRecord {
    /// 图标所属窗口（常是隐藏窗口或消息窗口）
    pub hwnd: u64,
    pub uid: u32,
    /// 防止窗口句柄被复用
    pub pid: u32,
    pub exe: String,
}

impl TrayRecord {
    pub fn same_icon(&self, o: &TrayRecord) -> bool {
        self.hwnd == o.hwnd && self.uid == o.uid
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Entry {
    Window(WindowRecord),
    Audio(AudioRecord),
    Tray(TrayRecord),
    RestoredWindow {
        hwnd: u64,
    },
    RestoredAudio {
        key: String,
    },
    RestoredTray {
        hwnd: u64,
        uid: u32,
    },
    /// 日志格式版本（每份日志第一行）
    Meta {
        version: u32,
    },
}

/// 日志里还没恢复的项，按写入顺序。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pending {
    pub windows: Vec<WindowRecord>,
    pub audio: Vec<AudioRecord>,
    pub trays: Vec<TrayRecord>,
    /// 读不懂的行数（截断的最后一行等）
    pub bad_lines: usize,
    /// 日志格式版本（没有 meta 行的旧日志是 1）
    pub version: u32,
}

impl Pending {
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.audio.is_empty() && self.trays.is_empty()
    }
}

/// 解析日志文本，算出还没恢复的项。同一个 hwnd 多次记录只留第一次（原始位置）。
pub fn pending_from_text(text: &str) -> Pending {
    let mut entries = Vec::new();
    let mut bad = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Entry>(line) {
            Ok(e) => entries.push(e),
            Err(_) => bad += 1,
        }
    }
    let mut restored_w = HashSet::new();
    let mut restored_a = HashSet::new();
    let mut restored_t = HashSet::new();
    for e in &entries {
        match e {
            Entry::RestoredWindow { hwnd } => {
                restored_w.insert(*hwnd);
            }
            Entry::RestoredAudio { key } => {
                restored_a.insert(key.clone());
            }
            Entry::RestoredTray { hwnd, uid } => {
                restored_t.insert((*hwnd, *uid));
            }
            _ => {}
        }
    }
    let version =
        entries.iter().find_map(|e| if let Entry::Meta { version } = e { Some(*version) } else { None }).unwrap_or(1);
    let mut out = Pending { bad_lines: bad, version, ..Default::default() };
    let mut seen_w = HashSet::new();
    let mut seen_a = HashSet::new();
    let mut seen_t = HashSet::new();
    for e in entries {
        match e {
            Entry::Window(w) if !restored_w.contains(&w.hwnd) && seen_w.insert(w.hwnd) => out.windows.push(w),
            Entry::Audio(a) if !restored_a.contains(&a.key) && seen_a.insert(a.key.clone()) => out.audio.push(a),
            Entry::Tray(t) if !restored_t.contains(&(t.hwnd, t.uid)) && seen_t.insert((t.hwnd, t.uid)) => {
                out.trays.push(t)
            }
            _ => {}
        }
    }
    out
}

/// 解析日志文本，取出所有 Window/Audio/Tray 记录（忽略已恢复标记）。
/// 用于对已归档的 .done 日志做「窗口找回」：同一个 hwnd / key 只保留第一次记录。
pub fn all_records_from_text(text: &str) -> Pending {
    let mut out = Pending::default();
    let mut seen_w = HashSet::new();
    let mut seen_a = HashSet::new();
    let mut seen_t = HashSet::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Entry>(line) {
            Ok(Entry::Window(w)) if seen_w.insert(w.hwnd) => out.windows.push(w),
            Ok(Entry::Audio(a)) if seen_a.insert(a.key.clone()) => out.audio.push(a),
            Ok(Entry::Tray(t)) if seen_t.insert((t.hwnd, t.uid)) => out.trays.push(t),
            Ok(_) => {}
            Err(_) => out.bad_lines += 1,
        }
    }
    out
}

pub struct Journal {
    path: PathBuf,
    file: File,
}

impl Journal {
    pub fn open(path: &Path) -> io::Result<Journal> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Journal { path: path.to_path_buf(), file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 追加一条并立刻落到系统缓存。进程被杀也不会丢（断电丢了也无所谓，窗口状态也没了）。
    pub fn append(&mut self, e: &Entry) -> io::Result<()> {
        self.append_many(std::slice::from_ref(e))
    }

    /// 空日志先写一行格式版本。core 和音频线程各有一个追加句柄，偶尔都写一行也无妨（读的时候取第一个）。
    fn meta_if_empty(&self, buf: &mut String) -> io::Result<()> {
        if std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0) == 0 {
            buf.push_str(&serde_json::to_string(&Entry::Meta { version: JOURNAL_VERSION }).map_err(io::Error::other)?);
            buf.push('\n');
        }
        Ok(())
    }

    /// 一次追加多条，只 flush 一次（开始保护时整批窗口先记日志再动手）。
    pub fn append_many(&mut self, es: &[Entry]) -> io::Result<()> {
        if es.is_empty() {
            return Ok(());
        }
        let mut buf = String::new();
        self.meta_if_empty(&mut buf)?;
        for e in es {
            buf.push_str(&serde_json::to_string(e).map_err(io::Error::other)?);
            buf.push('\n');
        }
        self.file.write_all(buf.as_bytes())?;
        self.file.flush()
    }

    pub fn read_pending(&self) -> io::Result<Pending> {
        read_pending(&self.path)
    }

    /// 全部恢复完后清空。
    pub fn clear(&mut self) -> io::Result<()> {
        // Windows 上追加模式的句柄没有截断权限（不带 FILE_WRITE_DATA），另开一个写句柄截断。
        // 追加句柄之后照样写在文件末尾；音频线程另开的追加句柄同理。
        OpenOptions::new().write(true).truncate(true).open(&self.path)?;
        Ok(())
    }

    /// 全部恢复完后归档：复制成 recovery.<stamp>.done，清空当前日志，只留最近 keep 份供排查。
    /// 用「复制 + 清空」而不是改名：core 和音频线程的追加句柄一直开着，改名后它们会写进旧文件。
    /// stamp 要按时间排序后字典序也有序（如 20261215-153000-123）。
    pub fn archive(&mut self, stamp: &str, keep: usize) -> io::Result<()> {
        if std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0) == 0 {
            return Ok(());
        }
        let dir = self.path.parent().unwrap_or(Path::new(".")).to_path_buf();
        std::fs::copy(&self.path, dir.join(format!("recovery.{stamp}.done")))?;
        self.clear()?;
        let mut done: Vec<PathBuf> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("recovery.") && n.ends_with(".done"))
            })
            .collect();
        done.sort();
        let extra = done.len().saturating_sub(keep);
        for old in &done[..extra] {
            std::fs::remove_file(old)?;
        }
        Ok(())
    }
}

pub fn read_pending(path: &Path) -> io::Result<Pending> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(pending_from_text(&t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Pending::default()),
        Err(e) => Err(e),
    }
}

/// 读出一份归档日志里的所有窗口和声音记录（忽略 Restored 标记）。
pub fn read_all_records(path: &Path) -> io::Result<Pending> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(all_records_from_text(&t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Pending::default()),
        Err(e) => Err(e),
    }
}

/// 找同目录下最近一份归档的 recovery.*.done。
/// 最近一份归档，而且是 max_age 以内归档的（打磨方案 B13：太旧的归档里的窗口，
/// 用户后来多半自己藏起来了，「窗口找回」不该再把它们翻出来）。
pub fn recent_done(journal_path: &Path, max_age: std::time::Duration) -> io::Result<Option<PathBuf>> {
    let Some(p) = latest_done(journal_path)? else { return Ok(None) };
    let fresh = std::fs::metadata(&p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age <= max_age);
    Ok(fresh.then_some(p))
}

pub fn latest_done(journal_path: &Path) -> io::Result<Option<PathBuf>> {
    let dir = journal_path.parent().unwrap_or(Path::new("."));
    let mut done: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("recovery.") && n.ends_with(".done"))
            })
            .collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    done.sort();
    Ok(done.pop())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(hwnd: u64, x: i32) -> WindowRecord {
        WindowRecord {
            hwnd,
            pid: 42,
            exe: "Weixin.exe".into(),
            class: "Qt51514QWindowIcon".into(),
            kind: WindowKind::Window,
            placement: Placement { show_cmd: 1, normal: (x, 0, x + 100, 100), ..Default::default() },
            at_ms: 0,
            fullscreen: false,
        }
    }

    #[test]
    fn pending_skips_restored_and_keeps_first_record() {
        let a = AudioRecord { key: "dev|s1".into(), pid: 42, exe: "Weixin.exe".into(), prev_mute: false };
        let lines = [
            Entry::Window(w(1, 10)),
            Entry::Window(w(2, 20)),
            Entry::Audio(a.clone()),
            Entry::Window(w(1, 99)), // 放行后又被重新隐藏，保留最初的位置
            Entry::RestoredWindow { hwnd: 2 },
        ];
        let text: String = lines.iter().map(|e| serde_json::to_string(e).unwrap() + "\n").collect();
        let p = pending_from_text(&format!("{}{{\"op\":\"window\",\"hw", text)); // 末行被截断
        assert_eq!(p.windows, vec![w(1, 10)]);
        assert_eq!(p.audio, vec![a]);
        assert_eq!(p.bad_lines, 1);
    }

    /// 第 1 版日志（没有 meta 行）照常读；第 2 版的 meta 行不算读不懂，版本号读得出来。
    #[test]
    fn versions_and_legacy() {
        let legacy = format!("{}\n", serde_json::to_string(&Entry::Window(w(7, 0))).unwrap());
        let p = pending_from_text(&legacy);
        assert_eq!((p.version, p.windows.len(), p.bad_lines), (1, 1, 0));
        let v2 = format!("{{\"op\":\"meta\",\"version\":2}}\n{legacy}");
        let p = pending_from_text(&v2);
        assert_eq!((p.version, p.windows.len(), p.bad_lines), (2, 1, 0));
    }

    #[test]
    fn append_many_is_one_batch() {
        let path = std::env::temp_dir().join("pingfeng-test-append-many.journal");
        let _ = std::fs::remove_file(&path);
        let mut j = Journal::open(&path).unwrap();
        j.append_many(&[]).unwrap();
        j.append_many(&[Entry::Window(w(1, 0)), Entry::Window(w(2, 0))]).unwrap();
        let p = j.read_pending().unwrap();
        assert_eq!(p.windows.len(), 2);
        assert_eq!(p.bad_lines, 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn recent_done_skips_old_archives() {
        let dir = std::env::temp_dir().join("pingfeng-test-recent-done");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let journal = dir.join("recovery.journal");
        assert_eq!(recent_done(&journal, std::time::Duration::from_secs(60)).unwrap(), None);
        std::fs::write(dir.join("recovery.20261217-000000-000.done"), "{}").unwrap();
        assert!(recent_done(&journal, std::time::Duration::from_secs(60)).unwrap().is_some());
        assert_eq!(recent_done(&journal, std::time::Duration::ZERO).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn journal_roundtrip_and_clear() {
        let dir = std::env::temp_dir().join(format!("pingfeng-journal-{}", std::process::id()));
        let path = dir.join("recovery.journal");
        let _ = std::fs::remove_file(&path);
        let mut j = Journal::open(&path).unwrap();
        j.append(&Entry::Window(w(7, 0))).unwrap();
        assert_eq!(j.read_pending().unwrap().windows.len(), 1);
        j.append(&Entry::RestoredWindow { hwnd: 7 }).unwrap();
        assert!(j.read_pending().unwrap().is_empty());
        j.append(&Entry::Window(w(8, 0))).unwrap();
        j.clear().unwrap();
        assert!(j.read_pending().unwrap().is_empty());
        // 清空后继续追加仍然可用
        j.append(&Entry::Window(w(9, 0))).unwrap();
        assert_eq!(j.read_pending().unwrap().windows[0].hwnd, 9);
    }

    #[test]
    fn archive_keeps_latest_and_clears() {
        let dir = std::env::temp_dir().join(format!("pingfeng-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("recovery.journal");
        let mut j = Journal::open(&path).unwrap();
        // 空日志不归档
        j.archive("20261215-000000-000", 2).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        for i in 1..=3 {
            j.append(&Entry::Window(w(i, 0))).unwrap();
            j.archive(&format!("20261215-00000{i}-000"), 2).unwrap();
        }
        assert!(j.read_pending().unwrap().is_empty());
        let mut names: Vec<String> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(
            names,
            ["recovery.20261215-000002-000.done", "recovery.20261215-000003-000.done", "recovery.journal"]
        );
        // 归档内容就是当时的日志
        let last = read_pending(&dir.join("recovery.20261215-000003-000.done")).unwrap();
        assert_eq!(last.windows[0].hwnd, 3);
        assert_eq!(latest_done(&path).unwrap(), Some(dir.join("recovery.20261215-000003-000.done")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tray_records_pending_until_restored() {
        let t = |hwnd, uid| TrayRecord { hwnd, uid, pid: 7, exe: "QQ.exe".into() };
        let lines =
            [Entry::Tray(t(5, 3)), Entry::Tray(t(5, 4)), Entry::Tray(t(5, 3)), Entry::RestoredTray { hwnd: 5, uid: 4 }];
        let text: String = lines.iter().map(|e| serde_json::to_string(e).unwrap() + "\n").collect();
        let p = pending_from_text(&text);
        assert_eq!(p.trays, vec![t(5, 3)]);
        assert!(!p.is_empty());
        assert_eq!(all_records_from_text(&text).trays, vec![t(5, 3), t(5, 4)]);
        assert!(text.contains("\"op\":\"tray\""));
    }

    #[test]
    fn all_records_ignores_restored_marks() {
        let a = AudioRecord { key: "dev|s1".into(), pid: 42, exe: "Weixin.exe".into(), prev_mute: false };
        let lines = [
            Entry::Window(w(1, 10)),
            Entry::Audio(a.clone()),
            Entry::RestoredWindow { hwnd: 1 },
            Entry::RestoredAudio { key: "dev|s1".into() },
            Entry::Window(w(1, 99)),
        ];
        let text: String = lines.iter().map(|e| serde_json::to_string(e).unwrap() + "\n").collect();
        assert!(pending_from_text(&text).is_empty());
        let all = all_records_from_text(&text);
        assert_eq!(all.windows, vec![w(1, 10)]);
        assert_eq!(all.audio, vec![a]);
    }
}
