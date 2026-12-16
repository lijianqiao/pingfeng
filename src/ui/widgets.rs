//! 自绘控件：照原型包 04 / design-tokens.json 和 Main.dc.html 绘制。
//!
//! 包含：
//! - 胶囊按钮（Button，带 .lift 悬停过渡，S5 / S6 用）
//! - 开关（Toggle / ToggleTrack，42×22，200ms 过渡，S3 / S6 用）
//! - 快捷开关块（QuickTile，64px 高，150ms 过渡，S2 用）
//! - 列表行（draw_list_row，58px 白卡片行，S3 / S6 用）
//! - 侧栏导航项（draw_nav_item，40px，选中态左竖条 + 薄荷浅底，S3 用）
//! - 统计格（draw_stat_card，S3 概览用）
//! - 胶囊标签（draw_pill，带删除叉号，S3 关键词用）
//! - 分段按钮（draw_segmented / hit_segmented，S3 概览「提示与战报」用）
//! - 键帽（draw_keycaps / measure_keycaps，S3 热键 / S6 第 3 步用）
//! - 步骤点（draw_step_dots，S6 首次引导用）
//! - 滚动区（ScrollView，滚轮 + 右侧细滚动条，S3 / S6 用）

use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext, ID2D1RenderTarget};
use windows::core::{Interface, Result};

use super::anim::{EASE, Tween, lerp};
use super::gfx::{self, Gfx, R, Shadow, Text, theme};
use super::icons::{self, Icon};

/// 原型 .lift 悬停：上移 1px + 0 6px 16px rgba(31,41,51,.08)，过渡 .15s
const LIFT_MS: u64 = 150;
/// 开关过渡时长（原型：transition .2s）
const TOGGLE_MS: u64 = 200;
/// 快捷开关块过渡时长
const TILE_MS: u64 = 150;

/// 胶囊按钮：高 42，左右内边距 22，全圆角；主按钮薄荷底深绿字，次按钮白底灰边。
pub struct Button {
    pub rect: R,
    label: Text,
    icon: Option<&'static Icon>,
    primary: bool,
    /// 悬停程度 0..1 的过渡
    from: f32,
    to: f32,
    tween: Option<Tween>,
}

impl Button {
    pub const H: f32 = 42.0;

    pub fn new(g: &Gfx, label: &str, icon: Option<&'static Icon>, primary: bool) -> Result<Button> {
        let label = g.text(label, 14.0, if primary { theme::W_BOLD } else { theme::W_REGULAR }, 0.0)?;
        let w = 22.0 + icon.map_or(0.0, |_| 16.0 + 6.0) + label.w + 22.0;
        Ok(Button { rect: R::new(0.0, 0.0, w, Self::H), label, icon, primary, from: 0.0, to: 0.0, tween: None })
    }

    pub fn lift(&self, now: u64) -> f32 {
        match self.tween {
            Some(t) => lerp(self.from, self.to, t.value(now)),
            None => self.to,
        }
    }

    /// 悬停状态变了：从当前位置开始过渡
    pub fn set_hover(&mut self, on: bool, now: u64) {
        let target = if on { 1.0 } else { 0.0 };
        if target != self.to {
            self.from = self.lift(now);
            self.to = target;
            self.tween = Some(Tween::new(now, LIFT_MS, EASE));
        }
    }

    /// 过渡还在走
    pub fn animating(&mut self, now: u64) -> bool {
        if self.tween.is_some_and(|t| t.done(now)) {
            self.tween = None;
        }
        self.tween.is_some()
    }

