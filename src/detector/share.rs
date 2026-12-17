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

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW,
};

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
        self.decide(rules, event, win::raw_of(hwnd), info, initial, || win::class_name(hwnd), || win::window_pid(hwnd))
    }

    /// 判断本身（不碰 Win32，回放测试直接喂采样数据）：类名、pid 用到时才取。
    #[allow(clippy::too_many_arguments)]
    fn decide(
        &mut self,
        rules: &Rules,
        event: u32,
        raw: u64,
        info: Option<&ProcInfo>,
        initial: bool,
        class_of: impl Fn() -> String,
        pid_of: impl Fn() -> u32,
    ) -> Option<Input> {
        if event == EVENT_OBJECT_HIDE || event == EVENT_OBJECT_DESTROY {
            let (app, _) = self.borders.remove(&raw)?;
            return self.ended(app);
        }
        let app_id = info?.meeting.as_ref()?;
        let app = rules.meeting_apps.iter().find(|a| &a.id == app_id)?;
        let start_event = if app.start_on_create { EVENT_OBJECT_CREATE } else { EVENT_OBJECT_SHOW };
        // 显示事件也认（startOnCreate 的软件创建后接着显示，重复的不会再发）
        if (event == start_event || event == EVENT_OBJECT_SHOW) && !app.start_classes.is_empty() {
            let class = class_of();
            if app.start_classes.iter().any(|c| class_matches(c, &class)) {
                let first = !self.borders.values().any(|(a, _)| *a == app.id);
                self.borders.insert(raw, (app.id.clone(), pid_of()));
                if first {
                    return Some(Input::ShareStart { app: app.id.clone() });
                }
                return None;
            }
        }
        if event == EVENT_OBJECT_CREATE && !initial && !app.warn_classes.is_empty() {
            let class = class_of();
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
        let all = crate::guard::window::top_windows();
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

#[cfg(test)]
mod tests {
    //! 回放测试（系统设计「测试策略 · 回放测试」）：share_watch 在实机上采的事件序列（去掉了窗口标题），
    //! 喂给共享识别和状态机，断言识别出几次共享、什么时候开始保护、什么时候结束。
    use super::*;
    use crate::core::machine::{Machine, Output};

    /// 读采样文件：毫秒、事件、窗口句柄、exe、类名。
    fn load(text: &str) -> Vec<(u64, u32, u64, String, String)> {
        text.lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let ev = match f[1] {
                    "create" => EVENT_OBJECT_CREATE,
                    "show" => EVENT_OBJECT_SHOW,
                    "hide" => EVENT_OBJECT_HIDE,
                    _ => EVENT_OBJECT_DESTROY,
                };
                let hwnd = u64::from_str_radix(f[2].trim_start_matches("0x"), 16).unwrap();
                (f[0].parse().unwrap(), ev, hwnd, f[3].to_string(), f[4].to_string())
            })
            .collect()
    }

    /// 回放一份采样：返回（时刻，识别结果），以及状态机的输出。
    /// 回放结果：（时刻，识别结果）和（时刻，状态机输出）。
    type Replayed = (Vec<(u64, Input)>, Vec<(u64, Output)>);

    fn replay(text: &str) -> Replayed {
        let rules = Rules::builtin();
        let mut d = ShareDetector::default();
        let mut m = Machine::new(rules.timing.clone());
        let (mut inputs, mut outputs) = (Vec::new(), Vec::new());
        for (t, ev, hwnd, exe, class) in load(text) {
            let info = ProcInfo {
                exe: exe.clone(),
                meeting: rules.meeting_app_of(&exe).map(|a| a.id.clone()),
                ..Default::default()
            };
            // 销毁事件拿不到 pid（钩子里也是这样）
            let info = (ev != EVENT_OBJECT_DESTROY).then_some(&info);
            // 定时器到点（预警超时、共享结束缓冲）先喂 Tick，和 core 一样
            while let Some(due) = m.next_deadline().filter(|&due| due <= t) {
                outputs.extend(m.handle(Input::Tick, due).into_iter().map(|o| (due, o)));
            }
            if let Some(i) = d.decide(&rules, ev, hwnd, info, false, || class.clone(), || 1) {
                outputs.extend(m.handle(i.clone(), t).into_iter().map(|o| (t, o)));
                inputs.push((t, i));
            }
        }
        // 共享结束缓冲期过后
        outputs.extend(m.handle(Input::Tick, 10_000_000).into_iter().map(|o| (10_000_000, o)));
        (inputs, outputs)
    }

    fn count(outputs: &[(u64, Output)], f: impl Fn(&Output) -> bool) -> usize {
        outputs.iter().filter(|(_, o)| f(o)).count()
    }

    /// 腾讯会议：两次整个屏幕、一次单个窗口共享，开始和结束各 3 次，共享边框（ScreenShareTrackerWindow）一创建就开始。
    #[test]
    fn replay_tencent_meeting() {
        let (inputs, outputs) = replay(include_str!("fixtures/tencent_meeting.tsv"));
        let starts: Vec<u64> =
            inputs.iter().filter(|(_, i)| matches!(i, Input::ShareStart { .. })).map(|(t, _)| *t).collect();
        let ends = inputs.iter().filter(|(_, i)| matches!(i, Input::ShareEnd { .. })).count();
        assert_eq!(starts.len(), 3, "{inputs:?}");
        assert_eq!(ends, 3);
        // 第一次在 13.134 秒（ScreenShareTrackerWindow 创建），单个窗口那次只创建不显示也认
        assert_eq!(starts[0], 13_134);
        assert_eq!(count(&outputs, |o| matches!(o, Output::Protect { silent: true })), 3);
        assert_eq!(count(&outputs, |o| matches!(o, Output::Release { .. })), 3);
    }

    /// 企业微信会议：两次共享，放大镜抓屏窗口创建即开始、销毁即结束。
    #[test]
    fn replay_wecom_meeting() {
        let (inputs, outputs) = replay(include_str!("fixtures/wecom_meeting.tsv"));
        let starts: Vec<u64> =
            inputs.iter().filter(|(_, i)| matches!(i, Input::ShareStart { .. })).map(|(t, _)| *t).collect();
        let ends: Vec<u64> =
            inputs.iter().filter(|(_, i)| matches!(i, Input::ShareEnd { .. })).map(|(t, _)| *t).collect();
        assert_eq!(starts, vec![16_304, 28_830]);
        assert_eq!(ends, vec![25_197, 95_409]);
        assert_eq!(count(&outputs, |o| matches!(o, Output::Protect { silent: true })), 2);
        assert_eq!(count(&outputs, |o| matches!(o, Output::Release { .. })), 2);
    }
}
