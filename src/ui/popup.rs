//! S2 托盘弹窗：左键点托盘图标打开，再点一次、点外面或按 Esc 关闭。
//!
//! - 320 宽，贴在任务栏内侧、托盘图标上方，边缘自动收进工作区。
//! - 头部：状态盾牌块 + 状态词 + 「屏风」+ 齿轮按钮（打开 S3）。
//! - 四块 64px 高快捷开关（共享 / 通知 / 声音 / 图标，开 = 薄荷绿实底，带颜色过渡）。
//!   「共享」是共享屏幕时自动清场的总开关。
//! - 主按钮：「立即清场」/「恢复窗口」+ 右侧老板键键标；共享中正在保护时、游戏模式下灰掉不可点。
//! - 底部：「窗口找回」/「游戏模式」（勾选，和托盘右键菜单那一项是同一个开关；共享中正在保护时不能勾）。
//! - 弹窗开着时收到 core 新状态会实时刷新；共享开始那一刻由 ui 自动关掉（静默原则）。

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCLIENT, HTTRANSPARENT, IDC_HAND, KillTimer, LoadCursorW, SetCursor, SetTimer, WA_INACTIVE,
    WM_ACTIVATE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_SETCURSOR, WM_TIMER,
};
use windows::core::{Result, w};

use super::anim::{self, POP, Tween};
use super::gfx::{self, Gfx, R, SHADOW_POPUP, theme};
use super::icons;
use super::layer::{self, Layer};
use super::widgets::QuickTile;
use crate::core::Snapshot;
use crate::core::machine::{Input, Mode};
use crate::store::config::{Config, Hotkey};
use crate::win;

const CLASS: windows::core::PCWSTR = w!("PingfengTrayPopup");
const TIMER_ANIM: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const POP_MS: u64 = 320;

pub(super) const WIDTH: f32 = 320.0;
pub(super) const HEIGHT: f32 = 258.0;
const RADIUS: f32 = 14.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Settings,
    Tile(usize),
    Primary,
    Recover,
    Game,
}

struct Layout {
    card: R,
    settings: R,
    tiles: [R; 4],
    primary: R,
    recover: R,
    game: R,
}

impl Layout {
    fn at(card: R) -> Layout {
        let (ox, oy) = (card.x, card.y);
        let settings = R::new(ox + WIDTH - 16.0 - 34.0, oy + 20.0, 34.0, 34.0);
        let tile_w = (WIDTH - 32.0 - 24.0) / 4.0;
        let mut tiles = [R::default(); 4];
        for (i, slot) in tiles.iter_mut().enumerate() {
            *slot = R::new(ox + 16.0 + i as f32 * (tile_w + 8.0), oy + 72.0, tile_w, QuickTile::H);
        }
        let primary = R::new(ox + 16.0, oy + 148.0, WIDTH - 32.0, 42.0);
        let foot_w = (WIDTH - 12.0 - 4.0) / 2.0;
        let recover = R::new(ox + 6.0, oy + 212.0, foot_w, 40.0);
        let game = R::new(ox + 6.0 + foot_w + 4.0, oy + 212.0, foot_w, 40.0);
        Layout { card, settings, tiles, primary, recover, game }
    }

    fn hit(&self, x: f32, y: f32, snap: &Snapshot) -> (bool, Option<Hit>) {
        if !self.card.contains(x, y) {
            return (false, None);
        }
        if self.settings.contains(x, y) {
            return (true, Some(Hit::Settings));
        }
        for (i, r) in self.tiles.iter().enumerate() {
            if r.contains(x, y) {
                return (true, Some(Hit::Tile(i)));
            }
        }
        if self.primary.contains(x, y) {
            return (true, (!primary_locked(snap)).then_some(Hit::Primary));
        }
        if self.recover.contains(x, y) {
            return (true, (!recover_disabled(snap)).then_some(Hit::Recover));
        }
        if self.game.contains(x, y) {
            return (true, (!game_disabled(snap)).then_some(Hit::Game));
        }
        (true, None)
    }
}

struct State {
    layer: Layer,
    layout: Layout,
    snap: Snapshot,
    config: Config,
    tiles: [QuickTile; 4],
    pop: Option<Tween>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    tracking: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// 因失活关闭的时刻：点托盘图标本身会先触发 WA_INACTIVE 再发 NIN_SELECT，250ms 内不再重新弹开
    static DEACTIVATED_AT: Cell<u64> = const { Cell::new(0) };
}

