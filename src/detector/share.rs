//! 共享识别。来自验证程序 share_watch，飞书规则两轮验证稳定：
//! - 预警：会议进程创建 WGCHelperWindow / Magnifier（系统抓屏开始，比边框早约 90–210 ms）
//! - 开始：会议进程显示 LarkSSPromptDesktop（只在共享时出现的边框）
//! - 结束：这个边框隐藏或销毁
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
    /// 正在显示的共享边框 hwnd -> 会议软件 id
    borders: HashMap<u64, String>,
}

impl ShareDetector {
    pub fn on_event(&mut self, rules: &Rules, event: u32, hwnd: HWND, info: Option<&ProcInfo>) -> Option<Input> {
        let raw = win::raw_of(hwnd);
        if event == EVENT_OBJECT_HIDE || event == EVENT_OBJECT_DESTROY {
            let app = self.borders.remove(&raw)?;
            // 同一个会议软件还有别的边框（多屏）就还不算结束
            if self.borders.values().any(|a| *a == app) {
                return None;
            }
            return Some(Input::ShareEnd { app });
        }
        let app_id = info?.meeting.as_ref()?;
        let app = rules.meeting_apps.iter().find(|a| &a.id == app_id)?;
        if event == EVENT_OBJECT_CREATE && !app.warn_classes.is_empty() {
            let class = win::class_name(hwnd);
            if app.warn_classes.iter().any(|c| class_matches(c, &class)) {
                return Some(Input::CaptureWarn { app: app.id.clone() });
            }
        } else if event == EVENT_OBJECT_SHOW && !app.start_classes.is_empty() {
            let class = win::class_name(hwnd);
            if app.start_classes.iter().any(|c| class_matches(c, &class)) {
                let first = !self.borders.values().any(|a| *a == app.id);
                self.borders.insert(raw, app.id.clone());
                if first {
                    return Some(Input::ShareStart { app: app.id.clone() });
                }
            }
        }
        None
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
        for h in all.into_iter().filter(|&h| win::visible(h)) {
            let info = classifier.get(win::window_pid(h));
            if let Some(input) = self.on_event(rules, EVENT_OBJECT_SHOW, h, Some(&info)) {
                out.push(input);
            }
        }
        out
    }
}
