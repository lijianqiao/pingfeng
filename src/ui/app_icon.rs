//! 屏风的图标：一扇三折屏风（2026-12-17 定，方案 B）。无底板，左右两扇浅色、中间一扇深色，
//! 看起来是向里折的。exe 图标（assets/pingfeng.ico，由 examples/make_icon.rs 生成）、托盘图标、
//! 设置窗和引导的窗口图标都用这一个形状。
//!
//! 纯计算，不依赖 Windows：examples/make_icon.rs 也用 #[path] 引用这个文件。
//! 坐标在 64×64 的设计格里，竖边落在 8、24、40、56，缩到 16 像素时正好对齐像素，边缘清楚。

/// 三扇屏风（左、中、右），每扇四个顶点，顺时针。前面两条竖边高、折进去的竖边矮。
const PANELS: [[(f32, f32); 4]; 3] = [
    [(8.0, 8.0), (24.0, 12.0), (24.0, 52.0), (8.0, 56.0)],
    [(24.0, 12.0), (40.0, 8.0), (40.0, 56.0), (24.0, 52.0)],
    [(40.0, 8.0), (56.0, 12.0), (56.0, 52.0), (40.0, 56.0)],
];

/// 左右两扇上沿的一道浅色横档（只在 48 像素及以上画，小了糊成一团）。
const RAILS: [(f32, f32, f32, f32); 2] = [(11.0, 17.0, 10.0, 2.5), (43.0, 17.0, 10.0, 2.5)];

/// 配色：浅色扇、深色扇、横档。
#[derive(Debug, Clone, Copy)]
pub struct Colors {
    pub light: u32,
    pub dark: u32,
    pub rail: u32,
}

/// 平时：薄荷 + 墨绿。
pub const NORMAL: Colors = Colors { light: 0x12B886, dark: 0x0B6E55, rail: 0xE6FAF3 };
/// 游戏模式（托盘变灰）。
pub const GREY: Colors = Colors { light: 0xADB5BD, dark: 0x868E96, rail: 0xF1F3F5 };

/// 点在凸四边形里（顶点顺时针，y 向下）。
fn in_quad(q: &[(f32, f32); 4], x: f32, y: f32) -> bool {
    (0..4).all(|i| {
        let (ax, ay) = q[i];
        let (bx, by) = q[(i + 1) % 4];
        (bx - ax) * (y - ay) - (by - ay) * (x - ax) >= 0.0
    })
}

/// 设计格里一点的颜色，None 是透明。
fn color_at(c: &Colors, x: f32, y: f32, rails: bool) -> Option<u32> {
    if rails && RAILS.iter().any(|&(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh) {
        return Some(c.rail);
    }
    PANELS.iter().enumerate().find(|(_, q)| in_quad(q, x, y)).map(|(i, _)| if i == 1 { c.dark } else { c.light })
}

/// 画 size×size 的图标，返回 BGRA（不预乘），从上到下。按 4×4 超采样做抗锯齿。
pub fn pixels(size: usize, c: &Colors) -> Vec<u8> {
    const SS: usize = 4;
    let rails = size >= 48;
    let k = 64.0 / size as f32;
    let mut px = vec![0u8; size * size * 4];
    for py in 0..size {
        for pxi in 0..size {
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (pxi as f32 + (sx as f32 + 0.5) / SS as f32) * k;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) * k;
                    if let Some(rgb) = color_at(c, x, y, rails) {
                        r += (rgb >> 16) & 0xFF;
                        g += (rgb >> 8) & 0xFF;
                        b += rgb & 0xFF;
                        n += 1;
                    }
                }
            }
            if n == 0 {
                continue;
            }
            let i = (py * size + pxi) * 4;
            px[i] = (b / n) as u8;
            px[i + 1] = (g / n) as u8;
            px[i + 2] = (r / n) as u8;
            px[i + 3] = (n * 255 / (SS * SS) as u32) as u8;
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_and_colors() {
        let p = pixels(16, &NORMAL);
        let at = |x: usize, y: usize| &p[(y * 16 + x) * 4..(y * 16 + x) * 4 + 4];
        // 四角透明，左扇浅色、中扇深色，竖边对齐像素
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(15, 15)[3], 0);
        assert_eq!(at(3, 8), &[0x86, 0xB8, 0x12, 255]);
        assert_eq!(at(7, 8), &[0x55, 0x6E, 0x0B, 255]);
        assert_eq!(at(1, 8)[3], 0, "左边 2 像素留白");
    }
}
