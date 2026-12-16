//! S1 托盘图标：16×16（按系统 DPI 放大）的实心盾牌。平时薄荷绿 #12B886，暂停时灰 #ADB5BD；
//! 共享中不变色、不加角标（系统设计「界面层」）。
//!
//! 图标在内存里画：盾牌形状按 4×4 超采样算覆盖率做抗锯齿，不需要图标文件，也不依赖 Direct2D。

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HGDIOBJ,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO, SM_CXSMICON};

pub const BRAND: u32 = 0x12B886;
pub const DISABLED: u32 = 0xADB5BD;

/// 托盘图标的回调消息（WM_APP + 2）。
pub const WM_TRAY: u32 = 0x8000 + 2;
const TRAY_ID: u32 = 1;

/// 盾牌形状，坐标归一化到 [0,1]：平顶圆角，两侧竖直，下半部收成尖。
fn in_shield(x: f32, y: f32) -> bool {
    const TOP: f32 = 0.06;
    const MID: f32 = 0.52;
    const BOTTOM: f32 = 0.96;
    const HW: f32 = 0.38;
    const R: f32 = 0.12;
    if !(TOP..=BOTTOM).contains(&y) {
        return false;
    }
    let dx = (x - 0.5).abs();
    let hw = if y <= MID {
        HW
    } else {
        let t = (y - MID) / (BOTTOM - MID);
        HW * (t * std::f32::consts::FRAC_PI_2).cos().powf(0.85)
    };
    if dx > hw {
        return false;
    }
    // 上面两个角做圆角
    if y < TOP + R && dx > HW - R {
        let (cx, cy) = (HW - R, TOP + R);
        return (dx - cx).powi(2) + (y - cy).powi(2) <= R * R;
    }
    true
}

/// 画 size×size 的盾牌，返回 BGRA（不预乘），从上到下。
fn shield_pixels(size: usize, rgb: u32) -> Vec<u8> {
    const SS: usize = 4;
    let (r, g, b) = (((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8);
    let mut px = vec![0u8; size * size * 4];
    for py in 0..size {
        for pxi in 0..size {
            let mut hit = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (pxi as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32;
                    if in_shield(x, y) {
                        hit += 1;
                    }
                }
            }
            let a = (hit * 255 / (SS * SS)) as u8;
            let i = (py * size + pxi) * 4;
            px[i..i + 4].copy_from_slice(&[b, g, r, a]);
        }
    }
    px
}

/// 生成盾牌图标。失败返回 None（托盘就用不了自定义图标，但程序照常运行）。
pub fn shield_icon(rgb: u32) -> Option<HICON> {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) }.max(16) as usize;
    let pixels = shield_pixels(size, rgb);
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(color.0));
            return None;
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
        let zeros = vec![0u8; size.div_ceil(16) * 2 * size];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(zeros.as_ptr() as *const _));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

/// 托盘图标：两种颜色的图标预先画好，切换时只改 NIM_MODIFY。
pub struct Tray {
    hwnd: HWND,
    normal: Option<HICON>,
    paused: Option<HICON>,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Tray {
        Tray { hwnd, normal: shield_icon(BRAND), paused: shield_icon(DISABLED), added: false }
    }

    fn data(&self, paused: bool, tip: &str) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_TRAY,
            hIcon: (if paused { self.paused } else { self.normal }).unwrap_or_default(),
            ..Default::default()
        };
        for (dst, src) in d.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *dst = src;
        }
        d
    }

    /// 加图标（资源管理器重启后也调这个重新加）。
    pub fn add(&mut self, paused: bool, tip: &str) {
        let mut d = self.data(paused, tip);
        unsafe {
            self.added = Shell_NotifyIconW(NIM_ADD, &d).as_bool();
            if self.added {
                d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
            } else {
                tracing::warn!("托盘图标添加失败");
            }
        }
    }

    pub fn update(&mut self, paused: bool, tip: &str) {
        if !self.added {
            self.add(paused, tip);
            return;
        }
        let d = self.data(paused, tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    /// 资源管理器重启后旧图标已经没了，标记一下重新加。
    pub fn lost(&mut self) {
        self.added = false;
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            if self.added {
                let d = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: TRAY_ID,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &d);
            }
            for i in [self.normal, self.paused].into_iter().flatten() {
                let _ = DestroyIcon(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shield_shape_is_sane() {
        // 中间实心，四角透明，底部尖
        assert!(in_shield(0.5, 0.5));
        assert!(!in_shield(0.02, 0.02));
        assert!(!in_shield(0.98, 0.02));
        assert!(!in_shield(0.1, 0.95));
        assert!(in_shield(0.5, 0.93));
        let px = shield_pixels(16, BRAND);
        let alpha = |x: usize, y: usize| px[(y * 16 + x) * 4 + 3];
        assert_eq!(alpha(8, 7), 255);
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(&px[(7 * 16 + 8) * 4..(7 * 16 + 8) * 4 + 3], &[0x86, 0xB8, 0x12]);
    }
}
