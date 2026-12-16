//! S3 设置窗（820×580，5 页）：普通可激活窗口 + ID2D1HwndRenderTarget + 嵌入系统 EDIT 控件。
//!
//! - 只能开一个：已开着就激活到前台。
//! - 创建后立刻设防采集（WDA_EXCLUDEFROMCAPTURE），Win11 开系统圆角和局部云母（标题栏+左侧栏），
//!   右侧内容区纯色，确保关键词页嵌入的 Win32 EDIT 子控件文字清晰且原生支持中文输入法。
//! - 收到 WM_DPICHANGED 按建议矩形挪动并重建 DPI 相关资源（RenderTarget 尺寸、EDIT 字体）。
//! - 标题关键词页开着时每秒刷新一次实时预览（最前面的窗口标题）。
//! - 共享开始那一刻由 ui 自动关掉（静默原则）；关闭后立刻释放 D2D 资源（gfx::trim）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject,
    EndPaint, FF_SWISS, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, ScreenToClient,
    SetBkColor, SetTextColor,
};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU,
    VK_RETURN, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, ES_AUTOHSCROLL, ES_LEFT,
    GWLP_WNDPROC, GetClientRect, GetWindowTextLengthW, GetWindowTextW, HICON, HTCAPTION, HTCLIENT, ICON_BIG,
    ICON_SMALL, IDC_HAND, KillTimer, LoadCursorW, PostMessageW, SW_HIDE, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE,
    WM_CTLCOLOREDIT, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFONT, WM_SETICON, WM_SIZE, WM_SYSKEYDOWN,
    WM_TIMER, WNDPROC, WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows::core::{PCWSTR, Result, w};

use super::gfx::{self, Gfx, R};
use super::layer;
use super::picker::{self, Purpose};
use super::settings_pages::{self, HitTarget, KwPreview, SIDEBAR_W, TITLE_H, Tab, View, WIN_H, WIN_W};
use super::tray;
use super::widgets::{ScrollView, ToggleAnims};
use crate::core::Snapshot;
use crate::guard::window;
use crate::store::config::{Config, CustomApp, Hotkey, SwitchTo};
use crate::store::rules::{self, Rules};
use crate::win::{self, app_info};

const CLASS: PCWSTR = w!("PingfengSettings");
const TIMER_ANIM: usize = 1;
/// 标题关键词页的实时预览，每秒刷新
const TIMER_PREVIEW: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_KW_COMMIT: u32 = WM_APP + 20;
const WM_KW_CANCEL: u32 = WM_APP + 21;
/// 查通知中心的线程查完了：LPARAM 是 Box<Vec<String>>（来源程序名）
const WM_TOAST_SENDERS: u32 = WM_APP + 22;

const RELEASE_URL: &str = "https://github.com/lijianqiao/pingfeng/releases";
const ISSUES_URL: &str = "https://github.com/lijianqiao/pingfeng/issues";

struct State {
    hwnd: HWND,
    edit_hwnd: HWND,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    icon: Option<HICON>,
    dpi: f32,
    mica: bool,
    gfx: Rc<Gfx>,
    rt: ID2D1HwndRenderTarget,
    tab: Tab,
    snap: Snapshot,
    config: Config,
    base_rules: Rules,
    app_icons: HashMap<String, Option<IWICBitmapSource>>,
    toggles: ToggleAnims,
    scroll: ScrollView,
    hits: Vec<(R, HitTarget)>,
    hover: Option<HitTarget>,
    pressed: Option<HitTarget>,
    tracking: bool,
    kw_editing: bool,
    kw_edit_rect: Option<R>,
    edit_shown: bool,
    blacklist_err: Option<String>,
    add_open: bool,
    kw_preview: Option<KwPreview>,
    /// 隐藏名单页：正以管理员身份运行、屏风藏不了的程序 id
    elevated: Vec<String>,
    recording: bool,
    hotkey_err: Option<String>,
    licenses_open: bool,
    /// 通知中心里现有通知的来源程序（概览页「只藏勾选的」列表用）
    toast_senders: Vec<String>,
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            if !self.edit_font.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.edit_font.0));
            }
            if !self.edit_brush.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.edit_brush.0));
            }
            if let Some(ic) = self.icon.take() {
                let _ = DestroyIcon(ic);
            }
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static ORIG_EDIT_PROC: RefCell<WNDPROC> = const { RefCell::new(None) };
    /// 本次运行中通过文件对话框添加的程序完整路径（用于立刻展示程序图标）
    static CUSTOM_PATHS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// 打开设置窗（如果已打开就激活到前台）。
