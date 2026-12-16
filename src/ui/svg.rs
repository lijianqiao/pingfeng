//! 线性图标：把原型里的 SVG path 字符串解析成绝对坐标的线段，再交给 Direct2D 画。
//! 只支持图标用得到的命令：M L H V C S A Z（大小写都行，可省略重复的命令字母）。纯逻辑，可单测。

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct P {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Move(P),
    Line(P),
    Cubic(P, P, P),
    /// SVG 弧：终点、半径、旋转角（度）、大弧、顺时针
    Arc {
        to: P,
        rx: f32,
        ry: f32,
        rot: f32,
        large: bool,
        sweep: bool,
    },
    Close,
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
}

impl Lexer<'_> {
    fn skip(&mut self) {
        while self.i < self.s.len() && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',') {
            self.i += 1;
        }
    }

    fn command(&mut self) -> Option<u8> {
        self.skip();
        let c = *self.s.get(self.i)?;
        if c.is_ascii_alphabetic() {
            self.i += 1;
            Some(c)
        } else {
            None
        }
    }

    fn at_number(&mut self) -> bool {
        self.skip();
        matches!(self.s.get(self.i), Some(c) if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.'))
    }

    fn number(&mut self) -> Option<f32> {
        self.skip();
        let start = self.i;
        if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        let mut dot = false;
        while let Some(&c) = self.s.get(self.i) {
            if c.is_ascii_digit() {
                self.i += 1;
            } else if c == b'.' && !dot {
                dot = true;
                self.i += 1;
            } else {
                break;
            }
        }
        if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
                self.i += 1;
            }
            while matches!(self.s.get(self.i), Some(c) if c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()
    }

    /// 弧的标志位只有一个字符（压缩写法里 "01" 是两个标志）
    fn flag(&mut self) -> Option<bool> {
        self.skip();
        let c = *self.s.get(self.i)?;
        self.i += 1;
        match c {
            b'0' => Some(false),
            b'1' => Some(true),
            _ => None,
        }
    }
}

/// 解析 path 数据。写法不对就返回 None（图标是写死的，单测保证都能解析）。
pub fn parse(d: &str) -> Option<Vec<Seg>> {
    let mut lx = Lexer { s: d.as_bytes(), i: 0 };
    let mut out = Vec::new();
    let (mut cur, mut start) = (P { x: 0.0, y: 0.0 }, P { x: 0.0, y: 0.0 });
    // 上一段三次曲线的第二控制点（S 命令用）
    let mut last_c2: Option<P> = None;
    let mut cmd = lx.command()?;
    loop {
        let rel = cmd.is_ascii_lowercase();
        let base = if rel { cur } else { P { x: 0.0, y: 0.0 } };
        let pt = |lx: &mut Lexer, base: P| -> Option<P> {
            let x = lx.number()?;
            let y = lx.number()?;
            Some(P { x: base.x + x, y: base.y + y })
        };
        let mut c2 = None;
        match cmd.to_ascii_uppercase() {
            b'M' => {
                cur = pt(&mut lx, base)?;
                start = cur;
                out.push(Seg::Move(cur));
                // M 后面跟的多组坐标按 L 处理
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                cur = pt(&mut lx, base)?;
                out.push(Seg::Line(cur));
            }
            b'H' => {
                let x = lx.number()?;
                cur = P { x: if rel { cur.x + x } else { x }, y: cur.y };
                out.push(Seg::Line(cur));
            }
            b'V' => {
                let y = lx.number()?;
                cur = P { x: cur.x, y: if rel { cur.y + y } else { y } };
                out.push(Seg::Line(cur));
            }
            b'C' => {
                let a = pt(&mut lx, base)?;
                let b = pt(&mut lx, base)?;
                cur = pt(&mut lx, base)?;
                out.push(Seg::Cubic(a, b, cur));
                c2 = Some(b);
            }
            b'S' => {
                let a = match last_c2 {
                    Some(p) => P { x: 2.0 * cur.x - p.x, y: 2.0 * cur.y - p.y },
                    None => cur,
                };
                let b = pt(&mut lx, base)?;
                cur = pt(&mut lx, base)?;
                out.push(Seg::Cubic(a, b, cur));
                c2 = Some(b);
            }
            b'A' => {
                let rx = lx.number()?;
                let ry = lx.number()?;
                let rot = lx.number()?;
                let large = lx.flag()?;
                let sweep = lx.flag()?;
                cur = pt(&mut lx, base)?;
                out.push(Seg::Arc { to: cur, rx, ry, rot, large, sweep });
            }
            b'Z' => {
                cur = start;
                out.push(Seg::Close);
            }
            _ => return None,
        }
        last_c2 = c2;
        if cmd.eq_ignore_ascii_case(&b'Z') || !lx.at_number() {
            match lx.command() {
                Some(c) => cmd = c,
                None => break,
            }
        }
    }
    lx.skip();
    (lx.i == lx.s.len()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> P {
        P { x, y }
    }

    #[test]
    fn shield_with_implicit_and_relative_commands() {
        let s = parse("M12 2 4 5v6c0 5 3.4 9.4 8 11 4.6-1.6 8-6 8-11V5z").unwrap();
        assert_eq!(s[0], Seg::Move(p(12.0, 2.0)));
        assert_eq!(s[1], Seg::Line(p(4.0, 5.0)), "M 后的坐标按 L");
        assert_eq!(s[2], Seg::Line(p(4.0, 11.0)));
        assert_eq!(s[3], Seg::Cubic(p(4.0, 16.0), p(7.4, 20.4), p(12.0, 22.0)));
        assert_eq!(s[4], Seg::Cubic(p(16.6, 20.4), p(20.0, 16.0), p(20.0, 11.0)), "c 重复时相对新的当前点");
        assert_eq!(s[5], Seg::Line(p(20.0, 5.0)));
        assert_eq!(s[6], Seg::Close);
    }

    #[test]
    fn arcs_and_compact_numbers() {
        let s = parse("M21 12a8 8 0 0 1-11.6 7.1L4 20l1-4.6A8 8 0 1 1 21 12z").unwrap();
        match &s[1] {
            Seg::Arc { to, rx, large, sweep, .. } => {
                assert!((to.x - 9.4).abs() < 1e-4 && (to.y - 19.1).abs() < 1e-4);
                assert_eq!((*rx, *large, *sweep), (8.0, false, true));
            }
            x => panic!("{x:?}"),
        }
        assert!(matches!(s[4], Seg::Arc { large: true, sweep: true, .. }));
        assert_eq!(parse("M12 14h.01").unwrap()[1], Seg::Line(p(12.01, 14.0)));
        // 压缩写法的弧标志
        assert!(parse("M0 0a1 1 0 01 2 2").is_some());
    }

    #[test]
    fn every_icon_parses() {
        for d in crate::ui::icons::ALL_PATHS {
            assert!(parse(d).is_some(), "图标解析失败：{d}");
        }
        assert!(parse("M0 0 Q1 1 2 2").is_none(), "不支持的命令要报错");
    }
}
