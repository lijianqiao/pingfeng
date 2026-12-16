//! 主线程（界面）：隐藏的消息窗口 + 托盘 + 全局热键 + 消息循环。
//!
//! - 托盘图标（S1）：左键、右键都弹菜单。v0.3 第 1 阶段先用系统菜单顶着，第 3 阶段换成自绘托盘弹窗（S2）。
//!   系统菜单不能设防采集，共享中打开会被对方看到，换成 S2 后解决。
//! - 热键：Ctrl+Alt+H 清场/恢复，Ctrl+Alt+P 暂停 1 小时 / 继续（都可在 config.json 里改）。
//! - core 推来的状态快照：更新托盘图标颜色和提示文字；一进入共享相关状态就关掉自己的浮层（静默原则）。
//! - core 推来的 S4 屏幕提示、S5 战报（战报在共享结束 1.5 秒后弹出，到点时还在共享就不出）。
//! - 注销、关机（WM_ENDSESSION）：先让 core 恢复全部再放行。
//! - --console 时：Ctrl+C 或关掉控制台窗口也先恢复全部再退出。
//!
//! 窗口过程可能重入（弹菜单时系统跑自己的消息循环），所以状态用 RefCell，弹菜单前先放掉借用。

mod anim;
mod gfx;
mod icons;
mod layer;
mod report;
mod svg;
mod toast;
pub mod tray;
mod widgets;

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, HMENU, KillTimer, MENU_ITEM_FLAGS, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG,
    PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetTimer, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE,
    WM_CONTEXTMENU, WM_ENDSESSION, WM_HOTKEY, WM_NULL, WM_QUERYENDSESSION, WM_QUIT, WM_TIMER, WM_USER, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

use crate::core::machine::{Input, Mode};
use crate::core::{Event, Report, Snapshot, UiMsg, WM_CORE};
use crate::store::config::{Config, Hotkey, Popups};
use tray::{Tray, WM_TRAY};

const HOTKEY_CLEAR: i32 = 1;
const HOTKEY_PAUSE: i32 = 2;

/// 战报延时弹出的定时器
const TIMER_REPORT: usize = 1;
/// 共享结束后多久弹战报
const REPORT_DELAY_MS: u32 = 1500;

// 托盘菜单命令
const CMD_CLEAR: u32 = 10;
const CMD_PAUSE: u32 = 11;
const CMD_NOTIFY: u32 = 20;
const CMD_AUDIO: u32 = 21;
const CMD_AUTOSTART: u32 = 22;
const CMD_EXIT: u32 = 99;

/// NOTIFYICON_VERSION_4 下左键单击 / 键盘选中的通知
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;

