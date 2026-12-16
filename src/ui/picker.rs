//! 窗口选择框：「从打开的窗口里选」（加进隐藏名单）和「清场后切到」共用。
//!
//! 列出现在打开着的主窗口（程序图标 + 窗口标题 + exe），不含屏风自己、桌面和会议软件；
//! 点一行就选中它所属的程序，关掉选择框，把结果交回设置窗。窗口标题只在这里显示，不存、不写日志
//! （系统设计「守护 · 从打开的窗口里选」）。
//!
//! 普通可激活窗口 + ID2D1HwndRenderTarget，打开时禁用设置窗（模态），关闭时恢复。
//! 创建后立刻设防采集；共享开始那一刻由 ui 关掉。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::{ID2D1HwndRenderTarget, ID2D1RenderTarget};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, ScreenToClient};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetShellWindow, GetWindowRect, HTCAPTION, HTCLIENT,
    IDC_HAND, LoadCursorW, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetWindowPos,
    ShowWindow, WINDOW_EX_STYLE, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SIZE, WS_CLIPCHILDREN, WS_POPUP, WS_SYSMENU,
};
use windows::core::{PCWSTR, Result, w};

use super::gfx::{self, Gfx, R, theme};
use super::icons;
use super::layer;
use super::settings_pages::draw_app_icon;
use super::widgets::ScrollView;
use crate::guard::window;
use crate::store::rules::Rules;
use crate::win::{self, process};

const CLASS: PCWSTR = w!("PingfengPicker");
const WM_MOUSELEAVE: u32 = 0x02A3;

pub(super) const WIN_W: f32 = 440.0;
pub(super) const WIN_H: f32 = 500.0;
const TITLE_H: f32 = 52.0;
const ROW_H: f32 = 52.0;

/// 选来做什么
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// 加进隐藏名单
    AddApp,
    /// 清场后切到（列表最上面多一行「不切」）
    SwitchTo,
}

/// 一个打开着的窗口
#[derive(Debug, Clone)]
pub struct Item {
    /// 窗口标题（只显示，不存）
    pub title: String,
    pub exe: String,
    /// exe 完整路径，取不到时为空
    pub path: String,
}

