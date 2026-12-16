//! 自绘控件。第 2 阶段先做战报要用的胶囊按钮；开关、快捷开关块、列表行、导航项等随第 3 阶段的界面一起做。

use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::core::Result;

use super::anim::{EASE, Tween, lerp};
use super::gfx::{self, Gfx, R, Shadow, Text, theme};
use super::icons::Icon;

/// 原型 .lift 悬停：上移 1px + 0 6px 16px rgba(31,41,51,.08)，过渡 .15s
const LIFT_MS: u64 = 150;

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

    pub fn draw(&self, dc: &ID2D1DeviceContext, g: &Gfx, now: u64) {
        let v = self.lift(now);
        let r = self.rect.offset(0.0, -v);
        let radius = r.h / 2.0;
        if v > 0.01 {
            gfx::shadow(dc, r, radius, Shadow { ring: 0.0, dy: 6.0, blur: 16.0, alpha: 0.08 * v });
        }
        let (bg, fg) = if self.primary { (theme::BRAND, theme::BRAND_ON) } else { (theme::CARD, theme::TEXT1) };
        gfx::fill_rrect(dc, r, radius, gfx::rgb(bg));
        if !self.primary {
            gfx::stroke_rrect(dc, r.inflate(-0.5), radius - 0.5, 1.0, gfx::rgb(theme::BORDER));
        }
        let mut x = r.x + 22.0;
        if let Some(icon) = self.icon {
            g.stroke_icon(dc, icon, (x, r.y + (r.h - 16.0) / 2.0), 16.0, fg, 2.2);
            x += 16.0 + 6.0;
        }
        gfx::draw_text(dc, &self.label, x, r.y + (r.h - self.label.h) / 2.0, fg);
    }
}