    pub fn draw(&self, rt: &ID2D1RenderTarget, g: &Gfx, now: u64) {
        let v = self.lift(now);
        let r = self.rect.offset(0.0, -v);
        let radius = r.h / 2.0;
        if v > 0.01
            && let Ok(dc) = rt.cast::<ID2D1DeviceContext>()
        {
            gfx::shadow(&dc, r, radius, Shadow { ring: 0.0, dy: 6.0, blur: 16.0, alpha: 0.08 * v });
        }
        let (bg, fg) = if self.primary { (theme::BRAND, theme::BRAND_ON) } else { (theme::CARD, theme::TEXT1) };
        gfx::fill_rrect(rt, r, radius, gfx::rgb(bg));
        if !self.primary {
            gfx::stroke_rrect(rt, r.inflate(-0.5), radius - 0.5, 1.0, gfx::rgb(theme::BORDER));
        }
        let mut x = r.x + 22.0;
        if let Some(icon) = self.icon {
            g.stroke_icon(rt, icon, (x, r.y + (r.h - 16.0) / 2.0), 16.0, fg, 2.2);
            x += 16.0 + 6.0;
        }
        gfx::draw_text(rt, &self.label, x, r.y + (r.h - self.label.h) / 2.0, fg);
    }
}

/// 单个布尔开关的过渡状态（0.0 = 关，1.0 = 开）。
#[derive(Debug, Clone, Copy)]
pub struct AnimVal {
    from: f32,
    to: f32,
    tween: Option<Tween>,
}

impl AnimVal {
    pub fn new(on: bool) -> AnimVal {
        let v = if on { 1.0 } else { 0.0 };
        AnimVal { from: v, to: v, tween: None }
    }

    pub fn value(&self, now: u64) -> f32 {
        match self.tween {
            Some(t) => lerp(self.from, self.to, t.value(now)),
            None => self.to,
        }
    }

    pub fn set(&mut self, on: bool, now: u64, dur_ms: u64) -> bool {
        let target = if on { 1.0 } else { 0.0 };
        if (target - self.to).abs() > f32::EPSILON {
            self.from = self.value(now);
            self.to = target;
            self.tween = Some(Tween::new(now, dur_ms, EASE));
            return true;
        }
        false
    }

    pub fn animating(&mut self, now: u64) -> bool {
        if self.tween.is_some_and(|t| t.done(now)) {
            self.tween = None;
        }
        self.tween.is_some()
    }
}

/// 按键名缓存一组开关的过渡状态（动态列表或切页时直接按 id 取进度）。
#[derive(Default)]
pub struct ToggleAnims {
    map: HashMap<String, AnimVal>,
}

impl ToggleAnims {
    /// 同步目标状态并返回当前进度 0..1。有变化时返回 true 表示需要启动动画定时器。
    pub fn sync(&mut self, id: &str, on: bool, now: u64) -> (f32, bool) {
        if let Some(a) = self.map.get_mut(id) {
            let started = a.set(on, now, TOGGLE_MS);
            (a.value(now), started)
        } else {
            self.map.insert(id.to_string(), AnimVal::new(on));
            (if on { 1.0 } else { 0.0 }, false)
        }
    }

    pub fn animating(&mut self, now: u64) -> bool {
        let mut any = false;
        for a in self.map.values_mut() {
            any |= a.animating(now);
        }
        any
    }
}

/// 开关（42×22，圆角 11，圆球直径 14）：按进度 t（0=关，1=开）绘制。
pub const TOGGLE_W: f32 = 42.0;
pub const TOGGLE_H: f32 = 22.0;

pub fn draw_toggle(rt: &ID2D1RenderTarget, r: R, t: f32) {
    let t = t.clamp(0.0, 1.0);
    let bg = gfx::lerp_color(theme::CARD, theme::BRAND, t);
    let bd = gfx::lerp_color(theme::TOGGLE_OFF_BORDER, theme::BRAND, t);
    let knob = gfx::lerp_color(theme::TOGGLE_OFF_KNOB, theme::CARD, t);
    gfx::fill_rrect(rt, r, r.h / 2.0, bg);
    gfx::stroke_rrect(rt, r.inflate(-0.5), r.h / 2.0 - 0.5, 1.0, bd);
    let cx = lerp(r.x + 11.0, r.x + r.w - 11.0, t);
    let cy = r.y + r.h / 2.0;
    gfx::fill_circle(rt, cx, cy, 7.0, knob);
}

