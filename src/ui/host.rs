//! 界面窗口共用的窗口过程小工具（2026-12-17，v0.1.1，打磨方案 3-1）。
//!
//! 设置窗、引导、窗口选择、托盘弹窗、右键菜单原来各写一遍：窗口过程外包 catch_unwind、取鼠标坐标、
//! TrackMouseEvent 跟踪鼠标离开、悬停时换手形光标、像素换 DIP、命中测试、WM_SIZE 时调整绘图目标、
//! 标题栏拖动；设置窗和引导的建窗过程（居中、云母、窗口图标、绘图目标）也几乎逐行相同。都收在这里。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, HICON, HTCAPTION, HTCLIENT, ICON_BIG,
    ICON_SMALL, IDC_HAND, LoadCursorW, SendMessageW, SetCursor, WINDOW_EX_STYLE, WM_SETICON, WS_CLIPCHILDREN,
    WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows::core::{PCWSTR, Result};

use super::gfx::{Gfx, R};
use super::{layer, tray};

/// TrackMouseEvent 之后鼠标离开窗口时收到的消息
pub const WM_MOUSELEAVE: u32 = 0x02A3;

/// 窗口过程外壳：handle 不处理的交给 DefWindowProc；handle 里 panic 不外溢到系统，调 on_panic 关窗。
pub fn guarded(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    handle: fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT>,
    on_panic: fn(),
) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(hwnd, msg, wp, lp))) {
        Ok(Some(v)) => v,
        Ok(None) => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        Err(_) => {
            on_panic();
            LRESULT(0)
        }
    }
}

/// 鼠标消息里的坐标（有符号，多屏时可能是负数）。
pub fn mouse_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// 还没跟踪就开始跟踪鼠标离开（之后会收到 WM_MOUSELEAVE）。
pub fn track_leave(hwnd: HWND, tracking: &mut bool) {
    if *tracking {
        return;
    }
    let mut t = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
    *tracking = true;
}

/// 换成手形光标，返回 WM_SETCURSOR 该返回的值。
pub fn hand_cursor() -> LRESULT {
    unsafe {
        SetCursor(LoadCursorW(None, IDC_HAND).ok());
    }
    LRESULT(1)
}

/// 物理像素换 DIP。
pub fn dip(px: i32, dpi: f32) -> f32 {
    px as f32 * 96.0 / dpi
}

/// 命中测试：(x, y) 落在哪个区域（DIP）。
pub fn hit<T: Clone>(hits: &[(R, T)], x: f32, y: f32) -> Option<T> {
    hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, t)| t.clone())
}

/// 窗口大小变了：绘图目标跟着变。
pub fn resize_rt(hwnd: HWND, rt: &ID2D1HwndRenderTarget) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        let _ = rt.Resize(&D2D_SIZE_U {
            width: (rc.right - rc.left).max(1) as u32,
            height: (rc.bottom - rc.top).max(1) as u32,
        });
    }
}

/// 无边框窗口的 WM_NCHITTEST：顶部 title_h 高、右边留出 close_w 宽（关闭按钮）以外的地方可以拖动窗口。
pub fn caption_hit(hwnd: HWND, lp: LPARAM, dpi: f32, win_w: f32, title_h: f32, close_w: f32) -> LRESULT {
    let (x, y) = mouse_xy(lp);
    let mut pt = POINT { x, y };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    let (dx, dy) = (dip(pt.x, dpi), dip(pt.y, dpi));
    if (0.0..title_h).contains(&dy) && (0.0..win_w - close_w).contains(&dx) {
        LRESULT(HTCAPTION as isize)
    } else {
        LRESULT(HTCLIENT as isize)
    }
}

/// 设置窗、引导这类有任务栏按钮的无边框窗口。
pub struct Framed {
    pub hwnd: HWND,
    pub icon: Option<HICON>,
    pub dpi: f32,
    pub mica: bool,
    pub rt: ID2D1HwndRenderTarget,
}

/// 在主屏工作区居中建窗：无边框、可最小化，开云母（margins 按 DPI 给），挂屏风图标，建软件渲染的绘图目标。
/// 建绘图目标失败时把窗口和图标都清理掉。
pub fn create_framed(
    g: &Gfx,
    class: PCWSTR,
    title: PCWSTR,
    (w_dip, h_dip): (f32, f32),
    margins: impl Fn(f32) -> MARGINS,
) -> Result<Framed> {
    let (work, init_dpi) = layer::popup_monitor(false);
    let k = init_dpi / 96.0;
    let w_px = (w_dip * k).round() as i32;
    let h_px = (h_dip * k).round() as i32;
    let x = work.left + ((work.right - work.left) - w_px) / 2;
    let y = work.top + ((work.bottom - work.top) - h_px) / 2;
    let (hwnd, icon, dpi, mica) = unsafe {
        let inst = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_APPWINDOW.0),
            class,
            title,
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
        let mica = layer::apply_window_chrome(hwnd, Some(margins(dpi)));
        let icon = tray::app_hicon(&super::app_icon::NORMAL);
        if let Some(ic) = icon {
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(ic.0 as isize)));
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(ic.0 as isize)));
        }
        (hwnd, icon, dpi, mica)
    };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    match g.create_hwnd_rt(hwnd, (rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32, dpi, mica) {
        Ok(rt) => Ok(Framed { hwnd, icon, dpi, mica, rt }),
        Err(e) => {
            unsafe {
                if let Some(ic) = icon {
                    let _ = DestroyIcon(ic);
                }
                let _ = DestroyWindow(hwnd);
            }
            Err(e)
        }
    }
}
