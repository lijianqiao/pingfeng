//! S6 首次引导：首次运行时（config.first_run_done == false）显示，三步完成初始配置。
//!
//! 1. 选要藏的程序（隐藏名单内置程序的开关；自己加程序去设置窗「隐藏名单」）
//! 2. 选触发方式（老板键；共享屏幕时自动清场总开关 + 各会议软件开关）
//! 3. 按一次老板键试试（实时感应清场与恢复），提示「浏览器里的敏感标签请单独放一个窗口」和「建议开机启动」
//!
//! - 窗口采用与设置窗相同的普通可激活窗口 + ID2D1HwndRenderTarget，创建后立即设防采集。
//! - 共享开始时自动关闭且不标记 first_run_done，等共享结束后再出现（静默原则）。
//! - 用户点「完成」标记 first_run_done = true、关闭引导并打开设置窗 S3；点右上角关闭仅标记并关闭。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::{ID2D1HwndRenderTarget, ID2D1RenderTarget};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, ScreenToClient};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, HICON, HTCAPTION, HTCLIENT, ICON_BIG,
    ICON_SMALL, IDC_HAND, KillTimer, LoadCursorW, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WM_CLOSE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR,
    WM_SETICON, WM_SIZE, WM_TIMER, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows::core::{PCWSTR, Result, w};
use windows_numerics::Matrix3x2;

use super::gfx::{self, Gfx, R, theme};
use super::icons;
use super::layer;
use super::settings;
use super::settings_pages::draw_app_icon;
use super::tray;
use super::widgets::{self, KEYCAP_H, LIST_ROW_H, ScrollView, TOGGLE_H, TOGGLE_W, ToggleAnims};
use crate::core::Snapshot;
use crate::core::machine::Mode;
use crate::store::config::{Config, Hotkey};
use crate::store::rules::Rules;
use crate::win;

const CLASS: PCWSTR = w!("PingfengOnboarding");
const TIMER_ANIM: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;

pub(super) const WIN_W: f32 = 520.0;
pub(super) const WIN_H: f32 = 488.0;
const TITLE_H: f32 = 40.0;
const FOOTER_H: f32 = 68.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trial {
    Waiting,
    Cleared,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HitTarget {
    Close,
    Prev,
    Next,
    Finish,
    ToggleBuiltin(String),
    ShareAuto,
    ToggleMeeting(String),
    Autostart,
    MiddleDouble,
    Away,
}

pub(super) struct View<'a> {
    pub step: usize,
    pub trial: Trial,
    pub config: &'a Config,
    pub base_rules: &'a Rules,
    pub app_icons: &'a HashMap<String, Option<IWICBitmapSource>>,
    pub toggles: &'a mut ToggleAnims,
    pub scroll: &'a mut ScrollView,
    pub hover: Option<HitTarget>,
    pub mica: bool,
    pub now: u64,
}

struct State {
    hwnd: HWND,
    icon: Option<HICON>,
    dpi: f32,
    mica: bool,
    gfx: Rc<Gfx>,
    rt: ID2D1HwndRenderTarget,
    step: usize,
    trial: Trial,
    config: Config,
    base_rules: Rules,
    app_icons: HashMap<String, Option<IWICBitmapSource>>,
    toggles: ToggleAnims,
    scroll: ScrollView,
    hits: Vec<(R, HitTarget)>,
    hover: Option<HitTarget>,
    pressed: Option<HitTarget>,
    tracking: bool,
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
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
}

pub fn is_open() -> bool {
    STATE.with(|s| s.try_borrow().is_ok_and(|b| b.is_some()))
}

/// 打开首次引导（已打开就激活到前台）。
pub fn open(config: Config, base_rules: Rules) {
    let existing = STATE.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|st| st.hwnd)));
    if let Some(hwnd) = existing {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    match build(config, base_rules) {
        Ok(st) => {
            let hwnd = st.hwnd;
            STATE.with(|s| *s.borrow_mut() = Some(st));
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        Err(e) => {
            tracing::warn!("首次引导打不开：{e}");
            gfx::reset();
        }
    }
}

/// 静默关闭（共享开始或程序退出时调用，不写 first_run_done，下次还会再出）。
pub fn close_silent() {
    let old = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.take()));
    if old.is_some() {
        drop(old);
        gfx::trim();
    }
}