/// S2 快捷开关块（高 64，圆角 10）：开 = 薄荷绿实底 + 深绿字，关 = 白底灰边。
pub struct QuickTile {
    pub rect: R,
    pub icon: &'static Icon,
    pub label: &'static str,
    pub anim: AnimVal,
}

impl QuickTile {
    pub const H: f32 = 64.0;

    pub fn new(icon: &'static Icon, label: &'static str, on: bool) -> QuickTile {
        QuickTile { rect: R::default(), icon, label, anim: AnimVal::new(on) }
    }

    pub fn set_on(&mut self, on: bool, now: u64) -> bool {
        self.anim.set(on, now, TILE_MS)
    }

    pub fn draw(&self, rt: &ID2D1RenderTarget, g: &Gfx, now: u64, hover: bool) {
        let t = self.anim.value(now);
        let bg = gfx::lerp_color(theme::CARD, theme::BRAND, t);
        let bd = gfx::lerp_color(theme::TILE_OFF_BORDER, theme::BRAND, t);
        let fg = gfx::lerp_color(theme::TEXT2, theme::BRAND_ON, t);
        gfx::fill_rrect(rt, self.rect, 10.0, bg);
        if hover {
            gfx::fill_rrect(rt, self.rect, 10.0, gfx::rgba(theme::TEXT1, if t > 0.5 { 0.06 } else { 0.04 }));
        }
        gfx::stroke_rrect(rt, self.rect.inflate(-0.5), 9.5, 1.0, bd);
        let Ok(txt) = g.text(self.label, 12.0, theme::W_SEMIBOLD, 0.0) else { return };
        let content_h = 20.0 + 6.0 + txt.h;
        let top = self.rect.y + (self.rect.h - content_h) / 2.0;
        g.stroke_icon_color(rt, self.icon, (self.rect.x + (self.rect.w - 20.0) / 2.0, top), 20.0, fg, 2.0);
        gfx::draw_text_color(rt, &txt, self.rect.x + (self.rect.w - txt.w) / 2.0, top + 20.0 + 6.0, fg);
    }
}

/// 列表行白卡片（最小高 58，圆角 10，1px 边框）。custom_bg 非 None 时用自定义底色且无边框（如关于页隐私行）。
pub const LIST_ROW_H: f32 = 58.0;

pub fn draw_list_row(rt: &ID2D1RenderTarget, r: R, custom_bg: Option<u32>, hover: bool) {
    let bg = custom_bg.unwrap_or(theme::CARD);
    gfx::fill_rrect(rt, r, 10.0, gfx::rgb(bg));
    if hover {
        gfx::fill_rrect(rt, r, 10.0, gfx::rgba(theme::TEXT1, 0.035));
    }
    if custom_bg.is_none() {
        gfx::stroke_rrect(rt, r.inflate(-0.5), 9.5, 1.0, gfx::rgb(theme::LINE));
    }
}

/// 侧栏导航项（高 40，圆角 8，选中时左 3×16 竖条 + 薄荷浅底 + 深绿图标）。
pub const NAV_ITEM_H: f32 = 40.0;

pub fn draw_nav_item(rt: &ID2D1RenderTarget, g: &Gfx, r: R, icon: &Icon, label: &str, active: bool, hover: bool) {
    if active {
        gfx::fill_rrect(rt, r, 8.0, gfx::rgba(theme::BRAND, 0.10));
        gfx::fill_rrect(rt, R::new(r.x, r.y + 12.0, 3.0, 16.0), 1.5, gfx::rgb(theme::BRAND));
    } else if hover {
        gfx::fill_rrect(rt, r, 8.0, gfx::rgba(theme::TEXT1, 0.05));
    }
    let ic = if active { theme::BRAND_INK } else { theme::TEXT2 };
    let fw = if active { theme::W_SEMIBOLD } else { theme::W_REGULAR };
    g.stroke_icon(rt, icon, (r.x + 12.0, r.y + (r.h - 17.0) / 2.0), 17.0, ic, 1.9);
    if let Ok(t) = g.text(label, 13.0, fw, 0.0) {
        gfx::draw_text(rt, &t, r.x + 12.0 + 17.0 + 12.0, r.y + (r.h - t.h) / 2.0, theme::TEXT1);
    }
}

