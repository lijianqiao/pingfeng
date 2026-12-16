//! S3 设置窗 5 个页面（概览、隐藏名单、标题关键词、触发方式、关于）的排版、绘制和点击区域计算。
//!
//! 画一页只依赖 `&ID2D1RenderTarget` 和 `&Gfx`，真实窗口（ID2D1HwndRenderTarget）与
//! 离屏预览（WIC + ID2D1DeviceContext）共用同一套函数。

use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows_numerics::Matrix3x2;

use super::gfx::{self, Gfx, R, theme};
use super::icons::{self, Icon};
use super::widgets::{self, KEYCAP_H, LIST_ROW_H, NAV_ITEM_H, PILL_H, ScrollView, TOGGLE_H, TOGGLE_W, ToggleAnims};
use crate::core::Snapshot;
use crate::core::machine::Mode;
use crate::store::config::{AWAY_MINUTES, Config, Hotkey};
use crate::store::rules::Rules;

pub const WIN_W: f32 = 820.0;
pub const WIN_H: f32 = 580.0;
pub const TITLE_H: f32 = 40.0;
pub const SIDEBAR_W: f32 = 210.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Home,
    Blacklist,
    Keywords,
    Triggers,
    About,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    Close,
    Tab(Tab),
    // 概览页开关
    FeatNotif,
    /// 系统通知横幅：false 全部藏 / true 只藏勾选的
    ToastOnly(bool),
    /// 「只藏勾选的」列表里勾 / 取消一个程序
    ToastApp(String),
    FeatAudio,
    FeatMedia,
    FeatIcons,
    FeatTray,
    Autostart,
    /// 「清场后切到」：打开窗口选择框
    SwitchTo,
    // 隐藏名单
    ToggleBuiltin(String),
    FamilyBuiltin(String),
    ToggleCustom(usize),
    FamilyCustom(usize),
    RemoveCustom(usize),
    AddApp,
    AddFromWindows,
    AddExe,
    // 标题关键词
    HideAllBrowsers,
    RemoveKeyword(usize),
    StartKeywordInput,
    // 触发方式
    RecordHotkey,
    MiddleDouble,
    Away,
    AwayMinutes(u32),
    ShareAuto,
    ToggleMeeting(String),
    // 关于
    CheckUpdate,
    Feedback,
    ToggleLicenses,
}

pub struct FrameOut {
    pub hits: Vec<(R, HitTarget)>,
    /// 关键词输入框（系统 EDIT）在窗口 DIP 坐标系里的位置（仅在编辑态且可见时非 None）
    pub kw_edit_rect: Option<R>,
    /// 动画还没走完，需要保持定时器
    pub animating: bool,
}

/// 标题关键词页的实时预览：最前面的窗口标题，和它现在会不会被藏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KwPreview {
    pub title: String,
    pub hide: bool,
}

/// 绘制设置窗所需的状态视图（窗口和离屏预览共用）。
pub struct View<'a> {
    pub tab: Tab,
    pub snap: &'a Snapshot,
    pub config: &'a Config,
    pub base_rules: &'a Rules,
    pub app_icons: &'a HashMap<String, Option<IWICBitmapSource>>,
    pub toggles: &'a mut ToggleAnims,
    pub scroll: &'a mut ScrollView,
    pub hover: Option<HitTarget>,
    pub kw_editing: bool,
    /// 隐藏名单页「＋ 添加程序」展开了两个选项
    pub add_open: bool,
    pub blacklist_err: Option<&'a str>,
    /// 实时预览；None：现在没有可看的窗口
    pub kw_preview: Option<&'a KwPreview>,
    /// 正以管理员身份运行、屏风藏不了的名单程序 id
    pub elevated: &'a [String],
    /// 通知中心里现有通知的来源程序（「只藏勾选的」列表）
    pub toast_senders: &'a [String],
    pub recording: bool,
    pub hotkey_err: Option<&'a str>,
    pub licenses_open: bool,
    pub mica: bool,
    pub now: u64,
}

/// 直接依赖的开源许可清单（对照 Cargo.toml）。
const LICENSES: &[(&str, &str)] = &[
    ("anyhow", "MIT OR Apache-2.0"),
    ("crossbeam-channel", "MIT OR Apache-2.0"),
    ("serde", "MIT OR Apache-2.0"),
    ("serde_json", "MIT OR Apache-2.0"),
    ("thiserror", "MIT OR Apache-2.0"),
    ("tracing", "MIT"),
    ("tracing-appender", "MIT"),
    ("tracing-subscriber", "MIT"),
    ("windows / windows-core / windows-numerics", "MIT OR Apache-2.0"),
];

/// 老板键的显示写法：「Ctrl+Alt+H」→「Ctrl Alt H」
pub fn hotkey_label(raw: &str) -> String {
    Hotkey::parse(raw).map(|k| k.format()).unwrap_or_else(|| raw.to_string()).replace('+', " ")
}