pub fn open(snap: Snapshot, config: Config, base_rules: Rules) {
    let existing = STATE.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|st| st.hwnd)));
    if let Some(hwnd) = existing {
        refresh(&snap, &config);
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    match build(snap, config, base_rules) {
        Ok(st) => {
            let hwnd = st.hwnd;
            STATE.with(|s| *s.borrow_mut() = Some(st));
            spawn_toast_senders(hwnd);
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        Err(e) => {
            tracing::warn!("设置窗打不开：{e}");
            gfx::reset();
        }
    }
}

/// 关闭设置窗并释放 D2D 资源。若正在录制老板键则恢复原来的。
pub fn close() {
    // 窗口选择框挂在设置窗下面，先关它
    picker::close();
    let mut was_recording = false;
    let old = STATE.with(|s| {
        s.try_borrow_mut().ok().and_then(|mut b| {
            let st = b.take()?;
            was_recording = st.recording;
            Some(st)
        })
    });
    if was_recording {
        super::resume_hotkeys();
    }
    if old.is_some() {
        drop(old);
        gfx::trim();
    }
}

/// 同步最新状态快照与配置并重画。
pub fn refresh(snap: &Snapshot, config: &Config) {
    let hwnd = STATE.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return None };
        let st = b.as_mut()?;
        st.snap = snap.clone();
        st.config = config.clone();
        Some(st.hwnd)
    });
    if let Some(h) = hwnd {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

/// 加载设置窗需要展示的程序图标（隐藏名单 + 会议软件 + 清场后切到）。
pub(super) fn load_app_icons(
    g: &Gfx,
    base_rules: &Rules,
    config: &Config,
    px: u32,
) -> HashMap<String, Option<IWICBitmapSource>> {
    let running = app_info::running_exe_paths();
    let custom_paths = CUSTOM_PATHS.with(|m| m.borrow().clone());
    let mut out = HashMap::new();
    for app in &base_rules.protected_apps {
        let icon = app_info::find_exe_path(&app.exe, &running).and_then(|p| g.exe_icon(&p, px));
        out.insert(app.id.clone(), icon);
    }
    for app in &config.custom_apps {
        let key = format!("custom:{}", app.exe.to_ascii_lowercase());
        let path = custom_paths
            .get(&app.exe.to_ascii_lowercase())
            .cloned()
            .or_else(|| (!app.path.is_empty()).then(|| app.path.clone()))
            .or_else(|| app_info::find_exe_path(std::slice::from_ref(&app.exe), &running));
        let icon = path.and_then(|p| g.exe_icon(&p, px));
        out.insert(key, icon);
    }
    for app in &base_rules.meeting_apps {
        let key = format!("meet:{}", app.id);
        let icon = app_info::find_exe_path(&app.exe, &running).and_then(|p| g.exe_icon(&p, px));
        out.insert(key, icon);
    }
    if let Some(s) = &config.switch_to {
        let path = (!s.path.is_empty())
            .then(|| s.path.clone())
            .or_else(|| app_info::find_exe_path(std::slice::from_ref(&s.exe), &running));
        out.insert(format!("switch:{}", s.exe.to_ascii_lowercase()), path.and_then(|p| g.exe_icon(&p, px)));
    }
    out
}

/// 实时预览：z 序最上面的主窗口（不含屏风自己、系统外壳、会议软件和名单程序）的标题，和老板键清场时会不会藏它。None：没有。
/// 标题只显示在设置窗里，不存、不写日志。
/// 刷新当前页上随外面变化的内容（标题关键词页的实时预览、隐藏名单页的管理员提示），变了返回 true。
fn refresh_live(st: &mut State) -> bool {
    match st.tab {
        Tab::Keywords => {
            let pv = kw_preview(&st.base_rules, &st.config);
            let changed = pv != st.kw_preview;
            st.kw_preview = pv;
            changed
        }
        Tab::Blacklist => {
            let mut rules = st.base_rules.clone();
            st.config.apply(&mut rules);
            let ids = crate::win::process::elevated_apps(&rules);
            let changed = ids != st.elevated;
            st.elevated = ids;
            changed
        }
        _ => false,
    }
}

pub(super) fn kw_preview(rules: &Rules, config: &Config) -> Option<KwPreview> {
    let table = crate::win::process::process_table();
    window::top_windows().into_iter().find_map(|h| {
        if !win::visible(h) || win::cloaked(h) || !window::is_titled_main(h) {
            return None;
        }
        let pid = win::window_pid(h);
        if pid == std::process::id() || rules.is_shell_class(&win::class_name(h)) {
            return None;
        }
        let (_, exe) = table.get(&pid)?;
        if rules.meeting_app_of(exe).is_some() || rules.protected_app_of(exe).is_some() {
            return None;
        }
        let title = win::title(h);
        let hide =
            (config.hide_all_browsers && rules.is_browser(exe)) || rules::title_matches(&config.keywords, &title);
        Some(KwPreview { title, hide })
    })
}

fn make_edit_font(dpi: f32) -> HFONT {
    let h = -((13.0 * dpi / 96.0).round() as i32).max(11);
    unsafe {
        CreateFontW(
            h,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        )
    }
}

fn mica_margins(dpi: f32) -> MARGINS {
    let k = dpi / 96.0;
    MARGINS {
        cxLeftWidth: (SIDEBAR_W * k).round() as i32,
        cxRightWidth: 0,
        cyTopHeight: (TITLE_H * k).round() as i32,
        cyBottomHeight: 0,
    }
}

fn build(snap: Snapshot, config: Config, base_rules: Rules) -> Result<State> {
    layer::register(CLASS, Some(wndproc));
    let g = gfx::get()?;
    let (work, init_dpi) = layer::popup_monitor(false);
    let k = init_dpi / 96.0;
    let w_px = (WIN_W * k).round() as i32;
    let h_px = (WIN_H * k).round() as i32;
    let x = work.left + ((work.right - work.left) - w_px) / 2;
    let y = work.top + ((work.bottom - work.top) - h_px) / 2;

    let (hwnd, edit_hwnd, edit_font, edit_brush, icon, dpi, mica) = unsafe {
        let inst = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_APPWINDOW.0),
            CLASS,
            w!("屏风 设置"),
            WS_POPUP | WS_CLIPCHILDREN | WS_MINIMIZEBOX | WS_SYSMENU,
            x,
            y,
            w_px,
            h_px,
            None,
            None,
            Some(inst.into()),
            None,
        )?;
        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
        let mica = layer::apply_window_chrome(hwnd, Some(mica_margins(dpi)));
        let icon = tray::app_hicon(&super::app_icon::NORMAL);
        if let Some(ic) = icon {
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(ic.0 as isize)));
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(ic.0 as isize)));
        }

        // 关键词输入用的系统 EDIT 子控件（默认隐藏，点「＋ 添加」后摆到对应位置并显示）
        let edit_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR::null(),
            WINDOW_STYLE(WS_CHILD.0 | ES_AUTOHSCROLL as u32 | ES_LEFT as u32),
            0,
            0,
            100,
            20,
            Some(hwnd),
            None,
            Some(inst.into()),
            None,
        )?;
        let edit_font = make_edit_font(dpi);
        let edit_brush = CreateSolidBrush(COLORREF(0x00FF_FFFF));
        let _ = SendMessageW(edit_hwnd, WM_SETFONT, Some(WPARAM(edit_font.0 as usize)), Some(LPARAM(0)));
        let prev = SetWindowLongPtrW(edit_hwnd, GWLP_WNDPROC, edit_proc as *const () as usize as isize);
        ORIG_EDIT_PROC.with(|p| {
            *p.borrow_mut() = Some(std::mem::transmute::<
                isize,
                unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            >(prev))
        });
        (hwnd, edit_hwnd, edit_font, edit_brush, icon, dpi, mica)
    };

    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let rt =
        match g.create_hwnd_rt(hwnd, (rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32, dpi, mica)
        {
            Ok(rt) => rt,
            Err(e) => {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(edit_font.0));
                    let _ = DeleteObject(HGDIOBJ(edit_brush.0));
                    if let Some(ic) = icon {
                        let _ = DestroyIcon(ic);
                    }
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
    let app_icons = load_app_icons(&g, &base_rules, &config, (32.0 * dpi / 96.0).round() as u32);

    Ok(State {
        hwnd,
        edit_hwnd,
        edit_font,
        edit_brush,
        icon,
        dpi,
        mica,
        gfx: g,
        rt,
        tab: Tab::Home,
        snap,
        config,
        base_rules,
        app_icons,
        toggles: ToggleAnims::default(),
        scroll: ScrollView::default(),
        hits: Vec::new(),
        hover: None,
        pressed: None,
        tracking: false,
        kw_editing: false,
        kw_edit_rect: None,
        edit_shown: false,
        blacklist_err: None,
        add_open: false,
        kw_preview: None,
        elevated: Vec::new(),
        recording: false,
        hotkey_err: None,
        licenses_open: false,
        toast_senders: Vec::new(),
    })
}

/// 在单独线程里查通知中心（约 1 秒），查完投回设置窗。
fn spawn_toast_senders(hwnd: HWND) {
    let raw = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("toast-senders".into()).spawn(move || {
        let v = crate::guard::toast_check::recent_senders();
        let p = Box::into_raw(Box::new(v));
        unsafe {
            if PostMessageW(Some(HWND(raw as *mut _)), WM_TOAST_SENDERS, WPARAM(0), LPARAM(p as isize)).is_err() {
                // 设置窗已经关了：自己收回
                drop(Box::from_raw(p));
            }
        }
    });
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN => {
            if wp.0 == VK_RETURN.0 as usize {
                let parent = unsafe { windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd).unwrap_or_default() };
                unsafe {
                    let _ = PostMessageW(Some(parent), WM_KW_COMMIT, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            if wp.0 == VK_ESCAPE.0 as usize {
                let parent = unsafe { windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd).unwrap_or_default() };
                unsafe {
                    let _ = PostMessageW(Some(parent), WM_KW_CANCEL, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
        }
        WM_CHAR if wp.0 == '\r' as usize || wp.0 == 0x1B => {
            // 吞掉回车和 Esc，避免 EDIT 发出系统提示音
            return LRESULT(0);
        }
        WM_KILLFOCUS => {
            let parent = unsafe { windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd).unwrap_or_default() };
            unsafe {
                let _ = PostMessageW(Some(parent), WM_KW_CANCEL, WPARAM(0), LPARAM(0));
            }
        }
        _ => {}
    }
    let orig = ORIG_EDIT_PROC.with(|p| *p.borrow());
    unsafe { CallWindowProcW(orig, hwnd, msg, wp, lp) }
}

fn read_edit_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(edit, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn sync_edit_window(edit: HWND, rect: Option<R>, dpi: f32, focus: bool) {
    unsafe {
        if let Some(r) = rect {
            let k = dpi / 96.0;
            let _ = SetWindowPos(
                edit,
                None,
                (r.x * k).round() as i32,
                (r.y * k).round() as i32,
                (r.w * k).round().max(10.0) as i32,
                (r.h * k).round().max(14.0) as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(edit, SW_SHOW);
            if focus {
                let _ = SetFocus(Some(edit));
            }
        } else {
            let _ = ShowWindow(edit, SW_HIDE);
        }
    }
}

/// 画一帧。clip：只重画这一块（DIP），None 是整窗。上一帧的内容保留着（RETAIN_CONTENTS），
/// 命中区域照样按整页算。
fn render(st: &mut State, clip: Option<R>) -> (Option<R>, bool) {
    let now = win::now_ms();
    let mut v = View {
        tab: st.tab,
        snap: &st.snap,
        config: &st.config,
        base_rules: &st.base_rules,
        app_icons: &st.app_icons,
        toggles: &mut st.toggles,
        scroll: &mut st.scroll,
        hover: st.hover.clone(),
        kw_editing: st.kw_editing,
        add_open: st.add_open,
        blacklist_err: st.blacklist_err.as_deref(),
        kw_preview: st.kw_preview.as_ref(),
        elevated: &st.elevated,
        toast_senders: &st.toast_senders,
        recording: st.recording,
        hotkey_err: st.hotkey_err.as_deref(),
        licenses_open: st.licenses_open,
        mica: st.mica,
        now,
    };
    unsafe {
        st.rt.BeginDraw();
        gfx::begin(&st.rt, st.dpi);
        let out = match clip {
            Some(c) => {
                let mut out = None;
                gfx::with_rect_clip(&st.rt, c, || out = Some(settings_pages::paint_window(&st.rt, &st.gfx, &mut v)));
                out.unwrap_or_else(|| settings_pages::paint_window(&st.rt, &st.gfx, &mut v))
            }
            None => settings_pages::paint_window(&st.rt, &st.gfx, &mut v),
        };
        let ended = st.rt.EndDraw(None, None);
        if let Err(e) = ended {
            tracing::debug!("设置窗 EndDraw 失败：{e}");
        }
        st.hits = out.hits;
        st.kw_edit_rect = out.kw_edit_rect;
        (out.kw_edit_rect, out.animating)
    }
}

/// 悬停变化要重画的区域：新旧两个目标的所有命中区域，各向外扩 6 DIP（阴影、描边、抗锯齿边）。
pub(super) fn hover_rects(hits: &[(R, HitTarget)], targets: [Option<&HitTarget>; 2]) -> Vec<R> {
    hits.iter().filter(|(_, t)| targets.iter().flatten().any(|x| *x == t)).map(|(r, _)| r.inflate(6.0)).collect()
}

fn hit_test(hits: &[(R, HitTarget)], x: f32, y: f32) -> Option<HitTarget> {
    hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, t)| t.clone())
}

fn dip(px: i32, dpi: f32) -> f32 {
    px as f32 * 96.0 / dpi
}

enum Action {
    Close,
    Invalidate,
    /// 只让这几块失效（DIP，带当时的 DPI）
    InvalidateRects(Vec<R>, f32),
    ApplyDpi {
        rect: RECT,
        dpi: f32,
        mica: bool,
        edit: HWND,
        new_font: HFONT,
        old_font: HFONT,
    },
    ClearEdit(HWND),
    PickExe(HWND),
    OpenPicker(HWND, Purpose, Rules),
    ShowEdit(HWND, Option<R>, f32, bool),
    SuspendHotkeys,
    ResumeHotkeys,
    ApplyHotkey(String),
    /// 切到 / 离开标题关键词页：开关预览定时器
    Preview(bool),
    OpenUrl(&'static str),
    CommitConfig(Config),
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(hwnd, msg, wp, lp)));
    match r {
        Ok(Some(v)) => v,
        Ok(None) => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        Err(_) => {
            close();
            LRESULT(0)
        }
    }
}

fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if msg == WM_TOAST_SENDERS {
        // SAFETY: spawn_toast_senders 用 Box::into_raw 投来，每条消息只收一次
        let v = *unsafe { Box::from_raw(lp.0 as *mut Vec<String>) };
        STATE.with(|s| {
            if let Ok(mut b) = s.try_borrow_mut()
                && let Some(st) = b.as_mut()
            {
                st.toast_senders = v;
            }
        });
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return Some(LRESULT(0));
    }
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
    // 读 EDIT 文本会向子控件发同步消息 WM_GETTEXT，先在借用外读出来
    let committed_kw = if msg == WM_KW_COMMIT {
        STATE
            .with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().filter(|st| st.kw_editing).map(|st| st.edit_hwnd)))
            .map(read_edit_text)
    } else {
        None
    };
    let mut actions: Vec<Action> = Vec::new();
    let res = STATE.with(|s| {
        let mut b = s.try_borrow_mut().ok()?;
        let st = b.as_mut()?;
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                }
                // 只重画失效的那一块：整窗失效时不裁剪
                let r = ps.rcPaint;
                let mut full = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut full);
                }
                let clip = (r.left > full.left || r.top > full.top || r.right < full.right || r.bottom < full.bottom)
                    .then(|| {
                        let k = st.dpi / 96.0;
                        R::new(
                            r.left as f32 / k,
                            r.top as f32 / k,
                            (r.right - r.left) as f32 / k,
                            (r.bottom - r.top) as f32 / k,
                        )
                    });
                let (edit_rect, animating) = render(st, clip);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                    if animating {
                        SetTimer(Some(hwnd), TIMER_ANIM, 16, None);
                    } else {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    }
                }
                if edit_rect.is_some() || st.edit_shown {
                    st.edit_shown = edit_rect.is_some();
                    actions.push(Action::ShowEdit(st.edit_hwnd, edit_rect, st.dpi, false));
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_ANIM => {
                actions.push(Action::Invalidate);
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_PREVIEW => {
                if refresh_live(st) {
                    actions.push(Action::Invalidate);
                }
                Some(LRESULT(0))
            }
            WM_SIZE => {
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                    let _ = st.rt.Resize(&D2D_SIZE_U {
                        width: (rc.right - rc.left).max(1) as u32,
                        height: (rc.bottom - rc.top).max(1) as u32,
                    });
                }
                actions.push(Action::Invalidate);
                Some(LRESULT(0))
            }
            WM_DPICHANGED => {
                let new_dpi = ((wp.0 & 0xFFFF) as u32).max(96) as f32;
                st.dpi = new_dpi;
                let suggested = unsafe { *(lp.0 as *const RECT) };
                let new_font = make_edit_font(new_dpi);
                let old_font = std::mem::replace(&mut st.edit_font, new_font);
                // SetWindowPos / SendMessageW 会同步重入窗口过程，放掉借用后再执行
                actions.push(Action::ApplyDpi {
                    rect: suggested,
                    dpi: new_dpi,
                    mica: st.mica,
                    edit: st.edit_hwnd,
                    new_font,
                    old_font,
                });
                actions.push(Action::Invalidate);
                Some(LRESULT(0))
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, COLORREF(0x0033_291F)); // #1F2933
                    SetBkColor(hdc, COLORREF(0x00FF_FFFF));
                }
                Some(LRESULT(st.edit_brush.0 as isize))
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let (dx, dy) = (dip(pt.x, st.dpi), dip(pt.y, st.dpi));
                // 标题栏（关闭按钮以外）支持拖动窗口
                if (0.0..TITLE_H).contains(&dy) && (0.0..WIN_W - 46.0).contains(&dx) {
                    return Some(LRESULT(HTCAPTION as isize));
                }
                Some(LRESULT(HTCLIENT as isize))
            }
            WM_MOUSEMOVE => {
                if !st.tracking {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    st.tracking = true;
                }
                let h = hit_test(&st.hits, dip(x, st.dpi), dip(y, st.dpi));
                if h != st.hover {
                    // 悬停变了：只重画旧的和新的那两块
                    let rects = hover_rects(&st.hits, [st.hover.as_ref(), h.as_ref()]);
                    st.hover = h;
                    actions.push(Action::InvalidateRects(rects, st.dpi));
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                st.tracking = false;
                if st.hover.is_some() {
                    let rects = hover_rects(&st.hits, [st.hover.as_ref(), None]);
                    st.hover = None;
                    actions.push(Action::InvalidateRects(rects, st.dpi));
                }
                st.pressed = None;
                Some(LRESULT(0))
            }
            WM_SETCURSOR => {
                if st.hover.is_some() {
                    unsafe {
                        SetCursor(LoadCursorW(None, IDC_HAND).ok());
                    }
                    return Some(LRESULT(1));
                }
                None
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
                if st.scroll.wheel(delta) {
                    actions.push(Action::Invalidate);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                st.pressed = hit_test(&st.hits, dip(x, st.dpi), dip(y, st.dpi));
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let hit = hit_test(&st.hits, dip(x, st.dpi), dip(y, st.dpi));
                if let Some(h) = hit
                    && st.pressed.take().as_ref() == Some(&h)
                {
                    on_click(st, h, &mut actions);
                }
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) == WA_INACTIVE as usize && std::mem::take(&mut st.recording) {
                    actions.push(Action::ResumeHotkeys);
                    actions.push(Action::Invalidate);
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if st.recording {
                    on_record_key(st, wp.0 as u32, &mut actions);
                    return Some(LRESULT(0));
                }
                if wp.0 == VK_ESCAPE.0 as usize && st.kw_editing {
                    st.kw_editing = false;
                    st.edit_shown = false;
                    actions.push(Action::ShowEdit(st.edit_hwnd, None, st.dpi, false));
                    actions.push(Action::Invalidate);
                    return Some(LRESULT(0));
                }
                None
            }
            WM_KW_COMMIT => {
                if st.kw_editing {
                    let kw = committed_kw.unwrap_or_default().trim().to_string();
                    st.kw_editing = false;
                    st.edit_shown = false;
                    actions.push(Action::ClearEdit(st.edit_hwnd));
                    actions.push(Action::ShowEdit(st.edit_hwnd, None, st.dpi, false));
                    if !kw.is_empty() && !st.config.keywords.iter().any(|k| k.eq_ignore_ascii_case(&kw)) {
                        st.config.keywords.push(kw);
                        actions.push(Action::CommitConfig(st.config.clone()));
                    }
                    actions.push(Action::Invalidate);
                }
                Some(LRESULT(0))
            }
            WM_KW_CANCEL => {
                if st.kw_editing {
                    st.kw_editing = false;
                    st.edit_shown = false;
                    actions.push(Action::ClearEdit(st.edit_hwnd));
                    actions.push(Action::ShowEdit(st.edit_hwnd, None, st.dpi, false));
                    actions.push(Action::Invalidate);
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                actions.push(Action::Close);
                Some(LRESULT(0))
            }
            _ => None,
        }
    });

    // 放掉 RefCell 借用后再做可能重入的操作
    for act in actions {
        match act {
            Action::Close => close(),
            Action::Invalidate => unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            },
            Action::InvalidateRects(rects, dpi) => unsafe {
                let k = dpi / 96.0;
                for r in rects {
                    let px = RECT {
                        left: (r.x * k).floor() as i32,
                        top: (r.y * k).floor() as i32,
                        right: (r.right() * k).ceil() as i32,
                        bottom: (r.bottom() * k).ceil() as i32,
                    };
                    let _ = InvalidateRect(Some(hwnd), Some(&px), false);
                }
            },
            Action::ApplyDpi { rect, dpi, mica, edit, new_font, old_font } => unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if mica {
                    let _ = DwmExtendFrameIntoClientArea(hwnd, &mica_margins(dpi));
                }
                let _ = SendMessageW(edit, WM_SETFONT, Some(WPARAM(new_font.0 as usize)), Some(LPARAM(1)));
                let _ = DeleteObject(HGDIOBJ(old_font.0));
            },
            Action::ClearEdit(edit) => unsafe {
                let _ = SetWindowTextW(edit, w!(""));
            },
            Action::ShowEdit(edit, rect, dpi, focus) => sync_edit_window(edit, rect, dpi, focus),
            Action::PickExe(owner) => pick_and_add_app(owner),
            Action::OpenPicker(owner, purpose, rules) => picker::open(owner, purpose, &rules),
            Action::SuspendHotkeys => super::suspend_hotkeys(),
            Action::ResumeHotkeys => super::resume_hotkeys(),
            Action::ApplyHotkey(combo) => apply_recorded_hotkey(&combo),
            Action::Preview(on) => unsafe {
                if on {
                    SetTimer(Some(hwnd), TIMER_PREVIEW, 1000, None);
                } else {
                    let _ = KillTimer(Some(hwnd), TIMER_PREVIEW);
                }
            },
            Action::OpenUrl(url) => app_info::open_url(url),
            Action::CommitConfig(cfg) => super::commit_config(cfg),
        }
    }
    res
}

