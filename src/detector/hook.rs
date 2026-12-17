//! 钩子线程：SetWinEventHook（OUTOFCONTEXT | SKIPOWNPROCESS）+ 自己的消息循环。
//!
//! 每个窗口事件：先给共享识别（产生状态机输入），再给 guard 快路径（保护中就地隐藏）。
//! 跨进程 ShowWindow 是同步调用，等待期间回调会重入，所以沿用验证程序的做法：
//! 事件先入 PENDING 队列，最外层那次回调统一处理，内层直接返回。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::thread::JoinHandle;

use crossbeam_channel::Sender;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GetMessageW, KillTimer, MSG, OBJID_WINDOW, PM_NOREMOVE,
    PeekMessageW, SetTimer, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_TIMER, WM_USER,
};

use super::share::ShareDetector;
use crate::core::{Event, Shared};
use crate::guard::fast::FastGuard;
use crate::store::rules::Rules;
use crate::win::{self, process::Classifier};

struct HookState {
    shared: Arc<Shared>,
    tx: Sender<Event>,
    rules: Arc<Rules>,
    rules_gen: u64,
    classifier: Classifier,
    share: ShareDetector,
    guard: FastGuard,
    /// 确认放行用的线程定时器 id（0 是没开）
    confirm_timer: usize,
}

thread_local! {
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
    static PENDING: RefCell<VecDeque<(HWND, u32, u32)>> = const { RefCell::new(VecDeque::new()) };
}

/// 回调入口不借 STATE 就能读快路径开关（过滤 NAMECHANGE 用）
static GUARD_SHARED: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    event_time: u32,
) {
    if hwnd.0.is_null() || id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    // 位置变化非常多：只看是不是横幅来源线程正盯着的那个横幅，是就做个记号，别的一概不管
    if event == EVENT_OBJECT_LOCATIONCHANGE {
        if let Some(s) = GUARD_SHARED.get() {
            s.toast_location_changed(win::raw_of(hwnd));
        }
        return;
    }
    // 标题变化非常多，只在保护中才看（浏览器切到命中关键词的标签）
    if event == EVENT_OBJECT_NAMECHANGE && !GUARD_SHARED.get().is_some_and(|s| s.guard_active()) {
        return;
    }
    // 只看顶层窗口；销毁时窗口可能已经没了父子关系，直接放过去按句柄判断
    if event != EVENT_OBJECT_DESTROY && !win::is_top_level(hwnd) {
        return;
    }
    PENDING.with(|p| p.borrow_mut().push_back((hwnd, event, event_time)));
    STATE.with(|cell| {
        // 借不到说明是重入：外层循环会处理刚入队的事件
        let Ok(mut b) = cell.try_borrow_mut() else { return };
        let Some(st) = b.as_mut() else { return };
        while let Some((hwnd, event, t)) = PENDING.with(|p| p.borrow_mut().pop_front()) {
            // 回调里绝不能 panic 外溢到系统
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(st, hwnd, event, t)));
        }
    });
}

fn handle(st: &mut HookState, hwnd: HWND, event: u32, event_time: u32) {
    // 换代时不用再清分类缓存：缓存按 (pid, 创建时间) 认，pid 被复用会自己发现（win::process）
    st.guard.sync(&st.shared);
    // 前台窗口变了：确认放行（见 guard::fast）
    if event == EVENT_SYSTEM_FOREGROUND {
        st.guard.on_foreground(hwnd, event_time);
        return;
    }
    let rg = st.shared.rules_gen();
    if rg != st.rules_gen {
        st.rules = st.shared.rules();
        st.rules_gen = rg;
        st.classifier.set_rules(st.rules.clone());
    }
    let pid = if event == EVENT_OBJECT_DESTROY { 0 } else { win::window_pid(hwnd) };
    let info = (pid != 0).then(|| st.classifier.get(pid));
    let info = info.as_deref();

    // 销毁事件拿不到 pid，只对 CREATE/SHOW/HIDE 以外的情况按句柄处理
    if event != EVENT_OBJECT_NAMECHANGE
        && let Some(input) = st.share.on_event(&st.rules, event, hwnd, info)
    {
        let _ = st.tx.send(Event::Input(input));
    }
    if event == EVENT_OBJECT_CREATE {
        // 名单程序建了新窗口：托盘图标可能也新加了，叫托盘扫描线程看一眼（只置个标记，不做别的）
        if info.is_some_and(|i| i.is_target()) {
            st.shared.mark_tray_dirty();
        }
        return;
    }
    if let Some(ev) = st.guard.on_event(&st.shared, &st.rules, event, hwnd, info, event_time) {
        let _ = st.tx.send(ev);
    }
    // 有等确认的放行：开一个 0.25 秒的定时器到点检查（没有就不开）
    if st.guard.has_unconfirmed() && st.confirm_timer == 0 {
        st.confirm_timer = unsafe { SetTimer(None, 0, CONFIRM_TICK_MS, None) };
    }
}

