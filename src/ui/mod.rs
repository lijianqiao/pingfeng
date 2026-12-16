//! 主线程（界面）：隐藏的消息窗口 + 托盘 + 全局热键 + 自绘浮层与设置窗 + 消息循环。
//!
//! - 托盘图标（S1）：左键打开 S2 托盘弹窗，右键打开自绘小菜单（窗口找回 / 设置 / 退出）。
//! - 热键：Ctrl+Alt+H 清场/恢复，Ctrl+Alt+P 暂停 1 小时 / 继续（可在设置窗 S3 热键页录制修改）。
//! - core 推来的状态快照：更新托盘图标颜色和提示文字；
//!   进入共享相关状态那一刻关掉 S2/菜单/S3/S4/S5/S6（静默原则）；共享中用户自己点开的 S2/S3 实时刷新。
//! - 首次运行（first_run_done == false）：不在共享时弹出 S6 首次引导，共享中则等结束后再出。
//! - 注销、关机（WM_ENDSESSION）与 --console 下 Ctrl+C：先让 core 恢复全部再退出。

mod anim;
mod gfx;
mod icons;
mod layer;
mod menu;
mod onboarding;
mod popup;
mod report;
mod settings;
mod settings_pages;
mod svg;
mod toast;
pub mod tray;
mod widgets;

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW,
    PostQuitMessage, PostThreadMessageW, RegisterClassW, RegisterWindowMessageW, SetTimer, TranslateMessage,
    WINDOW_EX_STYLE, WM_CONTEXTMENU, WM_ENDSESSION, WM_HOTKEY, WM_QUERYENDSESSION, WM_QUIT, WM_TIMER, WM_USER,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, w};

use crate::core::machine::{Input, Mode};
use crate::core::{Event, Report, Snapshot, UiMsg, WM_CORE};
use crate::store::config::{Config, Hotkey, Popups};
use crate::store::rules::Rules;
use settings_pages::HotkeySlot;
use tray::{Tray, WM_TRAY};

const HOTKEY_CLEAR: i32 = 1;
const HOTKEY_PAUSE: i32 = 2;

/// 战报延时弹出的定时器
const TIMER_REPORT: usize = 1;
/// 启动后延时弹首次引导的定时器（避开刚启动时钩子线程补发的 ShareStart）
const TIMER_ONBOARDING: usize = 2;
/// 共享结束后多久弹战报
const REPORT_DELAY_MS: u32 = 1500;
const ONBOARDING_DELAY_MS: u32 = 300;

/// NOTIFYICON_VERSION_4 下左键单击 / 键盘选中的通知
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;

struct UiState {
    hwnd: HWND,
    tx: Sender<Event>,
    rx: Receiver<UiMsg>,
    core_done: Receiver<()>,
    config: Config,
    base_rules: Rules,
    snap: Snapshot,
    tray: Tray,
    taskbar_created: u32,
    /// 最近一次共享的战报（S2「战报」打开它）
    last_report: Option<Report>,
    /// 首次引导还没弹出（启动时在共享或共享开始时被迫关闭，等不共享时再出）
    onboarding_pending: bool,
}

thread_local! {
    static STATE: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

/// 控制台处理函数要用的：投事件、等 core 退出、叫醒主线程
struct QuitCtx {
    tx: Sender<Event>,
    core_done: Receiver<()>,
    hwnd: u64,
}

static QUIT: OnceLock<QuitCtx> = OnceLock::new();

unsafe extern "system" fn on_ctrl(_kind: u32) -> BOOL {
    if let Some(q) = QUIT.get() {
        let _ = q.tx.send(Event::Quit);
        unsafe {
            let _ = PostMessageW(Some(HWND(q.hwnd as usize as *mut _)), WM_QUIT, WPARAM(0), LPARAM(0));
        }
        // core 退出时丢掉发送端，这里立刻返回 Disconnected
        let _ = q.core_done.recv_timeout(Duration::from_secs(4));
    }
    BOOL(1)
}

/// 给某个线程的消息循环投 WM_QUIT。
pub fn post_quit(tid: u32) {
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// 建界面的隐藏窗口（core 往它投 WM_CORE）。要在起 core 线程之前调。
pub fn create_window() -> anyhow::Result<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let class = w!("PingfengMain");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            anyhow::bail!("注册窗口类失败");
        }
        // 普通的隐藏顶层窗口（不是 message-only），才收得到资源管理器重启的广播
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            class,
            w!("屏风"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst.into()),
            None,
        )?;
        Ok(hwnd)
    }
}