pub fn paint_window(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>) -> FrameOut {
    let mut hits: Vec<(R, HitTarget)> = Vec::new();
    let mut animating = false;

    // 背景：Win11 云母时标题栏和左侧栏透明/轻透，右侧内容区纯色（保证 EDIT 控件文字清晰不发虚）
    unsafe {
        if v.mica {
            rt.Clear(Some(&gfx::rgba(0, 0.0)));
            gfx::fill_rrect(rt, R::new(0.0, 0.0, WIN_W, TITLE_H), 0.0, gfx::rgba(theme::SETTINGS_BG, 0.55));
            gfx::fill_rrect(
                rt,
                R::new(0.0, TITLE_H, SIDEBAR_W, WIN_H - TITLE_H),
                0.0,
                gfx::rgba(theme::SETTINGS_BG, 0.55),
            );
        } else {
            rt.Clear(Some(&gfx::rgb(theme::PAGE)));
        }
        gfx::fill_rrect(
            rt,
            R::new(SIDEBAR_W, TITLE_H, WIN_W - SIDEBAR_W, WIN_H - TITLE_H),
            0.0,
            gfx::rgb(theme::SETTINGS_BG),
        );
    }

    // 标题栏（高 40）
    if let Ok(t) = g.text("屏风 设置", 12.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, 16.0, (TITLE_H - t.h) / 2.0, theme::TEXT2);
    }
    let close_r = R::new(WIN_W - 46.0, 0.0, 46.0, TITLE_H);
    if v.hover == Some(HitTarget::Close) {
        gfx::fill_rrect(rt, close_r, 0.0, gfx::rgba(theme::TEXT1, 0.06));
    }
    g.stroke_icon(rt, &icons::CLOSE, (close_r.x + 17.0, close_r.y + 14.0), 12.0, theme::TEXT1, 1.8);
    hits.push((close_r, HitTarget::Close));

    // 左侧栏（宽 210）
    paint_sidebar(rt, g, v, &mut hits);

    // 右侧内容区（带滚动裁剪）
    let view_r = R::new(SIDEBAR_W, TITLE_H, WIN_W - SIDEBAR_W, WIN_H - TITLE_H);
    v.scroll.view = view_r;
    let content_x = SIDEBAR_W + 18.0;
    let content_w = WIN_W - SIDEBAR_W - 18.0 - 28.0;
    let start_y = TITLE_H + 6.0;
    let scroll_off = v.scroll.offset;

    let mut page_hits: Vec<(R, HitTarget)> = Vec::new();
    let mut kw_edit_rect: Option<R> = None;
    let mut content_h = 0.0f32;

    gfx::with_rect_clip(rt, view_r, || {
        let mut old = Matrix3x2::default();
        unsafe {
            rt.GetTransform(&mut old);
            rt.SetTransform(&(Matrix3x2::translation(0.0, -scroll_off) * old));
        }
        let mut p = PageCtx {
            x: content_x,
            y: start_y,
            w: content_w,
            hits: &mut page_hits,
            animating: &mut animating,
            kw_edit_rect: &mut kw_edit_rect,
        };
        let end_y = match v.tab {
            Tab::Home => paint_home(rt, g, v, &mut p),
            Tab::Blacklist => paint_blacklist(rt, g, v, &mut p),
            Tab::Keywords => paint_keywords(rt, g, v, &mut p),
            Tab::Triggers => paint_triggers(rt, g, v, &mut p),
            Tab::About => paint_about(rt, g, v, &mut p),
        };
        content_h = (end_y - TITLE_H) + 24.0;
        unsafe {
            rt.SetTransform(&old);
        }
    });

    v.scroll.content_h = content_h;
    v.scroll.clamp();
    v.scroll.draw_scrollbar(rt);

    // 把内容区里的命中矩形按滚动偏移换算到窗口 DIP 坐标，并裁到可视区
    for (r, target) in page_hits {
        let shifted = r.offset(0.0, -scroll_off);
        if shifted.bottom() > view_r.y && shifted.y < view_r.bottom() {
            hits.push((shifted, target));
        }
    }
    let kw_edit_rect = kw_edit_rect.and_then(|r| {
        let shifted = r.offset(0.0, -scroll_off);
        (shifted.y >= view_r.y && shifted.bottom() <= view_r.bottom()).then_some(shifted)
    });

    animating |= v.toggles.animating(v.now);
    FrameOut { hits, kw_edit_rect, animating }
}

/// 状态对应的底色、屏风标志色、文字色
fn status_colors(mode: Mode) -> (u32, u32, u32) {
    match mode {
        Mode::Game => (theme::NEUTRAL_TINT, theme::DISABLED, theme::TEXT3),
        Mode::Unguarded => (theme::DANGER_BG, theme::DANGER_FG, theme::DANGER_FG),
        _ => (theme::BRAND_TINT, theme::BRAND, theme::BRAND_INK),
    }
}

fn paint_sidebar(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, hits: &mut Vec<(R, HitTarget)>) {
    // 品牌头
    let (tint, shield_c, status_c) = status_colors(v.snap.mode);
    let ib = R::new(20.0, TITLE_H + 8.0, 40.0, 40.0);
    gfx::fill_rrect(rt, ib, 12.0, gfx::rgb(tint));
    g.fill_app_mark(rt, (ib.x + 9.0, ib.y + 9.0), 22.0, shield_c);
    if let (Ok(name), Ok(st)) =
        (g.text("屏风", 14.0, theme::W_BOLD, 0.0), g.text(v.snap.status_word(), 12.0, theme::W_REGULAR, 0.0))
    {
        let th = name.h + 2.0 + st.h;
        let ty = ib.y + (ib.h - th) / 2.0;
        gfx::draw_text(rt, &name, ib.right() + 10.0, ty, theme::TEXT1);
        gfx::draw_text(rt, &st, ib.right() + 10.0, ty + name.h + 2.0, status_c);
    }

    let tabs: [(Tab, &Icon, &str); 4] = [
        (Tab::Home, &icons::HOME, "概览"),
        (Tab::Blacklist, &icons::APP_WIN, "隐藏名单"),
        (Tab::Keywords, &icons::KEYWORDS, "标题关键词"),
        (Tab::Triggers, &icons::KEYBOARD, "触发方式"),
    ];
    let mut y = TITLE_H + 64.0;
    for (tab, icon, label) in tabs {
        let r = R::new(10.0, y, SIDEBAR_W - 20.0, NAV_ITEM_H);
        widgets::draw_nav_item(rt, g, r, icon, label, v.tab == tab, v.hover == Some(HitTarget::Tab(tab)));
        hits.push((r, HitTarget::Tab(tab)));
        y += NAV_ITEM_H + 2.0;
    }

    // 左栏最底下单独一项「关于」
    let about_r = R::new(10.0, WIN_H - 12.0 - NAV_ITEM_H, SIDEBAR_W - 20.0, NAV_ITEM_H);
    widgets::draw_nav_item(
        rt,
        g,
        about_r,
        &icons::INFO,
        "关于",
        v.tab == Tab::About,
        v.hover == Some(HitTarget::Tab(Tab::About)),
    );
    hits.push((about_r, HitTarget::Tab(Tab::About)));
}

struct PageCtx<'a> {
    x: f32,
    y: f32,
    w: f32,
    hits: &'a mut Vec<(R, HitTarget)>,
    animating: &'a mut bool,
    kw_edit_rect: &'a mut Option<R>,
}

fn draw_page_title(rt: &ID2D1RenderTarget, g: &Gfx, x: f32, y: f32, title: &str) -> f32 {
    if let Ok(t) = g.text(title, 26.0, theme::W_SEMIBOLD, 0.0) {
        gfx::draw_text(rt, &t, x, y, theme::TEXT1);
        return y + t.h + 14.0;
    }
    y + 44.0
}

/// 分组小标题，返回下一行的 y
fn draw_section(rt: &ID2D1RenderTarget, g: &Gfx, x: f32, y: f32, title: &str) -> f32 {
    if let Ok(sec) = g.text(title, 12.0, theme::W_SEMIBOLD, 0.0) {
        gfx::draw_text(rt, &sec, x + 2.0, y, theme::TEXT3);
        return y + sec.h + 8.0;
    }
    y + 24.0
}

