//! S5 会后战报：屏幕居中的卡片 + 「分享」「关闭」两个按钮。
//!
//! - 共享结束 1.5 秒后自动弹出（会后战报开关），以后 S2 的「战报」也打开它（第 3 阶段）。
//! - 8 秒没操作自动关闭；鼠标停在卡片或按钮上时不计时。
//! - 「分享」：把卡片离屏画成图片放进剪贴板（CF_DIB），关掉战报，出 S4「已复制」。
//! - 内容规则见系统设计「S5 会后战报」：大数字是拦下的消息提示数；程序图标行代替原型的模糊头像。
//! - 不抢焦点、防采集；共享开始时由 ui 关掉。

use std::cell::RefCell;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER, ScreenToClient};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_DIB;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCLIENT, HTTRANSPARENT, IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, SetCursor, SetTimer,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WM_SETCURSOR, WM_TIMER,
};
use windows::core::{Result, w};

use super::anim::{self, POP, Tween};
use super::gfx::{self, Gfx, R, SHADOW_REPORT, Text, theme};
use super::icons;
use super::layer::{self, Layer};
use super::toast;
use super::widgets::Button;
use crate::core::{BlockedApp, Report};
use crate::store::config::PopupMonitor;
use crate::win;

const CLASS: windows::core::PCWSTR = w!("PingfengReport");
const TIMER_ANIM: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_CLOSE: usize = 2;

const WIDTH: f32 = 360.0;
const RADIUS: f32 = 22.0;
const POP_MS: u64 = 320;
/// 程序图标边长
const AVATAR: f32 = 34.0;

/// 战报卡片排好的版（DIP，原点是卡片左上角）。窗口和分享图片共用。
struct Card {
    h: f32,
    head_h: f32,
    brand: Text,
    date: Text,
    row1_h: f32,
    big: Text,
    unit: Text,
    big_top: f32,
    lead: Text,
    lead_y: f32,
    stats: Vec<(Text, Text)>,
    stats_y: f32,
    apps: Vec<BlockedApp>,
    clean: Option<Text>,
    apps_y: f32,
    tip: Option<Text>,
    tip_y: f32,
}

