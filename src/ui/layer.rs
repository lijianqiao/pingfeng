//! 浮层窗口：一个顶层弹出窗口 + DirectComposition 表面，内容用 Direct2D 画，带透明和阴影。
//!
//! - 创建后立刻 SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)，再显示：会议软件抓不到（静默原则）。
//! - 不抢焦点（WS_EX_NOACTIVATE），不进任务栏（WS_EX_TOOLWINDOW），置顶。
//! - 出现、淡出的动画只改合成层的透明度和变换，不重画内容。
//! - 消息由各界面自己的窗口过程处理，这里只管窗口和画布。

use std::rc::Rc;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionEffectGroup, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, IDC_ARROW, LWA_ALPHA, LoadCursorW, RegisterClassW, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, SetWindowDisplayAffinity, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE,
    WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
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
    /// 建窗口（先不显示）。x, y：左上角物理像素；w, h：DIP。click_through：鼠标穿透（屏幕提示）。
    pub fn create(class: PCWSTR, x: i32, y: i32, w: f32, h: f32, dpi: f32, click_through: bool) -> Result<Layer> {
        let gfx = gfx::get()?;
        let Some(dcomp) = gfx.dcomp.clone() else { return Err(windows::core::Error::empty()) };
        let k = dpi / 96.0;
        let (w_px, h_px) = ((w * k).ceil() as u32, (h * k).ceil() as u32);
        unsafe {
            let inst = GetModuleHandleW(None)?;
            let mut ex = WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0;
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
            #[cfg(test)]
            let skip = std::env::var_os("PINGFENG_NO_WDA").is_some();
            #[cfg(not(test))]
            let skip = false;
            if skip {
            } else if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                tracing::warn!("设置防采集失败（系统太旧？）：{e}");
            }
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