/// 行下面的一行灰色小字说明，返回下一行的 y
fn draw_note(rt: &ID2D1RenderTarget, g: &Gfx, x: f32, y: f32, w: f32, text: &str) -> f32 {
    if let Ok(t) = g.text_wrap(text, 12.0, theme::W_REGULAR, w - 4.0) {
        gfx::draw_text(rt, &t, x + 2.0, y, theme::TEXT3);
        return y + t.h + 10.0;
    }
    y + 22.0
}

/// 一行开关的内容
struct ToggleRow<'a> {
    icon: Option<&'a Icon>,
    label: &'a str,
    /// 文字下面的灰色小字
    sub: Option<&'a str>,
    on: bool,
    id: &'a str,
    disabled: bool,
}

/// 一行开关：图标（可选）+ 文字（+ 小字）+ 右侧开关。
fn toggle_row(
    rt: &ID2D1RenderTarget,
    g: &Gfx,
    v: &mut View<'_>,
    animating: &mut bool,
    r: R,
    row: ToggleRow<'_>,
    target: &HitTarget,
) {
    let ToggleRow { icon, label, sub, on, id, disabled } = row;
    let hover = !disabled && v.hover.as_ref() == Some(target);
    widgets::draw_list_row(rt, r, None, hover);
    let mut lx = r.x + 16.0;
    if let Some(icon) = icon {
        g.stroke_icon(rt, icon, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
        lx = r.x + 52.0;
    }
    let fg = if disabled { theme::DISABLED } else { theme::TEXT1 };
    if let Ok(t) = g.text(label, 14.0, theme::W_REGULAR, 0.0) {
        match sub.and_then(|s| g.text(s, 12.0, theme::W_REGULAR, 0.0).ok()) {
            Some(st) => {
                let th = t.h + 2.0 + st.h;
                let ty = r.y + (r.h - th) / 2.0;
                gfx::draw_text(rt, &t, lx, ty, fg);
                gfx::draw_text(rt, &st, lx, ty + t.h + 2.0, theme::TEXT3);
            }
            None => gfx::draw_text(rt, &t, lx, r.y + (r.h - t.h) / 2.0, fg),
        }
    }
    let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
    let (prog, started) = v.toggles.sync(id, on, v.now);
    *animating |= started;
    widgets::draw_toggle(rt, tr, prog);
    if disabled {
        // 灰掉：盖一层半透明白
        gfx::fill_rrect(rt, tr.inflate(1.0), TOGGLE_H / 2.0 + 1.0, gfx::rgba(theme::CARD, 0.6));
    }
}

fn paint_home(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    y = draw_page_title(rt, g, x, y, "概览");

    // 状态卡（薄荷浅底 + 大屏风标志 + 状态词 + 一句说明）
    let card_h = 86.0;
    let (card_bg, shield_c, sub_c) = status_colors(v.snap.mode);
    let s_rect = R::new(x, y, w, card_h);
    gfx::fill_rrect(rt, s_rect, 12.0, gfx::rgb(card_bg));
    g.fill_app_mark(rt, (s_rect.x + 18.0, s_rect.y + (card_h - 46.0) / 2.0), 46.0, shield_c);
    let hk = hotkey_label(&v.config.hotkeys.toggle_clear);
    let sub = match v.snap.mode {
        Mode::Idle => format!("按 {hk} 清场"),
        Mode::Manual => format!("再按 {hk} 恢复"),
        Mode::Warning | Mode::Sharing => "共享结束后自动恢复".to_string(),
        Mode::Unguarded => "这次共享没有清场".to_string(),
        Mode::Game => "游戏模式中，屏风不会动".to_string(),
    };
    if let (Ok(t1), Ok(t2)) =
        (g.text(v.snap.status_word(), 18.0, theme::W_BOLD, 0.0), g.text(&sub, 12.0, theme::W_REGULAR, 0.0))
    {
        let th = t1.h + 3.0 + t2.h;
        let ty = s_rect.y + (card_h - th) / 2.0;
        gfx::draw_text(rt, &t1, s_rect.x + 78.0, ty, theme::TEXT1);
        gfx::draw_text(rt, &t2, s_rect.x + 78.0, ty + t1.h + 3.0, sub_c);
    }
    y += card_h + 14.0;

    let f = &v.config.features;
    let row = |id, icon, label, sub, on| ToggleRow { icon: Some(icon), label, sub, on, id, disabled: false };
    let r = R::new(x, y, w, LIST_ROW_H);
    let notif = row("home:notif", &icons::BELL_OFF, "藏新消息", Some("弹窗、预览、系统通知横幅"), f.mute_notifications);
    toggle_row(rt, g, v, p.animating, r, notif, &HitTarget::FeatNotif);
    p.hits.push((r, HitTarget::FeatNotif));
    y += LIST_ROW_H + 8.0;
    if f.mute_notifications {
        y = paint_toast_filter(rt, g, v, p, y);
    }
    let f = &v.config.features;
    let rows = [
        (row("home:audio", &icons::MUTE, "静音名单程序", None, f.mute_apps), HitTarget::FeatAudio),
        (
            row("home:media", &icons::PAUSE, "暂停正在播放的音视频", Some("恢复时只让被暂停的继续播放"), f.pause_media),
            HitTarget::FeatMedia,
        ),
        (row("home:icons", &icons::MONITOR, "隐藏桌面图标", None, f.hide_desktop_icons), HitTarget::FeatIcons),
        (
            row(
                "home:tray",
                &icons::TRAY,
                "隐藏名单程序的托盘图标",
                Some("任务栏右下角和「^」里的都藏"),
                f.hide_tray_icons,
            ),
            HitTarget::FeatTray,
        ),
        (row("home:boot", &icons::POWER, "开机启动", None, v.config.autostart), HitTarget::Autostart),
    ];
    for (row, target) in rows {
        let r = R::new(x, y, w, LIST_ROW_H);
        toggle_row(rt, g, v, p.animating, r, row, &target);
        p.hits.push((r, target));
        y += LIST_ROW_H + 8.0;
    }

    // 清场后切到：不切 / 选一个程序
    let r = R::new(x, y, w, LIST_ROW_H);
    widgets::draw_list_row(rt, r, None, v.hover == Some(HitTarget::SwitchTo));
    g.stroke_icon(rt, &icons::ARROW_RIGHT, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
    if let Ok(t) = g.text("清场后切到", 14.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, r.x + 52.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
    }
    let value = v.config.switch_to.as_ref().map_or("不切", |s| s.name.as_str());
    let chev_x = r.right() - 16.0 - 14.0;
    g.stroke_icon(rt, &icons::CHEVRON_RIGHT, (chev_x, r.y + (r.h - 14.0) / 2.0), 14.0, theme::MUTED_TEXT, 2.0);
    let mut vx = chev_x - 8.0;
    if let Ok(t) = g.text_clipped(value, 13.0, theme::W_REGULAR, w * 0.45) {
        vx -= t.w;
        gfx::draw_text(rt, &t, vx, r.y + (r.h - t.h) / 2.0, theme::TEXT2);
    }
    if let Some(s) = &v.config.switch_to {
        let key = format!("switch:{}", s.exe.to_ascii_lowercase());
        draw_app_icon(
            rt,
            g,
            R::new(vx - 8.0 - 20.0, r.y + (r.h - 20.0) / 2.0, 20.0, 20.0),
            v.app_icons.get(&key),
            &icons::APP_WIN,
        );
    }
    p.hits.push((r, HitTarget::SwitchTo));
    y += LIST_ROW_H + 6.0;
    y = draw_note(rt, g, x, y, w, "老板键清场后把这个程序切到最前面；它没开着就不切，不会替你启动。");
    y
}

/// 「藏新消息」下面：系统通知横幅全部藏 / 只藏勾选的，后者列出程序名和勾选框。返回下一行的 y。
fn paint_toast_filter(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, p: &mut PageCtx<'_>, mut y: f32) -> f32 {
    let (x, w) = (p.x + 24.0, p.w - 24.0);
    let only = v.config.features.toast_only;
    let targets = [HitTarget::ToastOnly(false), HitTarget::ToastOnly(true)];
    let choice = Choice {
        label: "系统通知横幅",
        options: &["全部藏", "只藏勾选的"],
        selected: usize::from(only),
        targets: &targets,
        enabled: true,
    };
    y = choice_row(rt, g, v, p, R::new(x, y, w, 52.0), choice);
    if !only {
        return y;
    }
    // 通知中心里现有的来源程序 + 已经勾选的
    let mut names: Vec<&str> = v.toast_senders.iter().map(|s| s.as_str()).collect();
    for a in &v.config.features.toast_apps {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(a)) {
            names.push(a);
        }
    }
    names.sort_by_key(|s| s.to_lowercase());
    for name in names {
        let r = R::new(x, y, w, 44.0);
        let target = HitTarget::ToastApp(name.to_string());
        let on = v.config.features.toast_apps.iter().any(|a| a.eq_ignore_ascii_case(name));
        widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
        widgets::draw_checkbox(rt, g, R::new(r.x + 16.0, r.y + (r.h - 16.0) / 2.0, 16.0, 16.0), on, false);
        if let Ok(t) = g.text_clipped(name, 14.0, theme::W_REGULAR, w - 64.0) {
            gfx::draw_text(rt, &t, r.x + 44.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
        }
        p.hits.push((r, target));
        y += 44.0 + 6.0;
    }
    let note = if v.toast_senders.is_empty() && v.config.features.toast_apps.is_empty() {
        "通知中心里还没有通知。收到通知后重新打开设置，这里会列出发通知的程序。"
    } else {
        "只藏勾选程序的横幅，其它程序的横幅照常弹出。列表来自通知中心里现有的通知。"
    };
    y = draw_note(rt, g, x, y, w, note);
    y + 6.0
}

/// 隐藏名单一行右侧的「☐ 整套」勾选框，返回点击区域。
fn draw_family(rt: &ID2D1RenderTarget, g: &Gfx, right: f32, cy: f32, on: bool, hover: bool) -> R {
    let Ok(t) = g.text("整套", 12.0, theme::W_REGULAR, 0.0) else { return R::default() };
    let w = 14.0 + 6.0 + t.w + 12.0;
    let r = R::new(right - w, cy - 14.0, w, 28.0);
    if hover {
        gfx::fill_rrect(rt, r, 6.0, gfx::rgba(theme::TEXT1, 0.05));
    }
    widgets::draw_checkbox(rt, g, R::new(r.x + 6.0, cy - 7.0, 14.0, 14.0), on, false);
    gfx::draw_text(rt, &t, r.x + 6.0 + 14.0 + 6.0, cy - t.h / 2.0, theme::TEXT2);
    r
}

/// 名称 + 下面一行小字（exe），垂直居中
/// 程序名 + 下面一行小字（文字和颜色）
fn draw_name(rt: &ID2D1RenderTarget, g: &Gfx, x: f32, r: R, name: &str, sub: Option<(&str, u32)>, max_w: f32) {
    let Ok(n) = g.text_clipped(name, 14.0, theme::W_REGULAR, max_w) else { return };
    let color = sub.map_or(theme::TEXT3, |(_, c)| c);
    let sub = sub.map(|(s, _)| s);
    match sub.and_then(|s| g.text_clipped(s, 11.0, theme::W_REGULAR, max_w).ok()) {
        Some(e) => {
            let th = n.h + 2.0 + e.h;
            let ty = r.y + (r.h - th) / 2.0;
            gfx::draw_text(rt, &n, x, ty, theme::TEXT1);
            gfx::draw_text(rt, &e, x, ty + n.h + 2.0, color);
        }
        None => gfx::draw_text(rt, &n, x, r.y + (r.h - n.h) / 2.0, theme::TEXT1),
    }
}

const ELEVATED_TIP: &str = "以管理员身份运行，屏风藏不了";

/// 名单程序名下面那行小字：正以管理员身份运行的换成红色提示
fn name_sub(sub: Option<&str>, elevated: bool) -> Option<(String, u32)> {
    match (sub, elevated) {
        (Some(s), true) => Some((format!("{s} · {ELEVATED_TIP}"), theme::DANGER_FG)),
        (None, true) => Some((ELEVATED_TIP.to_string(), theme::DANGER_FG)),
        (Some(s), false) => Some((s.to_string(), theme::TEXT3)),
        (None, false) => None,
    }
}

fn paint_blacklist(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    let animating = &mut *p.animating;
    y = draw_page_title(rt, g, x, y, "隐藏名单");

    // 内置程序（来自 rules/default.json 或本地覆盖）
    for app in &v.base_rules.protected_apps {
        let r = R::new(x, y, w, LIST_ROW_H);
        let on = v.config.blacklist.get(&app.id).copied().unwrap_or(app.enabled);
        let target = HitTarget::ToggleBuiltin(app.id.clone());
        widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
        let icon_r = R::new(r.x + 16.0, r.y + (r.h - 32.0) / 2.0, 32.0, 32.0);
        draw_app_icon(rt, g, icon_r, v.app_icons.get(&app.id), &icons::APP_WIN);
        let elevated = v.elevated.contains(&app.id);
        let sub = name_sub(None, elevated);
        draw_name(rt, g, r.x + 62.0, r, &app.name, sub.as_ref().map(|(s, c)| (s.as_str(), *c)), w - 220.0);
        let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
        if let Some(fam) = v.config.builtin_family(app) {
            let ft = HitTarget::FamilyBuiltin(app.id.clone());
            let fr = draw_family(rt, g, tr.x - 12.0, r.y + r.h / 2.0, fam, v.hover.as_ref() == Some(&ft));
            hits.push((fr, ft));
        }
        let (prog, started) = v.toggles.sync(&format!("bl:{}", app.id), on, v.now);
        *animating |= started;
        widgets::draw_toggle(rt, tr, prog);
        hits.push((r, target));
        y += LIST_ROW_H + 8.0;
    }

    // 用户自己添加的程序（可删）
    for (idx, app) in v.config.custom_apps.iter().enumerate() {
        let r = R::new(x, y, w, LIST_ROW_H);
        let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
        let del_r = R::new(tr.x - 10.0 - 28.0, r.y + (r.h - 28.0) / 2.0, 28.0, 28.0);
        let del_target = HitTarget::RemoveCustom(idx);
        let tog_target = HitTarget::ToggleCustom(idx);
        let fam_target = HitTarget::FamilyCustom(idx);
        widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&tog_target));
        let icon_key = format!("custom:{}", app.exe.to_ascii_lowercase());
        let icon_r = R::new(r.x + 16.0, r.y + (r.h - 32.0) / 2.0, 32.0, 32.0);
        draw_app_icon(rt, g, icon_r, v.app_icons.get(&icon_key), &icons::APP_WIN);
        let elevated = v.elevated.contains(&icon_key);
        let sub = name_sub(Some(&app.exe), elevated);
        draw_name(rt, g, r.x + 62.0, r, &app.name, sub.as_ref().map(|(s, c)| (s.as_str(), *c)), w - 260.0);
        let fr = draw_family(rt, g, del_r.x - 8.0, r.y + r.h / 2.0, app.family, v.hover.as_ref() == Some(&fam_target));
        // 删除按钮
        let del_hover = v.hover.as_ref() == Some(&del_target);
        if del_hover {
            gfx::fill_rrect(rt, del_r, 6.0, gfx::rgb(theme::DANGER_BG));
        }
        let del_ic = if del_hover { theme::DANGER_FG } else { theme::MUTED_TEXT };
        g.stroke_icon(rt, &icons::TRASH, (del_r.x + 6.0, del_r.y + 6.0), 16.0, del_ic, 1.8);

        let (prog, started) = v.toggles.sync(&icon_key, app.enabled, v.now);
        *animating |= started;
        widgets::draw_toggle(rt, tr, prog);

        // 先放小按钮（命中优先）再放整行切换
        hits.push((del_r, del_target));
        hits.push((fr, fam_target));
        hits.push((r, tog_target));
        y += LIST_ROW_H + 8.0;
    }

    // 底部虚线框「＋ 添加程序」，点开有两种：从打开的窗口里选 / 选择 exe 文件
    if v.add_open {
        let bw = (w - 10.0) / 2.0;
        let opts: [(R, &Icon, &str, HitTarget); 2] = [
            (R::new(x, y, bw, 48.0), &icons::WINDOW, "从打开的窗口里选", HitTarget::AddFromWindows),
            (R::new(x + bw + 10.0, y, bw, 48.0), &icons::FILE, "选择 exe 文件", HitTarget::AddExe),
        ];
        for (r, icon, label, target) in opts {
            let hover = v.hover.as_ref() == Some(&target);
            gfx::fill_rrect(rt, r, 10.0, gfx::rgb(if hover { theme::BRAND_TINT } else { theme::BRAND_TINT2 }));
            gfx::stroke_rrect(rt, r.inflate(-0.75), 9.25, 1.5, gfx::rgba(theme::BRAND, 0.55));
            if let Ok(t) = g.text(label, 13.0, theme::W_SEMIBOLD, 0.0) {
                let total = 16.0 + 8.0 + t.w;
                let lx = r.x + (r.w - total) / 2.0;
                g.stroke_icon(rt, icon, (lx, r.y + (r.h - 16.0) / 2.0), 16.0, theme::BRAND_INK, 2.0);
                gfx::draw_text(rt, &t, lx + 24.0, r.y + (r.h - t.h) / 2.0, theme::BRAND_INK);
            }
            hits.push((r, target));
        }
    } else {
        let add_r = R::new(x, y, w, 48.0);
        if v.hover == Some(HitTarget::AddApp) {
            gfx::fill_rrect(rt, add_r, 10.0, gfx::rgb(theme::BRAND_TINT2));
        }
        g.stroke_rrect_dashed(rt, add_r.inflate(-0.75), 9.5, 1.5, gfx::rgb(theme::DASHED_BORDER));
        if let Ok(t) = g.text("添加程序", 13.0, theme::W_SEMIBOLD, 0.0) {
            let total = 14.0 + 6.0 + t.w;
            let lx = add_r.x + (add_r.w - total) / 2.0;
            g.stroke_icon(rt, &icons::PLUS, (lx, add_r.y + (add_r.h - 14.0) / 2.0), 14.0, theme::BRAND_INK, 2.4);
            gfx::draw_text(rt, &t, lx + 20.0, add_r.y + (add_r.h - t.h) / 2.0, theme::BRAND_INK);
        }
        hits.push((add_r, HitTarget::AddApp));
    }
    y += 48.0;

    if let Some(err) = v.blacklist_err {
        y += 8.0;
        if let Ok(t) = g.text_wrap(err, 12.0, theme::W_REGULAR, w) {
            gfx::draw_text(rt, &t, x + 2.0, y, theme::DANGER_FG);
            y += t.h;
        }
    }
    y += 12.0;
    y = draw_note(
        rt,
        g,
        x,
        y,
        w,
        "勾上「整套」：连同它启动的程序、同一安装文件夹里的程序一起藏（游戏中心、启动器、游戏本体）。只藏不退出。",
    );
    if !v.elevated.is_empty() {
        y = draw_note(
            rt,
            g,
            x,
            y,
            w,
            "以管理员身份运行的程序，普通权限的屏风藏不了（Windows 的限制）。要藏它，请以管理员身份运行屏风。",
        );
    }
    y
}

