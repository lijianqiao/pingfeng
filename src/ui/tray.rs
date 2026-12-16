//! S1 托盘图标：16×16（按系统 DPI 放大）的三折屏风（形状见 app_icon.rs）。平时薄荷 + 墨绿，游戏模式时灰；
//! 共享中不变色、不加角标（系统设计「界面层」）。
//!
//! 图标在内存里画（超采样抗锯齿），不需要图标文件，也不依赖 Direct2D。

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

use super::app_icon;

/// 托盘图标的回调消息（WM_APP + 2）。
pub const WM_TRAY: u32 = 0x8000 + 2;
const TRAY_ID: u32 = 1;

/// 生成屏风图标（系统小图标尺寸）。失败返回 None（托盘就用不了自定义图标，但程序照常运行）。
pub fn app_hicon(colors: &app_icon::Colors) -> Option<HICON> {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) }.max(16) as usize;
    let pixels = app_icon::pixels(size, colors);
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
    grey: Option<HICON>,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Tray {
        Tray { hwnd, normal: app_hicon(&app_icon::NORMAL), grey: app_hicon(&app_icon::GREY), added: false }
    }

    fn data(&self, grey: bool, tip: &str) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_TRAY,
            hIcon: (if grey { self.grey } else { self.normal }).unwrap_or_default(),
            ..Default::default()
        };
        for (dst, src) in d.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *dst = src;
        }
        d
    }

    /// 加图标（资源管理器重启后也调这个重新加）。
    pub fn add(&mut self, grey: bool, tip: &str) {
        let mut d = self.data(grey, tip);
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

    pub fn update(&mut self, grey: bool, tip: &str) {
        if !self.added {
            self.add(grey, tip);
            return;
        }
        let d = self.data(grey, tip);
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
            for i in [self.normal, self.grey].into_iter().flatten() {
                let _ = DestroyIcon(i);
            }
        }
    }
}
