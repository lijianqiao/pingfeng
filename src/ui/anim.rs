//! 动效：CSS 的 cubic-bezier 缓动和简单补间。纯逻辑，可单测。数值照原型包 04「动效」。

/// cubic-bezier(x1, y1, x2, y2)：给定进度 t（0..1，时间），求输出进度。
#[derive(Debug, Clone, Copy)]
pub struct Ease(pub f32, pub f32, pub f32, pub f32);

/// 原型 pop：cubic-bezier(.2,.8,.2,1)
pub const POP: Ease = Ease(0.2, 0.8, 0.2, 1.0);
/// CSS ease
pub const EASE: Ease = Ease(0.25, 0.1, 0.25, 1.0);

impl Ease {
    fn bez(t: f32, a: f32, b: f32) -> f32 {
        // 端点 0 和 1 的三次贝塞尔
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    }

    fn bez_dt(t: f32, a: f32, b: f32) -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
    }

    pub fn at(&self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        if x == 0.0 || x == 1.0 {
            return x;
        }
        // 先用牛顿法由 x 反求参数 s，不收敛再二分
        let mut s = x;
        for _ in 0..8 {
            let err = Self::bez(s, self.0, self.2) - x;
            if err.abs() < 1e-5 {
                return Self::bez(s, self.1, self.3);
            }
            let d = Self::bez_dt(s, self.0, self.2);
            if d.abs() < 1e-6 {
                break;
            }
            s = (s - err / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        s = x;
        for _ in 0..30 {
            let v = Self::bez(s, self.0, self.2);
            if (v - x).abs() < 1e-5 {
                break;
            }
            if v < x {
                lo = s;
            } else {
                hi = s;
            }
            s = (lo + hi) / 2.0;
        }
        Self::bez(s, self.1, self.3)
    }
}

/// 一段补间：从 start_ms 起 dur_ms 内按缓动走完。
#[derive(Debug, Clone, Copy)]
pub struct Tween {
    pub start_ms: u64,
    pub dur_ms: u64,
    pub ease: Ease,
}

impl Tween {
    pub fn new(now: u64, dur_ms: u64, ease: Ease) -> Tween {
        Tween { start_ms: now, dur_ms, ease }
    }

    /// 缓动后的进度 0..1
    pub fn value(&self, now: u64) -> f32 {
        if self.dur_ms == 0 {
            return 1.0;
        }
        let x = now.saturating_sub(self.start_ms) as f32 / self.dur_ms as f32;
        self.ease.at(x)
    }

    pub fn done(&self, now: u64) -> bool {
        now >= self.start_ms + self.dur_ms
    }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_endpoints_and_shape() {
        for e in [POP, EASE] {
            assert_eq!(e.at(0.0), 0.0);
            assert_eq!(e.at(1.0), 1.0);
            let mut prev = 0.0;
            for i in 1..=20 {
                let v = e.at(i as f32 / 20.0);
                assert!(v >= prev - 1e-4, "单调");
                prev = v;
            }
        }
        // pop 前段很快：走了 25% 的时间就过了一大半
        assert!(POP.at(0.25) > 0.6);
        // 线性曲线
        let lin = Ease(0.0, 0.0, 1.0, 1.0);
        assert!((lin.at(0.3) - 0.3).abs() < 0.02);
    }

    #[test]
    fn tween_progress() {
        let t = Tween::new(1000, 320, POP);
        assert_eq!(t.value(900), 0.0);
        assert_eq!(t.value(1320), 1.0);
        assert!(t.done(1320) && !t.done(1319));
        assert_eq!(lerp(8.0, 0.0, 0.25), 6.0);
    }
}