fn paint_keywords(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    y = draw_page_title(rt, g, x, y, "标题关键词");

    // 顶部开关：清场时藏起所有浏览器窗口
    let r = R::new(x, y, w, 64.0);
    let row = ToggleRow {
        icon: None,
        label: "清场时藏起所有浏览器窗口",
        sub: Some("共享屏幕时仍只按关键词藏"),
        on: v.config.hide_all_browsers,
        id: "kw:all",
        disabled: false,
    };
    toggle_row(rt, g, v, p.animating, r, row, &HitTarget::HideAllBrowsers);
    p.hits.push((r, HitTarget::HideAllBrowsers));
    y += 64.0 + 16.0;

    let hits = &mut *p.hits;
    let kw_edit_rect = &mut *p.kw_edit_rect;
    y = draw_section(rt, g, x, y, "关键词（窗口标题里有就藏，浏览器看当前标签）");

    // 胶囊流式排版：先算所有胶囊和输入框的位置，再画白底卡片
    let pad = 14.0;
    let gap = 8.0;
    let max_x = x + w - pad;
    let mut cx = x + pad;
    let mut cy = y + pad;
    let mut pills: Vec<(R, usize)> = Vec::with_capacity(v.config.keywords.len());
    for (i, kw) in v.config.keywords.iter().enumerate() {
        let pw = widgets::measure_pill(g, kw).min(w - 2.0 * pad);
        if cx > x + pad && cx + pw > max_x {
            cx = x + pad;
            cy += PILL_H + gap;
        }
        pills.push((R::new(cx, cy, pw, PILL_H), i));
        cx += pw + gap;
    }
    let add_w = if v.kw_editing { 148.0 } else { 96.0 };
    if cx > x + pad && cx + add_w > max_x {
        cx = x + pad;
        cy += PILL_H + gap;
    }
    let add_r = R::new(cx, cy, add_w, PILL_H);
    let box_h = (add_r.bottom() - y) + pad;
    let box_r = R::new(x, y, w, box_h);

    widgets::draw_list_row(rt, box_r, None, false);
    for (pr, i) in pills {
        let target = HitTarget::RemoveKeyword(i);
        let close_r = widgets::draw_pill(rt, g, pr, &v.config.keywords[i], v.hover.as_ref() == Some(&target));
        hits.push((close_r, target));
    }

    if v.kw_editing {
        gfx::fill_rrect(rt, add_r, PILL_H / 2.0, gfx::rgb(theme::CARD));
        gfx::stroke_rrect(rt, add_r.inflate(-0.75), PILL_H / 2.0 - 0.75, 1.5, gfx::rgb(theme::BRAND));
        *kw_edit_rect = Some(R::new(add_r.x + 12.0, add_r.y + 5.0, add_r.w - 24.0, add_r.h - 10.0));
    } else {
        if v.hover == Some(HitTarget::StartKeywordInput) {
            gfx::fill_rrect(rt, add_r, PILL_H / 2.0, gfx::rgb(theme::BRAND_TINT2));
        }
        g.stroke_rrect_dashed(rt, add_r.inflate(-0.5), PILL_H / 2.0 - 0.5, 1.0, gfx::rgb(theme::DASHED_BORDER));
        if let Ok(t) = g.text("＋ 添加", 13.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(rt, &t, add_r.x + (add_r.w - t.w) / 2.0, add_r.y + (add_r.h - t.h) / 2.0, theme::TEXT2);
        }
        hits.push((add_r, HitTarget::StartKeywordInput));
    }
    y += box_h + 16.0;

    // 实时预览：最前面的窗口标题 + 「隐藏」/「保留」
    y = draw_section(rt, g, x, y, "实时预览");
    let prev_r = R::new(x, y, w, 52.0);
    widgets::draw_list_row(rt, prev_r, None, false);
    match v.kw_preview {
        Some(pv) => {
            let (tag, bg, fg) = if pv.hide {
                ("隐藏", theme::BRAND_TINT, theme::BRAND_INK)
            } else {
                ("保留", theme::NEUTRAL_TINT, theme::TEXT3)
            };
            let mut tag_w = 0.0;
            if let Ok(t) = g.text(tag, 12.0, theme::W_SEMIBOLD, 0.0) {
                tag_w = t.w + 20.0;
                let tr = R::new(prev_r.right() - 16.0 - tag_w, prev_r.y + (prev_r.h - 24.0) / 2.0, tag_w, 24.0);
                gfx::fill_rrect(rt, tr, 12.0, gfx::rgb(bg));
                gfx::draw_text(rt, &t, tr.x + 10.0, tr.y + (24.0 - t.h) / 2.0, fg);
            }
            if let Ok(t) = g.text_clipped(&pv.title, 13.0, theme::W_REGULAR, w - 32.0 - tag_w - 12.0) {
                gfx::draw_text(rt, &t, prev_r.x + 16.0, prev_r.y + (prev_r.h - t.h) / 2.0, theme::TEXT1);
            }
        }
        None => {
            if let Ok(t) = g.text("现在没有打开的窗口", 13.0, theme::W_REGULAR, 0.0) {
                gfx::draw_text(rt, &t, prev_r.x + 16.0, prev_r.y + (prev_r.h - t.h) / 2.0, theme::TEXT3);
            }
        }
    }
    y += 52.0 + 12.0;

    // 后台标签局限提示
    draw_note(
        rt,
        g,
        x,
        y,
        w,
        "只看浏览器当前显示的标签页。后台标签的标题仍会出现在标签栏里，敏感标签请拖到单独的窗口。",
    )
}

