//! 浮层窗口与普通窗口外观工具：
//! - `Layer`：顶层弹出窗口 + DirectComposition 表面，内容用 Direct2D 画，带透明和阴影（S2、右键菜单、S4、S5）。
//! - 创建后立刻 SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)，再显示：会议软件抓不到（静默原则）。
//! - `create` 默认不抢焦点（WS_EX_NOACTIVATE，给 S4/S5）；`create_active` 允许激活（给 S2/右键菜单收 Esc 和失活关闭）。
//! - `apply_window_chrome`：给普通窗口（S3/S6）设防采集、Win11 系统圆角和云母背景（Win10 自动退回纯色底）。

use std::rc::Rc;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionEffectGroup, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, IDC_ARROW, LWA_ALPHA, LoadCursorW, RegisterClassW, SW_SHOW,
    SW_SHOWNOACTIVATE, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowDisplayAffinity, ShowWindow,
    WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE, WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, Result};
use windows_numerics::Matrix3x2;

use super::gfx::{self, Gfx};

/// 屏幕提示、战报该出在哪块屏：工作区（物理像素）和 DPI。按设置取鼠标所在屏或主显示器。
pub fn popup_monitor(primary: bool) -> (RECT, f32) {
    unsafe {
        let mon = if primary {
            // 主显示器的左上角总是 (0, 0)
            MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
        } else {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
        };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (mi.rcWork, dx as f32)
    }
}

/// 算托盘浮层（S2 / 右键小菜单）的窗口左上角物理坐标和 DPI：
/// 按鼠标所在屏幕的任务栏位置贴在任务栏内侧，边缘收进工作区，减去阴影边距。
pub fn tray_anchor(card_w: f32, card_h: f32, side: f32, top: f32) -> (i32, i32, f32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let dpi = dx as f32;
        let k = dpi / 96.0;
        let cw = (card_w * k).round() as i32;
        let ch = (card_h * k).round() as i32;
        let gap = (10.0 * k).round() as i32;
        let work = mi.rcWork;
        let full = mi.rcMonitor;

        let (card_x, card_y) = if work.bottom < full.bottom {
            // 任务栏在底部
            let cx = (pt.x - cw / 2).clamp(work.left + gap, (work.right - gap - cw).max(work.left + gap));
            let cy = (work.bottom - gap - ch).max(work.top + gap);
            (cx, cy)
        } else if work.top > full.top {
            // 任务栏在顶部
            let cx = (pt.x - cw / 2).clamp(work.left + gap, (work.right - gap - cw).max(work.left + gap));
            let cy = work.top + gap;
            (cx, cy)
        } else if work.left > full.left {
            // 任务栏在左侧
            let cx = work.left + gap;
            let cy = (pt.y - ch / 2).clamp(work.top + gap, (work.bottom - gap - ch).max(work.top + gap));
            (cx, cy)
        } else if work.right < full.right {
            // 任务栏在右侧
            let cx = (work.right - gap - cw).max(work.left + gap);
            let cy = (pt.y - ch / 2).clamp(work.top + gap, (work.bottom - gap - ch).max(work.top + gap));
            (cx, cy)
        } else {
            // 自动隐藏任务栏或无任务栏：靠近鼠标上方
            let cx = (pt.x - cw / 2).clamp(work.left + gap, (work.right - gap - cw).max(work.left + gap));
            let cy = (pt.y - gap - ch).clamp(work.top + gap, (work.bottom - gap - ch).max(work.top + gap));
            (cx, cy)
        };
        (card_x - (side * k).round() as i32, card_y - (top * k).round() as i32, dpi)
    }
}

/// 窗口防采集（所有自有窗口创建后立刻调用）。
pub fn exclude_from_capture(hwnd: HWND) {
    #[cfg(test)]
    let skip = std::env::var_os("PINGFENG_NO_WDA").is_some();
    #[cfg(not(test))]
    let skip = false;
    if skip {
        return;
    }
    unsafe {
        if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            tracing::warn!("设置防采集失败（系统太旧？）：{e}");
        }
    }
}

/// 给普通可激活窗口（S3 设置窗、S6 首次引导）配置防采集、Win11 圆角和云母背景。
/// `mica_margins`：`None` 表示不用云母；`Some(m)` 尝试 Win11 DWMSBT_MAINWINDOW + DwmExtendFrameIntoClientArea。
/// 返回实际是否启用了云母背景（Win10 或失败时返回 false，调用方退回纯色底）。
pub fn apply_window_chrome(hwnd: HWND, mica_margins: Option<MARGINS>) -> bool {
    exclude_from_capture(hwnd);
    unsafe {
        // 明确浅色模式，避免系统深色主题把云母染成深灰
        let dark: u32 = 0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        // Win11 系统圆角（Win10 上返回错误，忽略即可）
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        if let Some(margins) = mica_margins {
            let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_MAINWINDOW;
            let ok = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const _,
                std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            )
            .is_ok();
            if ok && DwmExtendFrameIntoClientArea(hwnd, &margins).is_ok() {
                return true;
            }
        }
    }
    false
}

