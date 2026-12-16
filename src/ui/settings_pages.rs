//! S3 设置窗 6 个页面的排版、绘制和点击区域计算。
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
use crate::store::config::{Config, Hotkey, PopupMonitor};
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
    Hotkeys,
    Meetings,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeySlot {
    Clear,
    Pause,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    Close,
    Tab(Tab),
    // 概览页开关
    FeatIcons,
    FeatNotif,
    FeatAudio,
    FeatReport,
    FeatWhole,
    Autostart,
    // 提示与战报分段选择
    PopupMonitor(PopupMonitor),
    ToastSeconds(u32),
    ReportSeconds(u32),
    // 黑名单
    ToggleBuiltin(String),
    ToggleCustom(usize),
    RemoveCustom(usize),
    AddApp,
    // 关键词
    RemoveKeyword(usize),
    StartKeywordInput,
    // 热键
    RecordHotkey(HotkeySlot),
    // 会议软件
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
    pub blacklist_err: Option<&'a str>,
    pub recording: Option<HotkeySlot>,
    pub hotkey_err: Option<(HotkeySlot, &'a str)>,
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
            gfx::fill_rrect(
                rt,
                R::new(SIDEBAR_W, TITLE_H, WIN_W - SIDEBAR_W, WIN_H - TITLE_H),
                0.0,
                gfx::rgb(theme::SETTINGS_BG),
            );
        } else {
            rt.Clear(Some(&gfx::rgb(theme::PAGE)));
            gfx::fill_rrect(
                rt,
                R::new(SIDEBAR_W, TITLE_H, WIN_W - SIDEBAR_W, WIN_H - TITLE_H),
                0.0,
                gfx::rgb(theme::SETTINGS_BG),
            );
        }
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
            Tab::Hotkeys => paint_hotkeys(rt, g, v, &mut p),
            Tab::Meetings => paint_meetings(rt, g, v, &mut p),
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

fn paint_sidebar(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, hits: &mut Vec<(R, HitTarget)>) {
    // 品牌头
    let (tint, shield_c, status_c) = match v.snap.mode {
        Mode::Paused => (theme::NEUTRAL_TINT, theme::DISABLED, theme::TEXT3),
        Mode::Unguarded => (theme::DANGER_BG, theme::DANGER_FG, theme::DANGER_FG),
        _ => (theme::BRAND_TINT, theme::BRAND, theme::BRAND_INK),
    };
    let ib = R::new(20.0, TITLE_H + 8.0, 40.0, 40.0);
    gfx::fill_rrect(rt, ib, 12.0, gfx::rgb(tint));
    g.fill_icon(rt, &icons::SHIELD, (ib.x + 9.0, ib.y + 9.0), 22.0, shield_c);
    if let (Ok(name), Ok(st)) =
        (g.text("屏风", 14.0, theme::W_BOLD, 0.0), g.text(v.snap.status_word(), 12.0, theme::W_REGULAR, 0.0))
    {
        let th = name.h + 2.0 + st.h;
        let ty = ib.y + (ib.h - th) / 2.0;
        gfx::draw_text(rt, &name, ib.right() + 10.0, ty, theme::TEXT1);
        gfx::draw_text(rt, &st, ib.right() + 10.0, ty + name.h + 2.0, status_c);
    }

    let tabs: [(Tab, &Icon, &str); 5] = [
        (Tab::Home, &icons::HOME, "概览"),
        (Tab::Blacklist, &icons::APP_WIN, "黑名单"),
        (Tab::Keywords, &icons::KEYWORDS, "关键词"),
        (Tab::Hotkeys, &icons::KEYBOARD, "热键"),
        (Tab::Meetings, &icons::VIDEO, "会议软件"),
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

fn paint_home(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    let animating = &mut *p.animating;
    y = draw_page_title(rt, g, x, y, "概览");

    // 顶部三格：1.3fr : 1fr : 1fr，间距 10
    let gap = 10.0;
    let unit = (w - 2.0 * gap) / 3.3;
    let w0 = (unit * 1.3).round();
    let w1 = unit.round();
    let w2 = w - w0 - w1 - 2.0 * gap;
    let card_h = 86.0;

    // 状态卡（薄荷浅底 + 大盾牌 + 状态词 + 副文）
    let (card_bg, shield_c, sub_c) = match v.snap.mode {
        Mode::Paused => (theme::NEUTRAL_TINT, theme::DISABLED, theme::TEXT3),
        Mode::Unguarded => (theme::DANGER_BG, theme::DANGER_FG, theme::DANGER_FG),
        _ => (theme::BRAND_TINT, theme::BRAND, theme::BRAND_INK),
    };
    let s_rect = R::new(x, y, w0, card_h);
    gfx::fill_rrect(rt, s_rect, 12.0, gfx::rgb(card_bg));
    g.fill_icon(rt, &icons::SHIELD, (s_rect.x + 18.0, s_rect.y + (card_h - 46.0) / 2.0), 46.0, shield_c);
    if !v.snap.paused() && v.snap.mode != Mode::Unguarded {
        g.stroke_icon(rt, &icons::CHECK, (s_rect.x + 18.0, s_rect.y + (card_h - 46.0) / 2.0), 46.0, 0xFFFFFF, 2.4);
    }
    let sub = match v.snap.paused_left_ms {
        Some(ms) if v.snap.paused() => format!("{} 分钟后恢复", (ms / 60_000).max(1)),
        _ => "共享即清场".to_string(),
    };
    if let (Ok(t1), Ok(t2)) =
        (g.text(v.snap.status_word(), 18.0, theme::W_BOLD, 0.0), g.text(&sub, 12.0, theme::W_REGULAR, 0.0))
    {
        let th = t1.h + 3.0 + t2.h;
        let ty = s_rect.y + (card_h - th) / 2.0;
        gfx::draw_text(rt, &t1, s_rect.x + 78.0, ty, theme::TEXT1);
        gfx::draw_text(rt, &t2, s_rect.x + 78.0, ty + t1.h + 3.0, sub_c);
    }

    // 累计拦截、守护会议（第 4 阶段接统计，本阶段显示 0）
    widgets::draw_stat_card(rt, g, R::new(x + w0 + gap, y, w1, card_h), "0", "累计拦截");
    widgets::draw_stat_card(rt, g, R::new(x + w0 + w1 + 2.0 * gap, y, w2, card_h), "0", "守护会议");
    y += card_h + 14.0;

    // 6 个功能开关
    let rows: [(&str, &Icon, &str, bool, HitTarget); 6] = [
        ("home:icons", &icons::MONITOR, "隐藏桌面图标", v.config.features.hide_desktop_icons, HitTarget::FeatIcons),
        ("home:notif", &icons::BELL_OFF, "静默拦截通知", v.config.features.mute_notifications, HitTarget::FeatNotif),
        ("home:audio", &icons::MUTE, "静音黑名单程序", v.config.features.mute_apps, HitTarget::FeatAudio),
        ("home:report", &icons::BAR_CHART, "会后战报", v.config.features.post_meeting_report, HitTarget::FeatReport),
        ("home:whole", &icons::SCREEN_WARN, "整屏共享提醒", v.config.features.whole_screen_tip, HitTarget::FeatWhole),
        ("home:boot", &icons::POWER, "开机启动", v.config.autostart, HitTarget::Autostart),
    ];
    for (id, icon, label, on, target) in rows {
        let r = R::new(x, y, w, LIST_ROW_H);
        let hover = v.hover.as_ref() == Some(&target);
        widgets::draw_list_row(rt, r, None, hover);
        g.stroke_icon(rt, icon, (r.x + 16.0, r.y + (r.h - 20.0) / 2.0), 20.0, theme::TEXT2, 1.8);
        if let Ok(t) = g.text(label, 14.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(rt, &t, r.x + 52.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
        }
        let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
        let (prog, started) = v.toggles.sync(id, on, v.now);
        *animating |= started;
        widgets::draw_toggle(rt, tr, prog);
        hits.push((r, target));
        y += LIST_ROW_H + 8.0;
    }

    // 提示与战报一组
    y += 8.0;
    if let Ok(sec) = g.text("提示与战报", 12.0, theme::W_SEMIBOLD, 0.0) {
        gfx::draw_text(rt, &sec, x + 2.0, y, theme::TEXT3);
        y += sec.h + 8.0;
    }

    // 出现在
    let r = R::new(x, y, w, LIST_ROW_H);
    widgets::draw_list_row(rt, r, None, false);
    if let Ok(t) = g.text("出现在", 14.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, r.x + 16.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
    }
    let mon_opts = ["鼠标所在屏", "主显示器"];
    let mon_rects = widgets::layout_segmented(g, &mon_opts, r.right() - 16.0, r.y + r.h / 2.0);
    let mon_sel = if v.config.popups.monitor == PopupMonitor::Primary { 1 } else { 0 };
    let mon_hov = match v.hover {
        Some(HitTarget::PopupMonitor(PopupMonitor::Cursor)) => Some(0),
        Some(HitTarget::PopupMonitor(PopupMonitor::Primary)) => Some(1),
        _ => None,
    };
    widgets::draw_segmented(rt, g, &mon_opts, &mon_rects, mon_sel, mon_hov);
    hits.push((mon_rects[0], HitTarget::PopupMonitor(PopupMonitor::Cursor)));
    hits.push((mon_rects[1], HitTarget::PopupMonitor(PopupMonitor::Primary)));
    y += LIST_ROW_H + 8.0;

    // 屏幕提示停留
    let r = R::new(x, y, w, LIST_ROW_H);
    widgets::draw_list_row(rt, r, None, false);
    if let Ok(t) = g.text("屏幕提示停留", 14.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, r.x + 16.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
    }
    let toast_vals = [2u32, 3, 5];
    let toast_opts = ["2 秒", "3 秒", "5 秒"];
    let toast_rects = widgets::layout_segmented(g, &toast_opts, r.right() - 16.0, r.y + r.h / 2.0);
    let toast_sel = toast_vals.iter().position(|&s| s == v.config.popups.toast_seconds).unwrap_or(1);
    let toast_hov = match v.hover {
        Some(HitTarget::ToastSeconds(s)) => toast_vals.iter().position(|&x| x == s),
        _ => None,
    };
    widgets::draw_segmented(rt, g, &toast_opts, &toast_rects, toast_sel, toast_hov);
    for (sr, val) in toast_rects.into_iter().zip(toast_vals) {
        hits.push((sr, HitTarget::ToastSeconds(val)));
    }
    y += LIST_ROW_H + 8.0;

    // 战报自动关闭
    let r = R::new(x, y, w, LIST_ROW_H);
    widgets::draw_list_row(rt, r, None, false);
    if let Ok(t) = g.text("战报自动关闭", 14.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, r.x + 16.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
    }
    let rep_vals = [5u32, 8, 15, 0];
    let rep_opts = ["5 秒", "8 秒", "15 秒", "不自动关闭"];
    let rep_rects = widgets::layout_segmented(g, &rep_opts, r.right() - 16.0, r.y + r.h / 2.0);
    let rep_sel = rep_vals.iter().position(|&s| s == v.config.popups.report_seconds).unwrap_or(1);
    let rep_hov = match v.hover {
        Some(HitTarget::ReportSeconds(s)) => rep_vals.iter().position(|&x| x == s),
        _ => None,
    };
    widgets::draw_segmented(rt, g, &rep_opts, &rep_rects, rep_sel, rep_hov);
    for (sr, val) in rep_rects.into_iter().zip(rep_vals) {
        hits.push((sr, HitTarget::ReportSeconds(val)));
    }
    y + LIST_ROW_H
}

fn paint_blacklist(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    let animating = &mut *p.animating;
    y = draw_page_title(rt, g, x, y, "黑名单");

    // 内置程序（来自 rules/default.json 或本地覆盖）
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
        if let Ok(t) = g.text_clipped(&app.name, 14.0, theme::W_REGULAR, w - 130.0) {
            gfx::draw_text(rt, &t, r.x + 62.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
        }
        let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
        let (prog, started) = v.toggles.sync(&format!("bl:{}", app.id), on, v.now);
        *animating |= started;
        widgets::draw_toggle(rt, tr, prog);
        hits.push((r, target));
        y += LIST_ROW_H + 8.0;
    }

    // 用户自己添加的程序（可删）
    for (idx, app) in v.config.custom_apps.iter().enumerate() {
        let r = R::new(x, y, w, LIST_ROW_H);
        let del_r = R::new(r.right() - 16.0 - TOGGLE_W - 10.0 - 28.0, r.y + (r.h - 28.0) / 2.0, 28.0, 28.0);
        let del_target = HitTarget::RemoveCustom(idx);
        let tog_target = HitTarget::ToggleCustom(idx);
        let row_hover = v.hover.as_ref() == Some(&tog_target);
        widgets::draw_list_row(rt, r, None, row_hover);
        let icon_key = format!("custom:{}", app.exe.to_ascii_lowercase());
        draw_app_icon(
            rt,
            g,
            R::new(r.x + 16.0, r.y + (r.h - 32.0) / 2.0, 32.0, 32.0),
            v.app_icons.get(&icon_key),
            &icons::APP_WIN,
        );
        if let Ok(name) = g.text_clipped(&app.name, 14.0, theme::W_REGULAR, w - 190.0) {
            if let Ok(exe) = g.text_clipped(&app.exe, 11.0, theme::W_REGULAR, w - 190.0) {
                let th = name.h + 2.0 + exe.h;
                let ty = r.y + (r.h - th) / 2.0;
                gfx::draw_text(rt, &name, r.x + 62.0, ty, theme::TEXT1);
                gfx::draw_text(rt, &exe, r.x + 62.0, ty + name.h + 2.0, theme::TEXT3);
            } else {
                gfx::draw_text(rt, &name, r.x + 62.0, r.y + (r.h - name.h) / 2.0, theme::TEXT1);
            }
        }
        // 删除按钮
        if v.hover.as_ref() == Some(&del_target) {
            gfx::fill_rrect(rt, del_r, 6.0, gfx::rgb(theme::DANGER_BG));
        }
        let del_ic = if v.hover.as_ref() == Some(&del_target) { theme::DANGER_FG } else { theme::MUTED_TEXT };
        g.stroke_icon(rt, &icons::TRASH, (del_r.x + 6.0, del_r.y + 6.0), 16.0, del_ic, 1.8);

        let tr = R::new(r.right() - 16.0 - TOGGLE_W, r.y + (r.h - TOGGLE_H) / 2.0, TOGGLE_W, TOGGLE_H);
        let (prog, started) = v.toggles.sync(&icon_key, app.enabled, v.now);
        *animating |= started;
        widgets::draw_toggle(rt, tr, prog);

        // 先放删除按钮（命中优先）再放整行切换
        hits.push((del_r, del_target));
        hits.push((r, tog_target));
        y += LIST_ROW_H + 8.0;
    }

    // 底部虚线框「＋ 添加程序」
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
    y += 48.0;

    if let Some(err) = v.blacklist_err {
        y += 8.0;
        if let Ok(t) = g.text_wrap(err, 12.0, theme::W_REGULAR, w) {
            gfx::draw_text(rt, &t, x + 2.0, y, theme::DANGER_FG);
            y += t.h;
        }
    }
    y
}

fn paint_keywords(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    let kw_edit_rect = &mut *p.kw_edit_rect;
    y = draw_page_title(rt, g, x, y, "关键词");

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

    // 实时预览（第 4 阶段接上）
    if let Ok(sec) = g.text("实时预览", 12.0, theme::W_SEMIBOLD, 0.0) {
        gfx::draw_text(rt, &sec, x + 2.0, y, theme::TEXT3);
        y += sec.h + 8.0;
    }
    let prev_r = R::new(x, y, w, 52.0);
    widgets::draw_list_row(rt, prev_r, None, false);
    if let Ok(t) = g.text("浏览器关键词识别下个版本接上", 13.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, prev_r.x + 16.0, prev_r.y + (prev_r.h - t.h) / 2.0, theme::TEXT3);
    }
    y += 52.0 + 12.0;

    // 后台标签局限提示（系统设计第 165 行）
    if let Ok(note) = g.text_wrap(
        "仅识别浏览器当前显示的标签页，后台标签的标题仍会出现在标签栏里，敏感标签请拖到单独的窗口。",
        12.0,
        theme::W_REGULAR,
        w - 4.0,
    ) {
        gfx::draw_text(rt, &note, x + 2.0, y, theme::TEXT3);
        y += note.h;
    }
    y
}

fn paint_hotkeys(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    y = draw_page_title(rt, g, x, y, "热键");

    let items = [
        (HotkeySlot::Clear, "清场 / 恢复", &v.config.hotkeys.toggle_clear),
        (HotkeySlot::Pause, "暂停 1 小时", &v.config.hotkeys.pause),
    ];
    for (slot, label, raw) in items {
        let r = R::new(x, y, w, 64.0);
        let target = HitTarget::RecordHotkey(slot);
        let recording = v.recording == Some(slot);
        let hover = v.hover.as_ref() == Some(&target);
        widgets::draw_list_row(rt, r, None, hover);
        if let Ok(t) = g.text(label, 14.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(rt, &t, r.x + 16.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
        }
        let formatted = Hotkey::parse(raw).map(|k| k.format()).unwrap_or_else(|| raw.clone());
        let kw = widgets::measure_keycaps(g, &formatted, recording);
        widgets::draw_keycaps(rt, g, &formatted, r.right() - 16.0 - kw, r.y + (r.h - KEYCAP_H) / 2.0, recording, hover);
        hits.push((r, target));
        y += 64.0 + 8.0;

        if let Some((err_slot, msg)) = v.hotkey_err
            && err_slot == slot
            && let Ok(t) = g.text(msg, 12.0, theme::W_REGULAR, 0.0)
        {
            gfx::draw_text(rt, &t, x + 4.0, y - 2.0, theme::DANGER_FG);
            y += t.h + 6.0;
        }
    }
    if v.recording.is_some()
        && let Ok(t) = g.text(
            "请按下带修饰键的新组合（Ctrl / Alt / Shift / Win + 字母、数字或 F1–F24），按 Esc 取消。",
            12.0,
            theme::W_REGULAR,
            0.0,
        )
    {
        gfx::draw_text(rt, &t, x + 4.0, y + 4.0, theme::BRAND_INK);
        y += t.h + 8.0;
    }
    y
}

fn paint_meetings(rt: &ID2D1RenderTarget, g: &Gfx, v: &mut View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    let animating = &mut *p.animating;
    y = draw_page_title(rt, g, x, y, "会议软件");

    for app in &v.base_rules.meeting_apps {
        let r = R::new(x, y, w, LIST_ROW_H);
        let on = v.config.meeting_enabled(&app.id);
        let target = HitTarget::ToggleMeeting(app.id.clone());
        widgets::draw_list_row(rt, r, None, v.hover.as_ref() == Some(&target));
        draw_app_icon(
            rt,
            g,
            R::new(r.x + 16.0, r.y + (r.h - 32.0) / 2.0, 32.0, 32.0),
            v.app_icons.get(&format!("meet:{}", app.id)),
            &icons::VIDEO,
        );
        let mut label_right = r.x + 62.0;
        if let Ok(t) = g.text(&app.name, 14.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(rt, &t, r.x + 62.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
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
        *animating |= started;
        widgets::draw_toggle(rt, tr, prog);
        hits.push((r, target));
        y += LIST_ROW_H + 8.0;
    }
    y
}

fn paint_about(rt: &ID2D1RenderTarget, g: &Gfx, v: &View<'_>, p: &mut PageCtx<'_>) -> f32 {
    let (x, mut y, w) = (p.x, p.y, p.w);
    let hits = &mut *p.hits;
    let cx = x + w / 2.0;
    y += 14.0;
    let badge = R::new(cx - 36.0, y, 72.0, 72.0);
    gfx::fill_rrect(rt, badge, 20.0, gfx::rgb(theme::BRAND_TINT));
    g.fill_icon(rt, &icons::SHIELD, (badge.x + 15.0, badge.y + 15.0), 42.0, theme::BRAND);
    g.stroke_icon(rt, &icons::CHECK, (badge.x + 15.0, badge.y + 15.0), 42.0, 0xFFFFFF, 2.4);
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
    if let Ok(t) = g.text("开会共享屏幕时，替你藏好聊天、弹窗和声音。", 14.0, theme::W_REGULAR, 0.0)
    {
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
