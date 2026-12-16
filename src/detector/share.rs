//! 共享识别。来自验证程序 share_watch：
//! - 飞书（两轮验证稳定）：预警 = 会议进程创建 WGCHelperWindow / Magnifier（系统抓屏开始，比边框早约 90–210 ms）；
//!   开始 = 会议进程显示 LarkSSPromptDesktop（只在共享时出现的边框）；结束 = 这个边框隐藏或销毁。
//! - 腾讯会议：开始 = 会议进程创建 ScreenShareTrackerWindow（共享整个屏幕时随后显示，共享单个窗口时只创建不显示，
//!   所以规则写 startOnCreate）；结束 = 它隐藏或销毁。它比抓屏窗口早出现，不需要预警。
//! - 企业微信会议（wwmapp.exe）：开始 = 创建 SCREEN_CAPTURE_MAGNIFIER_WND（放大镜抓屏窗口，始终不显示，startOnCreate）；
//!   结束 = 它销毁。
//!
//! 类名都在 rules/default.json 里，换软件、软件改版只改规则。

use std::collections::HashMap;

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, EnumWindows,
};
use windows::core::BOOL;

use crate::core::machine::Input;
use crate::store::rules::{Rules, class_matches};
use crate::win::{self, process::Classifier, process::ProcInfo};

#[derive(Default)]
pub struct ShareDetector {
    /// 正在显示的共享边框 hwnd -> (会议软件 id, 进程 pid)
    borders: HashMap<u64, (String, u32)>,
}

impl ShareDetector {
    pub fn on_event(&mut self, rules: &Rules, event: u32, hwnd: HWND, info: Option<&ProcInfo>) -> Option<Input> {
        self.handle(rules, event, hwnd, info, false)
    }

    /// initial：启动时补扫现有窗口，只认共享开始，不发预警。
    fn handle(
        &mut self,
        rules: &Rules,
        event: u32,
        hwnd: HWND,
        info: Option<&ProcInfo>,
        initial: bool,
    ) -> Option<Input> {
        let raw = win::raw_of(hwnd);
        if event == EVENT_OBJECT_HIDE || event == EVENT_OBJECT_DESTROY {
            let (app, _) = self.borders.remove(&raw)?;
            return self.ended(app);
        }
        let app_id = info?.meeting.as_ref()?;
        let app = rules.meeting_apps.iter().find(|a| &a.id == app_id)?;
        let start_event = if app.start_on_create { EVENT_OBJECT_CREATE } else { EVENT_OBJECT_SHOW };
        // 显示事件也认（startOnCreate 的软件创建后接着显示，重复的不会再发）
        if (event == start_event || event == EVENT_OBJECT_SHOW) && !app.start_classes.is_empty() {
            let class = win::class_name(hwnd);
            if app.start_classes.iter().any(|c| class_matches(c, &class)) {
                let first = !self.borders.values().any(|(a, _)| *a == app.id);
                self.borders.insert(raw, (app.id.clone(), win::window_pid(hwnd)));
                if first {
                    return Some(Input::ShareStart { app: app.id.clone() });
                }
                return None;
            }
        }
        if event == EVENT_OBJECT_CREATE && !initial && !app.warn_classes.is_empty() {
            let class = win::class_name(hwnd);
            if app.warn_classes.iter().any(|c| class_matches(c, &class)) {
                return Some(Input::CaptureWarn { app: app.id.clone() });
            }
        }
        None
    }

    /// 一个边框没了：同一个会议软件还有别的边框（多屏）就还不算结束。
    fn ended(&self, app: String) -> Option<Input> {
        if self.borders.values().any(|(a, _)| *a == app) {
            return None;
        }
        Some(Input::ShareEnd { app })
    }

    /// 活性检查（钩子线程每 2 秒一次，打磨方案 A2）：会议软件崩溃或被强制结束时，可能收不到边框的
    /// 隐藏 / 销毁事件，共享就永远不结束、老板键一直被锁。这里看边框窗口还在不在、还是不是原来的进程；
    /// 按「显示」认的边框还要看它是否仍然可见。没了就补发「共享结束」。
    pub fn check_alive(&mut self, rules: &Rules) -> Vec<Input> {
        let dead: Vec<u64> = self
            .borders
            .iter()
            .filter(|&(&raw, (app, pid))| {
                let h = win::hwnd_of(raw);
                if !win::is_window(h) || win::window_pid(h) != *pid {
                    return true;
                }
                let by_show = rules.meeting_apps.iter().find(|a| &a.id == app).is_some_and(|a| !a.start_on_create);
                by_show && !win::visible(h)
            })
            .map(|(&raw, _)| raw)
            .collect();
        let mut out = Vec::new();
        for raw in dead {
            if let Some((app, _)) = self.borders.remove(&raw)
                && let Some(input) = self.ended(app)
            {
                tracing::warn!("共享边框 0x{raw:X} 已经不在了（会议软件可能崩溃或被结束），补发共享结束");
                out.push(input);
            }
        }
        out
    }

    /// 启动时已经在共享了（比如屏风是开会途中才打开的）：扫一遍现有窗口，补发「共享开始」。
    pub fn initial_scan(&mut self, rules: &Rules, classifier: &mut Classifier) -> Vec<Input> {
        let mut all: Vec<HWND> = Vec::new();
        unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
            let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
            v.push(hwnd);
            BOOL(1)
        }
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut Vec<HWND> as isize));
        }
        let mut out = Vec::new();
        let pids: Vec<u32> = all.iter().map(|&h| win::window_pid(h)).collect();
        let infos = classifier.get_many(&pids);
        for (h, info) in all.into_iter().zip(infos) {
            // 显示着的按「显示」，没显示的按「创建」（只有 startOnCreate 的软件会认）
            let ev = if win::visible(h) { EVENT_OBJECT_SHOW } else { EVENT_OBJECT_CREATE };
            if let Some(input) = self.handle(rules, ev, h, Some(&info), true) {
                out.push(input);
            }
        }
        out
    }
}