/// 注册窗口类（重复注册返回失败，忽略）。
pub fn register(class: PCWSTR, proc: WNDPROC) {
    unsafe {
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: inst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

pub struct Layer {
    pub hwnd: HWND,
    pub dpi: f32,
    w_px: u32,
    h_px: u32,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual2,
    effect: IDCompositionEffectGroup,
    surface: IDCompositionSurface,
    pub gfx: Rc<Gfx>,
}

impl Layer {
    /// 建不抢焦点的浮层窗口（S4 屏幕提示、S5 战报）。
    pub fn create(class: PCWSTR, x: i32, y: i32, w: f32, h: f32, dpi: f32, click_through: bool) -> Result<Layer> {
        Self::create_inner(class, (x, y), (w, h), dpi, click_through, false)
    }

    /// 建可激活的浮层窗口（S2 托盘弹窗、右键小菜单：能收 Esc、点外面失活自动关闭）。
    pub fn create_active(class: PCWSTR, x: i32, y: i32, w: f32, h: f32, dpi: f32) -> Result<Layer> {
        Self::create_inner(class, (x, y), (w, h), dpi, false, true)
    }

    fn create_inner(
        class: PCWSTR,
        (x, y): (i32, i32),
        (w, h): (f32, f32),
        dpi: f32,
        click_through: bool,
        activatable: bool,
    ) -> Result<Layer> {
        let gfx = gfx::get()?;
        let Some(dcomp) = gfx.dcomp.clone() else { return Err(windows::core::Error::empty()) };
        let k = dpi / 96.0;
        let (w_px, h_px) = ((w * k).ceil() as u32, (h * k).ceil() as u32);
        unsafe {
            let inst = GetModuleHandleW(None)?;
            let mut ex = WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;
            if !activatable {
                ex |= WS_EX_NOACTIVATE.0;
            }
            if click_through {
                ex |= WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
            }
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(ex),
                class,
                PCWSTR::null(),
                WS_POPUP,
                x,
                y,
                w_px as i32,
                h_px as i32,
                None,
                None,
                Some(inst.into()),
                None,
            )?;
            // 先设防采集再显示
            exclude_from_capture(hwnd);
            if click_through {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            }
            let made: Result<_> = (|| {
                let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
                let visual = dcomp.CreateVisual()?;
                let surface =
                    dcomp.CreateSurface(w_px, h_px, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                visual.SetContent(&surface)?;
                let effect = dcomp.CreateEffectGroup()?;
                effect.SetOpacity2(0.0)?;
                visual.SetEffect(&effect)?;
                target.SetRoot(&visual)?;
                Ok((target, visual, surface, effect))
            })();
            match made {
                Ok((target, visual, surface, effect)) => {
                    Ok(Layer { hwnd, dpi, w_px, h_px, _target: target, visual, effect, surface, gfx })
                }
                Err(e) => {
                    let _ = DestroyWindow(hwnd);
                    Err(e)
                }
            }
        }
    }

    /// 重画整块内容。f 在 DIP 坐标里画，原点是窗口左上角。
    pub fn draw(&self, f: impl FnOnce(&ID2D1DeviceContext, &Gfx)) -> Result<()> {
        unsafe {
            let mut off = POINT::default();
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(None, &mut off)?;
            gfx::begin(&dc, self.dpi);
            let k = self.dpi / 96.0;
            // 表面在图集里的偏移是物理像素
            dc.SetTransform(&Matrix3x2::translation(off.x as f32 / k, off.y as f32 / k));
            dc.Clear(Some(&gfx::rgba(0, 0.0)));
            f(&dc, &self.gfx);
            self.surface.EndDraw()?;
            self.commit()
        }
    }

    /// 合成层的样子：透明度、向下偏移（DIP）、以中心缩放。
    pub fn look(&self, opacity: f32, dy: f32, scale: f32) -> Result<()> {
        let k = self.dpi / 96.0;
        let (cx, cy) = (self.w_px as f32 / 2.0, self.h_px as f32 / 2.0);
        let m = Matrix3x2 {
            m11: scale,
            m12: 0.0,
            m21: 0.0,
            m22: scale,
            m31: cx - scale * cx,
            m32: cy - scale * cy + dy * k,
        };
        unsafe {
            self.visual.SetTransform2(&m)?;
            self.effect.SetOpacity2(opacity.clamp(0.0, 1.0))?;
        }
        self.commit()
    }

    fn commit(&self) -> Result<()> {
        match self.gfx.dcomp.as_ref() {
            Some(d) => unsafe { d.Commit() },
            None => Ok(()),
        }
    }

    pub fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// 显示并设为前台窗口（可收键盘 Esc、点外面失活关闭）。
    pub fn show_active(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// 物理像素 → DIP
    pub fn dip(&self, px: i32) -> f32 {
        px as f32 * 96.0 / self.dpi
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