/// 统计格（白底圆角 12，30px 粗体数字 + 12px 灰标签）。
pub fn draw_stat_card(rt: &ID2D1RenderTarget, g: &Gfx, r: R, value: &str, label: &str) {
    gfx::fill_rrect(rt, r, 12.0, gfx::rgb(theme::CARD));
    gfx::stroke_rrect(rt, r.inflate(-0.5), 11.5, 1.0, gfx::rgb(theme::LINE));
    if let Ok(v) = g.number(value, 30.0, theme::W_BOLD, 0.0) {
        gfx::draw_text(rt, &v, r.x + 16.0, r.y + 14.0, theme::TEXT1);
        if let Ok(l) = g.text(label, 12.0, theme::W_REGULAR, 0.0) {
            gfx::draw_text(rt, &l, r.x + 16.0, r.y + 14.0 + v.h + 2.0, theme::TEXT3);
        }
    }
}

/// 关键词胶囊标签（高 30，全圆角，文字 + 右侧 26×26 删除叉号）。返回 (整块宽度, 删除按钮矩形)。
pub const PILL_H: f32 = 30.0;

pub fn measure_pill(g: &Gfx, text: &str) -> f32 {
    let tw = g.text(text, 13.0, theme::W_REGULAR, 0.0).map_or(32.0, |t| t.w);
    12.0 + tw + 2.0 + 26.0 + 2.0
}

pub fn draw_pill(rt: &ID2D1RenderTarget, g: &Gfx, r: R, text: &str, close_hover: bool) -> R {
    gfx::fill_rrect(rt, r, r.h / 2.0, gfx::rgb(theme::PILL_BG));
    if let Ok(t) = g.text(text, 13.0, theme::W_REGULAR, 0.0) {
        gfx::draw_text(rt, &t, r.x + 12.0, r.y + (r.h - t.h) / 2.0, theme::BRAND_INK);
    }
    let close_r = R::new(r.right() - 28.0, r.y + (r.h - 26.0) / 2.0, 26.0, 26.0);
    if close_hover {
        gfx::fill_circle(
            rt,
            close_r.x + close_r.w / 2.0,
            close_r.y + close_r.h / 2.0,
            11.0,
            gfx::rgba(theme::BRAND_INK, 0.12),
        );
    }
    g.stroke_icon(rt, &icons::CLOSE, (close_r.x + 8.0, close_r.y + 8.0), 10.0, theme::BRAND_INK, 2.2);
    close_r
}

/// 分段按钮（胶囊式单选，S3 概览「提示与战报」用）。返回每一段的矩形。
pub const SEG_H: f32 = 32.0;

pub fn layout_segmented(g: &Gfx, options: &[&str], right_x: f32, center_y: f32) -> Vec<R> {
    let mut widths: Vec<f32> = Vec::with_capacity(options.len());
    for opt in options {
        let tw = g.text(opt, 12.0, theme::W_SEMIBOLD, 0.0).map_or(40.0, |t| t.w);
        widths.push((tw + 20.0).max(40.0));
    }
    let total_w: f32 = widths.iter().sum::<f32>() + 6.0;
    let mut x = right_x - total_w + 3.0;
    let y = center_y - (SEG_H - 6.0) / 2.0;
    let mut rects = Vec::with_capacity(options.len());
    for w in widths {
        rects.push(R::new(x, y, w, SEG_H - 6.0));
        x += w;
    }
    rects
}

