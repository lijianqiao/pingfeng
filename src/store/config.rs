//! 用户配置 config.json：只存用户的选择（开关、触发方式、隐藏名单、关键词、热键）。
//! 游戏模式不存：重启后回到正常状态（系统设计「触发方式 · 游戏模式」）。
//! 旧版本的战报、整屏提醒、提示与战报、暂停热键字段读到就忽略，下次保存时去掉。
//! 识别规则（exe、类名）在 rules 里，两者分开，规则升级不会冲掉用户的选择（系统设计「数据与存储」）。
//!
//! 读失败就把坏文件改名成 config.bad.json，再用默认值；写入先写临时文件再改名，不会写出半个文件。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::rules::{ProtectedApp, Rules};

/// 第 2 版（2026-12-17，v0.1.1）：去掉没实现的 antiFlash；新增 features.toastOnly / toastApps（v0.1.0 已有）。
/// 旧字段读到就忽略，缺的字段用默认值，所以升级只改版本号。
pub const CONFIG_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub version: u32,
    /// 开机启动（写 HKCU\...\Run）
    pub autostart: bool,
    pub features: Features,
    /// 触发方式（共享屏幕时自动清场的总开关等）
    pub triggers: Triggers,
    /// 会议软件开关，按规则里的 id；没写的算开
    pub meeting_apps: BTreeMap<String, bool>,
    /// 内置名单程序的开关，按规则里的 id；没写的用规则里的默认值
    pub blacklist: BTreeMap<String, bool>,
    /// 内置名单程序的「整套一起藏」，按规则里的 id；没写的用规则里的默认值
    pub family: BTreeMap<String, bool>,
    /// 用户自己加的程序
    pub custom_apps: Vec<CustomApp>,
    pub keywords: Vec<String>,
    /// 老板键、双击中键、离开清场时藏起所有浏览器窗口（共享触发的清场仍只按关键词）
    pub hide_all_browsers: bool,
    /// 清场后切到哪个程序（exe 名），None = 不切
    pub switch_to: Option<SwitchTo>,
    pub hotkeys: Hotkeys,
    /// 严格模式：共享中任何情况都不放行（暂不进界面）
    pub strict_mode: bool,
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
    /// 托盘「声音」：静音名单程序
    pub mute_apps: bool,
    /// 清场前暂停正在播放的音视频，恢复时只让被暂停的继续播放
    pub pause_media: bool,
    /// 隐藏名单程序的托盘图标
    pub hide_tray_icons: bool,
    /// 系统通知横幅只藏勾选的程序（false = 全部藏）
    pub toast_only: bool,
    /// 「只藏勾选的」时要藏的程序：横幅上显示的来源程序名
    pub toast_apps: Vec<String>,
}

