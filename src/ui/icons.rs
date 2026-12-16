//! 图标：照原型的 SVG 抄过来，24×24 视框。线性图标 2px 描边、圆角端点；屏风标志实心。

pub enum Part {
    Path(&'static str),
    /// x, y, w, h, 圆角
    Rect(f32, f32, f32, f32, f32),
    /// cx, cy, r
    Circle(f32, f32, f32),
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

use Part::{Circle, Path, Rect};

// 屏风标志（和 exe、托盘图标同一个形状，见 app_icon.rs，64 格按 0.375 缩到 24 格）：
// 左右两扇、中间一扇、两扇上沿的横档，分开填色（Gfx::fill_app_mark）
icon!(SCREEN_SIDES, Path("M3 3 9 4.5V19.5L3 21Z"), Path("M15 3 21 4.5V19.5L15 21Z"));
icon!(SCREEN_MID, Path("M9 4.5 15 3V21L9 19.5Z"));
icon!(SCREEN_RAILS, Rect(4.125, 6.375, 3.75, 0.95, 0.0), Rect(16.125, 6.375, 3.75, 0.95, 0.0));
// S3「添加程序」：从打开的窗口里选 / 选择 exe 文件
icon!(WINDOW, Rect(3.0, 4.0, 18.0, 16.0, 2.0), Path("M3 9h18"));
icon!(FILE, Path("M6 3h9l4 4v14H6z"), Path("M14 3v5h5"));
// S2 快捷开关「声音」、S3 静音名单程序
icon!(MUTE, Path("M4 9v6h4l5 4V5L8 9zM22 9l-6 6M16 9l6 6"));
// S2 快捷开关「通知」
icon!(BELL, Path("M18 8a6 6 0 0 0-12 0c0 7-3 9-3 9h18s-3-2-3-9M13.73 21a2 2 0 0 1-3.46 0"));
// S3 藏新消息
icon!(BELL_OFF, Path("M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9M10.3 21a1.9 1.9 0 0 0 3.4 0M3 3l18 18"));
// S2 头部设置按钮、右键菜单设置
icon!(SLIDERS, Path("M4 7h10M18 7h2M4 17h4M12 17h8"), Circle(16.0, 7.0, 2.0), Circle(10.0, 17.0, 2.0));
// S2 快捷开关「图标」、S3 隐藏桌面图标
icon!(MONITOR, Path("M3 4h18v12H3zM8 20h8M12 16v4"));
// S3 侧栏导航
icon!(HOME, Path("M3 11 12 3l9 8v9a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z"));
icon!(APP_WIN, Path("M4 4h16v16H4zM4 9h16"));
icon!(KEYWORDS, Path("M4 7h16M4 12h10M4 17h7M17 15l4 4M19 11a4 4 0 1 1-8 0 4 4 0 0 1 8 0"));
icon!(KEYBOARD, Path("M2 6h20v12H2zM6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10"));
icon!(VIDEO, Path("M3 6h12v12H3zM15 10l6-3v10l-6-3"));
icon!(INFO, Circle(12.0, 12.0, 9.0), Path("M12 11v5M12 8h.01"));
// S3 概览、隐藏名单、关键词、关于、右键菜单
icon!(POWER, Path("M12 2v10M5.6 6.6a8 8 0 1 0 12.8 0"));
icon!(PLUS, Path("M12 5v14M5 12h14"));
icon!(CLOSE, Path("M6 6l12 12M18 6 6 18"));
icon!(LOCK, Rect(5.0, 11.0, 14.0, 10.0, 2.0), Path("M8 11V8a4 4 0 0 1 8 0v3"));
icon!(REFRESH, Path("M21 12a9 9 0 1 1-3-6.7L21 8M21 3v5h-5"));
icon!(FEEDBACK, Path("M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"));
icon!(DOC, Path("M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9zM14 3v6h6M8 13h8M8 17h5"));
icon!(CHEVRON_RIGHT, Path("m9 6 6 6-6 6"));
icon!(CHEVRON_DOWN, Path("m6 9 6 6 6-6"));
icon!(LOGOUT, Path("M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9"));
icon!(TRASH, Path("M3 6h18M8 6V4h8v2M6 6l1 14h10l1-14"));
// S2 快捷开关「共享」
icon!(
    SCREEN_SHARE,
    Path("M13 3H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-3"),
    Path("M8 21h8M12 17v4M17 8l5-5M17 3h5v5")
);
// 游戏模式（S2 底部、右键菜单）
icon!(
    GAMEPAD,
    Path("M6 11h4M8 9v4M15 12h.01M18 10h.01"),
    Path(
        "M17.3 5H6.7a4 4 0 0 0-4 3.6l-.9 7.2a2.5 2.5 0 0 0 2.5 2.7c.9 0 1.5-.4 2-1L8 15h8l1.7 2.5c.5.6 1.1 1 2 1a2.5 2.5 0 0 0 2.5-2.7l-.9-7.2a4 4 0 0 0-4-3.6z"
    )
);
// S3 概览「清场后切到」
icon!(ARROW_RIGHT, Path("M5 12h14M13 6l6 6-6 6"));
// 勾选框里的勾
icon!(TICK, Path("M5 12.5l4.5 4.5L19 7.5"));
// S3 触发方式：双击中键、离开电脑；S3 概览：暂停正在播放的音视频
icon!(MOUSE, Rect(6.0, 3.0, 12.0, 18.0, 6.0), Path("M12 7v4"));
icon!(CLOCK, Circle(12.0, 12.0, 9.0), Path("M12 7v5l3 2"));
icon!(PAUSE, Path("M7 5h3v14H7zM14 5h3v14h-3z"));
// S3 概览：隐藏名单程序的托盘图标（任务栏 + 溢出区的「^」）
icon!(TRAY, Path("M3 15h18v5H3z"), Path("m8 10 4-4 4 4"));

/// 单测用：所有 path，保证都能解析
#[cfg(test)]
pub const ALL_PATHS: &[&str] = &[
    "M3 3 9 4.5V19.5L3 21Z",
    "M15 3 21 4.5V19.5L15 21Z",
    "M9 4.5 15 3V21L9 19.5Z",
    "M3 9h18",
    "M6 3h9l4 4v14H6z",
    "M14 3v5h5",
    "M4 9v6h4l5 4V5L8 9zM22 9l-6 6M16 9l6 6",
    "M18 8a6 6 0 0 0-12 0c0 7-3 9-3 9h18s-3-2-3-9M13.73 21a2 2 0 0 1-3.46 0",
    "M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9M10.3 21a1.9 1.9 0 0 0 3.4 0M3 3l18 18",
    "M4 7h10M18 7h2M4 17h4M12 17h8",
    "M3 4h18v12H3zM8 20h8M12 16v4",
    "M3 11 12 3l9 8v9a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z",
    "M4 4h16v16H4zM4 9h16",
    "M4 7h16M4 12h10M4 17h7M17 15l4 4M19 11a4 4 0 1 1-8 0 4 4 0 0 1 8 0",
    "M2 6h20v12H2zM6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10",
    "M3 6h12v12H3zM15 10l6-3v10l-6-3",
    "M12 11v5M12 8h.01",
    "M12 2v10M5.6 6.6a8 8 0 1 0 12.8 0",
    "M12 5v14M5 12h14",
    "M6 6l12 12M18 6 6 18",
    "M8 11V8a4 4 0 0 1 8 0v3",
    "M21 12a9 9 0 1 1-3-6.7L21 8M21 3v5h-5",
    "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z",
    "M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9zM14 3v6h6M8 13h8M8 17h5",
    "m9 6 6 6-6 6",
    "m6 9 6 6 6-6",
    "M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9",
    "M3 6h18M8 6V4h8v2M6 6l1 14h10l1-14",
    "M13 3H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-3",
    "M8 21h8M12 17v4M17 8l5-5M17 3h5v5",
    "M6 11h4M8 9v4M15 12h.01M18 10h.01",
    "M17.3 5H6.7a4 4 0 0 0-4 3.6l-.9 7.2a2.5 2.5 0 0 0 2.5 2.7c.9 0 1.5-.4 2-1L8 15h8l1.7 2.5c.5.6 1.1 1 2 1a2.5 2.5 0 0 0 2.5-2.7l-.9-7.2a4 4 0 0 0-4-3.6z",
    "M5 12h14M13 6l6 6-6 6",
    "M5 12.5l4.5 4.5L19 7.5",
    "M12 7v4",
    "M12 7v5l3 2",
    "M7 5h3v14H7zM14 5h3v14h-3z",
    "M3 15h18v5H3z",
    "m8 10 4-4 4 4",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_paths_listed() {
        let all = [
            &SCREEN_SIDES,
            &SCREEN_MID,
            &SCREEN_RAILS,
            &WINDOW,
            &FILE,
            &MUTE,
            &BELL,
            &BELL_OFF,
            &SLIDERS,
            &MONITOR,
            &HOME,
            &APP_WIN,
            &KEYWORDS,
            &KEYBOARD,
            &VIDEO,
            &INFO,
            &POWER,
            &PLUS,
            &CLOSE,
            &LOCK,
            &REFRESH,
            &FEEDBACK,
            &DOC,
            &CHEVRON_RIGHT,
            &CHEVRON_DOWN,
            &LOGOUT,
            &TRASH,
            &SCREEN_SHARE,
            &GAMEPAD,
            &ARROW_RIGHT,
            &TICK,
            &MOUSE,
            &CLOCK,
            &PAUSE,
            &TRAY,
        ];
        for icon in all {
            for p in icon.parts {
                if let Part::Path(d) = p {
                    assert!(ALL_PATHS.contains(d), "ALL_PATHS 漏了 {d}");
                }
            }
        }
    }
}