fn register_hotkey(hwnd: HWND, id: i32, text: &str) -> bool {
    let Some(k) = Hotkey::parse(text) else {
        tracing::warn!("热键「{text}」写法不对，没有注册");
        return false;
    };
    let mut mods: HOT_KEY_MODIFIERS = MOD_NOREPEAT;
    if k.ctrl {
        mods |= MOD_CONTROL;
    }
    if k.alt {
        mods |= MOD_ALT;
    }
    if k.shift {
        mods |= MOD_SHIFT;
    }
    if k.win {
        mods |= MOD_WIN;
    }
    match unsafe { RegisterHotKey(Some(hwnd), id, mods, k.vk) } {
        Ok(()) => {
            tracing::info!("热键 {} 已注册", k.format());
            true
        }
        Err(e) => {
            tracing::warn!("热键 {} 注册失败（可能被别的软件占用）：{e}", k.format());
            false
        }
    }
}

fn tip(snap: &Snapshot) -> String {
    match snap.paused_left_ms {
        Some(ms) if snap.mode == Mode::Paused => format!("屏风 · 已暂停（{} 分钟后恢复）", (ms / 60_000).max(1)),
        _ => format!("屏风 · {}", snap.status_word()),
    }
}

/// 跑主线程消息循环，收到 WM_QUIT 返回。console：有没有控制台（要不要装 Ctrl+C 处理）。
pub fn run(
    hwnd: HWND,
    tx: Sender<Event>,
    rx: Receiver<UiMsg>,
    core_done: Receiver<()>,
    config: Config,
    base_rules: Rules,
    console: bool,
) {
    let _ = QUIT.set(QuitCtx { tx: tx.clone(), core_done: core_done.clone(), hwnd: hwnd.0 as usize as u64 });
    // 界面线程用 STA（WIC、取程序图标、剪贴板、文件选择框）
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if console {
        unsafe {
            if let Err(e) = SetConsoleCtrlHandler(Some(on_ctrl), true) {
                tracing::warn!("控制台关闭处理安装失败：{e}");
            }
        }
    }
    register_hotkey(hwnd, HOTKEY_CLEAR, &config.hotkeys.toggle_clear);
    register_hotkey(hwnd, HOTKEY_PAUSE, &config.hotkeys.pause);

    let need_onboarding = !config.first_run_done;
    let snap = Snapshot { mode: Mode::Idle, protecting: false, paused_left_ms: None };
    let mut tray = Tray::new(hwnd);
    tray.add(false, &tip(&snap));
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    STATE.with(|c| {
        *c.borrow_mut() = Some(UiState {
            hwnd,
            tx,
            rx,
            core_done,
            config,
            base_rules,
            snap,
            tray,
            taskbar_created,
            last_report: None,
            onboarding_pending: need_onboarding,
        })
    });
    if need_onboarding {
        unsafe {
            SetTimer(Some(hwnd), TIMER_ONBOARDING, ONBOARDING_DELAY_MS, None);
        }
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    popup::close();
    menu::close();
    settings::close();
    onboarding::close_silent();
    toast::close();
    report::close();
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_PAUSE);
    }
    // 去掉托盘图标
    STATE.with(|c| c.borrow_mut().take());
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// 屏幕提示、战报的位置和停留时间（设置里改）。界面状态没起来时（测试）用默认值。
fn popups() -> Popups {
    with_state(|st| st.config.popups.clone()).unwrap_or_default()
}

