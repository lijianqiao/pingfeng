//! 托盘右键自绘小菜单：「窗口找回」「游戏模式」（勾选项）「设置」「退出」。
//!
//! 样式与 S2 一致（白底圆角卡片 + 阴影 + 悬停底色），出在鼠标附近、任务栏上方。
//! 点外面 / Esc 关闭；创建后设防采集（WDA_EXCLUDEFROMCAPTURE）。
//! 保护中（非已清场）时「窗口找回」灰掉不可点；共享中正在保护时「游戏模式」灰掉不能勾。

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCLIENT, HTTRANSPARENT, IDC_HAND, KillTimer, LoadCursorW, PostQuitMessage, SetCursor, SetTimer,
    WA_INACTIVE, WM_ACTIVATE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_SETCURSOR,
    WM_TIMER,
};
use windows::core::{Result, w};

use super::anim::{self, POP, Tween};
use super::gfx::{self, Gfx, R, SHADOW_MENU, theme};
use super::icons::{self, Icon};
use super::layer::{self, Layer};
use crate::core::Snapshot;
use crate::core::machine::Mode;

/// 菜单项能不能点、游戏模式勾没勾
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Flags {
    pub recover_disabled: bool,
    pub game: bool,
    pub game_disabled: bool,
}

impl Flags {
    fn of(snap: &Snapshot) -> Flags {
        Flags {
            recover_disabled: snap.protecting && snap.mode != Mode::Manual,
            game: snap.game(),
            game_disabled: snap.locked && !snap.game(),
        }
    }

    fn disabled(&self, i: usize) -> bool {
        (i == 0 && self.recover_disabled) || (i == 1 && self.game_disabled)
    }
}
use crate::win;

const CLASS: windows::core::PCWSTR = w!("PingfengTrayMenu");
const TIMER_ANIM: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const POP_MS: u64 = 200;

pub(super) const WIDTH: f32 = 152.0;
pub(super) const HEIGHT: f32 = 169.0;
const RADIUS: f32 = 12.0;

struct Layout {
    card: R,
    items: [R; 4],
    sep_y: f32,
}

impl Layout {
    fn at(card: R) -> Layout {
        let (ox, oy) = (card.x, card.y);
        let iw = WIDTH - 12.0;
        let r0 = R::new(ox + 6.0, oy + 6.0, iw, 36.0);
        let r1 = R::new(ox + 6.0, oy + 44.0, iw, 36.0);
        let sep_y = oy + 84.5;
        let r2 = R::new(ox + 6.0, oy + 89.0, iw, 36.0);
        let r3 = R::new(ox + 6.0, oy + 127.0, iw, 36.0);
        Layout { card, items: [r0, r1, r2, r3], sep_y }
    }

    fn hit(&self, x: f32, y: f32, flags: Flags) -> Option<usize> {
        self.items.iter().position(|r| r.contains(x, y)).filter(|&i| !flags.disabled(i))
    }
}

