//! 主线程（界面）：隐藏的消息窗口 + 托盘 + 全局热键 + 自绘浮层与设置窗 + 消息循环。
//!
//! - 托盘图标（S1）：左键打开 S2 托盘弹窗，右键打开自绘小菜单（窗口找回 / 游戏模式 / 设置 / 退出）。
//! - 老板键：默认 Ctrl+Alt+H 清场/恢复（设置窗「触发方式」页录制修改）。游戏模式下注销，退出游戏模式再注册。
//! - core 推来的状态快照：更新托盘图标颜色（游戏模式灰色）和提示文字；
//!   进入共享相关状态那一刻关掉 S2/菜单/S3/S4/S6 和窗口选择框（静默原则）；共享中用户自己点开的 S2/S3 实时刷新。
//! - 首次运行（first_run_done == false）：不在共享时弹出 S6 首次引导，共享中则等结束后再出。
//! - 注销、关机（WM_ENDSESSION）与 --console 下 Ctrl+C：先让 core 恢复全部再退出。

mod anim;
pub mod app_icon;
mod gfx;
mod host;
mod icons;
mod layer;
mod menu;
mod onboarding;
mod picker;
mod popup;
#[cfg(test)]
mod preview;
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
    WINDOW_EX_STYLE, WM_CLOSE, WM_CONTEXTMENU, WM_ENDSESSION, WM_HOTKEY, WM_QUERYENDSESSION, WM_QUIT, WM_TIMER,
    WM_USER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, w};

use crate::core::machine::Input;
use crate::core::{Event, Snapshot, UiMsg, WM_CORE};
use crate::store::config::{Config, Hotkey};
use crate::store::rules::Rules;
use tray::{Tray, WM_TRAY};

const HOTKEY_CLEAR: i32 = 1;

/// 启动后延时弹首次引导的定时器（避开刚启动时钩子线程补发的 ShareStart）
const TIMER_ONBOARDING: usize = 2;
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
    /// pingfeng.exe --quit 发来的专用退出消息（RegisterWindowMessage）
    quit_msg: u32,
    /// 看门狗发来的强制恢复消息
    force_msg: u32,
    /// 共享保护中收到 WM_CLOSE：等共享结束再退出
    close_pending: bool,
    /// 老板键现在注册着
    hotkey_on: bool,
    /// 正在录制新老板键（录制期间不注册）
    recording: bool,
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
            tracing::info!("老板键 {} 已注册", k.format());
            true
        }
        Err(e) => {
            tracing::warn!("老板键 {} 注册失败（可能被别的软件占用）：{e}", k.format());
            false
        }
    }
}

fn tip(snap: &Snapshot) -> String {
    format!("屏风 · {}", snap.status_word())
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
    // 界面线程用 STA（WIC、取程序图标、文件选择框）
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
    let hotkey_on = register_hotkey(hwnd, HOTKEY_CLEAR, &config.hotkeys.toggle_clear);

    let need_onboarding = !config.first_run_done;
    let snap = Snapshot::idle();
    let mut tray = Tray::new(hwnd);
    tray.add(false, &tip(&snap));
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let quit_msg = unsafe { RegisterWindowMessageW(crate::win::instance::QUIT_MSG) };
    let force_msg = unsafe { RegisterWindowMessageW(crate::watchdog::FORCE_RELEASE_MSG) };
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
            quit_msg,
            force_msg,
            close_pending: false,
            hotkey_on,
            recording: false,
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
    close_all();
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
    }
    // 去掉托盘图标
    STATE.with(|c| c.borrow_mut().take());
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn close_all() {
    picker::close();
    popup::close();
    menu::close();
    settings::close();
    onboarding::close_silent();
    toast::close();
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

/// 托盘菜单、S2 的「游戏模式」勾选：切换。共享中正在保护时打不开（core 会忽略，这里也不发）。
fn toggle_game_mode() {
    with_state(|st| {
        let on = !st.snap.game();
        if on && st.snap.locked {
            return;
        }
        let _ = st.tx.send(Event::Input(Input::SetGameMode(on)));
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

/// 老板键该不该注册着：不在录制、不在游戏模式。按需注册或注销。
fn sync_hotkey() {
    let Some((hwnd, want, on, combo)) = with_state(|st| {
        (st.hwnd, !st.recording && !st.snap.game(), st.hotkey_on, st.config.hotkeys.toggle_clear.clone())
    }) else {
        return;
    };
    if want == on {
        return;
    }
    let now_on = if want {
        register_hotkey(hwnd, HOTKEY_CLEAR, &combo)
    } else {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
        }
        tracing::info!("老板键已暂时注销");
        false
    };
    with_state(|st| st.hotkey_on = now_on);
}

/// 老板键录制开始：临时注销，让已注册的组合键也能落进设置窗。
fn suspend_hotkeys() {
    with_state(|st| st.recording = true);
    sync_hotkey();
}

/// 录制取消或窗口关闭：按当前配置重新注册（游戏模式中不注册）。
fn resume_hotkeys() {
    with_state(|st| st.recording = false);
    sync_hotkey();
}

/// 尝试应用录制好的新老板键；注册失败（被别的程序占用）就恢复原来的并返回 false。
/// 游戏模式中只检查能不能注册，检查完先注销，退出游戏模式时再注册。
fn try_apply_hotkey(combo: &str) -> bool {
    let Some((hwnd, old, game)) = with_state(|st| (st.hwnd, st.config.hotkeys.toggle_clear.clone(), st.snap.game()))
    else {
        return false;
    };
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
    }
    let ok = register_hotkey(hwnd, HOTKEY_CLEAR, combo);
    if !ok {
        register_hotkey(hwnd, HOTKEY_CLEAR, &old);
    }
    if game {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR);
        }
    }
    with_state(|st| {
        st.recording = false;
        st.hotkey_on = !game;
    });
    ok
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(hwnd, msg, wp, lp)));
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn on_state(hwnd: HWND, s: Snapshot) {
    let share_like = s.share_like();
    let state_out = with_state(|st| {
        let entered_share = !st.snap.share_like() && share_like;
        st.snap = s.clone();
        if st.close_pending && !st.snap.locked {
            // 共享保护结束了，执行之前推迟的退出
            st.close_pending = false;
            tracing::info!("共享保护已结束，执行之前收到的退出请求");
            unsafe { PostQuitMessage(0) };
        }
        let t = tip(&st.snap);
        st.tray.update(st.snap.game(), &t);
        if share_like && !st.config.first_run_done {
            st.onboarding_pending = true;
        }
        let show_onboarding = !share_like && !st.config.first_run_done && st.onboarding_pending;
        (entered_share, show_onboarding, st.config.clone(), st.base_rules.clone())
    });
    sync_hotkey();
    let Some((entered_share, show_onboarding, cfg, rules)) = state_out else { return };
    if share_like {
        // 静默原则：共享期间不主动出浮层/引导
        toast::close();
        onboarding::close_silent();
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ONBOARDING);
        }
        if entered_share {
            // 共享开始那一刻，把已开着的 S2 / 右键菜单 / S3 / 选择框一律关掉
            picker::close();
            popup::close();
            menu::close();
            settings::close();
            return;
        }
    }
    // 共享中用户自己再打开的 S2 / S3 保持打开并实时刷新
    popup::refresh(&s, &cfg);
    settings::refresh(&s, &cfg);
    menu::refresh(&s);
    if !share_like {
        onboarding::on_state(&s);
        if show_onboarding && !onboarding::is_open() {
            with_state(|st| st.onboarding_pending = false);
            onboarding::open(cfg, rules);
        }
    }
}

fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_CORE => {
            // 先在借用里把消息取出来，再按到达顺序处理（开关窗口会发同步消息，不能拿着借用）
            let msgs: Vec<UiMsg> = with_state(|st| st.rx.try_iter().collect()).unwrap_or_default();
            for m in msgs {
                match m {
                    UiMsg::State(s) => on_state(hwnd, s),
                    // core 只在非共享时发提示。不能拿界面这边的状态再判断一次：
                    // core 的状态快照在同一批处理的最后才发，界面收到提示时可能还停在「共享中」
                    UiMsg::Toast { title, text } => toast::show(&title, &text),
                }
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
            if wp.0 as i32 == HOTKEY_CLEAR {
                send_input(Input::ToggleClear);
            }
            Some(LRESULT(0))
        }
        WM_QUERYENDSESSION => Some(LRESULT(1)),
        // taskkill 不带 /F、「一键关闭所有窗口」之类的工具发来的 WM_CLOSE：和托盘「退出」一样先恢复全部再退出。
        // 但共享保护中不能把窗口当场放出来（打磨方案 A7）：先记下，等共享保护结束再退出
        WM_CLOSE => {
            let locked = with_state(|st| {
                if st.snap.locked {
                    st.close_pending = true;
                }
                st.snap.locked
            })
            .unwrap_or(false);
            if locked {
                tracing::info!("共享保护中收到退出请求（WM_CLOSE），等共享结束再退出");
            } else {
                tracing::info!("收到退出请求（WM_CLOSE）");
                unsafe { PostQuitMessage(0) };
            }
            Some(LRESULT(0))
        }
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
        // 安装包、卸载程序用的 pingfeng.exe --quit：是用户自己要装 / 卸，立即恢复全部再退出
        m if m >= 0xC000 && with_state(|st| st.quit_msg == m).unwrap_or(false) => {
            tracing::info!("收到 --quit 退出请求");
            unsafe { PostQuitMessage(0) };
            Some(LRESULT(0))
        }
        // 看门狗：应急热键或主进程卡住后，要求强制结束保护
        m if m >= 0xC000 && with_state(|st| st.force_msg == m).unwrap_or(false) => {
            tracing::warn!("看门狗要求强制恢复");
            send_input(Input::ForceRelease);
            Some(LRESULT(0))
        }
        m if m >= 0xC000 && with_state(|st| st.taskbar_created == m).unwrap_or(false) => {
            // 资源管理器重启了，托盘图标要重新加；保护中名单程序的托盘图标也要再藏一遍
            with_state(|st| {
                let _ = st.tx.send(Event::TaskbarCreated);
                st.tray.lost();
                let t = tip(&st.snap);
                st.tray.update(st.snap.game(), &t);
            });
            Some(LRESULT(0))
        }
        _ => None,
    }
}