fn with_state<R>(f: impl FnOnce(&mut UiState) -> R) -> Option<R> {
    STATE.with(|c| c.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

// ---- 给各子窗口调用的动作入口（避免直接持有 STATE 借用做重入调用） ----

fn send_input(input: Input) {
    with_state(|st| {
        let _ = st.tx.send(Event::Input(input));
    });
}

fn send_recover() {
    with_state(|st| {
        let _ = st.tx.send(Event::Recover);
    });
}

fn commit_config(cfg: Config) {
    let snap_and_cfg = with_state(|st| {
        st.config = cfg.clone();
        let _ = st.tx.send(Event::Config(Box::new(cfg.clone())));
        (st.snap.clone(), cfg)
    });
    if let Some((snap, cfg)) = snap_and_cfg {
        popup::refresh(&snap, &cfg);
        settings::refresh(&snap, &cfg);
        onboarding::refresh(&cfg);
    }
}

fn mutate_config(f: impl FnOnce(&mut Config)) {
    let updated = with_state(|st| {
        f(&mut st.config);
        st.config.clone()
    });
    if let Some(cfg) = updated {
        commit_config(cfg);
    }
}

fn open_settings() {
    let args = with_state(|st| (st.snap.clone(), st.config.clone(), st.base_rules.clone()));
    if let Some((snap, cfg, rules)) = args {
        settings::open(snap, cfg, rules);
    }
}

fn open_last_report() {
    let rep = with_state(|st| st.last_report.clone()).flatten();
    report::show(rep);
}

/// 热键录制开始：临时注销两个全局热键，让已注册的组合键也能落进设置窗。
fn suspend_hotkeys() {
    if let Some(hwnd) = with_state(|st| st.hwnd) {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_PAUSE);
        }
    }
}

/// 热键录制取消或窗口关闭：把当前配置的热键重新注册回来。
fn resume_hotkeys() {
    if let Some((hwnd, clear, pause)) =
        with_state(|st| (st.hwnd, st.config.hotkeys.toggle_clear.clone(), st.config.hotkeys.pause.clone()))
    {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_PAUSE);
        }
        register_hotkey(hwnd, HOTKEY_CLEAR, &clear);
        register_hotkey(hwnd, HOTKEY_PAUSE, &pause);
    }
}