pub fn is_open() -> bool {
    STATE.with(|s| s.try_borrow().is_ok_and(|b| b.is_some()))
}

pub fn close() {
    let old = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.take()));
    if old.is_some() {
        drop(old);
        gfx::trim();
    }
}

/// 左键点托盘图标：开着就关，关着就开（规避点托盘导致先失活再弹开的双重抖动）。
pub fn toggle(snap: Snapshot, config: Config) {
    if is_open() {
        close();
        return;
    }
    let now = win::now_ms();
    if now.saturating_sub(DEACTIVATED_AT.get()) < 250 {
        return;
    }
    super::menu::close();
    match build(snap, config) {
        Ok(st) => STATE.with(|s| *s.borrow_mut() = Some(st)),
        Err(e) => {
            tracing::warn!("托盘弹窗打不开：{e}");
            gfx::reset();
        }
    }
}

/// 弹窗开着时同步最新状态和配置并立即重画。
pub fn refresh(snap: &Snapshot, config: &Config) {
    let now = win::now_ms();
    STATE.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return };
        let Some(st) = b.as_mut() else { return };
        st.snap = snap.clone();
        st.config = config.clone();
        let vals = tile_states(snap, config);
        let mut animating = false;
        for (tile, on) in st.tiles.iter_mut().zip(vals) {
            animating |= tile.set_on(on, now);
        }
        if animating {
            unsafe {
                SetTimer(Some(st.layer.hwnd), TIMER_ANIM, 16, None);
            }
        }
        let _ = redraw(st, now);
    });
}

fn tile_states(_snap: &Snapshot, config: &Config) -> [bool; 4] {
    [
        config.triggers.share_auto,
        config.features.mute_notifications,
        config.features.mute_apps,
        config.features.hide_desktop_icons,
    ]
}

fn make_tiles(snap: &Snapshot, config: &Config, rects: [R; 4]) -> [QuickTile; 4] {
    let vals = tile_states(snap, config);
    let mut tiles = [
        QuickTile::new(&icons::SCREEN_SHARE, "共享", vals[0]),
        QuickTile::new(&icons::BELL, "通知", vals[1]),
        QuickTile::new(&icons::MUTE, "声音", vals[2]),
        QuickTile::new(&icons::MONITOR, "图标", vals[3]),
    ];
    for (t, r) in tiles.iter_mut().zip(rects) {
        t.rect = r;
    }
    tiles
}

fn primary_locked(snap: &Snapshot) -> bool {
    snap.locked || snap.game()
}

/// 「窗口找回」：保护中（已清场除外）不可点
fn recover_disabled(snap: &Snapshot) -> bool {
    snap.protecting && snap.mode != Mode::Manual
}

/// 「游戏模式」：共享中正在保护时不能勾
fn game_disabled(snap: &Snapshot) -> bool {
    snap.locked && !snap.game()
}

fn build(snap: Snapshot, config: Config) -> Result<State> {
    layer::register(CLASS, Some(wndproc));
    let (side, top, bottom) = SHADOW_POPUP.margins();
    let (win_w, win_h) = (WIDTH + 2.0 * side, top + HEIGHT + bottom);
    let (x, y, dpi) = layer::tray_anchor(WIDTH, HEIGHT, side, top);
    let layer = Layer::create_active(CLASS, x, y, win_w, win_h, dpi)?;
    let layout = Layout::at(R::new(side, top, WIDTH, HEIGHT));
    let tiles = make_tiles(&snap, &config, layout.tiles);
    let now = win::now_ms();
    let st = State {
        layer,
        layout,
        snap,
        config,
        tiles,
        pop: Some(Tween::new(now, POP_MS, POP)),
        hover: None,
        pressed: None,
        tracking: false,
    };
    redraw(&st, now)?;
    st.layer.look(0.0, 8.0, 0.985)?;
    st.layer.show_active();
    unsafe {
        SetTimer(Some(st.layer.hwnd), TIMER_ANIM, 16, None);
    }
    Ok(st)
}

struct PaintCtx<'a> {
    layout: &'a Layout,
    snap: &'a Snapshot,
    config: &'a Config,
    tiles: &'a [QuickTile; 4],
    hover: Option<Hit>,
    now: u64,
}

