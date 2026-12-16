//! S4 屏幕提示：右下角的小卡片，停 3.2 秒后淡出。非共享时的清场、恢复、复制战报时出。
//!
//! 样子照原型：300 宽，玻璃底 rgba(252,253,254,.94)，圆角 12，浮层阴影；左边薄荷浅底的盾牌对勾，
//! 右边标题 14 粗体 + 副文 12。鼠标穿透，不抢焦点，防采集。共享开始时由 ui 关掉。

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, KillTimer, SetTimer, WM_TIMER};
use windows::core::{Result, w};

use super::anim::{self, EASE, POP, Tween};
use super::gfx::{self, Gfx, R, SHADOW_TOAST, Text, theme};
use super::icons;
use super::layer::{self, Layer};
use crate::store::config::PopupMonitor;
use crate::win;

const CLASS: windows::core::PCWSTR = w!("PingfengToast");
const TIMER_ANIM: usize = 1;
const TIMER_HOLD: usize = 2;

pub(super) const WIDTH: f32 = 300.0;
const RADIUS: f32 = 12.0;
/// 卡片离工作区右边、下边的距离（原型：右 14，任务栏上方 12）
const RIGHT: f32 = 14.0;
const BOTTOM: f32 = 12.0;
/// 从出现到开始淡出
const POP_MS: u64 = 320;
const FADE_MS: u64 = 450;

enum Phase {
    In(Tween),
    Hold,
    Out(Tween),
}

struct State {
    layer: Layer,
    phase: Phase,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// 立即关掉（共享开始、退出）。
pub fn close() {
    let old = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.take()));
    if old.is_some() {
        drop(old);
        gfx::trim();
    }
}

/// 出一条提示（已有的直接换掉）。text 为空只显示标题。
pub fn show(title: &str, text: &str) {
    close();
    match build(title, text) {
        Ok(st) => STATE.with(|s| *s.borrow_mut() = Some(st)),
        Err(e) => {
            tracing::warn!("屏幕提示出不来：{e}");
            gfx::reset();
        }
    }
}

/// 排好版的提示卡片（DIP）
pub(super) struct Card {
    pub h: f32,
    title: Text,
    text: Option<Text>,
}

/// 排版：内边距 14 16，图标框 36，间距 12，标题和副文间隔 2
pub(super) fn layout(g: &Gfx, title: &str, text: &str) -> Result<Card> {
    let title = g.text(title, 14.0, theme::W_BOLD, 0.0)?;
    let text = if text.is_empty() { None } else { Some(g.text(text, 12.0, theme::W_REGULAR, 0.0)?) };
    let text_h = title.h + text.as_ref().map_or(0.0, |t| 2.0 + t.h);
    Ok(Card { h: 14.0 + text_h.max(36.0) + 14.0, title, text })
}

/// 画卡片（含阴影），card：卡片在画布上的位置
pub(super) fn paint(dc: &ID2D1DeviceContext, g: &Gfx, c: &Card, card: R) {
    gfx::shadow(dc, card, RADIUS, SHADOW_TOAST);
    gfx::fill_rrect(dc, card, RADIUS, gfx::rgba(theme::GLASS, theme::GLASS_ALPHA));
    // 薄荷浅底的盾牌对勾
    let ib = R::new(card.x + 16.0, card.y + (c.h - 36.0) / 2.0, 36.0, 36.0);
    gfx::fill_rrect(dc, ib, 10.0, gfx::rgb(theme::BRAND_TINT));
    g.fill_icon(dc, &icons::SHIELD, (ib.x + 8.0, ib.y + 8.0), 20.0, theme::BRAND);
    g.stroke_icon(dc, &icons::CHECK, (ib.x + 8.0, ib.y + 8.0), 20.0, 0xFFFFFF, 2.2);
    let text_h = c.title.h + c.text.as_ref().map_or(0.0, |t| 2.0 + t.h);
    let tx = ib.right() + 12.0;
    let ty = card.y + (c.h - text_h) / 2.0;
    gfx::draw_text(dc, &c.title, tx, ty, theme::TEXT1);
    if let Some(t) = &c.text {
        gfx::draw_text(dc, t, tx, ty + c.title.h + 2.0, theme::TEXT2);
    }
}

fn build(title: &str, text: &str) -> Result<State> {
    layer::register(CLASS, Some(wndproc));
    let c = layout(&*gfx::get()?, title, text)?;
    let (side, top, bottom) = SHADOW_TOAST.margins();
    let (win_w, win_h) = (WIDTH + 2.0 * side, top + c.h + bottom);
    let card = R::new(side, top, WIDTH, c.h);

    let opts = super::popups();
    let (work, dpi) = layer::popup_monitor(opts.monitor == PopupMonitor::Primary);
    let k = dpi / 96.0;
    let x = work.right - ((RIGHT + WIDTH + side) * k).round() as i32;
    let y = work.bottom - ((BOTTOM + c.h + top) * k).round() as i32;
    let layer = Layer::create(CLASS, x, y, win_w, win_h, dpi, true)?;
    layer.draw(|dc, g| paint(dc, g, &c, card))?;
    layer.look(0.0, 8.0, 0.985)?;
    layer.show();
    unsafe {
        SetTimer(Some(layer.hwnd), TIMER_ANIM, 16, None);
        SetTimer(Some(layer.hwnd), TIMER_HOLD, opts.toast_seconds.max(1) * 1000, None);
    }
    Ok(State { layer, phase: Phase::In(Tween::new(win::now_ms(), POP_MS, POP)) })
}

/// 走一帧动画。返回 false：淡出完了，该关了。
fn step(st: &mut State, now: u64) -> bool {
    match st.phase {
        Phase::In(t) => {
            let v = t.value(now);
            let _ = st.layer.look(v, anim::lerp(8.0, 0.0, v), anim::lerp(0.985, 1.0, v));
            if t.done(now) {
                st.phase = Phase::Hold;
                unsafe {
                    let _ = KillTimer(Some(st.layer.hwnd), TIMER_ANIM);
                }
            }
            true
        }
        Phase::Hold => true,
        Phase::Out(t) => {
            let _ = st.layer.look(1.0 - t.value(now), 0.0, 1.0);
            !t.done(now)
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        let r = std::panic::catch_unwind(|| on_timer(wp.0));
        if r.is_err() {
            close();
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn on_timer(id: usize) {
    let now = win::now_ms();
    let keep = STATE.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return true };
        let Some(st) = b.as_mut() else { return true };
        if id == TIMER_HOLD {
            unsafe {
                let _ = KillTimer(Some(st.layer.hwnd), TIMER_HOLD);
                SetTimer(Some(st.layer.hwnd), TIMER_ANIM, 16, None);
            }
            // 还在弹出就从当前透明度接着淡出
            st.phase = Phase::Out(Tween::new(now, FADE_MS, EASE));
        }
        step(st, now)
    });
    if !keep {
        close();
    }
}