/// 同步配置变更。
pub fn refresh(config: &Config) {
    let hwnd = STATE.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return None };
        let st = b.as_mut()?;
        st.config = config.clone();
        Some(st.hwnd)
    });
    if let Some(h) = hwnd {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

/// 收到 core 新状态快照：在第 3 步感应热键清场和恢复。
pub fn on_state(snap: &Snapshot) {
    let hwnd = STATE.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return None };
        let st = b.as_mut()?;
        if st.step != 2 {
            return None;
        }
        let next = match st.trial {
            Trial::Waiting if snap.mode == Mode::Manual => Trial::Cleared,
            Trial::Cleared if !snap.protecting => Trial::Done,
            other => other,
        };
        if next != st.trial {
            st.trial = next;
            return Some(st.hwnd);
        }
        None
    });
    if let Some(h) = hwnd {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn build(config: Config, base_rules: Rules) -> Result<State> {
    layer::register(CLASS, Some(wndproc));
    let g = gfx::get()?;
    let (work, init_dpi) = layer::popup_monitor(false);
    let k = init_dpi / 96.0;
    let w_px = (WIN_W * k).round() as i32;
    let h_px = (WIN_H * k).round() as i32;
    let x = work.left + ((work.right - work.left) - w_px) / 2;
    let y = work.top + ((work.bottom - work.top) - h_px) / 2;

    let (hwnd, icon, dpi, mica) = unsafe {
        let inst = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_APPWINDOW.0),
            CLASS,
            w!("屏风"),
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
        // 首次引导没有系统 EDIT 子控件，整窗可用云母
        let full = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let mica = layer::apply_window_chrome(hwnd, Some(full));
        let icon = tray::shield_icon(theme::BRAND);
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
    let rt =
        match g.create_hwnd_rt(hwnd, (rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32, dpi, mica)
        {
            Ok(rt) => rt,
            Err(e) => {
                unsafe {
                    if let Some(ic) = icon {
                        let _ = DestroyIcon(ic);
                    }
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
    let app_icons = settings::load_app_icons(&g, &base_rules, &config, (32.0 * dpi / 96.0).round() as u32);

    Ok(State {
        hwnd,
        icon,
        dpi,
        mica,
        gfx: g,
        rt,
        step: 0,
        trial: Trial::Waiting,
        config,
        base_rules,
        app_icons,
        toggles: ToggleAnims::default(),
        scroll: ScrollView::default(),
        hits: Vec::new(),
        hover: None,
        pressed: None,
        tracking: false,
    })
}

pub(super) fn paint_window(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>) -> (Vec<(R, HitTarget)>, bool) {
    let mut hits: Vec<(R, HitTarget)> = Vec::new();
    let mut animating = false;

    unsafe {
        if v.mica {
            rt.Clear(Some(&gfx::rgba(0, 0.0)));
            gfx::fill_rrect(rt, R::new(0.0, 0.0, WIN_W, WIN_H), 0.0, gfx::rgba(theme::SETTINGS_BG, 0.72));
        } else {
            rt.Clear(Some(&gfx::rgb(theme::PAGE)));
        }
    }

    // 标题栏
    g.fill_icon(rt, &icons::SHIELD, (16.0, 12.0), 16.0, theme::BRAND);
    if let Ok(t) = g.text("屏风", 12.0, theme::W_SEMIBOLD, 0.0) {
        gfx::draw_text(rt, &t, 38.0, (TITLE_H - t.h) / 2.0, theme::TEXT2);
    }
    let close_r = R::new(WIN_W - 46.0, 0.0, 46.0, TITLE_H);
    if v.hover == Some(HitTarget::Close) {
        gfx::fill_rrect(rt, close_r, 0.0, gfx::rgba(theme::TEXT1, 0.06));
    }
    g.stroke_icon(rt, &icons::CLOSE, (close_r.x + 17.0, close_r.y + 14.0), 12.0, theme::TEXT1, 1.8);
    hits.push((close_r, HitTarget::Close));

    // 步骤标题
    let x = 28.0;
    let w = WIN_W - 56.0;
    let title = match v.step {
        0 => "选择要藏的程序",
        1 => "选择触发方式",
        _ => "按一次老板键试试",
    };
    let mut content_top = TITLE_H + 6.0;
    if let Ok(t) = g.text(title, 20.0, theme::W_BOLD, 0.0) {
        gfx::draw_text(rt, &t, x, content_top, theme::TEXT1);
        content_top += t.h + 14.0;
    }

    // 内容区（可滚动）
    let body_r = R::new(0.0, content_top, WIN_W, WIN_H - FOOTER_H - content_top);
    v.scroll.view = body_r;
    let scroll_off = v.scroll.offset;
    let mut body_hits: Vec<(R, HitTarget)> = Vec::new();
    let mut end_y = content_top;

    gfx::with_rect_clip(rt, body_r, || {
        let mut old = Matrix3x2::default();
        unsafe {
            rt.GetTransform(&mut old);
            rt.SetTransform(&(Matrix3x2::translation(0.0, -scroll_off) * old));
        }
        let mut y = content_top;
        match v.step {
            0 => {
                for app in &v.base_rules.protected_apps {
                    let r = R::new(x, y, w, LIST_ROW_H);
                    let on = v.config.blacklist.get(&app.id).copied().unwrap_or(app.enabled);
                    let target = HitTarget::ToggleBuiltin(app.id.clone());
                    widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
                    draw_app_icon(
                        rt,
                        g,
                        R::new(r.x + 16.0, r.y + (r.h - 32.0) / 2.0, 32.0, 32.0),
                        v.app_icons.get(&app.id),
                        &icons::APP_WIN,
                    );
                    if let Ok(t) = g.text(&app.name, 14.0, theme::W_REGULAR, 0.0) {
                        gfx::draw_text(rt, &t, r.x + 62.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
                    }
                    let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
                    let (prog, started) = v.toggles.sync(&format!("ob:bl:{}", app.id), on, v.now);
                    animating |= started;
                    widgets::draw_toggle(rt, tr, prog);
                    body_hits.push((r, target));
                    y += LIST_ROW_H + 8.0;
                }
                if let Ok(t) = g.text_wrap(
                    "别的程序（比如游戏）以后在设置的「隐藏名单」里添加，可以直接从打开的窗口里选。",
                    12.0,
                    theme::W_REGULAR,
                    w - 4.0,
                ) {
                    gfx::draw_text(rt, &t, x + 2.0, y + 2.0, theme::TEXT3);
                    y += t.h + 6.0;
                }
            }
            1 => {
                // 老板键（只展示，在设置里改）
                let r = R::new(x, y, w, LIST_ROW_H);
                widgets::draw_list_row(rt, r, None, false);
                g.stroke_icon(rt, &icons::KEYBOARD, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
                if let (Ok(t), Ok(s)) = (
                    g.text("老板键", 14.0, theme::W_REGULAR, 0.0),
                    g.text("随时按一下清场，再按一下恢复", 12.0, theme::W_REGULAR, 0.0),
                ) {
                    let th = t.h + 2.0 + s.h;
                    let ty = r.y + (r.h - th) / 2.0;
                    gfx::draw_text(rt, &t, r.x + 52.0, ty, theme::TEXT1);
                    gfx::draw_text(rt, &s, r.x + 52.0, ty + t.h + 2.0, theme::TEXT3);
                }
                let combo = Hotkey::parse(&v.config.hotkeys.toggle_clear)
                    .map(|k| k.format())
                    .unwrap_or_else(|| v.config.hotkeys.toggle_clear.clone());
                let kw = widgets::measure_keycaps(g, &combo, false);
                widgets::draw_keycaps(rt, g, &combo, r.right() - 16.0 - kw, r.y + (r.h - KEYCAP_H) / 2.0, false, false);
                y += LIST_ROW_H + 8.0;

                // 另外几种触发方式（默认都关；哪个角、离开多久在设置里改）
                let t = &v.config.triggers;
                let away_sub = format!("{} 分钟没碰键盘鼠标就清场", t.away_ms() / 60_000);
                let lines = [
                    (
                        &icons::MOUSE,
                        "双击鼠标中键",
                        "同老板键：清场 / 恢复",
                        t.middle_double,
                        "ob:middle",
                        HitTarget::MiddleDouble,
                    ),
                    (&icons::CLOCK, "离开电脑", away_sub.as_str(), t.away, "ob:away", HitTarget::Away),
                ];
                for (icon, label, sub, on, id, target) in lines {
                    let r = R::new(x, y, w, LIST_ROW_H);
                    widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
                    g.stroke_icon(rt, icon, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
                    if let (Ok(t), Ok(s)) =
                        (g.text(label, 14.0, theme::W_REGULAR, 0.0), g.text(sub, 12.0, theme::W_REGULAR, 0.0))
                    {
                        let th = t.h + 2.0 + s.h;
                        let ty = r.y + (r.h - th) / 2.0;
                        gfx::draw_text(rt, &t, r.x + 52.0, ty, theme::TEXT1);
                        gfx::draw_text(rt, &s, r.x + 52.0, ty + t.h + 2.0, theme::TEXT3);
                    }
                    let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
                    let (prog, started) = v.toggles.sync(id, on, v.now);
                    animating |= started;
                    widgets::draw_toggle(rt, tr, prog);
                    body_hits.push((r, target));
                    y += LIST_ROW_H + 8.0;
                }

                // 共享屏幕时自动清场（总开关）
                let share = v.config.triggers.share_auto;
                let r = R::new(x, y, w, LIST_ROW_H);
                let target = HitTarget::ShareAuto;
                widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
                g.stroke_icon(
                    rt,
                    &icons::SCREEN_SHARE,
                    (r.x + 16.0, r.y + (r.h - 20.0) / 2.0),
                    20.0,
                    theme::TEXT2,
                    1.8,
                );
                if let Ok(t) = g.text("共享屏幕时自动清场", 14.0, theme::W_REGULAR, 0.0) {
                    gfx::draw_text(rt, &t, r.x + 52.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
                }
                let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
                let (prog, started) = v.toggles.sync("ob:share", share, v.now);
                animating |= started;
                widgets::draw_toggle(rt, tr, prog);
                body_hits.push((r, target));
                y += LIST_ROW_H + 8.0;

                for app in &v.base_rules.meeting_apps {
                    let r = R::new(x + 24.0, y, w - 24.0, LIST_ROW_H);
                    let on = v.config.meeting_enabled(&app.id);
                    let target = HitTarget::ToggleMeeting(app.id.clone());
                    widgets::draw_list_row(rt, r, None, share && v.hover.as_ref() == Some(&target));
                    draw_app_icon(
                        rt,
                        g,
                        R::new(r.x + 16.0, r.y + (r.h - 28.0) / 2.0, 28.0, 28.0),
                        v.app_icons.get(&format!("meet:{}", app.id)),
                        &icons::VIDEO,
                    );
                    let mut lr = r.x + 56.0;
                    if let Ok(t) = g.text(&app.name, 14.0, theme::W_REGULAR, 0.0) {
                        let fg = if share { theme::TEXT1 } else { theme::DISABLED };
                        gfx::draw_text(rt, &t, lr, r.y + (r.h - t.h) / 2.0, fg);
                        lr += t.w;
                    }
                    if app.warn_classes.is_empty()
                        && app.start_classes.is_empty()
                        && let Ok(tag) = g.text("待适配", 11.0, theme::W_REGULAR, 0.0)
                    {
                        let pr = R::new(lr + 8.0, r.y + (r.h - (tag.h + 6.0)) / 2.0, tag.w + 14.0, tag.h + 6.0);
                        gfx::fill_rrect(rt, pr, pr.h / 2.0, gfx::rgb(theme::NEUTRAL_TINT));
                        gfx::draw_text(rt, &tag, pr.x + 7.0, pr.y + 3.0, theme::TEXT3);
                    }
                    let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
                    let (prog, started) = v.toggles.sync(&format!("ob:mt:{}", app.id), on, v.now);
                    animating |= started;
                    widgets::draw_toggle(rt, tr, prog);
                    if share {
                        body_hits.push((r, target));
                    } else {
                        gfx::fill_rrect(rt, tr.inflate(1.0), TOGGLE_H / 2.0 + 1.0, gfx::rgba(theme::CARD, 0.6));
                    }
                    y += LIST_ROW_H + 8.0;
                }
            }
            _ => {
                // 第 3 步：热键试按卡片 + 后台标签提示
                let card = R::new(x, y, w, 148.0);
                widgets::draw_list_row(rt, card, None, false);
                let combo = Hotkey::parse(&v.config.hotkeys.toggle_clear)
                    .map(|k| k.format())
                    .unwrap_or_else(|| v.config.hotkeys.toggle_clear.clone());
                let kw = widgets::measure_keycaps(g, &combo, false);
                widgets::draw_keycaps(rt, g, &combo, card.x + (card.w - kw) / 2.0, card.y + 34.0, false, false);

                let status_y = card.y + 34.0 + KEYCAP_H + 22.0;
                match v.trial {
                    Trial::Waiting => {
                        if let Ok(t) = g.text("按一下试试", 14.0, theme::W_REGULAR, 0.0) {
                            gfx::draw_text(rt, &t, card.x + (card.w - t.w) / 2.0, status_y, theme::TEXT2);
                        }
                    }
                    Trial::Cleared => {
                        if let Ok(t) = g.text("好了，再按一次恢复", 14.0, theme::W_SEMIBOLD, 0.0) {
                            let pr =
                                R::new(card.x + (card.w - (t.w + 28.0)) / 2.0, status_y - 6.0, t.w + 28.0, t.h + 12.0);
                            gfx::fill_rrect(rt, pr, pr.h / 2.0, gfx::rgb(theme::BRAND_TINT));
                            gfx::draw_text(rt, &t, pr.x + 14.0, pr.y + 6.0, theme::BRAND_INK);
                        }
                    }
                    Trial::Done => {
                        if let Ok(t) = g.text("好了，以后随时按老板键清场或恢复", 14.0, theme::W_SEMIBOLD, 0.0)
                        {
                            let total = 20.0 + 8.0 + t.w;
                            let pr = R::new(
                                card.x + (card.w - (total + 28.0)) / 2.0,
                                status_y - 6.0,
                                total + 28.0,
                                t.h + 12.0,
                            );
                            gfx::fill_rrect(rt, pr, pr.h / 2.0, gfx::rgb(theme::BRAND_TINT));
                            let ix = pr.x + 14.0;
                            let iy = pr.y + (pr.h - 20.0) / 2.0;
                            g.fill_icon(rt, &icons::SHIELD, (ix, iy), 20.0, theme::BRAND);
                            g.stroke_icon(rt, &icons::CHECK, (ix, iy), 20.0, 0xFFFFFF, 2.2);
                            gfx::draw_text(rt, &t, ix + 28.0, pr.y + 6.0, theme::BRAND_INK);
                        }
                    }
                }
                y += 148.0 + 14.0;

                let tip_r = R::new(x, y, w, 52.0);
                gfx::fill_rrect(rt, tip_r, 10.0, gfx::rgb(theme::TIP_BG));
                gfx::stroke_rrect(rt, tip_r.inflate(-0.5), 9.5, 1.0, gfx::rgb(theme::LINE));
                g.stroke_icon(
                    rt,
                    &icons::INFO,
                    (tip_r.x + 14.0, tip_r.y + (tip_r.h - 18.0) / 2.0),
                    18.0,
                    theme::TEXT2,
                    1.8,
                );
                if let Ok(t) = g.text("浏览器里的敏感标签请单独放一个窗口", 13.0, theme::W_REGULAR, 0.0)
                {
                    gfx::draw_text(rt, &t, tip_r.x + 42.0, tip_r.y + (tip_r.h - t.h) / 2.0, theme::TEXT_TIP);
                }
                y += 52.0 + 8.0;

                // 建议开机启动
                let r = R::new(x, y, w, LIST_ROW_H);
                let target = HitTarget::Autostart;
                widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
                g.stroke_icon(rt, &icons::POWER, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
                if let (Ok(t), Ok(s)) = (
                    g.text("开机启动", 14.0, theme::W_REGULAR, 0.0),
                    g.text("建议打开，开机后老板键就能用", 12.0, theme::W_REGULAR, 0.0),
                ) {
                    let th = t.h + 2.0 + s.h;
                    let ty = r.y + (r.h - th) / 2.0;
                    gfx::draw_text(rt, &t, r.x + 52.0, ty, theme::TEXT1);
                    gfx::draw_text(rt, &s, r.x + 52.0, ty + t.h + 2.0, theme::TEXT3);
                }
                let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
                let (prog, started) = v.toggles.sync("ob:boot", v.config.autostart, v.now);
                animating |= started;
                widgets::draw_toggle(rt, tr, prog);
                body_hits.push((r, target));
                y += LIST_ROW_H;
            }
        }
        end_y = y;
        unsafe {
            rt.SetTransform(&old);
        }
    });

    v.scroll.content_h = (end_y - content_top) + 12.0;
    v.scroll.clamp();
    v.scroll.draw_scrollbar(rt);

    for (r, target) in body_hits {
        let shifted = r.offset(0.0, -scroll_off);
        if shifted.bottom() > body_r.y && shifted.y < body_r.bottom() {
            hits.push((shifted, target));
        }
    }

    // 底部栏：左侧步骤点 + 右侧「上一步」「下一步 / 完成」
    let foot_y = WIN_H - FOOTER_H;
    gfx::draw_line(rt, (0.0, foot_y), (WIN_W, foot_y), 1.0, gfx::rgb(theme::LINE));
    let cy = foot_y + FOOTER_H / 2.0;
    widgets::draw_step_dots(rt, x, cy, v.step, 3);

    let btn_h = 36.0;
    let btn_y = cy - btn_h / 2.0;
    let right_label = if v.step < 2 { "下一步" } else { "完成" };
    let right_target = if v.step < 2 { HitTarget::Next } else { HitTarget::Finish };
    let right_w = 88.0;
    let right_r = R::new(WIN_W - 28.0 - right_w, btn_y, right_w, btn_h);
    draw_action_btn(rt, g, right_r, right_label, true, v.hover.as_ref() == Some(&right_target));
    hits.push((right_r, right_target));

    if v.step > 0 {
        let prev_w = 84.0;
        let prev_r = R::new(right_r.x - 10.0 - prev_w, btn_y, prev_w, btn_h);
        draw_action_btn(rt, g, prev_r, "上一步", false, v.hover == Some(HitTarget::Prev));
        hits.push((prev_r, HitTarget::Prev));
    }

    animating |= v.toggles.animating(v.now);
    (hits, animating)
}

fn draw_action_btn(rt: &ID2D1RenderTarget, g: &Gfx, r: R, label: &str, primary: bool, hover: bool) {
    let (bg, fg, fw) = if primary {
        (theme::BRAND, theme::BRAND_ON, theme::W_BOLD)
    } else {
        (theme::CARD, theme::TEXT1, theme::W_REGULAR)
    };
    gfx::fill_rrect(rt, r, 10.0, gfx::rgb(bg));
    if hover {
        gfx::fill_rrect(rt, r, 10.0, gfx::rgba(theme::TEXT1, if primary { 0.06 } else { 0.04 }));
    }
    if !primary {
        gfx::stroke_rrect(rt, r.inflate(-0.5), 9.5, 1.0, gfx::rgb(theme::BORDER));
    }
    if let Ok(t) = g.text(label, 13.0, fw, 0.0) {
        gfx::draw_text(rt, &t, r.x + (r.w - t.w) / 2.0, r.y + (r.h - t.h) / 2.0, fg);
    }
}

fn render(st: &mut State) -> bool {
    let now = win::now_ms();
    let mut v = View {
        step: st.step,
        trial: st.trial,
        config: &st.config,
        base_rules: &st.base_rules,
        app_icons: &st.app_icons,
        toggles: &mut st.toggles,
        scroll: &mut st.scroll,
        hover: st.hover.clone(),
        mica: st.mica,
        now,
    };
    unsafe {
        st.rt.BeginDraw();
        gfx::begin(&st.rt, st.dpi);
        let (hits, animating) = paint_window(&st.rt, &st.gfx, &mut v);
        let _ = st.rt.EndDraw(None, None);
        st.hits = hits;
        animating
    }
}

fn dip(px: i32, dpi: f32) -> f32 {
    px as f32 * 96.0 / dpi
}

enum Action {
    Invalidate,
    MoveWindow(RECT),
    Dismiss(bool), // true = 打开设置窗 S3
    CommitConfig(Box<Config>),
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(hwnd, msg, wp, lp)));
    match r {
        Ok(Some(v)) => v,
        Ok(None) => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        Err(_) => {
            close_silent();
            LRESULT(0)
        }
    }
}

fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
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
                let animating = render(st);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                    if animating {
                        SetTimer(Some(hwnd), TIMER_ANIM, 16, None);
                    } else {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_ANIM => {
                actions.push(Action::Invalidate);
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
                st.dpi = ((wp.0 & 0xFFFF) as u32).max(96) as f32;
                let suggested = unsafe { *(lp.0 as *const RECT) };
                // SetWindowPos 会同步重入窗口过程，放掉借用后再执行
                actions.push(Action::MoveWindow(suggested));
                actions.push(Action::Invalidate);
                Some(LRESULT(0))
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let (dx, dy) = (dip(pt.x, st.dpi), dip(pt.y, st.dpi));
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
                let h =
                    st.hits.iter().find(|(r, _)| r.contains(dip(x, st.dpi), dip(y, st.dpi))).map(|(_, t)| t.clone());
                if h != st.hover {
                    st.hover = h;
                    actions.push(Action::Invalidate);
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                st.tracking = false;
                if st.hover.is_some() {
                    st.hover = None;
                    actions.push(Action::Invalidate);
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
                st.pressed =
                    st.hits.iter().find(|(r, _)| r.contains(dip(x, st.dpi), dip(y, st.dpi))).map(|(_, t)| t.clone());
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let hit =
                    st.hits.iter().find(|(r, _)| r.contains(dip(x, st.dpi), dip(y, st.dpi))).map(|(_, t)| t.clone());
                if let Some(h) = hit
                    && st.pressed.take().as_ref() == Some(&h)
                {
                    match h {
                        HitTarget::Close => actions.push(Action::Dismiss(false)),
                        HitTarget::Prev => {
                            st.step = st.step.saturating_sub(1);
                            st.scroll.reset();
                            actions.push(Action::Invalidate);
                        }
                        HitTarget::Next => {
                            st.step = (st.step + 1).min(2);
                            st.scroll.reset();
                            actions.push(Action::Invalidate);
                        }
                        HitTarget::Finish => actions.push(Action::Dismiss(true)),
                        HitTarget::ToggleBuiltin(id) => {
                            let def =
                                st.base_rules.protected_apps.iter().find(|a| a.id == id).is_none_or(|a| a.enabled);
                            let cur = st.config.blacklist.get(&id).copied().unwrap_or(def);
                            st.config.blacklist.insert(id, !cur);
                            actions.push(Action::CommitConfig(Box::new(st.config.clone())));
                            actions.push(Action::Invalidate);
                        }
                        HitTarget::ToggleMeeting(id) => {
                            let cur = st.config.meeting_enabled(&id);
                            st.config.meeting_apps.insert(id, !cur);
                            actions.push(Action::CommitConfig(Box::new(st.config.clone())));
                            actions.push(Action::Invalidate);
                        }
                        HitTarget::ShareAuto => {
                            st.config.triggers.share_auto = !st.config.triggers.share_auto;
                            actions.push(Action::CommitConfig(Box::new(st.config.clone())));
                            actions.push(Action::Invalidate);
                        }
                        h @ (HitTarget::MiddleDouble | HitTarget::Away) => {
                            let t = &mut st.config.triggers;
                            match h {
                                HitTarget::MiddleDouble => t.middle_double = !t.middle_double,
                                _ => t.away = !t.away,
                            }
                            actions.push(Action::CommitConfig(Box::new(st.config.clone())));
                            actions.push(Action::Invalidate);
                        }
                        HitTarget::Autostart => {
                            st.config.autostart = !st.config.autostart;
                            actions.push(Action::CommitConfig(Box::new(st.config.clone())));
                            actions.push(Action::Invalidate);
                        }
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                actions.push(Action::Dismiss(false));
                Some(LRESULT(0))
            }
            _ => None,
        }
    });

    for act in actions {
        match act {
            Action::Invalidate => unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            },
            Action::MoveWindow(rect) => unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            },
            Action::CommitConfig(cfg) => super::commit_config(*cfg),
            Action::Dismiss(open_s3) => {
                super::mutate_config(|c| c.first_run_done = true);
                close_silent();
                if open_s3 {
                    super::open_settings();
                }
            }
        }
    }
    res
}