struct State {
    layer: Layer,
    layout: Layout,
    flags: Flags,
    pop: Option<Tween>,
    hover: Option<usize>,
    pressed: Option<usize>,
    tracking: bool,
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

pub fn show(snap: &Snapshot) {
    super::popup::close();
    close();
    match build(Flags::of(snap)) {
        Ok(st) => STATE.with(|s| *s.borrow_mut() = Some(st)),
        Err(e) => {
            tracing::warn!("托盘右键菜单打不开：{e}");
            gfx::reset();
        }
    }
}

/// core 状态变了：菜单开着就更新能不能点、勾没勾。
pub fn refresh(snap: &Snapshot) {
    STATE.with(|s| {
        if let Ok(mut b) = s.try_borrow_mut()
            && let Some(st) = b.as_mut()
        {
            let f = Flags::of(snap);
            if f != st.flags {
                st.flags = f;
                if st.hover.is_some_and(|i| f.disabled(i)) {
                    st.hover = None;
                }
                let _ = redraw(st);
            }
        }
    });
}

fn build(flags: Flags) -> Result<State> {
    layer::register(CLASS, Some(wndproc));
    let (side, top, bottom) = SHADOW_MENU.margins();
    let (win_w, win_h) = (WIDTH + 2.0 * side, top + HEIGHT + bottom);
    let (x, y, dpi) = layer::tray_anchor(WIDTH, HEIGHT, side, top);
    let layer = Layer::create_active(CLASS, x, y, win_w, win_h, dpi)?;
    let layout = Layout::at(R::new(side, top, WIDTH, HEIGHT));
    let now = win::now_ms();
    let st = State {
        layer,
        layout,
        flags,
        pop: Some(Tween::new(now, POP_MS, POP)),
        hover: None,
        pressed: None,
        tracking: false,
    };
    redraw(&st)?;
    st.layer.look(0.0, 6.0, 0.985)?;
    st.layer.show_active();
    unsafe {
        SetTimer(Some(st.layer.hwnd), TIMER_ANIM, 16, None);
    }
    Ok(st)
}

fn paint(dc: &ID2D1DeviceContext, g: &Gfx, layout: &Layout, flags: Flags, hover: Option<usize>) {
    gfx::shadow(dc, layout.card, RADIUS, SHADOW_MENU);
    gfx::fill_rrect(dc, layout.card, RADIUS, gfx::rgba(theme::POPUP_GLASS, theme::GLASS_ALPHA));

    let defs: [(&Icon, &str); 4] = [
        (&icons::REFRESH, "窗口找回"),
        (&icons::GAMEPAD, "游戏模式"),
        (&icons::SLIDERS, "设置"),
        (&icons::LOGOUT, "退出"),
    ];
    for (i, ((icon, label), &r)) in defs.iter().zip(&layout.items).enumerate() {
        let disabled = &flags.disabled(i);
        if !disabled && hover == Some(i) {
            gfx::fill_rrect(dc, r, 8.0, gfx::rgba(theme::TEXT1, 0.05));
        }
        let (ic, fg) = if *disabled { (theme::DISABLED, theme::DISABLED) } else { (theme::TEXT2, theme::TEXT1) };
        g.stroke_icon(dc, icon, (r.x + 12.0, r.y + (r.h - 16.0) / 2.0), 16.0, ic, 1.9);
        if let Ok(t) = g.text(label, 13.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(dc, &t, r.x + 12.0 + 16.0 + 10.0, r.y + (r.h - t.h) / 2.0, fg);
        }
        if i == 1 && flags.game {
            let c = if *disabled { theme::DISABLED } else { theme::BRAND };
            g.stroke_icon(dc, &icons::TICK, (r.right() - 12.0 - 14.0, r.y + (r.h - 14.0) / 2.0), 14.0, c, 2.2);
        }
    }
    gfx::draw_line(
        dc,
        (layout.card.x + 12.0, layout.sep_y),
        (layout.card.right() - 12.0, layout.sep_y),
        1.0,
        gfx::rgb(theme::LINE),
    );
}

fn redraw(st: &State) -> Result<()> {
    st.layer.draw(|dc, g| paint(dc, g, &st.layout, st.flags, st.hover))
}

enum Action {
    None,
    Close,
    Recover,
    Game,
    Settings,
    Quit,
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
            WM_TIMER if wp.0 == TIMER_ANIM => {
                if let Some(t) = st.pop {
                    let v = t.value(now);
                    let _ = st.layer.look(v, anim::lerp(6.0, 0.0, v), anim::lerp(0.985, 1.0, v));
                    if t.done(now) {
                        st.pop = None;
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                        }
                    }
                }
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) == WA_INACTIVE as usize {
                    action = Action::Close;
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                if wp.0 == VK_ESCAPE.0 as usize {
                    action = Action::Close;
                }
                Some(LRESULT(0))
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let inside = st.layout.card.contains(st.layer.dip(pt.x), st.layer.dip(pt.y));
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
                let hit = st.layout.hit(st.layer.dip(x), st.layer.dip(y), st.flags);
                if hit != st.hover {
                    st.hover = hit;
                    let _ = redraw(st);
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                st.tracking = false;
                st.hover = None;
                st.pressed = None;
                let _ = redraw(st);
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
                st.pressed = st.layout.hit(st.layer.dip(x), st.layer.dip(y), st.flags);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let hit = st.layout.hit(st.layer.dip(x), st.layer.dip(y), st.flags);
                if let Some(idx) = hit
                    && st.pressed.take() == Some(idx)
                {
                    action = match idx {
                        0 => Action::Recover,
                        1 => Action::Game,
                        2 => Action::Settings,
                        _ => Action::Quit,
                    };
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    });

    match action {
        Action::None => {}
        Action::Close => close(),
        Action::Recover => {
            close();
            super::send_recover();
        }
        Action::Game => {
            close();
            super::toggle_game_mode();
        }
        Action::Settings => {
            close();
            super::open_settings();
        }
        Action::Quit => {
            close();
            unsafe { PostQuitMessage(0) };
        }
    }
    res
}

/// 离屏预览（ui_preview 测试用）。
#[cfg(test)]
pub(super) fn paint_preview(dc: &ID2D1DeviceContext, g: &Gfx, flags: Flags, hover: Option<usize>, card: R) {
    let layout = Layout::at(card);
    paint(dc, g, &layout, flags, hover);
}
