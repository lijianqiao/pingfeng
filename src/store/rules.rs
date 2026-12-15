//! 识别规则：哪些是会议软件、靠什么窗口判断共享、哪些程序要藏和静音。
//! 默认规则编译进 exe；%LOCALAPPDATA%\Pingfeng\rules.json 存在时整份替换。

use serde::{Deserialize, Serialize};

pub const DEFAULT_RULES: &str = include_str!("../../rules/default.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rules {
    pub version: u32,
    #[serde(default)]
    pub timing: Timing,
    #[serde(default)]
    pub meeting_apps: Vec<MeetingApp>,
    #[serde(default)]
    pub protected_apps: Vec<ProtectedApp>,
    #[serde(default)]
    pub never_mute: Vec<String>,
    #[serde(default)]
    pub shell_classes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Timing {
    /// 抓屏预警后多久没等到「共享开始」就撤销清场
    pub warn_timeout_ms: u64,
    /// 共享结束后再等多久恢复（等会议软件把边框收干净）
    pub end_grace_ms: u64,
    /// 点任务栏/托盘后多久内出现的窗口算「你自己点开的」
    pub intent_ms: u32,
    pub pause_minutes: u64,
    /// 保护期间补扫新音频会话的间隔
    pub audio_rescan_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { warn_timeout_ms: 2000, end_grace_ms: 150, intent_ms: 1000, pause_minutes: 60, audio_rescan_ms: 500 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingApp {
    pub id: String,
    pub name: String,
    pub exe: Vec<String>,
    /// 会议进程「创建」这些类名的窗口 = 开始抓屏（预警）
    #[serde(default)]
    pub warn_classes: Vec<String>,
    /// 会议进程「显示」这些类名的窗口 = 共享开始；它隐藏或销毁 = 共享结束
    #[serde(default)]
    pub start_classes: Vec<String>,
    /// 会议软件自己的消息通知，保护期间也要藏
    #[serde(default)]
    pub popups: Vec<PopupRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupRule {
    pub class: String,
    #[serde(default)]
    pub title_empty: bool,
    pub max_width: i32,
    pub max_height: i32,
    #[serde(default)]
    pub corner: Corner,
    #[serde(default)]
    pub require_topmost_or_tool: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Corner {
    #[default]
    Any,
    BottomRight,
    TopRight,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectedApp {
    pub id: String,
    pub name: String,
    pub exe: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// 类名匹配：规则以 `*` 结尾按前缀，以 `*` 开头按后缀，否则全等。都不区分大小写。
pub fn class_matches(pattern: &str, class: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let c = class.to_ascii_lowercase();
    if let Some(prefix) = p.strip_suffix('*') {
        c.starts_with(prefix)
    } else if let Some(suffix) = p.strip_prefix('*') {
        c.ends_with(suffix)
    } else {
        p == c
    }
}

impl Rules {
    pub fn parse(text: &str) -> Result<Rules, serde_json::Error> {
        serde_json::from_str(text)
    }

    pub fn builtin() -> Rules {
        Rules::parse(DEFAULT_RULES).expect("内置规则 rules/default.json 必须能解析")
    }

    /// 读本地覆盖文件；不存在或解析失败就用内置规则，并返回原因供日志记录。
    pub fn load(override_path: &std::path::Path) -> (Rules, String) {
        match std::fs::read_to_string(override_path) {
            Ok(text) => match Rules::parse(&text) {
                Ok(r) => (r, format!("使用本地规则 {}", override_path.display())),
                Err(e) => (Rules::builtin(), format!("本地规则解析失败（{}），改用内置规则", e)),
            },
            Err(_) => (Rules::builtin(), "使用内置规则".to_string()),
        }
    }

    /// 需要藏和静音的 exe（已启用的）。
    #[allow(dead_code)] // 目前只有单测用
    pub fn protected_exes(&self) -> Vec<String> {
        self.protected_apps.iter().filter(|a| a.enabled).flat_map(|a| a.exe.iter().cloned()).collect()
    }

    pub fn protected_app_of(&self, exe: &str) -> Option<&ProtectedApp> {
        self.protected_apps.iter().find(|a| a.enabled && a.exe.iter().any(|e| e.eq_ignore_ascii_case(exe)))
    }

    pub fn meeting_app_of(&self, exe: &str) -> Option<&MeetingApp> {
        self.meeting_apps.iter().find(|a| a.exe.iter().any(|e| e.eq_ignore_ascii_case(exe)))
    }

    /// 会议软件和 neverMute 里的进程永远不静音。
    pub fn is_never_mute(&self, exe: &str) -> bool {
        self.never_mute.iter().any(|e| e.eq_ignore_ascii_case(exe)) || self.meeting_app_of(exe).is_some()
    }

    pub fn is_shell_class(&self, class: &str) -> bool {
        self.shell_classes.iter().any(|c| class_matches(c, class))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_rules_parse() {
        let r = Rules::builtin();
        assert!(r.meeting_app_of("feishu.exe").is_some());
        assert_eq!(r.protected_app_of("Weixin.exe").unwrap().id, "wechat");
        assert!(r.is_never_mute("Lark.exe"));
        assert!(!r.is_never_mute("Weixin.exe"));
        assert!(r.is_shell_class("Shell_TrayWnd"));
    }

    #[test]
    fn class_pattern() {
        assert!(class_matches("Qt5*QWindowIcon", "Qt5*QWindowIcon"));
        assert!(class_matches("Qt5*", "Qt51514QWindowIcon"));
        assert!(class_matches("*QWindowToolSaveBits", "Qt51514QWindowToolSaveBits"));
        assert!(class_matches("larksspromptdesktop", "LarkSSPromptDesktop"));
        assert!(!class_matches("Magnifier", "MagnifierX"));
    }

    #[test]
    fn disabled_app_not_protected() {
        let mut r = Rules::builtin();
        r.protected_apps[1].enabled = false;
        assert!(r.protected_app_of("QQ.exe").is_none());
        assert!(!r.protected_exes().iter().any(|e| e == "QQ.exe"));
    }

    #[test]
    fn bad_override_falls_back() {
        let dir = std::env::temp_dir().join("pingfeng-test-rules");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("rules.json");
        std::fs::write(&p, "{ not json").unwrap();
        let (r, why) = Rules::load(&p);
        assert!(why.contains("解析失败"));
        assert!(!r.meeting_apps.is_empty());
    }
}