pub fn draw_segmented(
    rt: &ID2D1RenderTarget,
    g: &Gfx,
    options: &[&str],
    rects: &[R],
    selected: usize,
    hover: Option<usize>,
) {
    let (Some(first), Some(last)) = (rects.first(), rects.last()) else { return };
    let track = R::new(first.x - 3.0, first.y - 3.0, last.right() - first.x + 6.0, SEG_H);
    gfx::fill_rrect(rt, track, 8.0, gfx::rgb(theme::PAGE));
    for (i, (opt, &r)) in options.iter().zip(rects).enumerate() {
        let is_sel = i == selected;
        if is_sel {
            gfx::fill_rrect(rt, r, 6.0, gfx::rgb(theme::CARD));
            gfx::stroke_rrect(rt, r.inflate(-0.5), 5.5, 1.0, gfx::rgb(theme::LINE));
        } else if hover == Some(i) {
            gfx::fill_rrect(rt, r, 6.0, gfx::rgba(theme::TEXT1, 0.05));
        }
        let (fg, fw) = if is_sel { (theme::BRAND_INK, theme::W_SEMIBOLD) } else { (theme::TEXT2, theme::W_REGULAR) };
        if let Ok(t) = g.text(opt, 12.0, fw, 0.0) {
            gfx::draw_text(rt, &t, r.x + (r.w - t.w) / 2.0, r.y + (r.h - t.h) / 2.0, fg);
        }
    }
}

/// 键帽（S3 热键页、S6 第 3 步用）：把 "Ctrl+Alt+H" 按 "+" 拆成多枚立体键帽，右对齐或居中。
/// `recording == true` 时画薄荷浅底录制提示。返回整组键帽占用的矩形。
pub const KEYCAP_H: f32 = 28.0;

pub fn measure_keycaps(g: &Gfx, combo: &str, recording: bool) -> f32 {
    if recording {
        let tw = g.text("请按下新组合…", 12.0, theme::W_SEMIBOLD, 0.0).map_or(96.0, |t| t.w);
        return tw + 24.0;
    }
    let parts: Vec<&str> = combo.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return 60.0;
    }
    let mut total = 0.0f32;
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            total += 5.0;
        }
        let tw = g.text(p, 12.0, theme::W_SEMIBOLD, 0.0).map_or(20.0, |t| t.w);
        total += (tw + 18.0).max(28.0);
    }
    total
}

pub fn draw_keycaps(
    rt: &ID2D1RenderTarget,
    g: &Gfx,
    combo: &str,
    left_x: f32,
    top_y: f32,
    recording: bool,
    hover: bool,
) -> R {
    let w = measure_keycaps(g, combo, recording);
    let bounds = R::new(left_x, top_y, w, KEYCAP_H);
    if recording {
        gfx::fill_rrect(rt, bounds, 8.0, gfx::rgb(theme::BRAND_TINT));
        gfx::stroke_rrect(rt, bounds.inflate(-0.5), 7.5, 1.5, gfx::rgb(theme::BRAND));
        if let Ok(t) = g.text("请按下新组合…", 12.0, theme::W_SEMIBOLD, 0.0) {
            gfx::draw_text(
                rt,
                &t,
                bounds.x + (bounds.w - t.w) / 2.0,
                bounds.y + (bounds.h - t.h) / 2.0,
                theme::BRAND_INK,
            );
        }
        return bounds;
    }
    let parts: Vec<&str> = combo.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
    let mut x = left_x;
    for p in parts {
        let tw = g.text(p, 12.0, theme::W_SEMIBOLD, 0.0).map_or(20.0, |t| t.w);
        let kw = (tw + 18.0).max(28.0);
        // 底部 2px 立体阴影边
        let base_r = R::new(x, top_y + 2.0, kw, KEYCAP_H - 2.0);
        gfx::fill_rrect(rt, base_r, 6.0, gfx::rgb(theme::BORDER));
        let face_r = R::new(x, top_y, kw, KEYCAP_H - 2.0);
        gfx::fill_rrect(rt, face_r, 6.0, gfx::rgb(if hover { theme::BRAND_TINT2 } else { theme::CARD }));
        gfx::stroke_rrect(
            rt,
            face_r.inflate(-0.5),
            5.5,
            1.0,
            gfx::rgb(if hover { theme::BRAND } else { theme::BORDER }),
        );
        if let Ok(t) = g.text(p, 12.0, theme::W_SEMIBOLD, 0.0) {
            gfx::draw_text(rt, &t, face_r.x + (face_r.w - t.w) / 2.0, face_r.y + (face_r.h - t.h) / 2.0, theme::TEXT1);
        }
        x += kw + 5.0;
    }
    bounds
}