fn paint(dc: &ID2D1DeviceContext, g: &Gfx, ctx: &PaintCtx<'_>) {
    let (layout, snap, config, tiles, hover, now) = (ctx.layout, ctx.snap, ctx.config, ctx.tiles, ctx.hover, ctx.now);
    let card = layout.card;
    let (ox, oy) = (card.x, card.y);
    gfx::shadow(dc, card, RADIUS, SHADOW_POPUP);
    gfx::fill_rrect(dc, card, RADIUS, gfx::rgba(theme::POPUP_GLASS, theme::GLASS_ALPHA));

    // 头部：42×42 盾牌状态块 + 状态词 + 副标题 + 齿轮按钮
    let (tint, shield_color) = match snap.mode {
        Mode::Game => (theme::NEUTRAL_TINT, theme::DISABLED),
        Mode::Unguarded => (theme::DANGER_BG, theme::DANGER_FG),
        _ => (theme::BRAND_TINT, theme::BRAND),
    };
    let ib = R::new(ox + 16.0, oy + 16.0, 42.0, 42.0);
    gfx::fill_rrect(dc, ib, 12.0, gfx::rgb(tint));
    g.fill_icon(dc, &icons::SHIELD, (ib.x + 10.0, ib.y + 10.0), 22.0, shield_color);

    if let (Ok(title), Ok(sub)) =
        (g.text(snap.status_word(), 15.0, theme::W_BOLD, 0.0), g.text("屏风", 12.0, theme::W_REGULAR, 0.0))
    {
        let th = title.h + 2.0 + sub.h;
        let ty = ib.y + (ib.h - th) / 2.0;
        gfx::draw_text(dc, &title, ib.right() + 12.0, ty, theme::TEXT1);
        gfx::draw_text(dc, &sub, ib.right() + 12.0, ty + title.h + 2.0, theme::TEXT3);
    }

    if hover == Some(Hit::Settings) {
        gfx::fill_rrect(dc, layout.settings, 8.0, gfx::rgba(theme::TEXT1, 0.05));
    }
    g.stroke_icon(dc, &icons::SLIDERS, (layout.settings.x + 8.0, layout.settings.y + 8.0), 18.0, theme::TEXT2, 1.8);

    // 四个快捷开关块
    for (i, tile) in tiles.iter().enumerate() {
        tile.draw(dc, g, now, hover == Some(Hit::Tile(i)));
    }

    // 主按钮（立即清场 / 恢复窗口 + 热键标签）
    let locked = primary_locked(snap);
    let pr = layout.primary;
    let (bg, fg, badge_bg) = if locked {
        (gfx::rgb(theme::LINE), theme::DISABLED, gfx::rgba(theme::CARD, 0.45))
    } else {
        (gfx::rgb(theme::BRAND), theme::BRAND_ON, gfx::rgba(theme::CARD, 0.45))
    };
    gfx::fill_rrect(dc, pr, 10.0, bg);
    if !locked && hover == Some(Hit::Primary) {
        gfx::fill_rrect(dc, pr, 10.0, gfx::rgba(theme::TEXT1, 0.06));
    }
    let label = if snap.protecting { "恢复窗口" } else { "立即清场" };
    if let Ok(t) = g.text(label, 14.0, theme::W_BOLD, 0.0) {
        gfx::draw_text(dc, &t, pr.x + 14.0, pr.y + (pr.h - t.h) / 2.0, fg);
    }
    let hk = Hotkey::parse(&config.hotkeys.toggle_clear)
        .map(|k| k.format().replace('+', " "))
        .unwrap_or_else(|| config.hotkeys.toggle_clear.replace('+', " "));
    if let Ok(t) = g.text(&hk, 11.0, theme::W_SEMIBOLD, 0.0) {
        let bw = t.w + 12.0;
        let bh = t.h + 4.0;
        let br = R::new(pr.right() - 14.0 - bw, pr.y + (pr.h - bh) / 2.0, bw, bh);
        gfx::fill_rrect(dc, br, 5.0, badge_bg);
        gfx::draw_text(dc, &t, br.x + 6.0, br.y + 2.0, fg);
    }

    // 底部分割线 + 「窗口找回」「游戏模式」
    gfx::draw_line(dc, (ox, oy + 206.5), (ox + WIDTH, oy + 206.5), 1.0, gfx::rgb(theme::LINE));
    let rd = recover_disabled(snap);
    let recover = FooterBtn { icon: &icons::REFRESH, label: "窗口找回", check: None, disabled: rd };
    draw_footer_btn(dc, g, layout.recover, recover, hover == Some(Hit::Recover));
    let gd = game_disabled(snap);
    let game = FooterBtn { icon: &icons::GAMEPAD, label: "游戏模式", check: Some(snap.game()), disabled: gd };
    draw_footer_btn(dc, g, layout.game, game, hover == Some(Hit::Game));
}