fn paint_triggers(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    y = draw_page_title(rt, g, x, y, "触发方式");

    // 分组一：按键
    y = draw_section(rt, g, x, y, "按键");
    let r = R::new(x, y, w, 64.0);
    let target = HitTarget::RecordHotkey;
    let hover = v.hover.as_ref() == Some(&target);
    widgets::draw_list_row(rt, r, None, hover);
    g.stroke_icon(rt, &icons::KEYBOARD, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
    if let (Ok(t), Ok(s)) = (
        g.text("老板键", 14.0, theme::W_REGULAR, 0.0),
        g.text("清场 / 恢复，点一下录制新组合", 12.0, theme::W_REGULAR, 0.0),
    ) {
        let th = t.h + 2.0 + s.h;
        let ty = r.y + (r.h - th) / 2.0;
        gfx::draw_text(rt, &t, r.x + 52.0, ty, theme::TEXT1);
        gfx::draw_text(rt, &s, r.x + 52.0, ty + t.h + 2.0, theme::TEXT3);
    }
    let raw = &v.config.hotkeys.toggle_clear;
    let formatted = Hotkey::parse(raw).map(|k| k.format()).unwrap_or_else(|| raw.clone());
    let kw = widgets::measure_keycaps(g, &formatted, v.recording);
    widgets::draw_keycaps(rt, g, &formatted, r.right() - 16.0 - kw, r.y + (r.h - KEYCAP_H) / 2.0, v.recording, hover);
    p.hits.push((r, target));
    y += 64.0 + 8.0;
    if let Some(msg) = v.hotkey_err
        && let Ok(t) = g.text(msg, 12.0, theme::W_REGULAR, 0.0)
    {
        gfx::draw_text(rt, &t, x + 4.0, y - 2.0, theme::DANGER_FG);
        y += t.h + 6.0;
    }
    if v.recording {
        y = draw_note(
            rt,
            g,
            x,
            y,
            w,
            "请按下带修饰键的新组合（Ctrl / Alt / Shift / Win + 字母、数字或 F1–F24），按 Esc 取消。",
        );
    }
    let t = &v.config.triggers;
    let r = R::new(x, y, w, 64.0);
    let row = ToggleRow {
        icon: Some(&icons::MOUSE),
        label: "双击鼠标中键",
        sub: Some("同老板键：清场 / 恢复"),
        on: t.middle_double,
        id: "trig:middle",
        disabled: false,
    };
    toggle_row(rt, g, v, p.animating, r, row, &HitTarget::MiddleDouble);
    p.hits.push((r, HitTarget::MiddleDouble));
    y += 64.0 + 8.0;
    y = draw_note(rt, g, x, y, w, "不少游戏会用到中键，玩游戏时容易误触，可以在托盘右键菜单打开游戏模式。");
    y += 10.0;

    // 分组二：自动清场
    y = draw_section(rt, g, x, y, "自动清场");
    let t = v.config.triggers.clone();
    let r = R::new(x, y, w, 64.0);
    let row = ToggleRow {
        icon: Some(&icons::CLOCK),
        label: "离开电脑",
        sub: Some("一段时间没碰键盘鼠标就清场"),
        on: t.away,
        id: "trig:away",
        disabled: false,
    };
    toggle_row(rt, g, v, p.animating, r, row, &HitTarget::Away);
    p.hits.push((r, HitTarget::Away));
    y += 64.0 + 8.0;
    let minutes: Vec<String> = AWAY_MINUTES.iter().map(|m| format!("{m} 分钟")).collect();
    let labels: Vec<&str> = minutes.iter().map(|s| s.as_str()).collect();
    let cur = t.away_ms() / 60_000;
    let sel = AWAY_MINUTES.iter().position(|&m| m as u64 == cur).unwrap_or(2);
    let targets: Vec<HitTarget> = AWAY_MINUTES.iter().map(|&m| HitTarget::AwayMinutes(m)).collect();
    let choice =
        Choice { label: "多久算离开", options: &labels, selected: sel, targets: &targets, enabled: t.away };
    y = choice_row(rt, g, v, p, R::new(x + 24.0, y, w - 24.0, 52.0), choice);
    y = draw_note(rt, g, x, y, w, "全屏或正在播放音视频时不算离开。");
    y += 6.0;
    let r = R::new(x, y, w, 64.0);
    let share = v.config.triggers.share_auto;
    let row = ToggleRow {
        icon: Some(&icons::SCREEN_SHARE),
        label: "共享屏幕时自动清场",
        sub: Some("会议软件开始共享就藏，共享结束自动恢复"),
        on: share,
        id: "trig:share",
        disabled: false,
    };
    toggle_row(rt, g, v, p.animating, r, row, &HitTarget::ShareAuto);
    p.hits.push((r, HitTarget::ShareAuto));
    y += 64.0 + 8.0;

    for app in &v.base_rules.meeting_apps {
        let r = R::new(x + 24.0, y, w - 24.0, LIST_ROW_H);
        let on = v.config.meeting_enabled(&app.id);
        let target = HitTarget::ToggleMeeting(app.id.clone());
        let hover = share && v.hover.as_ref() == Some(&target);
        widgets::draw_list_row(rt, r, None, hover);
        draw_app_icon(
            rt,
            g,
            R::new(r.x + 16.0, r.y + (r.h - 28.0) / 2.0, 28.0, 28.0),
            v.app_icons.get(&format!("meet:{}", app.id)),
            &icons::VIDEO,
        );
        let mut label_right = r.x + 56.0;
        if let Ok(t) = g.text(&app.name, 14.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(
                rt,
                &t,
                r.x + 56.0,
                r.y + (r.h - t.h) / 2.0,
                if share { theme::TEXT1 } else { theme::DISABLED },
            );
            label_right += t.w;
        }
        // 规则里还没有检测信号字段的显示灰色小字「待适配」
        if app.warn_classes.is_empty()
            && app.start_classes.is_empty()
            && let Ok(tag) = g.text("待适配", 11.0, theme::W_REGULAR, 0.0)
        {
            let pr = R::new(label_right + 8.0, r.y + (r.h - (tag.h + 6.0)) / 2.0, tag.w + 14.0, tag.h + 6.0);
            gfx::fill_rrect(rt, pr, pr.h / 2.0, gfx::rgb(theme::NEUTRAL_TINT));
            gfx::draw_text(rt, &tag, pr.x + 7.0, pr.y + 3.0, theme::TEXT3);
        }
        let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
        let (prog, started) = v.toggles.sync(&format!("meet:{}", app.id), on, v.now);
        *p.animating |= started;
        widgets::draw_toggle(rt, tr, prog);
        if !share {
            gfx::fill_rrect(rt, tr.inflate(1.0), TOGGLE_H / 2.0 + 1.0, gfx::rgba(theme::CARD, 0.6));
        } else {
            p.hits.push((r, target));
        }
        y += LIST_ROW_H + 8.0;
    }
    y += 4.0;
    draw_note(rt, g, x, y, w, "离开只清场，回来请按老板键恢复。")
}

/// 开关下面缩进的一行单选（「哪个角」「多久算离开」）
struct Choice<'a> {
    label: &'a str,
    options: &'a [&'a str],
    selected: usize,
    /// 每一段点下去的命中目标
    targets: &'a [HitTarget],
    /// 所属开关开着；关着时整行变灰、不能点
    enabled: bool,
}