fn commit(st: &State, actions: &mut Vec<Action>) {
    actions.push(Action::CommitConfig(st.config.clone()));
    actions.push(Action::Invalidate);
}

fn on_click(st: &mut State, target: HitTarget, actions: &mut Vec<Action>) {
    // 切换操作时若之前在录制老板键，先退出录制并恢复
    if target != HitTarget::RecordHotkey && std::mem::take(&mut st.recording) {
        actions.push(Action::ResumeHotkeys);
    }
    if !matches!(target, HitTarget::AddApp | HitTarget::AddFromWindows | HitTarget::AddExe) && st.add_open {
        st.add_open = false;
        actions.push(Action::Invalidate);
    }
    match target {
        HitTarget::Close => actions.push(Action::Close),
        HitTarget::Tab(tab) => {
            if st.tab != tab {
                st.tab = tab;
                st.scroll.reset();
                st.kw_editing = false;
                st.blacklist_err = None;
                st.hotkey_err = None;
                if st.edit_shown {
                    st.edit_shown = false;
                    actions.push(Action::ShowEdit(st.edit_hwnd, None, st.dpi, false));
                }
                refresh_live(st);
                actions.push(Action::Preview(matches!(tab, Tab::Keywords | Tab::Blacklist)));
                actions.push(Action::Invalidate);
            }
        }
        HitTarget::FeatIcons => {
            st.config.features.hide_desktop_icons = !st.config.features.hide_desktop_icons;
            commit(st, actions);
        }
        HitTarget::FeatTray => {
            st.config.features.hide_tray_icons = !st.config.features.hide_tray_icons;
            commit(st, actions);
        }
        HitTarget::FeatNotif => {
            st.config.features.mute_notifications = !st.config.features.mute_notifications;
            commit(st, actions);
        }
        HitTarget::ToastOnly(only) => {
            if st.config.features.toast_only != only {
                st.config.features.toast_only = only;
                commit(st, actions);
            }
        }
        HitTarget::ToastApp(name) => {
            let apps = &mut st.config.features.toast_apps;
            match apps.iter().position(|a| a.eq_ignore_ascii_case(&name)) {
                Some(i) => {
                    apps.remove(i);
                }
                None => apps.push(name),
            }
            commit(st, actions);
        }
        HitTarget::FeatAudio => {
            st.config.features.mute_apps = !st.config.features.mute_apps;
            commit(st, actions);
        }
        HitTarget::FeatMedia => {
            st.config.features.pause_media = !st.config.features.pause_media;
            commit(st, actions);
        }
        HitTarget::Autostart => {
            st.config.autostart = !st.config.autostart;
            commit(st, actions);
        }
        HitTarget::SwitchTo => actions.push(Action::OpenPicker(st.hwnd, Purpose::SwitchTo, st.base_rules.clone())),
        HitTarget::ToggleBuiltin(id) => {
            let def = st.base_rules.protected_apps.iter().find(|a| a.id == id).is_none_or(|a| a.enabled);
            let cur = st.config.blacklist.get(&id).copied().unwrap_or(def);
            st.config.blacklist.insert(id, !cur);
            commit(st, actions);
        }
        HitTarget::FamilyBuiltin(id) => {
            if let Some(cur) =
                st.base_rules.protected_apps.iter().find(|a| a.id == id).and_then(|a| st.config.builtin_family(a))
            {
                st.config.family.insert(id, !cur);
                commit(st, actions);
            }
        }
        HitTarget::ToggleCustom(idx) => {
            if let Some(a) = st.config.custom_apps.get_mut(idx) {
                a.enabled = !a.enabled;
                commit(st, actions);
            }
        }
        HitTarget::FamilyCustom(idx) => {
            if let Some(a) = st.config.custom_apps.get_mut(idx) {
                a.family = !a.family;
                commit(st, actions);
            }
        }
        HitTarget::RemoveCustom(idx) => {
            if idx < st.config.custom_apps.len() {
                st.config.custom_apps.remove(idx);
                st.blacklist_err = None;
                commit(st, actions);
            }
        }
        HitTarget::AddApp => {
            st.blacklist_err = None;
            st.add_open = true;
            actions.push(Action::Invalidate);
        }
        HitTarget::AddFromWindows => {
            st.add_open = false;
            actions.push(Action::Invalidate);
            actions.push(Action::OpenPicker(st.hwnd, Purpose::AddApp, st.base_rules.clone()));
        }
        HitTarget::AddExe => {
            st.add_open = false;
            actions.push(Action::Invalidate);
            actions.push(Action::PickExe(st.hwnd));
        }
        HitTarget::HideAllBrowsers => {
            st.config.hide_all_browsers = !st.config.hide_all_browsers;
            st.kw_preview = kw_preview(&st.base_rules, &st.config);
            commit(st, actions);
        }
        HitTarget::RemoveKeyword(idx) => {
            if idx < st.config.keywords.len() {
                st.config.keywords.remove(idx);
                st.kw_preview = kw_preview(&st.base_rules, &st.config);
                commit(st, actions);
            }
        }
        HitTarget::StartKeywordInput => {
            st.kw_editing = true;
            // 先画一次算出输入框坐标，再在借用外清空文本并把 EDIT 摆过去给焦点
            let (rect, _) = render(st, None);
            st.edit_shown = rect.is_some();
            actions.push(Action::ClearEdit(st.edit_hwnd));
            actions.push(Action::ShowEdit(st.edit_hwnd, rect, st.dpi, true));
        }
        HitTarget::RecordHotkey => {
            st.hotkey_err = None;
            st.recording = !st.recording;
            actions.push(if st.recording { Action::SuspendHotkeys } else { Action::ResumeHotkeys });
            actions.push(Action::Invalidate);
        }
        HitTarget::ShareAuto => {
            st.config.triggers.share_auto = !st.config.triggers.share_auto;
            commit(st, actions);
        }
        HitTarget::MiddleDouble => {
            st.config.triggers.middle_double = !st.config.triggers.middle_double;
            commit(st, actions);
        }
        HitTarget::Away => {
            st.config.triggers.away = !st.config.triggers.away;
            commit(st, actions);
        }
        HitTarget::AwayMinutes(m) => {
            if st.config.triggers.away_minutes != m {
                st.config.triggers.away_minutes = m;
                commit(st, actions);
            }
        }
        HitTarget::ToggleMeeting(id) => {
            let cur = st.config.meeting_enabled(&id);
            st.config.meeting_apps.insert(id, !cur);
            commit(st, actions);
        }
        HitTarget::CheckUpdate => actions.push(Action::OpenUrl(RELEASE_URL)),
        HitTarget::Feedback => actions.push(Action::OpenUrl(ISSUES_URL)),
        HitTarget::ToggleLicenses => {
            st.licenses_open = !st.licenses_open;
            actions.push(Action::Invalidate);
        }
    }
}

