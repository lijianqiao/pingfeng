//! 用户配置 config.json：只存用户的选择（开关、会议软件、黑名单、关键词、热键）。
//! 识别规则（exe、类名）在 rules 里，两者分开，规则升级不会冲掉用户的选择（系统设计「数据与存储」）。
//!
//! 读失败就把坏文件改名成 config.bad.json，再用默认值；写入先写临时文件再改名，不会写出半个文件。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::rules::{ProtectedApp, Rules};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub version: u32,
    /// 开机启动（写 HKCU\...\Run）
    pub autostart: bool,
    pub features: Features,
    /// 屏幕提示和战报出在哪块屏、停多久
    pub popups: Popups,
    /// 会议软件开关，按规则里的 id；没写的算开
    pub meeting_apps: BTreeMap<String, bool>,
    /// 内置黑名单程序的开关，按规则里的 id；没写的用规则里的默认值
    pub blacklist: BTreeMap<String, bool>,
    /// 用户自己加的程序
    pub custom_apps: Vec<CustomApp>,
    pub keywords: Vec<String>,
    pub hotkeys: Hotkeys,
    /// 严格模式：共享中任何情况都不放行（暂不进界面）
    pub strict_mode: bool,
    /// 防闪兜底（暂不进界面，还没实现）
    pub anti_flash: bool,
    /// 看过首次引导
    pub first_run_done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Features {
    /// 托盘「图标」：隐藏桌面图标
    pub hide_desktop_icons: bool,
    /// 托盘「通知」：静默拦截消息弹窗、托盘预览、系统通知横幅
    pub mute_notifications: bool,
    /// 托盘「声音」：静音黑名单程序
    pub mute_apps: bool,
    /// 共享结束后自动弹战报
    pub post_meeting_report: bool,
    /// 整屏共享提醒（识别做完技术验证前不生效）
    pub whole_screen_tip: bool,
}

impl Default for Features {
    fn default() -> Self {
        Features {
            hide_desktop_icons: true,
            mute_notifications: true,
            mute_apps: true,
            post_meeting_report: true,
            whole_screen_tip: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomApp {
    pub name: String,
    pub exe: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hotkeys {
    pub toggle_clear: String,
    pub pause: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys { toggle_clear: "Ctrl+Alt+H".into(), pause: "Ctrl+Alt+P".into() }
    }
}

/// 屏幕提示（S4）和会后战报（S5）出在哪块屏、停多久。设置窗「概览」页「提示与战报」一组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Popups {
    pub monitor: PopupMonitor,
    /// 屏幕提示停留秒数（界面给 2 / 3 / 5）
    pub toast_seconds: u32,
    /// 战报多少秒没操作自动关闭，0 = 不自动关闭（界面给 5 / 8 / 15 / 不自动关闭）
    pub report_seconds: u32,
}

impl Default for Popups {
    fn default() -> Self {
        Popups { monitor: PopupMonitor::Cursor, toast_seconds: 3, report_seconds: 8 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PopupMonitor {
    /// 鼠标所在的那块屏
    #[default]
    Cursor,
    /// 主显示器
    Primary,
}

pub const DEFAULT_KEYWORDS: [&str; 9] = ["招聘", "直聘", "猎聘", "简历", "面试", "淘宝", "京东", "拼多多", "工资"];

impl Default for Config {
    fn default() -> Self {
        Config {
            version: CONFIG_VERSION,
            autostart: true,
            features: Features::default(),
            popups: Popups::default(),
            meeting_apps: BTreeMap::new(),
            blacklist: BTreeMap::new(),
            custom_apps: Vec::new(),
            keywords: DEFAULT_KEYWORDS.iter().map(|s| s.to_string()).collect(),
            hotkeys: Hotkeys::default(),
            strict_mode: false,
            anti_flash: false,
            first_run_done: false,
        }
    }
}

impl Config {
    /// 读配置。返回配置和一句给日志的说明。
    pub fn load(path: &Path) -> (Config, String) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Config::default(), "没有 config.json，用默认配置".into());
            }
            Err(e) => return (Config::default(), format!("读 config.json 失败（{e}），用默认配置")),
        };
        match serde_json::from_str::<Config>(&text) {
            Ok(mut c) => {
                let why = if c.version < CONFIG_VERSION {
                    // 以后有字段改名时在这里逐级迁移；目前只有第 1 版
                    format!("config.json 从第 {} 版升级到第 {CONFIG_VERSION} 版", c.version)
                } else {
                    "使用 config.json".to_string()
                };
                c.version = CONFIG_VERSION;
                (c, why)
            }
            Err(e) => {
                let bad = path.with_file_name("config.bad.json");
                let moved = std::fs::rename(path, &bad).is_ok();
                let why = format!(
                    "config.json 解析失败（{e}），{}用默认配置",
                    if moved { "已备份成 config.bad.json，" } else { "" }
                );
                (Config::default(), why)
            }
        }
    }

    /// 先写 config.json.tmp 再改名覆盖，断电也不会留下半个文件。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    pub fn meeting_enabled(&self, id: &str) -> bool {
        self.meeting_apps.get(id).copied().unwrap_or(true)
    }

    /// 被关掉的会议软件 id（状态机据此判断「未清场」）。
    pub fn disabled_meetings(&self, rules: &Rules) -> std::collections::BTreeSet<String> {
        rules.meeting_apps.iter().filter(|a| !self.meeting_enabled(&a.id)).map(|a| a.id.clone()).collect()
    }