struct UiState {
    tx: Sender<Event>,
    rx: Receiver<UiMsg>,
    core_done: Receiver<()>,
    config: Config,
    snap: Snapshot,
    tray: Tray,
    taskbar_created: u32,
    /// 最近一次共享的战报（S2「战报」打开它）
    last_report: Option<Report>,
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

fn register_hotkey(hwnd: HWND, id: i32, text: &str) {
    let Some(k) = Hotkey::parse(text) else {
        tracing::warn!("热键「{text}」写法不对，没有注册");
        return;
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
        Ok(()) => tracing::info!("热键 {} 已注册", k.format()),
        Err(e) => tracing::warn!("热键 {} 注册失败（可能被别的软件占用）：{e}", k.format()),
    }
}

fn tip(snap: &Snapshot) -> String {
    match snap.paused_left_ms {
        Some(ms) if snap.mode == Mode::Paused => format!("屏风 · 已暂停（{} 分钟后恢复）", ms / 60_000),
        _ => format!("屏风 · {}", snap.status_word()),
    }
}

/// 跑主线程消息循环，收到 WM_QUIT 返回。console：有没有控制台（要不要装 Ctrl+C 处理）。
pub fn run(hwnd: HWND, tx: Sender<Event>, rx: Receiver<UiMsg>, core_done: Receiver<()>, config: Config, console: bool) {
    let _ = QUIT.set(QuitCtx { tx: tx.clone(), core_done: core_done.clone(), hwnd: hwnd.0 as usize as u64 });
    // 界面线程用 STA（WIC、取程序图标、剪贴板）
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

    let snap = Snapshot { mode: Mode::Idle, protecting: false, paused_left_ms: None };
    let mut tray = Tray::new(hwnd);
    tray.add(false, &tip(&snap));
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    STATE.with(|c| {
        *c.borrow_mut() = Some(UiState { tx, rx, core_done, config, snap, tray, taskbar_created, last_report: None })
    });

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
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
            // 先在借用里把消息取出来，再按到达顺序处理（开关浮层会发同步消息，不能拿着借用）
            let msgs: Vec<UiMsg> = with_state(|st| st.rx.try_iter().collect()).unwrap_or_default();
            for m in msgs {
                match m {
                    UiMsg::State(s) => {
                        let share_like = s.share_like();
                        with_state(|st| {
                            st.snap = s;
                            let t = tip(&st.snap);
                            st.tray.update(st.snap.paused(), &t);
                        });
                        if share_like {
                            // 静默原则：一进入共享相关状态，自己的浮层一律关掉，待弹的战报也取消
                            toast::close();
                            report::close();
                            unsafe {
                                let _ = KillTimer(Some(hwnd), TIMER_REPORT);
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
        WM_TRAY => {
            let event = (lp.0 as u32) & 0xFFFF;
            if event == NIN_SELECT || event == NIN_KEYSELECT || event == WM_CONTEXTMENU {
                show_menu(hwnd);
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

fn hotkey_label(text: &str) -> String {
    Hotkey::parse(text).map(|k| format!("\t{}", k.format())).unwrap_or_default()
}

fn append(menu: HMENU, flags: u32, id: u32, text: &str) {
    let h = HSTRING::from(text);
    unsafe {
        let _ = AppendMenuW(menu, MENU_ITEM_FLAGS(flags), id as usize, PCWSTR(h.as_ptr()));
    }
}

/// 临时托盘菜单（第 3 阶段换成自绘的 S2 托盘弹窗）。
fn show_menu(hwnd: HWND) {
    let Some((snap, cfg)) = with_state(|st| (st.snap.clone(), st.config.clone())) else { return };
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return };
    let check = |on: bool| if on { MF_CHECKED.0 } else { 0 };
    append(menu, MF_STRING.0 | MF_GRAYED.0, 1, &format!("屏风 · {}", snap.status_word()));
    append(menu, MF_SEPARATOR.0, 0, "");
    // 共享中正在保护时热键无效，这一项也灰掉
    let locked = matches!(snap.mode, Mode::Sharing | Mode::Warning);
    let clear = if snap.protecting { "恢复窗口" } else { "立即清场" };
    append(
        menu,
        MF_STRING.0 | if locked { MF_GRAYED.0 } else { 0 },
        CMD_CLEAR,
        &format!("{clear}{}", hotkey_label(&cfg.hotkeys.toggle_clear)),
    );
    let pause = match snap.paused_left_ms {
        Some(ms) => format!("继续（{} 分钟后自动恢复）", ms / 60_000),
        None => "暂停 1 小时".to_string(),
    };
    append(menu, MF_STRING.0, CMD_PAUSE, &format!("{pause}{}", hotkey_label(&cfg.hotkeys.pause)));
    append(menu, MF_SEPARATOR.0, 0, "");
    append(menu, MF_STRING.0 | check(cfg.features.mute_notifications), CMD_NOTIFY, "通知：静默拦截弹窗");
    append(menu, MF_STRING.0 | check(cfg.features.mute_apps), CMD_AUDIO, "声音：静音黑名单程序");
    append(menu, MF_STRING.0 | check(cfg.autostart), CMD_AUTOSTART, "开机启动");
    append(menu, MF_SEPARATOR.0, 0, "");
    append(menu, MF_STRING.0, CMD_EXIT, "退出");

    let mut pt = POINT::default();
    let cmd = unsafe {
        let _ = GetCursorPos(&mut pt);
        // 不先把自己设成前台，点菜单外面时菜单不会消失
        let _ = SetForegroundWindow(hwnd);
        let c = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        c.0 as u32
    };
    with_state(|st| match cmd {
        CMD_CLEAR => {
            let _ = st.tx.send(Event::Input(Input::ToggleClear));
        }
        CMD_PAUSE => {
            let _ = st.tx.send(Event::Input(Input::TogglePause));
        }
        CMD_NOTIFY | CMD_AUDIO | CMD_AUTOSTART => {
            let c = &mut st.config;
            match cmd {
                CMD_NOTIFY => c.features.mute_notifications = !c.features.mute_notifications,
                CMD_AUDIO => c.features.mute_apps = !c.features.mute_apps,
                _ => c.autostart = !c.autostart,
            }
            let _ = st.tx.send(Event::Config(Box::new(c.clone())));
        }
        CMD_EXIT => unsafe { PostQuitMessage(0) },
        _ => {}
    });
}