fn key_down(vk: u16) -> bool {
    unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn is_valid_hotkey_vk(vk: u32) -> bool {
    matches!(vk, 0x30..=0x39 | 0x41..=0x5A | 0x70..=0x87)
}

fn on_record_key(st: &mut State, vk: u32, actions: &mut Vec<Action>) {
    if vk == VK_ESCAPE.0 as u32 {
        st.recording = false;
        actions.push(Action::ResumeHotkeys);
        actions.push(Action::Invalidate);
        return;
    }
    if is_modifier_vk(vk) {
        return;
    }
    let ctrl = key_down(VK_CONTROL.0);
    let alt = key_down(VK_MENU.0);
    let shift = key_down(VK_SHIFT.0);
    let win_k = key_down(VK_LWIN.0) || key_down(VK_RWIN.0);
    if !(ctrl || alt || shift || win_k) || !is_valid_hotkey_vk(vk) {
        st.hotkey_err = Some("请至少按一个修饰键（Ctrl/Alt/Shift/Win）加字母、数字或 F1–F24".into());
        actions.push(Action::Invalidate);
        return;
    }
    let combo = Hotkey { ctrl, alt, shift, win: win_k, vk }.format();
    st.recording = false;
    actions.push(Action::ApplyHotkey(combo));
}

fn apply_recorded_hotkey(combo: &str) {
    let ok = super::try_apply_hotkey(combo);
    let hwnd = STATE.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return None };
        let st = b.as_mut()?;
        if ok {
            st.config.hotkeys.toggle_clear = combo.to_string();
            st.hotkey_err = None;
        } else {
            st.hotkey_err = Some("被别的程序占用了，还用原来的".into());
        }
        Some((st.hwnd, ok.then(|| st.config.clone())))
    });
    if let Some((h, new_cfg)) = hwnd {
        if let Some(cfg) = new_cfg {
            super::commit_config(cfg);
        }
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn pick_and_add_app(owner: HWND) {
    let Some(path) = app_info::pick_exe(owner) else { return };
    let Some(exe) = path.file_name().and_then(|n| n.to_str()).map(|s| s.to_string()) else { return };
    let name = app_info::exe_display_name(&path);
    add_app(exe, path.to_string_lossy().to_string(), name);
}

/// 把程序加进隐藏名单（默认勾上「整套」）。会议软件、已经在名单里的拒绝，在页面上写明原因。
fn add_app(exe: String, full_path: String, display_name: String) {
    let result = STATE.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return None };
        let st = b.as_mut()?;
        if st.base_rules.meeting_app_of(&exe).is_some() {
            st.blacklist_err = Some(format!("「{display_name}」是会议软件，不能加入隐藏名单"));
            return Some((st.hwnd, None));
        }
        let exists_builtin =
            st.base_rules.protected_apps.iter().any(|a| a.exe.iter().any(|e| e.eq_ignore_ascii_case(&exe)));
        let exists_custom = st.config.custom_apps.iter().any(|c| c.exe.eq_ignore_ascii_case(&exe));
        if exists_builtin || exists_custom {
            st.blacklist_err = Some(format!("「{exe}」已经在隐藏名单里了"));
            return Some((st.hwnd, None));
        }
        let exe_low = exe.to_ascii_lowercase();
        if !full_path.is_empty() {
            CUSTOM_PATHS.with(|m| m.borrow_mut().insert(exe_low.clone(), full_path.clone()));
            let icon = st.gfx.exe_icon(&full_path, (32.0 * st.dpi / 96.0).round() as u32);
            st.app_icons.insert(format!("custom:{exe_low}"), icon);
        }
        st.config.custom_apps.push(CustomApp { name: display_name, exe, enabled: true, path: full_path, family: true });
        st.blacklist_err = None;
        Some((st.hwnd, Some(st.config.clone())))
    });

    if let Some((h, new_cfg)) = result {
        if let Some(cfg) = new_cfg {
            super::commit_config(cfg);
        }
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

/// 窗口选择框选好了。item 为 None：「清场后切到」选了「不切」。
pub(super) fn on_picked(purpose: Purpose, item: Option<picker::Item>) {
    match purpose {
        Purpose::AddApp => {
            if let Some(it) = item {
                let name = if it.path.is_empty() {
                    it.exe.trim_end_matches(".exe").trim_end_matches(".EXE").to_string()
                } else {
                    app_info::exe_display_name(std::path::Path::new(&it.path))
                };
                add_app(it.exe, it.path, name);
            }
        }
        Purpose::SwitchTo => {
            let out = STATE.with(|s| {
                let Ok(mut b) = s.try_borrow_mut() else { return None };
                let st = b.as_mut()?;
                st.config.switch_to = item.map(|it| {
                    let name = if it.path.is_empty() {
                        it.exe.clone()
                    } else {
                        app_info::exe_display_name(std::path::Path::new(&it.path))
                    };
                    let key = format!("switch:{}", it.exe.to_ascii_lowercase());
                    let icon = (!it.path.is_empty())
                        .then(|| st.gfx.exe_icon(&it.path, (32.0 * st.dpi / 96.0).round() as u32))
                        .flatten();
                    st.app_icons.insert(key, icon);
                    SwitchTo { name, exe: it.exe, path: it.path }
                });
                Some((st.hwnd, st.config.clone()))
            });
            if let Some((h, cfg)) = out {
                super::commit_config(cfg);
                unsafe {
                    let _ = InvalidateRect(Some(h), None, false);
                }
            }
        }
    }
}
