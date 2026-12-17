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
    /// Windows 系统通知横幅（QQ 等走系统通知的程序）。横幅由系统进程画，分不出来源，保护期间全部藏
    #[serde(default)]
    pub system_toasts: Vec<ToastRule>,
    #[serde(default)]
    pub never_mute: Vec<String>,
    #[serde(default)]
    pub shell_classes: Vec<String>,
    /// 浏览器名单：当前标签标题命中关键词就藏整个窗口；「藏全部浏览器」时全藏（系统设计「守护 · 浏览器关键词」）
    #[serde(default)]
    pub browsers: Vec<String>,
    /// 「整套一起藏」认「它启动的程序」时排除的命令行和系统程序（浏览器另外排除）
    #[serde(default)]
    pub family_exclude: Vec<String>,
    /// 标题关键词（来自 config，不在规则文件里），对所有程序的主窗口生效
    #[serde(skip)]
    pub keywords: Vec<String>,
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
    /// 保护期间补扫新音频会话的间隔
    pub audio_rescan_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { warn_timeout_ms: 2000, end_grace_ms: 150, intent_ms: 1000, audio_rescan_ms: 500 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingApp {
    pub id: String,
    pub name: String,
    pub exe: Vec<String>,
    /// 它的子进程里，哪些 exe 也算它（见 owns）
    #[serde(default)]
    pub child_exe: Vec<String>,
    /// 会议进程「创建」这些类名的窗口 = 开始抓屏（预警）
    #[serde(default)]
    pub warn_classes: Vec<String>,
    /// 会议进程「显示」这些类名的窗口 = 共享开始；它隐藏或销毁 = 共享结束
    #[serde(default)]
    pub start_classes: Vec<String>,
    /// 共享开始看「创建」而不是「显示」（腾讯会议共享单个窗口时，共享窗口只创建不显示）
    #[serde(default)]
    pub start_on_create: bool,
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

/// (left, top, right, bottom)，屏幕坐标。
pub type Rect = (i32, i32, i32, i32);

impl Corner {
    /// 窗口是否在所在屏幕工作区的这个角落（按工作区中线分四块，以窗口左上角判断）。
    pub fn contains(self, win: Rect, work: Rect) -> bool {
        let cx = (work.0 + work.2) / 2;
        let cy = (work.1 + work.3) / 2;
        match self {
            Corner::Any => true,
            Corner::BottomRight => win.0 >= cx && win.1 >= cy,
            Corner::TopRight => win.0 >= cx && win.3 <= cy,
        }
    }
}

/// 系统通知横幅的识别规则（系统设计「守护 · 系统通知横幅」）。不认标题：标题随系统语言变。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToastRule {
    /// 画横幅的系统进程（只看进程自己，不沿父进程找）
    pub exe: Vec<String>,
    pub class: String,
    pub max_width: i32,
    pub max_height: i32,
    #[serde(default)]
    pub corner: Corner,
    #[serde(default)]
    pub require_topmost: bool,
}

impl ToastRule {
    pub fn matches_exe(&self, exe: &str) -> bool {
        self.exe.iter().any(|e| e.eq_ignore_ascii_case(exe))
    }

    /// 位置和尺寸是否像横幅。横幅刚去掉云隐时高度（第一次出现时连宽度）还是 0，也算命中，
    /// 这样能在它长高之前就藏掉。
    pub fn fits(&self, win: Rect, work: Rect, topmost: bool) -> bool {
        let (w, h) = (win.2 - win.0, win.3 - win.1);
        if w < 0 || h < 0 || w > self.max_width || h > self.max_height {
            return false;
        }
        if self.require_topmost && !topmost {
            return false;
        }
        self.corner.contains(win, work)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectedApp {
    pub id: String,
    pub name: String,
    pub exe: Vec<String>,
    /// 它的子进程里，哪些 exe 也算它（微信的小程序、文章窗口在 WeChatAppEx.exe 里）。
    /// 没列出的子进程不算：在聊天软件里点链接打开的浏览器、命令行，父进程也是它。
    #[serde(default)]
    pub child_exe: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// 「整套一起藏」：规则里写了才在设置里显示这个选项，值是默认勾不勾；套上 config 后表示当前勾没勾。
    /// 微信、QQ、淘宝/千牛有专门的识别规则，不写（系统设计「守护 · 整套一起藏」）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<bool>,
    /// 安装文件夹（用户加程序时记下的 exe 所在文件夹；整套一起藏用，不在规则文件里）
    #[serde(skip)]
    pub install_dir: Option<String>,
}

fn yes() -> bool {
    true
}

fn listed(list: &[String], exe: &str) -> bool {
    list.iter().any(|e| e.eq_ignore_ascii_case(exe))
}

impl ProtectedApp {
    /// 往上找父进程找到了这个程序时，exe 为 `exe` 的子孙进程算不算它：只认同名进程和 childExe 里列出的。
    pub fn owns(&self, exe: &str) -> bool {
        listed(&self.exe, exe) || listed(&self.child_exe, exe)
    }

    /// 现在勾着「整套一起藏」
    pub fn whole_family(&self) -> bool {
        self.family == Some(true)
    }
}

impl MeetingApp {
    /// 同 ProtectedApp::owns。
    pub fn owns(&self, exe: &str) -> bool {
        listed(&self.exe, exe) || listed(&self.child_exe, exe)
    }
}

/// 标题里包含任一关键词（不区分大小写，空白关键词不算）。
pub fn title_matches(keywords: &[String], title: &str) -> bool {
    if title.is_empty() {
        return false;
    }
    let t = title.to_lowercase();
    keywords.iter().any(|k| !k.trim().is_empty() && t.contains(&k.trim().to_lowercase()))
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

    /// 旧版本的本地覆盖规则按内置规则补全，返回补了几项：
    /// - 内置有、覆盖文件没有的会议软件、名单程序，整条补上；
    /// - 两边都有的会议软件：覆盖文件里开始信号是空的，用内置的预警 / 开始信号；开始信号相同的，补上「按创建认」。
    pub fn merge_older(&mut self, builtin: &Rules) -> usize {
        let mut added = 0;
        for b in &builtin.meeting_apps {
            match self.meeting_apps.iter_mut().find(|a| a.id == b.id) {
                None => {
                    self.meeting_apps.push(b.clone());
                    added += 1;
                }
                Some(a) if a.start_classes.is_empty() && !b.start_classes.is_empty() => {
                    a.warn_classes = b.warn_classes.clone();
                    a.start_classes = b.start_classes.clone();
                    a.start_on_create = b.start_on_create;
                    added += 1;
                }
                Some(a) if a.start_classes == b.start_classes && a.start_on_create != b.start_on_create => {
                    a.start_on_create = b.start_on_create;
                    added += 1;
                }
                _ => {}
            }
        }
        for b in &builtin.protected_apps {
            if !self.protected_apps.iter().any(|a| a.id == b.id) {
                self.protected_apps.push(b.clone());
                added += 1;
            }
        }
        added
    }

    pub fn builtin() -> Rules {
        Rules::parse(DEFAULT_RULES).expect("内置规则 rules/default.json 必须能解析")
    }

    /// 读本地覆盖文件；不存在或解析失败就用内置规则，并返回原因供日志记录。
    /// 覆盖文件比内置规则旧时，按 id 补上它没有的会议软件和名单程序，并补全旧格式里没有的识别信号（打磨方案 B9）。
    pub fn load(override_path: &std::path::Path) -> (Rules, String) {
        match std::fs::read_to_string(override_path) {
            Ok(text) => match Rules::parse(&text) {
                Ok(mut r) => {
                    let builtin = Rules::builtin();
                    if r.version < builtin.version {
                        let added = r.merge_older(&builtin);
                        let why = format!(
                            "使用本地规则 {}（第 {} 版，比内置的第 {} 版旧，已按内置规则补上 {added} 项）",
                            override_path.display(),
                            r.version,
                            builtin.version
                        );
                        return (r, why);
                    }
                    (r, format!("使用本地规则 {}", override_path.display()))
                }
                Err(e) => (Rules::builtin(), format!("本地规则解析失败（{}），改用内置规则", e)),
            },
            Err(_) => (Rules::builtin(), "使用内置规则".to_string()),
        }
    }

    /// 需要藏和静音的 exe（已启用的）。
    #[allow(dead_code)] // 目前只有单测用
    #[cfg(test)]
    pub fn protected_exes(&self) -> Vec<String> {
        self.protected_apps.iter().filter(|a| a.enabled).flat_map(|a| a.exe.iter().cloned()).collect()
    }

    pub fn protected_app_of(&self, exe: &str) -> Option<&ProtectedApp> {
        self.protected_apps.iter().find(|a| a.enabled && a.exe.iter().any(|e| e.eq_ignore_ascii_case(exe)))
    }

    pub fn meeting_app_of(&self, exe: &str) -> Option<&MeetingApp> {
        self.meeting_apps.iter().find(|a| a.exe.iter().any(|e| e.eq_ignore_ascii_case(exe)))
    }

    pub fn is_browser(&self, exe: &str) -> bool {
        listed(&self.browsers, exe)
    }

    /// 整套一起藏认「它启动的程序」时不算的：浏览器、命令行和系统程序。
    pub fn family_excluded(&self, exe: &str) -> bool {
        self.is_browser(exe) || listed(&self.family_exclude, exe)
    }

    /// 标题里包含任一关键词（不区分大小写）。
    pub fn title_hit(&self, title: &str) -> bool {
        title_matches(&self.keywords, title)
    }

    /// 会议软件和 neverMute 里的进程永远不静音。
    pub fn is_never_mute(&self, exe: &str) -> bool {
        self.never_mute.iter().any(|e| e.eq_ignore_ascii_case(exe)) || self.meeting_app_of(exe).is_some()
    }

    #[allow(dead_code)] // 目前只有单测用
    pub fn is_shell_class(&self, class: &str) -> bool {
        self.shell_classes.iter().any(|c| class_matches(c, class))
    }

    /// 这个进程、这个类名可能是系统通知横幅的规则（位置尺寸另判）。
    pub fn toast_rules_for<'a>(&'a self, exe: &'a str, class: &'a str) -> impl Iterator<Item = &'a ToastRule> + 'a {
        self.system_toasts.iter().filter(move |r| r.matches_exe(exe) && class_matches(&r.class, class))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 旧版本覆盖规则：腾讯会议没有开始信号、没有企业微信会议，补全后都和内置一致。
    #[test]
    fn merge_older_override() {
        let builtin = Rules::builtin();
        let mut old = builtin.clone();
        old.version = 1;
        old.meeting_apps.retain(|a| a.id != "wecom_meeting");
        let tm = old.meeting_apps.iter_mut().find(|a| a.id == "tencent_meeting").unwrap();
        tm.start_classes.clear();
        tm.start_on_create = false;
        let added = old.merge_older(&builtin);
        assert_eq!(added, 2);
        let tm = old.meeting_app_of("WeMeetApp.exe").unwrap();
        assert!(tm.start_on_create && tm.start_classes == ["ScreenShareTrackerWindow"]);
        assert!(old.meeting_app_of("wwmapp.exe").is_some());
    }

    #[test]
    fn builtin_rules_parse() {
        let r = Rules::builtin();
        assert!(r.meeting_app_of("feishu.exe").is_some());
        let tm = r.meeting_app_of("WeMeetApp.exe").unwrap();
        assert!(tm.start_on_create && tm.start_classes == ["ScreenShareTrackerWindow"]);
        assert!(!r.meeting_app_of("Feishu.exe").unwrap().start_on_create);
        let wc = r.meeting_app_of("wwmapp.exe").unwrap();
        assert!(wc.start_on_create && wc.start_classes == ["SCREEN_CAPTURE_MAGNIFIER_WND"]);
        assert!(r.is_never_mute("wwmapp.exe"));
        assert_eq!(r.protected_app_of("Weixin.exe").unwrap().id, "wechat");
        assert!(r.is_never_mute("Lark.exe"));
        assert!(!r.is_never_mute("Weixin.exe"));
        assert!(r.is_shell_class("Shell_TrayWnd"));
        assert_eq!(r.toast_rules_for("shellexperiencehost.exe", "Windows.UI.Core.CoreWindow").count(), 1);
        assert_eq!(r.toast_rules_for("Weixin.exe", "Windows.UI.Core.CoreWindow").count(), 0);
        assert_eq!(r.toast_rules_for("ShellExperienceHost.exe", "IME").count(), 0);
        assert!(r.is_browser("MSEDGE.exe"));
        assert!(r.family_excluded("cmd.exe") && r.family_excluded("chrome.exe"));
        assert_eq!(r.protected_app_of("steam.exe").map(|a| a.family), None, "Steam 默认不在名单里");
        let steam = r.protected_apps.iter().find(|a| a.id == "steam").unwrap();
        assert_eq!(steam.family, Some(true));
        assert!(r.protected_apps.iter().find(|a| a.id == "wechat").unwrap().family.is_none());
    }

    #[test]
    fn keyword_title_hit() {
        let mut r = Rules::builtin();
        r.keywords = vec!["工资".into(), "QQ邮箱".into(), " ".into()];
        assert!(r.title_hit("十二月工资条 - Google Chrome"));
        assert!(r.title_hit("qq邮箱 - 收件箱"));
        assert!(!r.title_hit("飞书文档"));
        assert!(!r.title_hit(""));
    }

    /// 用 toast_probe 实测的数据：2560×1600 屏幕，任务栏 72 高，工作区 (0,0,2560,1528)。
    #[test]
    fn toast_geometry() {
        let r = Rules::builtin();
        let rule = &r.system_toasts[0];
        let work = (0, 0, 2560, 1528);
        // 第一次出现：刚去掉云隐，0×0 贴在右下角
        assert!(rule.fits((2560, 1528, 2560, 1528), work, true));
        // 之后每次：宽 594、高 0，从底边往上长
        assert!(rule.fits((1966, 1528, 2560, 1528), work, true));
        // 完整横幅 594×248
        assert!(rule.fits((1966, 1280, 2560, 1528), work, true));
        // 不置顶的不算
        assert!(!rule.fits((1966, 1280, 2560, 1528), work, false));
        // 进程启动时那个 1×1 停在左上角的窗口不算
        assert!(!rule.fits((0, 0, 1, 1), work, true));
        // 整列的通知中心面板太高，不算
        assert!(!rule.fits((2160, 100, 2560, 1528), work, true));
        // 第二块屏幕上的横幅按那块屏幕的工作区判断
        assert!(rule.fits((4526, 1280, 5120, 1528), (2560, 0, 5120, 1528), true));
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