/// 共享边框活性检查的间隔
const LIVENESS_MS: u32 = 2_000;
/// 确认放行的检查间隔
const CONFIRM_TICK_MS: u32 = 250;

/// 到点还没成为前台的放行重新藏起；都处理完了就关定时器。
fn check_releases() {
    STATE.with(|cell| {
        let Ok(mut b) = cell.try_borrow_mut() else { return };
        let Some(st) = b.as_mut() else { return };
        for ev in st.guard.expire(&st.shared, win::tick32()) {
            let _ = st.tx.send(ev);
        }
        if !st.guard.has_unconfirmed() && st.confirm_timer != 0 {
            unsafe {
                let _ = KillTimer(None, st.confirm_timer);
            }
            st.confirm_timer = 0;
        }
    });
}

fn check_alive() {
    STATE.with(|cell| {
        let Ok(mut b) = cell.try_borrow_mut() else { return };
        let Some(st) = b.as_mut() else { return };
        let rules = st.rules.clone();
        for input in st.share.check_alive(&rules) {
            let _ = st.tx.send(Event::Input(input));
        }
    });
}

/// 起钩子线程，返回线程句柄和线程 id（退出时投 WM_QUIT）。
pub fn spawn(shared: Arc<Shared>, tx: Sender<Event>) -> std::io::Result<(JoinHandle<()>, u32)> {
    let (id_tx, id_rx) = std::sync::mpsc::channel();
    let h = std::thread::Builder::new().name("hook".into()).spawn(move || {
        let mut msg = MSG::default();
        unsafe {
            let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
            let _ = id_tx.send(GetCurrentThreadId());
        }
        let _ = GUARD_SHARED.set(shared.clone());
        let rules = shared.rules();
        let rules_gen = shared.rules_gen();
        let mut st = HookState {
            classifier: Classifier::new(rules.clone()),
            rules,
            rules_gen,
            shared,
            tx,
            share: ShareDetector::default(),
            guard: FastGuard::default(),
            confirm_timer: 0,
        };
        // 屏风启动时如果已经在共享，补发共享开始
        for input in st.share.initial_scan(&st.rules, &mut st.classifier) {
            tracing::info!("启动时发现正在共享：{input:?}");
            let _ = st.tx.send(Event::Input(input));
        }
        STATE.with(|c| *c.borrow_mut() = Some(st));

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hooks: Vec<HWINEVENTHOOK> = unsafe {
            vec![
                // CREATE(8000) DESTROY(8001) SHOW(8002) HIDE(8003)
                SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, None, Some(on_event), 0, 0, flags),
                // 前台窗口变化：确认放行的窗口是不是你点开的
                SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, flags),
                SetWinEventHook(
                    EVENT_SYSTEM_MINIMIZESTART,
                    EVENT_SYSTEM_MINIMIZEEND,
                    None,
                    Some(on_event),
                    0,
                    0,
                    flags,
                ),
                // 去掉云隐（DWM 重新画出窗口）：系统通知横幅第一次出现时只有这个事件，没有 SHOW
                SetWinEventHook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), 0, 0, flags),
                // 标题变化：浏览器切标签
                SetWinEventHook(EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE, None, Some(on_event), 0, 0, flags),
                // 位置变化：放回去的系统通知横幅叠进来新通知时会变高
                SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(on_event),
                    0,
                    0,
                    flags,
                ),
            ]
        };
        if hooks.iter().any(|h| h.0.is_null()) {
            tracing::error!("窗口事件钩子安装失败，屏风无法工作");
        } else {
            tracing::info!("窗口事件钩子已安装");
        }
        // 共享边框活性检查：线程定时器，每 2 秒一次
        let timer = unsafe { SetTimer(None, 0, LIVENESS_MS, None) };
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_TIMER && msg.hwnd.0.is_null() {
                    if msg.wParam.0 == timer {
                        check_alive();
                    } else {
                        check_releases();
                    }
                    continue;
                }
                DispatchMessageW(&msg);
            }
            let _ = KillTimer(None, timer);
            for h in hooks {
                if !h.0.is_null() {
                    let _ = UnhookWinEvent(h);
                }
            }
        }
        STATE.with(|c| *c.borrow_mut() = None);
    })?;
    Ok((h, id_rx.recv().unwrap_or(0)))
}