/// 步骤点（S6 首次引导用）：当前步拉成长胶囊，已完成薄荷绿，未完成浅灰。
pub fn draw_step_dots(rt: &ID2D1RenderTarget, x: f32, cy: f32, current: usize, total: usize) {
    let mut cx = x;
    for i in 0..total {
        let active = i == current;
        let w = if active { 22.0 } else { 8.0 };
        let color = if i <= current { theme::BRAND } else { theme::BORDER };
        gfx::fill_rrect(rt, R::new(cx, cy - 4.0, w, 8.0), 4.0, gfx::rgb(color));
        cx += w + 8.0;
    }
}

/// 滚动区：管偏移、滚轮与右侧细滚动条。
#[derive(Debug, Default)]
pub struct ScrollView {
    pub offset: f32,
    pub content_h: f32,
    pub view: R,
}

impl ScrollView {
    pub fn max_offset(&self) -> f32 {
        (self.content_h - self.view.h).max(0.0)
    }

    pub fn clamp(&mut self) {
        self.offset = self.offset.clamp(0.0, self.max_offset());
    }

    pub fn wheel(&mut self, delta: i16) -> bool {
        let old = self.offset;
        self.offset = (self.offset - (delta as f32 / 120.0) * 48.0).clamp(0.0, self.max_offset());
        (self.offset - old).abs() > 0.1
    }

    pub fn reset(&mut self) {
        self.offset = 0.0;
    }

    /// 内容超过可视高度时在最右侧画一条细滚动条。
    pub fn draw_scrollbar(&self, rt: &ID2D1RenderTarget) {
        let max = self.max_offset();
        if max <= 1.0 || self.content_h <= 0.0 {
            return;
        }
        let track_h = self.view.h - 12.0;
        let thumb_h = (self.view.h / self.content_h * track_h).clamp(28.0, track_h);
        let ratio = self.offset / max;
        let thumb_y = self.view.y + 6.0 + ratio * (track_h - thumb_h);
        let bar = R::new(self.view.right() - 8.0, thumb_y, 4.0, thumb_h);
        gfx::fill_rrect(rt, bar, 2.0, gfx::rgba(theme::TEXT1, 0.20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_view_clamps_and_wheels() {
        let mut sv = ScrollView { offset: 0.0, content_h: 800.0, view: R::new(0.0, 0.0, 500.0, 500.0) };
        assert_eq!(sv.max_offset(), 300.0);
        assert!(sv.wheel(-120));
        assert_eq!(sv.offset, 48.0);
        assert!(!sv.wheel(1200) || sv.offset == 0.0);
        assert_eq!(sv.offset, 0.0);
        sv.offset = 999.0;
        sv.clamp();
        assert_eq!(sv.offset, 300.0);
    }

    #[test]
    fn anim_val_transitions() {
        let mut a = AnimVal::new(false);
        assert_eq!(a.value(0), 0.0);
        assert!(a.set(true, 100, 200));
        assert!(a.animating(150));
        assert!(a.value(150) > 0.0 && a.value(150) < 1.0);
        assert!(!a.animating(300));
        assert_eq!(a.value(300), 1.0);
    }
}