fn choice_row(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, p: &mut PageCtx<'_>, r: R, c: Choice<'_>) -> f32 {
    let Choice { label, options, selected, targets, enabled } = c;
    widgets::draw_list_row(rt, r, None, false);
    if let Ok(t) = g.text(label, 14.0, theme::W_REGULAR, 0.0) {
        let c = if enabled { theme::TEXT1 } else { theme::DISABLED };
        gfx::draw_text(rt, &t, r.x + 16.0, r.y + (r.h - t.h) / 2.0, c);
    }
    let rects = widgets::layout_segmented(g, options, 0.0, r.y + r.h / 2.0);
    let total = rects.last().map_or(0.0, |l| l.right() + 3.0);
    let rects: Vec<R> = rects.into_iter().map(|s| s.offset(r.right() - 16.0 - total, 0.0)).collect();
    let hover = if enabled { targets.iter().position(|t| v.hover.as_ref() == Some(t)) } else { None };
    widgets::draw_segmented(rt, g, options, &rects, selected, hover, !enabled);
    if enabled {
        for (sr, t) in rects.into_iter().zip(targets) {
            p.hits.push((sr, t.clone()));
        }
    }
    r.bottom() + 8.0
}

fn paint_about(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    let cx = x + w / 2.0;
    y += 14.0;
    let badge = R::new(cx - 36.0, y, 72.0, 72.0);
    gfx::fill_rrect(rt, badge, 20.0, gfx::rgb(theme::BRAND_TINT));
    g.fill_app_mark(rt, (badge.x + 15.0, badge.y + 15.0), 42.0, theme::BRAND);
    y += 72.0 + 10.0;

    if let Ok(t) = g.text("屏风", 26.0, theme::W_BOLD, 0.0) {
        gfx::draw_text(rt, &t, cx - t.w / 2.0, y, theme::TEXT1);
        y += t.h + 4.0;
    }
    let ver = format!("版本 {} · {}", env!("CARGO_PKG_VERSION"), env!("PINGFENG_BUILD_YM"));
    if let Ok(t) = g.text(&ver, 12.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, cx - t.w / 2.0, y, theme::TEXT3);
        y += t.h + 8.0;
    }
    if let Ok(t) = g.text("按一下，屏幕上不该给别人看的全收起来。", 14.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, cx - t.w / 2.0, y, theme::TEXT1);
        y += t.h + 20.0;
    }

    // 1. 隐私承诺（薄荷浅底）
    let r = R::new(x, y, w, LIST_ROW_H);
    widgets::draw_list_row(rt, r, Some(theme::BRAND_TINT), false);
    g.stroke_icon(rt, &icons::LOCK, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::BRAND_INK, 1.8);
    if let Ok(t) = g.text("全部在本机运行，不联网，不上传任何内容", 14.0, theme::W_SEMIBOLD, 0.0) {
        gfx::draw_text(rt, &t, r.x + 50.0, r.y + (r.h - t.h) / 2.0, theme::BRAND_INK);
    }
    y += LIST_ROW_H + 8.0;

    // 2. 检查更新 / 3. 意见反馈 / 4. 开源许可
    let link_rows: [(&Icon, &str, HitTarget, &Icon); 3] = [
        (&icons::REFRESH, "检查更新", HitTarget::CheckUpdate, &icons::CHEVRON_RIGHT),
        (&icons::FEEDBACK, "意见反馈", HitTarget::Feedback, &icons::CHEVRON_RIGHT),
        (
            &icons::DOC,
            "开源许可",
            HitTarget::ToggleLicenses,
            if v.licenses_open { &icons::CHEVRON_DOWN } else { &icons::CHEVRON_RIGHT },
        ),
    ];
    for (icon, label, target, tail) in link_rows {
        let r = R::new(x, y, w, LIST_ROW_H);
        widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
        g.stroke_icon(rt, icon, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
        if let Ok(t) = g.text(label, 14.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(rt, &t, r.x + 50.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
        }
        g.stroke_icon(rt, tail, (r.right() - 16.0 - 14.0, r.y + (r.h - 14.0) / 2.0), 14.0, theme::MUTED_TEXT, 2.0);
        hits.push((r, target));
        y += LIST_ROW_H + 8.0;
    }

    // 开源许可页内展开列表
    if v.licenses_open {
        let row_h = 26.0;
        let box_h = 16.0 + LICENSES.len() as f32 * row_h;
        let lr = R::new(x, y, w, box_h);
        widgets::draw_list_row(rt, lr, None, false);
        let mut ly = lr.y + 8.0;
        for (crate_name, license) in LICENSES {
            if let Ok(t1) = g.text(crate_name, 12.0, theme::W_SEMIBOLD, 0.0) {
                gfx::draw_text(rt, &t1, lr.x + 16.0, ly + (row_h - t1.h) / 2.0, theme::TEXT1);
            }
            if let Ok(t2) = g.text(license, 12.0, theme::W_REGULAR, 0.0) {
                gfx::draw_text(rt, &t2, lr.right() - 16.0 - t2.w, ly + (row_h - t2.h) / 2.0, theme::TEXT3);
            }
            ly += row_h;
        }
        y += box_h + 12.0;
    }

    y += 10.0;
    if let Ok(foot) = g.text("用 Rust 写成 · Win32 + Direct2D 绘制", 12.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &foot, cx - foot.w / 2.0, y, theme::MUTED_TEXT);
        y += foot.h;
    }
    y
}

/// 画程序图标：有 WIC 位图就直接画，否则画浅灰圆角块 + 通用图标。
pub fn draw_app_icon(rt: &ID2D1RenderTarget, g: &Gfx, r: R, bmp: Option<&Option<IWICBitmapSource>>, fallback: &Icon) {
    if let Some(Some(src)) = bmp
        && gfx::draw_wic_bitmap(rt, src, r)
    {
        return;
    }
    gfx::fill_rrect(rt, r, 9.0, gfx::rgb(theme::NEUTRAL_TINT));
    g.stroke_icon(rt, fallback, (r.x + 7.0, r.y + 7.0), 18.0, theme::TEXT2, 1.8);
}
