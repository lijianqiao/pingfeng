//! 绘图底座：Direct2D / DirectWrite / DirectComposition / WIC 的设备和常用画法。
//!
//! - 只在界面主线程用。第一次开窗口时创建，所有窗口关掉后释放（`trim`），平时只剩托盘。
//! - 画图一律用 DIP（= 原型里的 CSS px），设备上下文按窗口 DPI 设好缩放。
//! - 颜色、字号、圆角、阴影照原型包 04 和 design-tokens.json，常量放在 `theme`。
//! - 常用绘制函数面向 `ID2D1RenderTarget`：DirectComposition（ID2D1DeviceContext）、普通窗口（ID2D1HwndRenderTarget）
//!   和离屏 WIC 预览目标共用同一套画法。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F,
    D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1Shadow, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS,
    D2D1_PROPERTY_TYPE_FLOAT, D2D1_PROPERTY_TYPE_VECTOR4, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION, D2D1_SHADOW_PROP_COLOR, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Device, ID2D1DeviceContext, ID2D1Factory, ID2D1Factory1, ID2D1Geometry,
    ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1RenderTarget, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice2, IDCompositionDesktopDevice};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_LINE_METRICS, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextLayout, IDWriteTextLayout1,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::SHDefExtractIconW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows::core::{BOOL, HSTRING, Interface, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use super::anim::lerp;
use super::icons::{self, Icon, Part};
use super::svg::{self, Seg};

/// 视觉常量（原型包 04 / design-tokens.json）
pub mod theme {
    pub const BRAND: u32 = 0x12B886;
    pub const BRAND_ON: u32 = 0x053B2C;
    pub const BRAND_INK: u32 = 0x0B6E55;
    pub const BRAND_TINT: u32 = 0xE6FAF3;
    pub const BRAND_TINT2: u32 = 0xF4FBF8;
    pub const CARD: u32 = 0xFFFFFF;
    pub const PAGE: u32 = 0xF2F5F7;
    pub const SETTINGS_BG: u32 = 0xF7F9FA;
    pub const LINE: u32 = 0xE6EBEF;
    pub const TEXT1: u32 = 0x1F2933;
    pub const TEXT2: u32 = 0x52606D;
    pub const TEXT3: u32 = 0x66737F;
    pub const TEXT_TIP: u32 = 0x3E4C59;
    pub const DISABLED: u32 = 0xADB5BD;
    pub const MUTED_TEXT: u32 = 0x9AA5B1;
    pub const SHADOW: u32 = 0x1F2933;
    pub const BORDER: u32 = 0xD5DDE3;
    pub const TILE_OFF_BORDER: u32 = 0xE1E7EC;
    pub const DASHED_BORDER: u32 = 0xC7D0D8;
    pub const TOGGLE_OFF_BORDER: u32 = 0x9AA5B1;
    pub const TOGGLE_OFF_KNOB: u32 = 0x7B8794;
    pub const NEUTRAL_TINT: u32 = 0xF1F3F5;
    pub const PILL_BG: u32 = 0xF1F8F5;
    pub const TIP_BG: u32 = 0xF6F8FA;
    pub const DANGER_FG: u32 = 0xC92A2A;
    pub const DANGER_BG: u32 = 0xFFF0F0;
    /// 浮层的「玻璃」底：rgba(252,253,254,.94)
    pub const GLASS: u32 = 0xFCFDFE;
    /// 托盘弹窗底：rgba(250,251,252,.94)
    pub const POPUP_GLASS: u32 = 0xFAFBFC;
    pub const GLASS_ALPHA: f32 = 0.94;

    pub const W_REGULAR: i32 = 400;
    pub const W_SEMIBOLD: i32 = 600;
    pub const W_BOLD: i32 = 700;
}

pub fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

/// 把颜色按比例调暗（k < 1）。
pub fn darken(hex: u32, k: f32) -> u32 {
    let ch = |sh: u32| ((((hex >> sh) & 0xFF) as f32 * k).round() as u32).min(255) << sh;
    ch(16) | ch(8) | ch(0)
}

pub fn rgb(hex: u32) -> D2D1_COLOR_F {
    rgba(hex, 1.0)
}

pub fn lerp_color(a: u32, b: u32, t: f32) -> D2D1_COLOR_F {
    let ca = rgb(a);
    let cb = rgb(b);
    D2D1_COLOR_F { r: lerp(ca.r, cb.r, t), g: lerp(ca.g, cb.g, t), b: lerp(ca.b, cb.b, t), a: 1.0 }
}

/// DIP 矩形
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl R {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> R {
        R { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn inflate(&self, d: f32) -> R {
        R { x: self.x - d, y: self.y - d, w: self.w + 2.0 * d, h: self.h + 2.0 * d }
    }
    pub fn offset(&self, dx: f32, dy: f32) -> R {
        R { x: self.x + dx, y: self.y + dy, ..*self }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
    pub fn rounded(&self, r: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT { rect: self.d2d(), radiusX: r, radiusY: r }
    }
}

/// CSS box-shadow 的一层（0 偏移 x）
#[derive(Debug, Clone, Copy)]
pub struct Shadow {
    /// 0 0 0 1px 那圈细边的不透明度
    pub ring: f32,
    pub dy: f32,
    pub blur: f32,
    pub alpha: f32,
}

/// 浮层（S4）：0 0 0 1px rgba(31,41,51,.08), 0 14px 36px rgba(31,41,51,.18)
pub const SHADOW_TOAST: Shadow = Shadow { ring: 0.08, dy: 14.0, blur: 36.0, alpha: 0.18 };
/// 托盘弹窗（S2）：0 0 0 1px rgba(31,41,51,.08), 0 20px 50px rgba(31,41,51,.22)
pub const SHADOW_POPUP: Shadow = Shadow { ring: 0.08, dy: 20.0, blur: 50.0, alpha: 0.22 };
/// 托盘右键小菜单
pub const SHADOW_MENU: Shadow = Shadow { ring: 0.08, dy: 12.0, blur: 28.0, alpha: 0.18 };
impl Shadow {
    /// 阴影要占的边距：左右、上、下
    pub fn margins(&self) -> (f32, f32, f32) {
        let side = self.blur.ceil() + 1.0;
        (side, (self.blur - self.dy).max(0.0).ceil() + 1.0, (self.blur + self.dy).ceil() + 1.0)
    }
}

/// 排好版的一段文字
#[derive(Clone)]
pub struct Text {
    pub layout: IDWriteTextLayout,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Copy)]
struct TextStyle {
    size: f32,
    weight: i32,
    tracking: f32,
    max_w: f32,
    wrap: bool,
}

pub struct Gfx {
    pub d2d: ID2D1Factory1,
    pub dwrite: IDWriteFactory,
    pub wic: IWICImagingFactory,
    /// 窗口用的 DirectComposition 设备（离屏画图不用）
    pub dcomp: Option<IDCompositionDesktopDevice>,
    _d2d_device: Option<ID2D1Device>,
    _d3d: Option<ID3D11Device>,
    family: HSTRING,
    round: ID2D1StrokeStyle,
    dashed: ID2D1StrokeStyle,
    /// 排好的文字（打磨方案 P7）：原来每画一次都新建 TextFormat 和 TextLayout，设置页一帧要建 35 次以上。
    /// 键是「字体|字号|字重|字距|宽度|换行|文字」，满了整个清掉。换 DPI 不影响（DirectWrite 按 DIP 排版）。
    text_cache: RefCell<HashMap<String, Text>>,
    /// 图标路径几何（SVG path 解析结果），按 path 字符串缓存
    path_cache: RefCell<HashMap<String, Option<ID2D1PathGeometry>>>,
}

/// 文字缓存最多存多少条
const TEXT_CACHE_MAX: usize = 1024;

thread_local! {
    static GFX: RefCell<Option<Rc<Gfx>>> = const { RefCell::new(None) };
}

/// 取（必要时创建）绘图设备。只能在界面线程调。
pub fn get() -> Result<Rc<Gfx>> {
    GFX.with(|g| {
        if let Some(x) = g.borrow().as_ref() {
            return Ok(x.clone());
        }
        let x = Rc::new(Gfx::new(true)?);
        GFX_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        *g.borrow_mut() = Some(x.clone());
        Ok(x)
    })
}

/// 每建一次绘图设备加一：延迟收缩内存时据此判断这期间有没有又打开界面
static GFX_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 界面全关之后多久收缩内存
const SHRINK_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// 界面全关了：30 秒后（这期间没再打开界面）把空闲的堆内存还给系统、收缩工作集（打磨方案 P8）。
/// 打开过界面后 WARP 和 DirectWrite 用过的堆不会自己还回去，私有内存一直停在打开时的水平。
fn shrink_later() {
    let gen_now = GFX_GEN.load(std::sync::atomic::Ordering::Acquire);
    let _ = std::thread::Builder::new().name("shrink".into()).spawn(move || {
        std::thread::sleep(SHRINK_AFTER);
        if GFX_GEN.load(std::sync::atomic::Ordering::Acquire) != gen_now {
            return;
        }
        crate::win::shrink_memory();
    });
}

/// 没有窗口在用了就释放设备（窗口关掉后调）。
pub fn trim() {
    GFX.with(|g| {
        let mut b = g.borrow_mut();
        if b.as_ref().is_some_and(|x| Rc::strong_count(x) == 1) {
            *b = None;
            shrink_later();
        }
    });
}

/// 设备丢了（显卡驱动重置等）：丢掉重建。
pub fn reset() {
    GFX.with(|g| *g.borrow_mut() = None);
}

/// 浮层（托盘弹窗、右键菜单、提示）用的设备，先用 WARP（CPU 渲染），不行再用显卡。
/// 实测（RTX 4060 笔记本）：显卡设备冷启动要 2.4 秒（第一次右键托盘图标卡 2–3 秒），显卡空闲后再建也要 200 ms，
/// 打开过一次菜单后私有内存从 8 MB 涨到 71 MB；WARP 第一次打开菜单共 89 ms，涨到 27 MB。
/// 浮层面积小，CPU 画足够快，还不会把独显叫醒。设置窗、引导、选择窗见 create_hwnd_rt，同样用 CPU 画。
fn d3d_device() -> Result<ID3D11Device> {
    let mut last = None;
    for kind in [D3D_DRIVER_TYPE_WARP, D3D_DRIVER_TYPE_HARDWARE] {
        match try_d3d(kind) {
            Ok(d) => return Ok(d),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(windows::core::Error::empty))
}

fn try_d3d(kind: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut dev = None;
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )?;
    }
    dev.ok_or_else(windows::core::Error::empty)
}

impl Gfx {
    /// with_device：要不要建显卡设备和 DirectComposition（只离屏画图时不要）。
    pub fn new(with_device: bool) -> Result<Gfx> {
        unsafe {
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let (d3d, d2d_device, dcomp) = if with_device {
                let d3d = d3d_device()?;
                let dxgi: IDXGIDevice = d3d.cast()?;
                let dev = d2d.CreateDevice(&dxgi)?;
                let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&dev)?;
                (Some(d3d), Some(dev), Some(dcomp))
            } else {
                (None, None, None)
            };
            let base: &ID2D1Factory = &d2d;
            let round = base.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;
            let dashed = base.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_CUSTOM,
                    ..Default::default()
                },
                Some(&[4.0, 3.0]),
            )?;
            let family = ui_family(&dwrite);
            Ok(Gfx {
                d2d,
                dwrite,
                wic,
                dcomp,
                _d2d_device: d2d_device,
                _d3d: d3d,
                family,
                round,
                dashed,
                text_cache: RefCell::new(HashMap::new()),
                path_cache: RefCell::new(HashMap::new()),
            })
        }
    }

    /// 建普通重定向窗口的 HwndRenderTarget（设置窗 S3、引导 S6 用，可与系统 EDIT 子控件共存）。
    /// 用软件渲染（SOFTWARE）：默认会用显卡，独显空闲时第一次打开引导要 2.3 秒；软件渲染 125–140 ms，
    /// 悬停重画一帧约 3 ms。
    pub fn create_hwnd_rt(
        &self,
        hwnd: HWND,
        w_px: u32,
        h_px: u32,
        dpi: f32,
        alpha: bool,
    ) -> Result<ID2D1HwndRenderTarget> {
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: if alpha { D2D1_ALPHA_MODE_PREMULTIPLIED } else { D2D1_ALPHA_MODE_IGNORE },
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width: w_px.max(1), height: h_px.max(1) },
            // 保留上一帧：悬停变化时只重画变了的那一小块（打磨方案 P7）
            presentOptions: D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS,
        };
        unsafe { self.d2d.CreateHwndRenderTarget(&rt_props, &hwnd_props) }
    }

    /// 排一段单行文字。tracking：字距（CSS letter-spacing）。
    pub fn text(&self, s: &str, size: f32, weight: i32, tracking: f32) -> Result<Text> {
        self.text_in(&self.family.clone(), s, TextStyle { size, weight, tracking, max_w: 10_000.0, wrap: false })
    }

    /// 单行文字，超出 max_w 自动截断加省略号。
    pub fn text_clipped(&self, s: &str, size: f32, weight: i32, max_w: f32) -> Result<Text> {
        self.text_in(
            &self.family.clone(),
            s,
            TextStyle { size, weight, tracking: 0.0, max_w: max_w.max(1.0), wrap: false },
        )
    }

    /// 自动换行的文字（长提示语、多行说明用）。
    pub fn text_wrap(&self, s: &str, size: f32, weight: i32, max_w: f32) -> Result<Text> {
        self.text_in(
            &self.family.clone(),
            s,
            TextStyle { size, weight, tracking: 0.0, max_w: max_w.max(1.0), wrap: true },
        )
    }

    fn text_in(&self, family: &HSTRING, s: &str, st: TextStyle) -> Result<Text> {
        let key = format!(
            "{}|{}|{}|{}|{}|{}|{s}",
            family.to_string_lossy(),
            st.size.to_bits(),
            st.weight,
            st.tracking.to_bits(),
            st.max_w.to_bits(),
            st.wrap
        );
        if let Some(t) = self.text_cache.borrow().get(&key) {
            return Ok(t.clone());
        }
        let t = self.layout_text(family, s, st)?;
        let mut c = self.text_cache.borrow_mut();
        if c.len() >= TEXT_CACHE_MAX {
            c.clear();
        }
        c.insert(key, t.clone());
        Ok(t)
    }

    fn layout_text(&self, family: &HSTRING, s: &str, st: TextStyle) -> Result<Text> {
        unsafe {
            let fmt = self.dwrite.CreateTextFormat(
                family,
                None::<&IDWriteFontCollection>,
                DWRITE_FONT_WEIGHT(st.weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                st.size,
                w!("zh-cn"),
            )?;
            fmt.SetWordWrapping(if st.wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
            if !st.wrap && st.max_w < 9_999.0 {
                let sign = self.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = fmt.SetTrimming(&trim, &sign);
            }
            let wide: Vec<u16> = s.encode_utf16().collect();
            let layout = self.dwrite.CreateTextLayout(&wide, &fmt, st.max_w, 10_000.0)?;
            if st.tracking != 0.0
                && let Ok(l1) = layout.cast::<IDWriteTextLayout1>()
            {
                let range = DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 };
                // CSS 的字距加在每个字后面
                l1.SetCharacterSpacing(0.0, st.tracking, 0.0, range)?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let mut lines = [DWRITE_LINE_METRICS::default(); 1];
            let mut n = 0;
            let _ = layout.GetLineMetrics(Some(&mut lines), &mut n);
            Ok(Text { layout, w: m.widthIncludingTrailingWhitespace, h: m.height })
        }
    }

    /// 由 SVG path 建几何（缓存）。
    fn path(&self, d: &str) -> Option<ID2D1PathGeometry> {
        if let Some(g) = self.path_cache.borrow().get(d) {
            return g.clone();
        }
        let g = self.build_path(d);
        self.path_cache.borrow_mut().insert(d.to_string(), g.clone());
        g
    }

    fn build_path(&self, d: &str) -> Option<ID2D1PathGeometry> {
        let segs = svg::parse(d)?;
        unsafe {
            let base: &ID2D1Factory = &self.d2d;
            let geo = base.CreatePathGeometry().ok()?;
            let sink = geo.Open().ok()?;
            let v = |p: svg::P| Vector2 { x: p.x, y: p.y };
            let mut open = false;
            for s in segs {
                match s {
                    Seg::Move(p) => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        sink.BeginFigure(v(p), D2D1_FIGURE_BEGIN_FILLED);
                        open = true;
                    }
                    Seg::Line(p) => sink.AddLine(v(p)),
                    Seg::Cubic(a, b, c) => {
                        sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v(a), point2: v(b), point3: v(c) })
                    }
                    Seg::Arc { to, rx, ry, rot, large, sweep } => sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: v(to),
                        size: windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_F { width: rx, height: ry },
                        rotationAngle: rot,
                        sweepDirection: if sweep {
                            D2D1_SWEEP_DIRECTION_CLOCKWISE
                        } else {
                            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                        },
                        arcSize: if large { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                    }),
                    Seg::Close => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            open = false;
                        }
                    }
                }
            }
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close().ok()?;
            Some(geo)
        }
    }

    /// 画线性图标（圆角端点）：左上角 (x, y)，边长 size。
    pub fn stroke_icon(&self, rt: &ID2D1RenderTarget, icon: &Icon, at: (f32, f32), size: f32, color: u32, width: f32) {
        self.icon_color(rt, icon, at, size, rgb(color), Some(width));
    }

    /// 画线性图标（直接传 D2D1_COLOR_F，动画过渡用）。
    pub fn stroke_icon_color(
        &self,
        rt: &ID2D1RenderTarget,
        icon: &Icon,
        at: (f32, f32),
        size: f32,
        color: D2D1_COLOR_F,
        width: f32,
    ) {
        self.icon_color(rt, icon, at, size, color, Some(width));
    }

    /// 画实心图标（屏风标志）
    pub fn fill_icon(&self, rt: &ID2D1RenderTarget, icon: &Icon, at: (f32, f32), size: f32, color: u32) {
        self.icon_color(rt, icon, at, size, rgb(color), None);
    }

    /// 屏风标志：左右两扇用 light，中间一扇用深一档的颜色；36 DIP 及以上加两道浅色横档。
    pub fn fill_app_mark(&self, rt: &ID2D1RenderTarget, at: (f32, f32), size: f32, light: u32) {
        let (dark, rail) = match light {
            theme::BRAND => (theme::BRAND_INK, theme::BRAND_TINT),
            theme::DISABLED => (0x868E96, 0xF1F3F5),
            c => (darken(c, 0.68), 0xF8F9FA),
        };
        self.fill_icon(rt, &icons::SCREEN_SIDES, at, size, light);
        self.fill_icon(rt, &icons::SCREEN_MID, at, size, dark);
        if size >= 36.0 {
            self.fill_icon(rt, &icons::SCREEN_RAILS, at, size, rail);
        }
    }

    fn icon_color(
        &self,
        rt: &ID2D1RenderTarget,
        icon: &Icon,
        (x, y): (f32, f32),
        size: f32,
        color: D2D1_COLOR_F,
        stroke: Option<f32>,
    ) {
        unsafe {
            let Ok(brush) = rt.CreateSolidColorBrush(&color, None) else { return };
            let mut old = Matrix3x2::default();
            rt.GetTransform(&mut old);
            let k = size / icon.view;
            let m = Matrix3x2 { m11: k, m12: 0.0, m21: 0.0, m22: k, m31: x, m32: y } * old;
            rt.SetTransform(&m);
            for part in icon.parts {
                let geo: Option<ID2D1Geometry> = match part {
                    Part::Path(d) => self.path(d).and_then(|g| g.cast().ok()),
                    Part::Rect(rx, ry, rw, rh, r) => self
                        .d2d
                        .CreateRoundedRectangleGeometry(&R::new(*rx, *ry, *rw, *rh).rounded(*r))
                        .ok()
                        .and_then(|g| g.cast().ok()),
                    Part::Circle(cx, cy, rad) => self
                        .d2d
                        .CreateEllipseGeometry(&D2D1_ELLIPSE {
                            point: Vector2 { x: *cx, y: *cy },
                            radiusX: *rad,
                            radiusY: *rad,
                        })
                        .ok()
                        .and_then(|g| g.cast().ok()),
                };
                let Some(geo) = geo else { continue };
                match stroke {
                    Some(wd) => rt.DrawGeometry(&geo, &brush, wd, &self.round),
                    None => rt.FillGeometry(&geo, &brush, None),
                }
            }
            rt.SetTransform(&old);
        }
    }

    /// 虚线圆角边框（黑名单「＋ 添加程序」、关键词「＋ 添加」）。
    pub fn stroke_rrect_dashed(&self, rt: &ID2D1RenderTarget, r: R, radius: f32, width: f32, color: D2D1_COLOR_F) {
        unsafe {
            if let Ok(b) = rt.CreateSolidColorBrush(&color, None) {
                rt.DrawRoundedRectangle(&r.rounded(radius), &b, width, &self.dashed);
            }
        }
    }

    /// 程序图标：exe 路径 → 预乘 BGRA 的 WIC 位图。px：要的物理像素边长。
    pub fn exe_icon(&self, path: &str, px: u32) -> Option<IWICBitmapSource> {
        unsafe {
            let mut large = HICON::default();
            let hr = SHDefExtractIconW(&HSTRING::from(path), 0, 0, Some(&mut large), None, px);
            if hr.is_err() || large.is_invalid() {
                return None;
            }
            let src = self.wic.CreateBitmapFromHICON(large);
            let _ = DestroyIcon(large);
            let conv = self.wic.CreateFormatConverter().ok()?;
            let src: IWICBitmapSource = src.ok()?.cast().ok()?;
            conv.Initialize(
                &src,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )
            .ok()?;
            conv.cast().ok()
        }
    }
}

