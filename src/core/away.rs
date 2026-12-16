//! 离开电脑一段时间：只清场（系统设计「触发方式 · 离开电脑一段时间」）。纯逻辑，可在任何平台单测。
//!
//! - core 每秒看一次距上次键盘鼠标输入过了多久，到点且能清场就清场。
//! - 一次离开只触发一次：清场后再有输入才重新计时。
//! - 已在保护中、游戏模式中不触发，这次离开也不再算（要等下一次输入）。
//! - 全屏看视频、放 PPT、正在播放音视频、锁屏时不算离开：这次离开作废，从下一次输入重新算起。

/// 闲了这么久才去查全屏、播放这些（不用每秒都查）
const CHECK_AFTER_MS: u32 = 5_000;

#[derive(Debug, Default)]
pub struct Away {
    /// 这次离开（以「最后一次输入的时刻」标识）已经触发过或作废了
    done: Option<u32>,
}

impl Away {
    /// last_input：最后一次输入的 tick；idle_ms：离现在多久；can_clear：没在保护、不是游戏模式；
    /// busy：现在是不是全屏 / 演示 / 正在播放 / 锁屏（只在需要时才调用）。返回 true 表示该清场了。
    pub fn check(
        &mut self,
        last_input: u32,
        idle_ms: u32,
        threshold_ms: u64,
        can_clear: bool,
        busy: impl FnOnce() -> bool,
    ) -> bool {
        if self.done == Some(last_input) {
            return false;
        }
        if !can_clear {
            self.done = Some(last_input);
            return false;
        }
        if idle_ms < CHECK_AFTER_MS {
            return false;
        }
        if busy() {
            self.done = Some(last_input);
            return false;
        }
        if idle_ms as u64 >= threshold_ms {
            self.done = Some(last_input);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIVE_MIN: u64 = 300_000;

    #[test]
    fn fires_once_per_absence() {
        let mut a = Away::default();
        assert!(!a.check(100, 60_000, FIVE_MIN, true, || false));
        assert!(a.check(100, 300_000, FIVE_MIN, true, || false), "到点清场");
        assert!(!a.check(100, 400_000, FIVE_MIN, true, || false), "同一次离开只触发一次");
        // 回来动了一下（新的输入），再离开 5 分钟又触发
        assert!(!a.check(900_000, 1_000, FIVE_MIN, true, || false));
        assert!(a.check(900_000, 300_500, FIVE_MIN, true, || false));
    }

    #[test]
    fn busy_cancels_this_absence() {
        let mut a = Away::default();
        // 全屏看视频：这次离开作废
        assert!(!a.check(100, 10_000, FIVE_MIN, true, || true));
        // 视频放完了，还是没有输入：不触发
        assert!(!a.check(100, 600_000, FIVE_MIN, true, || false));
        // 有了新输入，从这里重新算
        assert!(a.check(700_000, 300_000, FIVE_MIN, true, || false));
    }

    #[test]
    fn not_while_protecting_or_game() {
        let mut a = Away::default();
        assert!(!a.check(100, 600_000, FIVE_MIN, false, || false));
        assert!(!a.check(100, 700_000, FIVE_MIN, true, || false), "保护结束了，但这次离开不再算");
    }

    #[test]
    fn busy_not_queried_while_active() {
        let mut a = Away::default();
        assert!(!a.check(100, 1_000, FIVE_MIN, true, || panic!("刚动过鼠标，不该去查")));
    }
}