fn fmt_duration(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn layout(g: &Gfx, rep: Option<&Report>) -> Result<Card> {
    let (month, day) = rep.map(|r| (r.month, r.day)).unwrap_or_else(win::local_date);
    let duration = rep.map_or(0, |r| r.duration_ms);
    let blocked = rep.map_or(0, |r| r.blocked);
    let brand = g.text("屏风", 12.0, theme::W_BOLD, 0.0)?;
    let date = g.text(&format!("{month}.{day:02} · {}", fmt_duration(duration)), 12.0, theme::W_REGULAR, 0.0)?;
    let big = g.number(&blocked.to_string(), 96.0, theme::W_BLACK, -2.0)?;
    let unit = g.text("次", 18.0, theme::W_BOLD, 0.0)?;
    let lead_s = match rep {
        None => "还没开过会",
        Some(r) if r.blocked > 0 => "翻车，已避免",
        Some(_) => "全程零翻车",
    };
    let lead = g.text(lead_s, 15.0, theme::W_SEMIBOLD, 0.0)?;

    // 头部：内边距 22 24 20，竖排间距 4；大数字行上边距 10，行高 96
    let row1_h = brand.h.max(date.h).max(15.0);
    let big_top = 22.0 + row1_h + 4.0 + 10.0;
    let lead_y = big_top + 96.0 + 4.0;
    let head_h = lead_y + lead.h + 20.0;

    // 四格：内边距 18 20 4
    let nums = rep.map_or([0; 4], |r| [r.blocked, r.windows, r.icons, r.muted]);
    let mut stats = Vec::new();
    for (n, label) in nums.iter().zip(["私聊", "窗口", "图标", "声音"]) {
        stats.push((g.text(&n.to_string(), 22.0, theme::W_BOLD, 0.0)?, g.text(label, 12.0, theme::W_REGULAR, 0.0)?));
    }
    let stats_y = head_h + 18.0;
    let stats_h = 22.0 + 4.0 + stats[0].0.h + 4.0 + stats[0].1.h;

    // 程序图标行：内边距 14 24 6
    let apps: Vec<BlockedApp> = rep.map(|r| r.apps.clone()).unwrap_or_default();
    let clean = if apps.is_empty() { Some(g.text("全程干净", 13.0, theme::W_REGULAR, 0.0)?) } else { None };
    let apps_y = stats_y + stats_h + 4.0 + 14.0;
    let apps_h = clean.as_ref().map_or(AVATAR, |t| t.h);
    let mut y = apps_y + apps_h + 6.0;

    // 提醒行（没藏住的窗口；整屏共享提醒要等技术验证，先不出）
    let leaked = rep.map_or(0, |r| r.leaked);
    let tip = if leaked > 0 {
        Some(g.text(&format!("{leaked} 个窗口没藏住"), 12.0, theme::W_REGULAR, 0.0)?)
    } else {
        None
    };
    let tip_y = y + 10.0;
    if let Some(t) = &tip {
        y = tip_y + 10.0 + t.h.max(18.0) + 10.0;
    }
    Ok(Card {
        h: y + 20.0,
        head_h,
        brand,
        date,
        row1_h,
        big,
        unit,
        big_top,
        lead,
        lead_y,
        stats,
        stats_y,
        apps,
        clean,
        apps_y,
        tip,
        tip_y,
    })
}

/// 程序图标先从 exe 里取出来缓存（画的时候再转成位图，悬停动画时不用反复读文件）。
fn load_icons(g: &Gfx, apps: &[BlockedApp], px: u32) -> Vec<Option<IWICBitmapSource>> {
    apps.iter()
        .map(|a| match a {
            BlockedApp::Exe(p) => g.exe_icon(p, px),
            BlockedApp::SystemToast => None,
        })
        .collect()
}

fn paint(dc: &ID2D1DeviceContext, g: &Gfx, c: &Card, icons_src: &[Option<IWICBitmapSource>], ox: f32, oy: f32) {
    let card = R::new(ox, oy, WIDTH, c.h);
    gfx::fill_rrect(dc, card, RADIUS, gfx::rgb(theme::CARD));
    gfx::with_clip(g, dc, card, RADIUS, || {
        gfx::fill_rrect(dc, R::new(ox, oy, WIDTH, c.head_h), 0.0, gfx::rgb(theme::BRAND_TINT));
    });
    // 第一行：盾牌「屏风」+ 日期 · 时长
    let ry = oy + 22.0;
    g.fill_icon(dc, &icons::SHIELD, (ox + 24.0, ry + (c.row1_h - 15.0) / 2.0), 15.0, theme::BRAND);
    gfx::draw_text(dc, &c.brand, ox + 24.0 + 15.0 + 6.0, ry + (c.row1_h - c.brand.h) / 2.0, theme::BRAND_INK);
    gfx::draw_text(dc, &c.date, ox + WIDTH - 24.0 - c.date.w, ry + (c.row1_h - c.date.h) / 2.0, theme::BRAND_INK);
    // 大数字（行高 96，字形居中）+「次」基线对齐
    let big_y = oy + c.big_top + (96.0 - c.big.h) / 2.0;
    gfx::draw_text(dc, &c.big, ox + 24.0, big_y, theme::BRAND_STRONG);
    let base = big_y + c.big.baseline;
    gfx::draw_text(dc, &c.unit, ox + 24.0 + c.big.w + 6.0, base - c.unit.baseline, theme::BRAND_STRONG);
    gfx::draw_text(dc, &c.lead, ox + 24.0, oy + c.lead_y, theme::TEXT1);

    // 四格
    let col_w = (WIDTH - 40.0 - 18.0) / 4.0;
    for (i, ((num, label), icon)) in
        c.stats.iter().zip([&icons::CHAT, &icons::WINDOW, &icons::FILE, &icons::MUTE]).enumerate()
    {
        let cx = ox + 20.0 + i as f32 * (col_w + 6.0) + col_w / 2.0;
        let y = oy + c.stats_y;
        g.stroke_icon(dc, icon, (cx - 11.0, y), 22.0, theme::BRAND, 2.0);
        gfx::draw_text(dc, num, cx - num.w / 2.0, y + 26.0, theme::TEXT1);
        gfx::draw_text(dc, label, cx - label.w / 2.0, y + 26.0 + num.h + 4.0, theme::TEXT3);
    }

    // 程序图标行
    let ay = oy + c.apps_y;
    if let Some(t) = &c.clean {
        gfx::draw_text(dc, t, ox + 24.0, ay, theme::TEXT3);
    } else {
        let mut x = ox + 24.0;
        for (i, app) in c.apps.iter().enumerate() {
            let (cx, cy) = (x + AVATAR / 2.0, ay + AVATAR / 2.0);
            gfx::fill_circle(dc, cx, cy, AVATAR / 2.0, gfx::rgb(theme::BAR));
            let drawn = match (app, icons_src.get(i).and_then(|s| s.as_ref())) {
                (BlockedApp::Exe(_), Some(src)) => {
                    gfx::draw_wic_bitmap(dc, src, R::new(cx - 12.0, cy - 12.0, 24.0, 24.0))
                }
                _ => false,
            };
            if !drawn {
                g.stroke_icon(dc, &icons::BELL, (cx - 9.0, cy - 9.0), 18.0, theme::TEXT2, 2.0);
            }
            x += AVATAR + 8.0;
        }
        // 后面两条灰条（占位，不显示任何内容）
        let bw = ox + WIDTH - 24.0 - x;
        let by = ay + (AVATAR - 19.0) / 2.0;
        gfx::fill_rrect(dc, R::new(x, by, bw * 0.9, 7.0), 3.5, gfx::rgb(theme::BAR));
        gfx::fill_rrect(dc, R::new(x, by + 12.0, bw * 0.6, 7.0), 3.5, gfx::rgb(theme::BAR));
    }

    // 提醒行
    if let Some(t) = &c.tip {
        let h = 10.0 + t.h.max(18.0) + 10.0;
        let r = R::new(ox + 24.0, oy + c.tip_y, WIDTH - 48.0, h);
        gfx::fill_rrect(dc, r, 10.0, gfx::rgb(theme::TIP_BG));
        g.stroke_icon(dc, &icons::SCREEN_WARN, (r.x + 12.0, r.y + (h - 18.0) / 2.0), 18.0, theme::WARN, 2.0);
        gfx::draw_text(dc, t, r.x + 12.0 + 18.0 + 10.0, r.y + (h - t.h) / 2.0, theme::TEXT_TIP);
    }
}

struct State {
    layer: Layer,
    report: Option<Report>,
    card: Card,
    icons: Vec<Option<IWICBitmapSource>>,
    card_rect: R,
    buttons: [Button; 2],
    pop: Option<Tween>,
    hover: Option<usize>,
    pressed: Option<usize>,
    inside: bool,
    tracking: bool,
    /// 自动关闭还剩多少毫秒；running_since：从什么时候开始计（鼠标在卡片上时为 None）
    /// 自动关闭还剩多久；None = 不自动关闭
    close_left: Option<u64>,
    running_since: Option<u64>,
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

/// 打开战报。report 为 None：还没开过会。
pub fn show(report: Option<Report>) {
    close();
    match build(report) {
        Ok(st) => STATE.with(|s| *s.borrow_mut() = Some(st)),
        Err(e) => {
            tracing::warn!("战报出不来：{e}");
            gfx::reset();
        }
    }
}

fn build(report: Option<Report>) -> Result<State> {
    layer::register(CLASS, Some(wndproc));
    let g = gfx::get()?;
    let opts = super::popups();
    let (work, dpi) = layer::popup_monitor(opts.monitor == PopupMonitor::Primary);
    let k = dpi / 96.0;
    let card = layout(&g, report.as_ref())?;
    let icons = load_icons(&g, &card.apps, (24.0 * k).round() as u32);
    let mut buttons = [Button::new(&g, "分享", Some(&icons::SHARE), true)?, Button::new(&g, "关闭", None, false)?];
    drop(g);

    // 窗口 = 卡片 + 阴影边距；按钮在卡片下方 16，居中，间距 10
    let (side, top, bottom) = SHADOW_REPORT.margins();
    let card_rect = R::new(side, top, WIDTH, card.h);
    let total = buttons[0].rect.w + 10.0 + buttons[1].rect.w;
    let mut bx = side + (WIDTH - total) / 2.0;
    for b in buttons.iter_mut() {
        b.rect.x = bx;
        b.rect.y = card_rect.bottom() + 16.0;
        bx += b.rect.w + 10.0;
    }
    let (win_w, win_h) = (WIDTH + 2.0 * side, top + card.h + bottom.max(16.0 + Button::H + 24.0));
    // 卡片和按钮这一组在工作区里居中
    let group_h = card.h + 16.0 + Button::H;
    let cx = (work.left + work.right) / 2;
    let cy = (work.top + work.bottom) / 2;
    let x = cx - ((side + WIDTH / 2.0) * k).round() as i32;
    let y = cy - ((top + group_h / 2.0) * k).round() as i32;
    let layer = Layer::create(CLASS, x, y, win_w, win_h, dpi, false)?;

    let now = win::now_ms();
    let st = State {
        layer,
        report,
        card,
        icons,
        card_rect,
        buttons,
        pop: Some(Tween::new(now, POP_MS, POP)),
        hover: None,
        pressed: None,
        inside: false,
        tracking: false,
        close_left: (opts.report_seconds > 0).then_some(opts.report_seconds as u64 * 1000),
        running_since: Some(now),
    };
    redraw(&st, now)?;
    st.layer.look(0.0, 8.0, 0.985)?;
    st.layer.show();
    unsafe {
        SetTimer(Some(st.layer.hwnd), TIMER_ANIM, 16, None);
        if let Some(ms) = st.close_left {
            SetTimer(Some(st.layer.hwnd), TIMER_CLOSE, ms as u32, None);
        }
    }
    Ok(st)
}

fn redraw(st: &State, now: u64) -> Result<()> {
    st.layer.draw(|dc, g| {
        gfx::shadow(dc, st.card_rect, RADIUS, SHADOW_REPORT);
        paint(dc, g, &st.card, &st.icons, st.card_rect.x, st.card_rect.y);
        for b in &st.buttons {
            b.draw(dc, g, now);
        }
    })
}

/// 走一帧动画，返回还要不要继续计时
fn step(st: &mut State, now: u64) -> bool {
    let mut more = false;
    if let Some(t) = st.pop {
        let v = t.value(now);
        let _ = st.layer.look(v, anim::lerp(8.0, 0.0, v), anim::lerp(0.985, 1.0, v));
        if t.done(now) {
            st.pop = None;
        } else {
            more = true;
        }
    }
    let lifting = st.buttons.iter_mut().fold(false, |acc, b| b.animating(now) | acc);
    if lifting || st.buttons.iter().any(|b| b.lift(now) > 0.0 && b.lift(now) < 1.0) {
        let _ = redraw(st, now);
    }
    more || lifting
}

fn hit(st: &State, x: f32, y: f32) -> (bool, Option<usize>) {
    let btn = st.buttons.iter().position(|b| b.rect.contains(x, y));
    (btn.is_some() || st.card_rect.contains(x, y), btn)
}

fn set_inside(st: &mut State, inside: bool, now: u64) {
    if inside == st.inside {
        return;
    }
    st.inside = inside;
    let hwnd = Some(st.layer.hwnd);
    unsafe {
        if inside {
            // 鼠标停在卡片上：暂停自动关闭
            if let (Some(t), Some(left)) = (st.running_since.take(), st.close_left.as_mut()) {
                *left = left.saturating_sub(now - t);
            }
            let _ = KillTimer(hwnd, TIMER_CLOSE);
        } else {
            st.running_since = Some(now);
            if let Some(left) = st.close_left {
                SetTimer(hwnd, TIMER_CLOSE, left.max(1) as u32, None);
            }
        }
    }
}

enum Action {
    None,
    Close,
    Share(Option<Report>),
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
    let now = win::now_ms();
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
    let mut action = Action::None;
    let res = STATE.with(|s| {
        let mut b = s.try_borrow_mut().ok()?;
        let st = b.as_mut()?;
        match msg {
            WM_TIMER => {
                if wp.0 == TIMER_CLOSE {
                    action = Action::Close;
                } else if !step(st, now) {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_NCHITTEST => {
                // 只有卡片和按钮接鼠标，阴影那圈透明
                let mut pt = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let (inside, _) = hit(st, st.layer.dip(pt.x), st.layer.dip(pt.y));
                Some(LRESULT(if inside { HTCLIENT as isize } else { HTTRANSPARENT as isize }))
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
                let (inside, btn) = hit(st, st.layer.dip(x), st.layer.dip(y));
                set_inside(st, inside, now);
                if btn != st.hover {
                    st.hover = btn;
                    for (i, b) in st.buttons.iter_mut().enumerate() {
                        b.set_hover(Some(i) == btn, now);
                    }
                    unsafe {
                        SetTimer(Some(hwnd), TIMER_ANIM, 16, None);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                st.tracking = false;
                st.hover = None;
                st.pressed = None;
                for b in st.buttons.iter_mut() {
                    b.set_hover(false, now);
                }
                set_inside(st, false, now);
                unsafe {
                    SetTimer(Some(hwnd), TIMER_ANIM, 16, None);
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
            WM_LBUTTONDOWN => {
                st.pressed = hit(st, st.layer.dip(x), st.layer.dip(y)).1;
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let btn = hit(st, st.layer.dip(x), st.layer.dip(y)).1;
                if btn.is_some() && btn == st.pressed.take() {
                    action = if btn == Some(0) { Action::Share(st.report.clone()) } else { Action::Close };
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    });
    // 放掉借用后再做会重入的事
    match action {
        Action::None => {}
        Action::Close => close(),
        Action::Share(rep) => {
            let ok = copy_image(hwnd, rep.as_ref());
            close();
            match ok {
                Ok(()) => toast::show("已复制", "战报已打码，可直接粘贴"),
                Err(e) => tracing::warn!("复制战报图片失败：{e}"),
            }
        }
    }
    res
}

/// 分享图片：卡片放在页面底色上，四周留 24，2 倍清晰度。
fn render_image(g: &Gfx, rep: Option<&Report>) -> Result<(u32, u32, Vec<u8>)> {
    const PAD: f32 = 24.0;
    const DPI: f32 = 192.0;
    let card = layout(g, rep)?;
    let icons = load_icons(g, &card.apps, (24.0 * DPI / 96.0) as u32);
    gfx::offscreen(g, WIDTH + 2.0 * PAD, card.h + 2.0 * PAD, DPI, |dc| {
        unsafe { dc.Clear(Some(&gfx::rgb(theme::PAGE))) };
        paint(dc, g, &card, &icons, PAD, PAD);
    })
}

/// 把战报图片放进剪贴板（CF_DIB，32 位，从下往上）。
fn copy_image(hwnd: HWND, rep: Option<&Report>) -> Result<()> {
    let g = gfx::get()?;
    let (w, h, px) = render_image(&g, rep)?;
    let header = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: h as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: w * h * 4,
        ..Default::default()
    };
    let hs = std::mem::size_of::<BITMAPINFOHEADER>();
    let stride = (w * 4) as usize;
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, hs + px.len())?;
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(windows::core::Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(&header as *const _ as *const u8, p, hs);
        // DIB 从最下面一行开始存
        for row in 0..h as usize {
            let src = &px[row * stride..(row + 1) * stride];
            let dst = p.add(hs + (h as usize - 1 - row) * stride);
            std::ptr::copy_nonoverlapping(src.as_ptr(), dst, stride);
        }
        let _ = GlobalUnlock(mem);
        OpenClipboard(Some(hwnd))?;
        let _ = EmptyClipboard();
        let r = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(mem.0)));
        let _ = CloseClipboard();
        if let Err(e) = r {
            let _ = GlobalFree(Some(mem));
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod preview {
    //! 把 S4、S5 离屏画成 PNG（target\ui-preview\），对照原型看。手动跑：
    //! cargo test ui_preview -- --ignored
    use super::*;
    use windows::Win32::Graphics::Imaging::{
        GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA, WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, STGM_CREATE, STGM_WRITE};
    use windows::Win32::UI::Shell::SHCreateStreamOnFileW;

    fn save_png(g: &Gfx, path: &str, w: u32, h: u32, px: &[u8]) -> Result<()> {
        unsafe {
            let stream = SHCreateStreamOnFileW(&windows::core::HSTRING::from(path), (STGM_CREATE | STGM_WRITE).0)?;
            let enc = g.wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.unwrap();
            frame.Initialize(None)?;
            frame.SetSize(w, h)?;
            let mut fmt = GUID_WICPixelFormat32bppPBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WritePixels(h, w * 4, px)?;
            frame.Commit()?;
            enc.Commit()?;
        }
        Ok(())
    }

    fn sample() -> Report {
        Report {
            month: 12,
            day: 16,
            duration_ms: 101_000,
            blocked: 3,
            windows: 2,
            icons: 0,
            muted: 2,
            apps: vec![
                BlockedApp::Exe(r"C:\Windows\explorer.exe".into()),
                BlockedApp::SystemToast,
                BlockedApp::Exe(r"C:\Windows\System32\notepad.exe".into()),
            ],
            leaked: 1,
        }
    }

    #[test]
    #[ignore]
    fn ui_preview() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let g = Gfx::new(false).unwrap();
        std::fs::create_dir_all("target/ui-preview").unwrap();
        for (name, rep) in [("report", Some(sample())), ("report-zero", Some(Report::default())), ("report-none", None)]
        {
            // 带阴影的窗口样子，铺在页面底色上
            let card = layout(&g, rep.as_ref()).unwrap();
            let icons = load_icons(&g, &card.apps, 48);
            let (side, top, bottom) = SHADOW_REPORT.margins();
            let mut btns = [
                Button::new(&g, "分享", Some(&icons::SHARE), true).unwrap(),
                Button::new(&g, "关闭", None, false).unwrap(),
            ];
            let total = btns[0].rect.w + 10.0 + btns[1].rect.w;
            let mut bx = side + (WIDTH - total) / 2.0;
            for b in btns.iter_mut() {
                b.rect.x = bx;
                b.rect.y = top + card.h + 16.0;
                bx += b.rect.w + 10.0;
            }
            btns[0].set_hover(true, 0);
            let (w, h, px) = gfx::offscreen(&g, WIDTH + 2.0 * side, top + card.h + bottom, 192.0, |dc| {
                unsafe { dc.Clear(Some(&gfx::rgb(theme::PAGE))) };
                let r = R::new(side, top, WIDTH, card.h);
                gfx::shadow(dc, r, RADIUS, SHADOW_REPORT);
                paint(dc, &g, &card, &icons, side, top);
                for b in &btns {
                    b.draw(dc, &g, 1000);
                }
            })
            .unwrap();
            save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
        }
        let (w, h, px) = render_image(&g, Some(&sample())).unwrap();
        save_png(&g, "target/ui-preview/report-share.png", w, h, &px).unwrap();
        for (i, (title, text)) in
            [("已清场", "2 窗口 · 2 静音"), ("手动清场中", "Ctrl Alt H 恢复"), ("已恢复", "")].iter().enumerate()
        {
            let c = toast::layout(&g, title, text).unwrap();
            let (side, top, bottom) = gfx::SHADOW_TOAST.margins();
            let (w, h, px) = gfx::offscreen(&g, toast::WIDTH + 2.0 * side, top + c.h + bottom, 192.0, |dc| {
                unsafe { dc.Clear(Some(&gfx::rgb(0xDDE4EA))) };
                toast::paint(dc, &g, &c, R::new(side, top, toast::WIDTH, c.h));
            })
            .unwrap();
            save_png(&g, &format!("target/ui-preview/toast-{i}.png"), w, h, &px).unwrap();
        }

        // S2 托盘弹窗（守护中 / 静默保护中 / 已暂停）
        let cfg = crate::store::config::Config::default();
        let pop_cases = [
            (
                "popup-idle",
                crate::core::Snapshot {
                    mode: crate::core::machine::Mode::Idle,
                    protecting: false,
                    paused_left_ms: None,
                },
            ),
            (
                "popup-protecting",
                crate::core::Snapshot {
                    mode: crate::core::machine::Mode::Sharing,
                    protecting: true,
                    paused_left_ms: None,
                },
            ),
            (
                "popup-paused",
                crate::core::Snapshot {
                    mode: crate::core::machine::Mode::Paused,
                    protecting: false,
                    paused_left_ms: Some(45 * 60_000),
                },
            ),
        ];
        for (name, snap) in &pop_cases {
            let (side, top, bottom) = gfx::SHADOW_POPUP.margins();
            let (w, h, px) = gfx::offscreen(
                &g,
                super::super::popup::WIDTH + 2.0 * side,
                top + super::super::popup::HEIGHT + bottom,
                192.0,
                |dc| {
                    unsafe { dc.Clear(Some(&gfx::rgb(0xDDE4EA))) };
                    super::super::popup::paint_preview(
                        dc,
                        &g,
                        snap,
                        &cfg,
                        R::new(side, top, super::super::popup::WIDTH, super::super::popup::HEIGHT),
                    );
                },
            )
            .unwrap();
            save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
        }

        // 托盘右键小菜单
        {
            let (side, top, bottom) = gfx::SHADOW_MENU.margins();
            let (w, h, px) = gfx::offscreen(
                &g,
                super::super::menu::WIDTH + 2.0 * side,
                top + super::super::menu::HEIGHT + bottom,
                192.0,
                |dc| {
                    unsafe { dc.Clear(Some(&gfx::rgb(0xDDE4EA))) };
                    super::super::menu::paint_preview(
                        dc,
                        &g,
                        false,
                        Some(1),
                        R::new(side, top, super::super::menu::WIDTH, super::super::menu::HEIGHT),
                    );
                },
            )
            .unwrap();
            save_png(&g, "target/ui-preview/menu.png", w, h, &px).unwrap();
        }

        // S3 设置窗 6 页
        let base_rules = crate::store::rules::Rules::builtin();
        let mut s3_cfg = cfg.clone();
        s3_cfg.custom_apps.push(crate::store::config::CustomApp {
            name: "记事本".into(),
            exe: "notepad.exe".into(),
            enabled: true,
        });
        let app_icons = super::super::settings::load_app_icons(&g, &base_rules, &s3_cfg, 64);
        let s3_tabs = [
            ("settings-home", super::super::settings_pages::Tab::Home),
            ("settings-black", super::super::settings_pages::Tab::Blacklist),
            ("settings-kw", super::super::settings_pages::Tab::Keywords),
            ("settings-hot", super::super::settings_pages::Tab::Hotkeys),
            ("settings-meet", super::super::settings_pages::Tab::Meetings),
            ("settings-about", super::super::settings_pages::Tab::About),
        ];
        let idle_snap =
            crate::core::Snapshot { mode: crate::core::machine::Mode::Idle, protecting: false, paused_left_ms: None };
        for (name, tab) in s3_tabs {
            let mut toggles = super::super::widgets::ToggleAnims::default();
            let mut scroll = super::super::widgets::ScrollView::default();
            let (w, h, px) = gfx::offscreen(
                &g,
                super::super::settings_pages::WIN_W,
                super::super::settings_pages::WIN_H,
                192.0,
                |dc| {
                    let mut v = super::super::settings_pages::View {
                        tab,
                        snap: &idle_snap,
                        config: &s3_cfg,
                        base_rules: &base_rules,
                        app_icons: &app_icons,
                        toggles: &mut toggles,
                        scroll: &mut scroll,
                        hover: None,
                        kw_editing: false,
                        blacklist_err: None,
                        recording: None,
                        hotkey_err: None,
                        licenses_open: false,
                        mica: false,
                        now: 0,
                    };
                    super::super::settings_pages::paint_window(dc, &g, &mut v);
                },
            )
            .unwrap();
            save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
        }

        // S6 首次引导 3 步
        for (idx, (name, step, trial)) in [
            ("onboarding-1", 0usize, super::super::onboarding::Trial::Waiting),
            ("onboarding-2", 1usize, super::super::onboarding::Trial::Waiting),
            ("onboarding-3", 2usize, super::super::onboarding::Trial::Cleared),
        ]
        .into_iter()
        .enumerate()
        {
            let _ = idx;
            let mut toggles = super::super::widgets::ToggleAnims::default();
            let mut scroll = super::super::widgets::ScrollView::default();
            let (w, h, px) =
                gfx::offscreen(&g, super::super::onboarding::WIN_W, super::super::onboarding::WIN_H, 192.0, |dc| {
                    let mut v = super::super::onboarding::View {
                        step,
                        trial,
                        config: &cfg,
                        base_rules: &base_rules,
                        app_icons: &app_icons,
                        toggles: &mut toggles,
                        scroll: &mut scroll,
                        hover: None,
                        mica: false,
                        now: 0,
                    };
                    super::super::onboarding::paint_window(dc, &g, &mut v);
                })
                .unwrap();
            save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
        }
    }
}

#[cfg(test)]
mod live {
    //! 真窗口跑一遍（DirectComposition、防采集、动画、鼠标穿透）。手动跑：
    //! cargo test ui_live -- --ignored
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};

    #[test]
    #[ignore]
    fn ui_live() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        toast::show("已清场", "2 窗口 · 2 静音");
        show(Some(Report {
            month: 12,
            day: 16,
            duration_ms: 101_000,
            blocked: 3,
            windows: 2,
            muted: 2,
            apps: vec![BlockedApp::Exe(r"C:\Windows\explorer.exe".into()), BlockedApp::SystemToast],
            ..Default::default()
        }));
        let end = win::now_ms() + 12_000;
        let mut msg = MSG::default();
        while win::now_ms() < end {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        close();
        toast::close();
    }
}

#[cfg(test)]
mod live_windows {
    //! 真窗口看 S2 / 右键菜单 / S3 / S6（按 PINGFENG_LIVE 选：popup、menu、settings、onboarding）。手动跑：
    //! PINGFENG_LIVE=settings cargo test ui_live_windows -- --ignored
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};

    use crate::core::Snapshot;
    use crate::core::machine::Mode;
    use crate::store::config::Config;
    use crate::store::rules::Rules;
    use crate::ui::{menu, onboarding, popup, settings};
    use crate::win;

    #[test]
    #[ignore]
    fn ui_live_windows() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let snap = Snapshot { mode: Mode::Idle, protecting: false, paused_left_ms: None };
        let which = std::env::var("PINGFENG_LIVE").unwrap_or_else(|_| "settings".into());
        match which.as_str() {
            "popup" => popup::toggle(snap.clone(), Config::default()),
            "menu" => menu::show(&snap),
            "onboarding" => onboarding::open(Config::default(), Rules::builtin()),
            _ => settings::open(snap.clone(), Config::default(), Rules::builtin()),
        }
        let secs: u64 = std::env::var("PINGFENG_LIVE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
        let end = win::now_ms() + secs * 1000;
        let mut msg = MSG::default();
        while win::now_ms() < end {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        popup::close();
        menu::close();
        settings::close();
        onboarding::close_silent();
    }
}