impl Default for Features {
    fn default() -> Self {
        Features {
            hide_desktop_icons: true,
            mute_notifications: true,
            mute_apps: true,
            pause_media: true,
            hide_tray_icons: true,
            toast_only: false,
            toast_apps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Triggers {
    /// 共享屏幕时自动清场（总开关，下面还有各会议软件的开关）
    pub share_auto: bool,
    /// 双击鼠标中键：同老板键，清场 / 恢复
    pub middle_double: bool,
    /// 离开电脑一段时间：只清场
    pub away: bool,
    /// 离开多少分钟算离开：1 / 3 / 5 / 10 / 15 / 30
    pub away_minutes: u32,
}

impl Default for Triggers {
    fn default() -> Self {
        Triggers { share_auto: true, middle_double: false, away: false, away_minutes: 5 }
    }
}

/// 离开时间可选的分钟数（系统设计「触发方式 · 离开电脑一段时间」）
pub const AWAY_MINUTES: [u32; 6] = [1, 3, 5, 10, 15, 30];

impl Triggers {
    /// 离开多少毫秒触发；手改成不在可选范围里的按最近的可选值算
    pub fn away_ms(&self) -> u64 {
        let m = AWAY_MINUTES.iter().copied().min_by_key(|m| m.abs_diff(self.away_minutes)).unwrap_or(5);
        m as u64 * 60_000
    }
}

/// 「清场后切到」的程序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchTo {
    pub name: String,
    pub exe: String,
    /// exe 完整路径（显示图标用），不知道就空着
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomApp {
    pub name: String,
    pub exe: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// exe 完整路径（添加时记下；整套一起藏认安装文件夹、显示图标用），不知道就空着
    #[serde(default)]
    pub path: String,
    /// 整套一起藏：同一安装文件夹里的程序、它启动的程序也一起藏（自己加的默认勾上）
    #[serde(default = "yes")]
    pub family: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hotkeys {
    /// 老板键：清场 / 恢复
    pub toggle_clear: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys { toggle_clear: "Ctrl+Alt+H".into() }
    }
}

pub const DEFAULT_KEYWORDS: [&str; 9] = ["招聘", "直聘", "猎聘", "简历", "面试", "淘宝", "京东", "拼多多", "工资"];

impl Default for Config {
    fn default() -> Self {
        Config {
            version: CONFIG_VERSION,
            autostart: true,
            features: Features::default(),
            triggers: Triggers::default(),
            meeting_apps: BTreeMap::new(),
            blacklist: BTreeMap::new(),
            family: BTreeMap::new(),
            custom_apps: Vec::new(),
            keywords: DEFAULT_KEYWORDS.iter().map(|s| s.to_string()).collect(),
            hide_all_browsers: false,
            switch_to: None,
            hotkeys: Hotkeys::default(),
            strict_mode: false,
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
                    // 以后有字段改名时在这里逐级迁移；第 1 → 2 版只删了字段，不用迁移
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

    /// 不自动清场的会议软件 id（状态机据此判断「未清场」）。总开关关着就是全部。
    pub fn disabled_meetings(&self, rules: &Rules) -> std::collections::BTreeSet<String> {
        rules
            .meeting_apps
            .iter()
            .filter(|a| !self.triggers.share_auto || !self.meeting_enabled(&a.id))
            .map(|a| a.id.clone())
            .collect()
    }

    /// 内置程序现在勾没勾「整套一起藏」；规则里没这个选项的返回 None。
    pub fn builtin_family(&self, app: &ProtectedApp) -> Option<bool> {
        app.family.map(|def| self.family.get(&app.id).copied().unwrap_or(def))
    }

    /// 把用户的选择套到规则上：内置程序的开关和整套一起藏、自己加的程序、标题关键词。
    /// 会议软件不能进名单。
    pub fn apply(&self, rules: &mut Rules) {
        for app in &mut rules.protected_apps {
            if let Some(&on) = self.blacklist.get(&app.id) {
                app.enabled = on;
            }
            if let Some(&on) = self.family.get(&app.id)
                && app.family.is_some()
            {
                app.family = Some(on);
            }
        }
        rules.keywords = self.keywords.clone();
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
                family: Some(c.family),
                install_dir: std::path::Path::new(&c.path)
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty()),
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
    fn away_minutes_snap_to_choices() {
        let mut t = Triggers { away_minutes: 4, ..Default::default() };
        assert_eq!(t.away_ms(), 180_000);
        t.away_minutes = 0;
        assert_eq!(t.away_ms(), 60_000);
        t.away_minutes = 99;
        assert_eq!(t.away_ms(), 1_800_000);
    }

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
        assert!(c.triggers.share_auto);
        assert!(!c.triggers.middle_double && !c.triggers.away, "新触发方式默认都关");
        assert_eq!(c.triggers.away_ms(), 300_000);
        assert!(c.features.pause_media, "暂停播放默认开");
        assert!(!c.features.toast_only && c.features.toast_apps.is_empty(), "系统通知横幅默认全部藏");
        let c: Config = serde_json::from_str(r#"{"features":{"toastOnly":true,"toastApps":["QQ"]}}"#).unwrap();
        assert!(c.features.toast_only && c.features.toast_apps == ["QQ"]);
        // 旧版本的战报、提示、暂停热键字段：读到就忽略，保存时去掉
        let old = r#"{"popups":{"monitor":"primary"},"features":{"postMeetingReport":false,"wholeScreenTip":true},"hotkeys":{"toggleClear":"Ctrl+Alt+J","pause":"Ctrl+Alt+P"}}"#;
        let c: Config = serde_json::from_str(old).unwrap();
        assert_eq!(c.hotkeys.toggle_clear, "Ctrl+Alt+J");
        let saved = serde_json::to_string(&c).unwrap();
        assert!(!saved.contains("popups") && !saved.contains("\"pause\"") && !saved.contains("postMeetingReport"));
        // 旧版本自己加的程序没有 path / family：默认整套一起藏
        let c: Config = serde_json::from_str(r#"{"customApps":[{"name":"记事本","exe":"notepad.exe"}]}"#).unwrap();
        assert!(c.custom_apps[0].family && c.custom_apps[0].enabled && c.custom_apps[0].path.is_empty());
    }

    /// 第 1 版配置（带已删掉的 antiFlash）读得进来，升级到当前版本，保存时不再带旧字段。
    #[test]
    fn migrate_v1() {
        let dir = std::env::temp_dir().join("pingfeng-test-config-v1");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"version":1,"antiFlash":true,"features":{"muteApps":false}}"#).unwrap();
        let (c, why) = Config::load(&path);
        assert_eq!(c.version, CONFIG_VERSION);
        assert!(why.contains("升级"));
        assert!(!c.features.mute_apps);
        c.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("antiFlash"));
        let _ = std::fs::remove_dir_all(&dir);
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
        c.custom_apps.push(CustomApp {
            name: "钉钉".into(),
            exe: "DingTalk.exe".into(),
            enabled: true,
            path: String::new(),
            family: true,
        });
        c.custom_apps.push(CustomApp {
            name: "记事本".into(),
            exe: "notepad.exe".into(),
            enabled: true,
            path: r"D:\Tools\Notepad\notepad.exe".into(),
            family: false,
        });
        c.family.insert("steam".into(), false);
        c.family.insert("wechat".into(), true);
        c.keywords = vec!["工资".into()];
        c.apply(&mut rules);
        let np = rules.protected_app_of("notepad.exe").unwrap();
        assert_eq!(np.family, Some(false));
        assert_eq!(np.install_dir.as_deref(), Some(r"D:\Tools\Notepad"));
        let steam = rules.protected_apps.iter().find(|a| a.id == "steam").unwrap();
        assert_eq!(steam.family, Some(false));
        assert!(rules.protected_apps.iter().find(|a| a.id == "wechat").unwrap().family.is_none(), "微信没有整套选项");
        assert_eq!(rules.keywords, vec!["工资".to_string()]);
        assert!(rules.protected_app_of("QQ.exe").is_none());
        assert!(rules.protected_app_of("Weixin.exe").is_some());
        assert!(rules.protected_app_of("NOTEPAD.EXE").is_some());
        assert!(rules.protected_app_of("DingTalk.exe").is_none(), "会议软件不能进黑名单");
        assert!(c.disabled_meetings(&rules).contains("feishu"));
        assert!(!c.disabled_meetings(&rules).contains("zoom"));
        c.triggers.share_auto = false;
        assert_eq!(c.disabled_meetings(&rules).len(), rules.meeting_apps.len(), "总开关关掉就全部不自动清场");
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
