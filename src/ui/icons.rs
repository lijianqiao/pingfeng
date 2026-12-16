//! 图标：照原型的 SVG 抄过来，24×24 视框（盾牌品牌图形另有 32 视框）。线性图标 2px 描边、圆角端点。

pub enum Part {
    Path(&'static str),
    /// x, y, w, h, 圆角
    Rect(f32, f32, f32, f32, f32),
}

pub struct Icon {
    pub parts: &'static [Part],
    /// 视框边长
    pub view: f32,
}

macro_rules! icon {
    ($name:ident, $($part:expr),+) => {
        pub const $name: Icon = Icon { parts: &[$($part),+], view: 24.0 };
    };
}

use Part::{Path, Rect};

// 实心盾牌（S4、S5 头部）
icon!(SHIELD, Path("M12 2 4 5v6c0 5 3.4 9.4 8 11 4.6-1.6 8-6 8-11V5z"));
// 盾牌上的白色对勾（S4）
icon!(CHECK, Path("m8.5 12 2.5 2.5 4.5-5"));
// S5 四格
icon!(CHAT, Path("M21 12a8 8 0 0 1-11.6 7.1L4 20l1-4.6A8 8 0 1 1 21 12z"));
icon!(WINDOW, Rect(3.0, 4.0, 18.0, 16.0, 2.0), Path("M3 9h18"));
icon!(FILE, Path("M6 3h9l4 4v14H6z"), Path("M14 3v5h5"));
icon!(MUTE, Path("M4 9v6h4l5 4V5L8 9zM22 9l-6 6M16 9l6 6"));
// S5 按钮「分享」
icon!(SHARE, Path("M4 12v7a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-7M16 6l-4-4-4 4M12 2v13"));
// S5 提醒行（整屏共享、没藏住的窗口）
icon!(SCREEN_WARN, Rect(3.0, 4.0, 18.0, 13.0, 2.0), Path("M8 21h8M12 8v3M12 14h.01"));
// 系统通知横幅（战报里代替程序图标）
icon!(BELL, Path("M18 8a6 6 0 0 0-12 0c0 7-3 9-3 9h18s-3-2-3-9M13.73 21a2 2 0 0 1-3.46 0"));

/// 单测用：所有 path，保证都能解析
#[cfg(test)]
pub const ALL_PATHS: &[&str] = &[
    "M12 2 4 5v6c0 5 3.4 9.4 8 11 4.6-1.6 8-6 8-11V5z",
    "m8.5 12 2.5 2.5 4.5-5",
    "M21 12a8 8 0 0 1-11.6 7.1L4 20l1-4.6A8 8 0 1 1 21 12z",
    "M3 9h18",
    "M6 3h9l4 4v14H6z",
    "M14 3v5h5",
    "M4 9v6h4l5 4V5L8 9zM22 9l-6 6M16 9l6 6",
    "M4 12v7a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-7M16 6l-4-4-4 4M12 2v13",
    "M8 21h8M12 8v3M12 14h.01",
    "M18 8a6 6 0 0 0-12 0c0 7-3 9-3 9h18s-3-2-3-9M13.73 21a2 2 0 0 1-3.46 0",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_paths_listed() {
        for icon in [&SHIELD, &CHECK, &CHAT, &WINDOW, &FILE, &MUTE, &SHARE, &SCREEN_WARN, &BELL] {
            for p in icon.parts {
                if let Part::Path(d) = p {
                    assert!(ALL_PATHS.contains(d), "ALL_PATHS 漏了 {d}");
                }
            }
        }
    }
}