struct State {
    hwnd: HWND,
    owner: HWND,
    dpi: f32,
    gfx: Rc<Gfx>,
    rt: ID2D1HwndRenderTarget,
    purpose: Purpose,
    items: Vec<Item>,
    icons: HashMap<String, Option<IWICBitmapSource>>,
    scroll: ScrollView,
    hits: Vec<(R, Hit)>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    tracking: bool,
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            if !self.owner.0.is_null() {
                let _ = EnableWindow(self.owner, true);
            }
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
        if !self.owner.0.is_null() {
            unsafe {
                let _ = SetForegroundWindow(self.owner);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Close,
    /// 「不切」
    None,
    Row(usize),
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub fn close() {
    let old = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.take()));
    if old.is_some() {
        drop(old);
        gfx::trim();
    }
}

/// 现在打开着的主窗口，按 z 序从上到下：不含屏风自己、桌面、会议软件。
pub fn open_windows(rules: &Rules) -> Vec<Item> {
    let me = unsafe { GetCurrentProcessId() };
    let shell = unsafe { GetShellWindow() };
    let table = process::process_table();
    let mut out = Vec::new();
    for h in window::top_windows() {
        if h == shell || !window::is_app_window(h) {
            continue;
        }
        let pid = win::window_pid(h);
        let Some((_, exe)) = table.get(&pid) else { continue };
        if pid == me || rules.meeting_app_of(exe).is_some() {
            continue;
        }
        out.push(Item { title: win::title(h), exe: exe.clone(), path: process::image_path(pid).unwrap_or_default() });
    }
    out
}

/// 程序图标，按 exe 小写去重（同一程序的几个窗口共用一个）
pub(super) fn load_icons(g: &Gfx, items: &[Item], px: u32) -> HashMap<String, Option<IWICBitmapSource>> {
    let mut out = HashMap::new();
    for it in items {
        out.entry(it.exe.to_ascii_lowercase())
            .or_insert_with(|| (!it.path.is_empty()).then(|| g.exe_icon(&it.path, px)).flatten());
    }
    out
}

/// 打开选择框，盖在 owner（设置窗）中间。
pub fn open(owner: HWND, purpose: Purpose, rules: &Rules) {
    close();
    match build(owner, purpose, rules) {
        Ok(st) => {
            let hwnd = st.hwnd;
            STATE.with(|s| *s.borrow_mut() = Some(st));
            unsafe {
                let _ = EnableWindow(owner, false);
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        Err(e) => {
            tracing::warn!("窗口选择框打不开：{e}");
            gfx::reset();
        }
    }
}

fn build(owner: HWND, purpose: Purpose, rules: &Rules) -> Result<State> {
    layer::register(CLASS, Some(wndproc));
    let g = gfx::get()?;
    let dpi0 = unsafe { GetDpiForWindow(owner) }.max(96) as f32;
    let k = dpi0 / 96.0;
    let (w_px, h_px) = ((WIN_W * k).round() as i32, (WIN_H * k).round() as i32);
    let mut orc = RECT::default();
    unsafe {
        let _ = GetWindowRect(owner, &mut orc);
    }
    let x = orc.left + ((orc.right - orc.left) - w_px) / 2;
    let y = orc.top + ((orc.bottom - orc.top) - h_px) / 2;
    let hwnd = unsafe {
        let inst = GetModuleHandleW(None)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("选择窗口"),
            WS_POPUP | WS_CLIPCHILDREN | WS_SYSMENU,
            x,
            y,
            w_px,
            h_px,
            Some(owner),
            None,
            Some(inst.into()),
            None,
        )?
    };
    layer::apply_window_chrome(hwnd, None);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let rt = match g.create_hwnd_rt(
        hwnd,
        (rc.right - rc.left).max(1) as u32,
        (rc.bottom - rc.top).max(1) as u32,
        dpi,
        false,
    ) {
        Ok(rt) => rt,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(e);
        }
    };
    let items = open_windows(rules);
    let icons = load_icons(&g, &items, (28.0 * dpi / 96.0).round() as u32);
    Ok(State {
        hwnd,
        owner,
        dpi,
        gfx: g,
        rt,
        purpose,
        items,
        icons,
        scroll: ScrollView::default(),
        hits: Vec::new(),
        hover: None,
        pressed: None,
        tracking: false,
    })
}

/// 画选择框（窗口和离屏预览共用），返回点击区域。
pub(super) fn paint(
    rt: &ID2D1RenderTarget,
    g: &Gfx,
    purpose: Purpose,
    items: &[Item],
    icons_map: &HashMap<String, Option<IWICBitmapSource>>,
    scroll: &mut ScrollView,
    hover: Option<Hit>,
) -> Vec<(R, Hit)> {
    let mut hits = Vec::new();
    unsafe {
        rt.Clear(Some(&gfx::rgb(theme::SETTINGS_BG)));
    }
    let title = match purpose {
        Purpose::AddApp => "从打开的窗口里选",
        Purpose::SwitchTo => "清场后切到",
    };
    if let Ok(t) = g.text(title, 16.0, theme::W_SEMIBOLD, 0.0) {
        gfx::draw_text(rt, &t, 20.0, (TITLE_H - t.h) / 2.0, theme::TEXT1);
    }
    let close_r = R::new(WIN_W - 46.0, 0.0, 46.0, 40.0);
    if hover == Some(Hit::Close) {
        gfx::fill_rrect(rt, close_r, 0.0, gfx::rgba(theme::TEXT1, 0.06));
    }
    g.stroke_icon(rt, &icons::CLOSE, (close_r.x + 17.0, close_r.y + 14.0), 12.0, theme::TEXT1, 1.8);
    hits.push((close_r, Hit::Close));

    let view = R::new(0.0, TITLE_H, WIN_W, WIN_H - TITLE_H);
    scroll.view = view;
    let (x, w) = (14.0, WIN_W - 28.0);
    let mut rows: Vec<(R, Hit)> = Vec::new();
    let off = scroll.offset;
    let mut y = TITLE_H;
    gfx::with_rect_clip(rt, view, || {
        if purpose == Purpose::SwitchTo {
            let r = R::new(x, y - off, w, ROW_H);
            draw_row_bg(rt, r, hover == Some(Hit::None));
            gfx::fill_rrect(rt, R::new(r.x + 12.0, r.y + 12.0, 28.0, 28.0), 8.0, gfx::rgb(theme::NEUTRAL_TINT));
            g.stroke_icon(rt, &icons::CLOSE, (r.x + 20.0, r.y + 20.0), 12.0, theme::TEXT2, 2.0);
            if let Ok(t) = g.text("不切", 14.0, theme::W_REGULAR, 0.0) {
                gfx::draw_text(rt, &t, r.x + 52.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
            }
            rows.push((r, Hit::None));
            y += ROW_H + 6.0;
        }
        if items.is_empty()
            && let Ok(t) = g.text("现在没有打开的窗口", 13.0, theme::W_REGULAR, 0.0)
        {
            gfx::draw_text(rt, &t, x + 12.0, y + 12.0 - off, theme::TEXT3);
            y += 40.0;
        }
        for (i, it) in items.iter().enumerate() {
            let r = R::new(x, y - off, w, ROW_H);
            draw_row_bg(rt, r, hover == Some(Hit::Row(i)));
            let icon_r = R::new(r.x + 12.0, r.y + (r.h - 28.0) / 2.0, 28.0, 28.0);
            draw_app_icon(rt, g, icon_r, icons_map.get(&it.exe.to_ascii_lowercase()), &icons::APP_WIN);
            let max_w = r.w - 52.0 - 14.0;
            if let (Ok(t), Ok(e)) = (
                g.text_clipped(&it.title, 13.0, theme::W_REGULAR, max_w),
                g.text_clipped(&it.exe, 11.0, theme::W_REGULAR, max_w),
            ) {
                let th = t.h + 2.0 + e.h;
                let ty = r.y + (r.h - th) / 2.0;
                gfx::draw_text(rt, &t, r.x + 52.0, ty, theme::TEXT1);
                gfx::draw_text(rt, &e, r.x + 52.0, ty + t.h + 2.0, theme::TEXT3);
            }
            rows.push((r, Hit::Row(i)));
            y += ROW_H + 6.0;
        }
    });
    scroll.content_h = y - TITLE_H + 8.0;
    scroll.clamp();
    scroll.draw_scrollbar(rt);
    for (r, h) in rows {
        if r.bottom() > view.y && r.y < view.bottom() {
            hits.push((r, h));
        }
    }
    hits
}

fn draw_row_bg(rt: &ID2D1RenderTarget, r: R, hover: bool) {
    gfx::fill_rrect(rt, r, 10.0, gfx::rgb(if hover { theme::BRAND_TINT2 } else { theme::CARD }));
    gfx::stroke_rrect(rt, r.inflate(-0.5), 9.5, 1.0, gfx::rgb(if hover { theme::BRAND } else { theme::LINE }));
}

fn render(st: &mut State) {
    unsafe {
        st.rt.BeginDraw();
        gfx::begin(&st.rt, st.dpi);
        st.hits = paint(&st.rt, &st.gfx, st.purpose, &st.items, &st.icons, &mut st.scroll, st.hover);
        if let Err(e) = st.rt.EndDraw(None, None) {
            tracing::debug!("窗口选择框 EndDraw 失败：{e}");
        }
    }
}

fn hit_test(hits: &[(R, Hit)], x: f32, y: f32) -> Option<Hit> {
    hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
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

enum Action {
    None,
    Close,
    Invalidate,
    Picked(Purpose, Option<Item>),
    Move(RECT),
}

fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
    let mut action = Action::None;
    let res = STATE.with(|s| {
        let mut b = s.try_borrow_mut().ok()?;
        let st = b.as_mut()?;
        let dip = |px: i32| px as f32 * 96.0 / st.dpi;
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                }
                render(st);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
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
                action = Action::Invalidate;
                Some(LRESULT(0))
            }
            WM_DPICHANGED => {
                st.dpi = ((wp.0 & 0xFFFF) as u32).max(96) as f32;
                action = Action::Move(unsafe { *(lp.0 as *const RECT) });
                Some(LRESULT(0))
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let (dx, dy) = (dip(pt.x), dip(pt.y));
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
                let h = hit_test(&st.hits, dip(x), dip(y));
                if h != st.hover {
                    st.hover = h;
                    action = Action::Invalidate;
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                st.tracking = false;
                st.pressed = None;
                if st.hover.take().is_some() {
                    action = Action::Invalidate;
                }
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
                if st.scroll.wheel(((wp.0 >> 16) & 0xFFFF) as i16) {
                    action = Action::Invalidate;
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                st.pressed = hit_test(&st.hits, dip(x), dip(y));
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let hit = hit_test(&st.hits, dip(x), dip(y));
                if hit.is_some() && st.pressed.take() == hit {
                    action = match hit {
                        Some(Hit::Close) => Action::Close,
                        Some(Hit::None) => Action::Picked(st.purpose, None),
                        Some(Hit::Row(i)) => Action::Picked(st.purpose, st.items.get(i).cloned()),
                        None => Action::None,
                    };
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                if wp.0 == VK_ESCAPE.0 as usize {
                    action = Action::Close;
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                action = Action::Close;
                Some(LRESULT(0))
            }
            _ => None,
        }
    });
    match action {
        Action::None => {}
        Action::Close => close(),
        Action::Invalidate => unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        },
        Action::Picked(purpose, item) => {
            close();
            super::settings::on_picked(purpose, item);
        }
        Action::Move(r) => unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        },
    }
    res
}