/// 尝试应用录制好的新热键；注册失败（被别的程序占用）就恢复原热键并返回 false。
fn try_apply_hotkey(slot: HotkeySlot, combo: &str) -> bool {
    let Some((hwnd, old_clear, old_pause)) =
        with_state(|st| (st.hwnd, st.config.hotkeys.toggle_clear.clone(), st.config.hotkeys.pause.clone()))
    else {
        return false;
    };
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_PAUSE);
    }
    let (new_id, other_id, other_str) = match slot {
        HotkeySlot::Clear => (HOTKEY_CLEAR, HOTKEY_PAUSE, old_pause.as_str()),
        HotkeySlot::Pause => (HOTKEY_PAUSE, HOTKEY_CLEAR, old_clear.as_str()),
    };
    if register_hotkey(hwnd, new_id, combo) {
        register_hotkey(hwnd, other_id, other_str);
        true
    } else {
        // 恢复原来的热键
        register_hotkey(hwnd, HOTKEY_CLEAR, &old_clear);
        register_hotkey(hwnd, HOTKEY_PAUSE, &old_pause);
        false
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(hwnd, msg, wp, lp)));
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_CORE => {
            // 先在借用里把消息取出来，再按到达顺序处理（开关窗口会发同步消息，不能拿着借用）
            let msgs: Vec<UiMsg> = with_state(|st| st.rx.try_iter().collect()).unwrap_or_default();
            for m in msgs {
                match m {
                    UiMsg::State(s) => {
                        let share_like = s.share_like();
                        let state_out = with_state(|st| {
                            let entered_share = !st.snap.share_like() && share_like;
                            st.snap = s.clone();
                            let t = tip(&st.snap);
                            st.tray.update(st.snap.paused(), &t);
                            if share_like && !st.config.first_run_done {
                                st.onboarding_pending = true;
                            }
                            let show_onboarding = !share_like && !st.config.first_run_done && st.onboarding_pending;
                            (entered_share, show_onboarding, st.config.clone(), st.base_rules.clone())
                        });
                        if let Some((entered_share, show_onboarding, cfg, rules)) = state_out {
                            if share_like {
                                // 静默原则：共享期间不主动出浮层/引导
                                toast::close();
                                report::close();
                                onboarding::close_silent();
                                unsafe {
                                    let _ = KillTimer(Some(hwnd), TIMER_REPORT);
                                    let _ = KillTimer(Some(hwnd), TIMER_ONBOARDING);
                                }
                                if entered_share {
                                    // 共享开始那一刻，把已开着的 S2 / 右键菜单 / S3 一律关掉
                                    popup::close();
                                    menu::close();
                                    settings::close();
                                } else {
                                    // 共享中用户自己再打开的 S2 / S3 保持打开并实时刷新
                                    popup::refresh(&s, &cfg);
                                    settings::refresh(&s, &cfg);
                                }
                            } else {
                                popup::refresh(&s, &cfg);
                                settings::refresh(&s, &cfg);
                                onboarding::on_state(&s);
                                if show_onboarding && !onboarding::is_open() {
                                    with_state(|st| st.onboarding_pending = false);
                                    onboarding::open(cfg, rules);
                                }
                            }
                        }
                    }
                    // core 只在非共享时发提示。不能拿界面这边的状态再判断一次：
                    // core 的状态快照在同一批处理的最后才发，界面收到提示时可能还停在「共享中」
                    UiMsg::Toast { title, text } => toast::show(&title, &text),
                    UiMsg::Report { report, show } => {
                        with_state(|st| st.last_report = Some(report));
                        if show {
                            // 到点时再看是不是又在共享了
                            unsafe {
                                SetTimer(Some(hwnd), TIMER_REPORT, REPORT_DELAY_MS, None);
                            }
                        }
                    }
                }
            }
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_REPORT => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_REPORT);
            }
            // 到点时又在共享了就不出
            let rep = with_state(|st| if st.snap.share_like() { None } else { st.last_report.clone() }).flatten();
            if let Some(rep) = rep {
                report::show(Some(rep));
            }
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_ONBOARDING => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ONBOARDING);
            }
            let args = with_state(|st| {
                if !st.snap.share_like() && !st.config.first_run_done && st.onboarding_pending {
                    st.onboarding_pending = false;
                    Some((st.config.clone(), st.base_rules.clone()))
                } else {
                    None
                }
            })
            .flatten();
            if let Some((cfg, rules)) = args {
                onboarding::open(cfg, rules);
            }
            Some(LRESULT(0))
        }
        WM_TRAY => {
            let event = (lp.0 as u32) & 0xFFFF;
            if event == NIN_SELECT || event == NIN_KEYSELECT {
                if let Some((snap, cfg)) = with_state(|st| (st.snap.clone(), st.config.clone())) {
                    popup::toggle(snap, cfg);
                }
            } else if event == WM_CONTEXTMENU
                && let Some(snap) = with_state(|st| st.snap.clone())
            {
                menu::show(&snap);
            }
            Some(LRESULT(0))
        }
        WM_HOTKEY => {
            let input = match wp.0 as i32 {
                HOTKEY_CLEAR => Some(Input::ToggleClear),
                HOTKEY_PAUSE => Some(Input::TogglePause),
                _ => None,
            };
            if let Some(i) = input {
                with_state(|st| st.tx.send(Event::Input(i)));
            }
            Some(LRESULT(0))
        }
        WM_QUERYENDSESSION => Some(LRESULT(1)),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                // 注销或关机：先把窗口和声音还回去，系统等我们返回才继续
                tracing::info!("系统注销或关机，先恢复全部");
                let wait = with_state(|st| {
                    let _ = st.tx.send(Event::Quit);
                    st.core_done.clone()
                });
                if let Some(done) = wait {
                    let _ = done.recv_timeout(Duration::from_secs(4));
                }
                unsafe { PostQuitMessage(0) };
            }
            Some(LRESULT(0))
        }
        m if m >= 0xC000 && with_state(|st| st.taskbar_created == m).unwrap_or(false) => {
            // 资源管理器重启了，托盘图标要重新加
            with_state(|st| {
                st.tray.lost();
                let t = tip(&st.snap);
                st.tray.update(st.snap.paused(), &t);
            });
            Some(LRESULT(0))
        }
        _ => None,
    }
}