/// 界面字体：Win11 有 Segoe UI Variable Text，Win10 退回 Segoe UI。中文由系统字体回退到微软雅黑。
fn ui_family(dw: &IDWriteFactory) -> HSTRING {
    unsafe {
        let mut col = None;
        if dw.GetSystemFontCollection(&mut col, false).is_ok()
            && let Some(col) = col
        {
            let (mut idx, mut exists) = (0u32, BOOL(0));
            if col.FindFamilyName(w!("Segoe UI Variable Text"), &mut idx, &mut exists).is_ok() && exists.as_bool() {
                return HSTRING::from("Segoe UI Variable Text");
            }
        }
    }
    HSTRING::from("Segoe UI")
}

// ---- 设备上下文 / RenderTarget 上的常用画法 ----

pub fn begin(rt: &ID2D1RenderTarget, dpi: f32) {
    unsafe {
        rt.SetDpi(dpi, dpi);
        rt.SetTransform(&Matrix3x2::identity());
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        // 透明底 / 云母底上不能用 ClearType
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
    }
}

pub fn fill_rrect(rt: &ID2D1RenderTarget, r: R, radius: f32, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(b) = rt.CreateSolidColorBrush(&color, None) {
            rt.FillRoundedRectangle(&r.rounded(radius), &b);
        }
    }
}