/// 底部按钮
struct FooterBtn<'a> {
    icon: &'a icons::Icon,
    label: &'a str,
    /// 勾选项的勾选状态（画一个小勾选框）；None：普通按钮
    check: Option<bool>,
    disabled: bool,
}

fn draw_footer_btn(dc: &ID2D1DeviceContext, g: &Gfx, r: R, b: FooterBtn<'_>, hover: bool) {
    let FooterBtn { icon, label, check, disabled } = b;
    if hover && !disabled {
        gfx::fill_rrect(dc, r, 8.0, gfx::rgba(theme::TEXT1, 0.05));
    }
    let Ok(t) = g.text(label, 13.0, theme::W_REGULAR, 0.0) else { return };
    let (ic, fg) = if disabled { (theme::DISABLED, theme::DISABLED) } else { (theme::TEXT2, theme::TEXT1) };
    let box_w = if check.is_some() { 14.0 + 8.0 } else { 0.0 };
    let total = box_w + 16.0 + 6.0 + t.w;
    let mut x = r.x + (r.w - total) / 2.0;
    if let Some(on) = check {
        super::widgets::draw_checkbox(dc, g, R::new(x, r.y + (r.h - 14.0) / 2.0, 14.0, 14.0), on, disabled);
        x += box_w;
    }
    g.stroke_icon(dc, icon, (x, r.y + (r.h - 16.0) / 2.0), 16.0, ic, 2.0);
    gfx::draw_text(dc, &t, x + 22.0, r.y + (r.h - t.h) / 2.0, fg);
}

fn redraw(st: &State, now: u64) -> Result<()> {
    let ctx =
        PaintCtx { layout: &st.layout, snap: &st.snap, config: &st.config, tiles: &st.tiles, hover: st.hover, now };
    st.layer.draw(|dc, g| paint(dc, g, &ctx))
}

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
    let mut tiles_anim = false;
    for tile in &mut st.tiles {
        tiles_anim |= tile.anim.animating(now);
    }
    if tiles_anim {
        let _ = redraw(st, now);
    }
    more || tiles_anim
}

enum Action {
    None,
    Close,
    Settings,
    Recover,
    Game,
    Input(Input),
    ToggleFeature(usize),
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
                if !step(st, now) {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    }
                }
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) == WA_INACTIVE as usize {
                    DEACTIVATED_AT.set(now);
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
                let (_, hit) = st.layout.hit(st.layer.dip(x), st.layer.dip(y), &st.snap);
                if hit != st.hover {
                    st.hover = hit;
                    let _ = redraw(st, now);
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                st.tracking = false;
                st.hover = None;
                st.pressed = None;
                let _ = redraw(st, now);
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
                st.pressed = st.layout.hit(st.layer.dip(x), st.layer.dip(y), &st.snap).1;
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let hit = st.layout.hit(st.layer.dip(x), st.layer.dip(y), &st.snap).1;
                if let Some(h) = hit
                    && st.pressed.take() == Some(h)
                {
                    action = match h {
                        Hit::Settings => Action::Settings,
                        Hit::Tile(i) => Action::ToggleFeature(i),
                        Hit::Primary => Action::Input(Input::ToggleClear),
                        Hit::Recover => Action::Recover,
                        Hit::Game => Action::Game,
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
        Action::Settings => {
            close();
            super::open_settings();
        }
        Action::Recover => {
            close();
            super::send_recover();
        }
        Action::Game => super::toggle_game_mode(),
        Action::Input(input) => {
            let should_close = input == Input::ToggleClear;
            super::send_input(input);
            if should_close {
                close();
            }
        }
        Action::ToggleFeature(i) => {
            super::mutate_config(|c| match i {
                0 => c.triggers.share_auto = !c.triggers.share_auto,
                1 => c.features.mute_notifications = !c.features.mute_notifications,
                2 => c.features.mute_apps = !c.features.mute_apps,
                3 => c.features.hide_desktop_icons = !c.features.hide_desktop_icons,
                _ => {}
            });
        }
    }
    res
}

/// 离屏预览（ui_preview 测试用）。
#[cfg(test)]
pub(super) fn paint_preview(dc: &ID2D1DeviceContext, g: &Gfx, snap: &Snapshot, config: &Config, card: R) {
    let layout = Layout::at(card);
    let tiles = make_tiles(snap, config, layout.tiles);
    let ctx = PaintCtx { layout: &layout, snap, config, tiles: &tiles, hover: None, now: 0 };
    paint(dc, g, &ctx);
}