    /// 把用户的选择套到规则上：内置程序的开关、自己加的程序。会议软件不能进黑名单。
    pub fn apply(&self, rules: &mut Rules) {
        for app in &mut rules.protected_apps {
            if let Some(&on) = self.blacklist.get(&app.id) {
                app.enabled = on;
            }
        }
        for c in &self.custom_apps {
            if rules.meeting_app_of(&c.exe).is_some() || rules.protected_app_of(&c.exe).is_some() {
                continue;
            }
            rules.protected_apps.push(ProtectedApp {
                id: format!("custom:{}", c.exe.to_ascii_lowercase()),
                name: c.name.clone(),
                exe: vec![c.exe.clone()],
                child_exe: Vec::new(),
                enabled: c.enabled,
            });
        }
    }
}

/// 热键：Ctrl/Alt/Shift/Win 组合 + 一个键（A–Z、0–9、F1–F24）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// Windows 虚拟键码：字母数字就是它的 ASCII 大写，F1 = 0x70
    pub vk: u32,
}

impl Hotkey {
    /// 解析「Ctrl+Alt+H」这种写法，不区分大小写。至少要一个修饰键。
    pub fn parse(text: &str) -> Option<Hotkey> {
        let mut k = Hotkey { ctrl: false, alt: false, shift: false, win: false, vk: 0 };
        for part in text.split('+').map(|p| p.trim()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => k.ctrl = true,
                "alt" => k.alt = true,
                "shift" => k.shift = true,
                "win" => k.win = true,
                key => {
                    if k.vk != 0 {
                        return None;
                    }
                    k.vk = key_code(key)?;
                }
            }
        }
        (k.vk != 0 && (k.ctrl || k.alt || k.shift || k.win)).then_some(k)
    }

    /// 写回「Ctrl+Alt+H」。
    pub fn format(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".into());
        }
        if self.alt {
            parts.push("Alt".into());
        }
        if self.shift {
            parts.push("Shift".into());
        }
        if self.win {
            parts.push("Win".into());
        }
        parts.push(key_name(self.vk));
        parts.join("+")
    }
}

fn key_code(key: &str) -> Option<u32> {
    let up = key.to_ascii_uppercase();
    let b = up.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) {
        return Some(b[0] as u32);
    }
    let n: u32 = up.strip_prefix('F')?.parse().ok()?;
    (1..=24).contains(&n).then_some(0x70 + n - 1)
}

fn key_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        _ => format!("0x{vk:02X}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roundtrip_and_partial_file() {
        let c = Config::default();
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&text).unwrap(), c);
        // 只写了一部分字段的文件：其余用默认值
        let c: Config = serde_json::from_str(r#"{"version":1,"features":{"muteApps":false}}"#).unwrap();
        assert!(!c.features.mute_apps);
        assert!(c.features.mute_notifications);
        assert_eq!(c.hotkeys.toggle_clear, "Ctrl+Alt+H");
        assert_eq!(c.keywords.len(), 9);
        assert_eq!(c.popups, Popups::default());
        let c: Config = serde_json::from_str(r#"{"popups":{"monitor":"primary","reportSeconds":0}}"#).unwrap();
        assert_eq!(c.popups.monitor, PopupMonitor::Primary);
        assert_eq!(c.popups.report_seconds, 0);
        assert_eq!(c.popups.toast_seconds, 3);
    }

    #[test]
    fn bad_file_is_backed_up() {
        let dir = std::env::temp_dir().join("pingfeng-test-config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        std::fs::write(&p, "{ 坏了").unwrap();
        let (c, why) = Config::load(&p);
        assert_eq!(c, Config::default());
        assert!(why.contains("config.bad.json"));
        assert!(dir.join("config.bad.json").exists());
        // 保存再读回来
        let c = Config { autostart: false, ..Default::default() };
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).0, c);
    }

    #[test]
    fn apply_blacklist_and_custom_apps() {
        let mut rules = Rules::builtin();
        let mut c = Config::default();
        c.blacklist.insert("qq".into(), false);
        c.meeting_apps.insert("feishu".into(), false);
        c.custom_apps.push(CustomApp { name: "钉钉".into(), exe: "DingTalk.exe".into(), enabled: true });
        c.custom_apps.push(CustomApp { name: "记事本".into(), exe: "notepad.exe".into(), enabled: true });
        c.apply(&mut rules);
        assert!(rules.protected_app_of("QQ.exe").is_none());
        assert!(rules.protected_app_of("Weixin.exe").is_some());
        assert!(rules.protected_app_of("NOTEPAD.EXE").is_some());
        assert!(rules.protected_app_of("DingTalk.exe").is_none(), "会议软件不能进黑名单");
        assert!(c.disabled_meetings(&rules).contains("feishu"));
        assert!(!c.disabled_meetings(&rules).contains("zoom"));
    }

    #[test]
    fn hotkey_parse_format() {
        let k = Hotkey::parse("ctrl+alt+h").unwrap();
        assert!(k.ctrl && k.alt && !k.shift && !k.win);
        assert_eq!(k.vk, b'H' as u32);
        assert_eq!(k.format(), "Ctrl+Alt+H");
        assert_eq!(Hotkey::parse("Ctrl+Shift+F12").unwrap().vk, 0x7B);
        assert_eq!(Hotkey::parse("Win+Alt+1").unwrap().format(), "Alt+Win+1");
        assert!(Hotkey::parse("H").is_none(), "至少要一个修饰键");
        assert!(Hotkey::parse("Ctrl+H+J").is_none());
        assert!(Hotkey::parse("Ctrl+F25").is_none());
    }
}