pub fn stroke_rrect(rt: &ID2D1RenderTarget, r: R, radius: f32, width: f32, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(b) = rt.CreateSolidColorBrush(&color, None) {
            rt.DrawRoundedRectangle(&r.rounded(radius), &b, width, None);
        }
    }
}

pub fn fill_circle(rt: &ID2D1RenderTarget, cx: f32, cy: f32, rad: f32, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(b) = rt.CreateSolidColorBrush(&color, None) {
            let e = D2D1_ELLIPSE { point: Vector2 { x: cx, y: cy }, radiusX: rad, radiusY: rad };
            rt.FillEllipse(&e, &b);
        }
    }
}

pub fn draw_line(rt: &ID2D1RenderTarget, a: (f32, f32), b: (f32, f32), width: f32, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(br) = rt.CreateSolidColorBrush(&color, None) {
            rt.DrawLine(Vector2 { x: a.0, y: a.1 }, Vector2 { x: b.0, y: b.1 }, &br, width, None);
        }
    }
}

pub fn draw_text(rt: &ID2D1RenderTarget, t: &Text, x: f32, y: f32, color: u32) {
    draw_text_color(rt, t, x, y, rgb(color));
}

pub fn draw_text_color(rt: &ID2D1RenderTarget, t: &Text, x: f32, y: f32, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(b) = rt.CreateSolidColorBrush(&color, None) {
            rt.DrawTextLayout(Vector2 { x, y }, &t.layout, &b, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
    }
}

pub fn draw_bitmap(rt: &ID2D1RenderTarget, bmp: &ID2D1Bitmap, r: R) {
    unsafe {
        rt.DrawBitmap(bmp, Some(&r.d2d()), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
    }
}

/// 把 WIC 位图转成 D2D 位图并画到指定矩形。
pub fn draw_wic_bitmap(rt: &ID2D1RenderTarget, src: &IWICBitmapSource, r: R) -> bool {
    let Ok(bmp) = (unsafe { rt.CreateBitmapFromWicBitmap(src, None) }) else {
        return false;
    };
    draw_bitmap(rt, &bmp, r);
    true
}

/// 卡片阴影：先画模糊的投影，再画 1px 细边。卡片本身由调用方画在上面。
pub fn shadow(dc: &ID2D1DeviceContext, card: R, radius: f32, s: Shadow) {
    unsafe {
        let r: Result<()> = (|| {
            // 把卡片形状画进命令列表，交给阴影效果模糊
            let target = dc.GetTarget()?;
            let list = dc.CreateCommandList()?;
            dc.SetTarget(&list);
            fill_rrect(dc, card, radius, rgb(0));
            dc.SetTarget(&target);
            list.Close()?;
            let fx = dc.CreateEffect(&CLSID_D2D1Shadow)?;
            fx.SetInput(0, &list, true);
            // CSS 的模糊半径约等于高斯标准差的 2 倍
            fx.SetValue(
                D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &(s.blur / 2.0).to_le_bytes(),
            )?;
            let c = rgba(theme::SHADOW, s.alpha);
            let v: Vec<u8> = [c.r, c.g, c.b, c.a].iter().flat_map(|f| f.to_le_bytes()).collect();
            fx.SetValue(D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &v)?;
            let out = fx.GetOutput()?;
            dc.DrawImage(
                &out,
                Some(&Vector2 { x: 0.0, y: s.dy }),
                None,
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            Ok(())
        })();
        if let Err(e) = r {
            tracing::debug!("画阴影失败：{e}");
        }
    }
    // 0 0 0 1px 的细边：贴着卡片外沿描 1px
    if s.ring > 0.0 {
        stroke_rrect(dc, card.inflate(0.5), radius + 0.5, 1.0, rgba(theme::SHADOW, s.ring));
    }
}

/// 在矩形里裁剪着画（滚动区用，比 PushLayer 轻量）。
pub fn with_rect_clip(rt: &ID2D1RenderTarget, r: R, f: impl FnOnce()) {
    unsafe {
        rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        f();
        rt.PopAxisAlignedClip();
    }
}

/// 离屏画图：按 DIP 尺寸和 DPI 建 WIC 位图，画完返回 (宽, 高, 预乘 BGRA 像素，从上到下)。界面预览测试用。
#[cfg(test)]
pub fn offscreen(
    g: &Gfx,
    w: f32,
    h: f32,
    dpi: f32,
    f: impl FnOnce(&ID2D1DeviceContext),
) -> Result<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Imaging::WICBitmapCacheOnLoad;
    let k = dpi / 96.0;
    let (pw, ph) = ((w * k).ceil() as u32, (h * k).ceil() as u32);
    unsafe {
        let bmp = g.wic.CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = g.d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
        let dc: ID2D1DeviceContext = rt.cast()?;
        dc.BeginDraw();
        begin(&dc, dpi);
        f(&dc);
        dc.EndDraw(None, None)?;
        let mut buf = vec![0u8; (pw * ph * 4) as usize];
        bmp.CopyPixels(std::ptr::null(), pw * 4, &mut buf)?;
        Ok((pw, ph, buf))
    }
}
