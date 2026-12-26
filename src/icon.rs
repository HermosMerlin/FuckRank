//! 托盘图标渲染 —— 对应 core.py 的 `IconRenderer`。
//!
//! 直接用 16×16 RGBA 缓冲区绘制，不依赖 Pillow。几何位置与原版一致：
//!   - 云朵主体：4 个重叠椭圆
//!   - 状态点：右下角，白描边 + 彩色圆点
//!   - 答案行：READY 且持有单选/判断答案时，用同尺寸点代替状态点
//!   - 程序填空：用数字显示剩余空数

use crate::answer::{Answer, AnswerKind};
use crate::state::State;

pub const SIZE: u32 = 16;

type Rgba = [u8; 4];

const CLOUD: Rgba = [0x94, 0xA3, 0xB8, 0xFF]; // 浅灰蓝
const ANSWER_SELECTED: Rgba = [0x22, 0xC5, 0x5E, 0xFF]; // 亮绿
const ANSWER_SOCKET: Rgba = [0x47, 0x55, 0x69, 0xFF]; // 深石板灰
const WHITE: Rgba = [0xFF, 0xFF, 0xFF, 0xFF];

const CHOICE_Y: i32 = 10;
const CHOICE_X: [i32; 4] = [1, 5, 9, 13];
const CHOICE_SIZE: i32 = 3;
const BOOL_Y: i32 = 9;
const BOOL_X: [i32; 2] = [3, 8];
const BOOL_SIZE: i32 = 5;

/// 状态点调色板。
pub fn dot_color(state: State) -> Rgba {
    match state {
        State::Idle => [0x47, 0x55, 0x69, 0xFF],       // 深灰
        State::Requesting => [0xD4, 0xA3, 0x73, 0xFF], // 暗沙金
        State::Ready => [0x6B, 0xCB, 0x9F, 0xFF],      // 薄荷绿
        State::Typing => [0x8D, 0x99, 0xAE, 0xFF],     // 灰蓝
        State::Error => [0xE0, 0x7A, 0x5F, 0xFF],      // 砖红
    }
}

/// 16×16 RGBA 图像。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba16 {
    data: Vec<u8>,
}

impl Rgba16 {
    fn new() -> Self {
        Self {
            data: vec![0; (SIZE * SIZE * 4) as usize],
        }
    }

    pub fn as_rgba(&self) -> &[u8] {
        &self.data
    }

    pub fn into_rgba(self) -> Vec<u8> {
        self.data
    }

    pub fn pixel(&self, x: i32, y: i32) -> Rgba {
        let idx = ((y * SIZE as i32 + x) * 4) as usize;
        [
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ]
    }

    fn set(&mut self, x: i32, y: i32, color: Rgba) {
        if x < 0 || y < 0 || x >= SIZE as i32 || y >= SIZE as i32 {
            return;
        }
        let idx = ((y * SIZE as i32 + x) * 4) as usize;
        self.data[idx..idx + 4].copy_from_slice(&color);
    }

    fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgba) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.set(x, y, color);
            }
        }
    }

    /// 填充以包围盒表示的实心椭圆（包含边界像素，接近 Pillow 的 aliased 填充）。
    fn fill_ellipse(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgba) {
        let cx = (x0 + x1) as f64 / 2.0;
        let cy = (y0 + y1) as f64 / 2.0;
        let rx = (x1 - x0) as f64 / 2.0;
        let ry = (y1 - y0) as f64 / 2.0;
        if rx <= 0.0 || ry <= 0.0 {
            self.fill_rect(x0, y0, x1, y1, color);
            return;
        }
        for y in y0..=y1 {
            let dy = (y as f64 - cy) / ry;
            if dy * dy > 1.0 {
                continue;
            }
            let half = rx * (1.0 - dy * dy).sqrt();
            let left = ((cx - half).floor() as i32).max(x0);
            let right = ((cx + half).ceil() as i32).min(x1);
            for x in left..=right {
                self.set(x, y, color);
            }
        }
    }

    fn draw_cloud(&mut self) {
        // 底部宽椭圆
        self.fill_ellipse(1, 8, 15, 14, CLOUD);
        // 左凸起
        self.fill_ellipse(2, 5, 8, 11, CLOUD);
        // 右凸起
        self.fill_ellipse(6, 5, 12, 11, CLOUD);
        // 顶部小凸起
        self.fill_ellipse(4, 3, 10, 9, CLOUD);
    }

    fn draw_status_dot(&mut self, state: State) {
        let (cx, cy, r) = (12, 12, 3);
        // 白色描边
        self.fill_ellipse(cx - r - 1, cy - r - 1, cx + r + 1, cy + r + 1, WHITE);
        // 彩色圆点
        self.fill_ellipse(cx - r, cy - r, cx + r, cy + r, dot_color(state));
    }

    fn draw_single_choice_row(&mut self, selected: &str) {
        let selected = selected.to_uppercase();
        for (i, x) in CHOICE_X.iter().enumerate() {
            let key = ["A", "B", "C", "D"][i];
            let color = if key == selected {
                ANSWER_SELECTED
            } else {
                ANSWER_SOCKET
            };
            self.fill_rect(
                *x,
                CHOICE_Y,
                x + CHOICE_SIZE - 1,
                CHOICE_Y + CHOICE_SIZE - 1,
                color,
            );
        }
    }

    fn draw_boolean_row(&mut self, value: bool) {
        let (left_color, right_color) = if value {
            (ANSWER_SELECTED, ANSWER_SOCKET)
        } else {
            (ANSWER_SOCKET, ANSWER_SELECTED)
        };
        for (x, color) in [(BOOL_X[0], left_color), (BOOL_X[1], right_color)] {
            self.fill_rect(x, BOOL_Y, x + BOOL_SIZE - 1, BOOL_Y + BOOL_SIZE - 1, color);
        }
    }
}

/// 渲染托盘图标。
pub fn render(state: State, answer: Option<&Answer>) -> Rgba16 {
    let mut img = Rgba16::new();
    img.draw_cloud();

    if state == State::Ready {
        if let Some(answer) = answer {
            match answer.kind {
                AnswerKind::Single if !answer.choices.is_empty() => {
                    img.draw_single_choice_row(&answer.choices[0]);
                    return img;
                }
                AnswerKind::Boolean if answer.value.is_some() => {
                    img.draw_boolean_row(answer.value.unwrap());
                    return img;
                }
                _ => {}
            }
        }
    }

    img.draw_status_dot(state);
    img
}

/// 3×5 点阵放大两倍，双位数之间保留两列空白。超过两位时显示加号，悬停可看准确数字。
pub(crate) fn render_remaining(remaining: usize) -> Rgba16 {
    const GLYPHS: [[u8; 5]; 11] = [
        [0b111, 0b101, 0b101, 0b101, 0b111], // 0
        [0b010, 0b110, 0b010, 0b010, 0b111], // 1
        [0b111, 0b001, 0b111, 0b100, 0b111], // 2
        [0b111, 0b001, 0b111, 0b001, 0b111], // 3
        [0b101, 0b101, 0b111, 0b001, 0b001], // 4
        [0b111, 0b100, 0b111, 0b001, 0b111], // 5
        [0b111, 0b100, 0b111, 0b101, 0b111], // 6
        [0b111, 0b001, 0b010, 0b010, 0b010], // 7
        [0b111, 0b101, 0b111, 0b101, 0b111], // 8
        [0b111, 0b101, 0b111, 0b001, 0b111], // 9
        [0b000, 0b010, 0b111, 0b010, 0b000], // +
    ];
    let mut img = Rgba16::new();
    img.fill_rect(0, 2, 15, 13, ANSWER_SOCKET);
    img.fill_rect(2, 0, 13, 15, ANSWER_SOCKET);
    let mut draw = |digit: usize, left: i32| {
        for (row, bits) in GLYPHS[digit].iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    let x = left + col * 2;
                    let y = 3 + row as i32 * 2;
                    img.fill_rect(x, y, x + 1, y + 1, WHITE);
                }
            }
        }
    };
    match remaining {
        0..=9 => draw(remaining, 5),
        10..=99 => {
            draw(remaining / 10, 1);
            draw(remaining % 10, 9);
        }
        _ => draw(10, 5),
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    const SELECTED: Rgba = ANSWER_SELECTED;
    const SOCKET: Rgba = ANSWER_SOCKET;

    fn rgb(p: Rgba) -> (u8, u8, u8) {
        (p[0], p[1], p[2])
    }

    #[test]
    fn render_all_states_16x16_rgba() {
        for state in [
            State::Idle,
            State::Requesting,
            State::Ready,
            State::Typing,
            State::Error,
        ] {
            let img = render(state, None);
            assert_eq!(img.as_rgba().len(), 16 * 16 * 4);
            assert_eq!(img.pixel(0, 0)[3], 0);
        }
    }

    #[test]
    fn each_state_is_unique() {
        let states = [
            State::Idle,
            State::Requesting,
            State::Ready,
            State::Typing,
            State::Error,
        ];
        let images: Vec<_> = states.iter().map(|s| render(*s, None)).collect();
        for i in 0..images.len() {
            for j in (i + 1)..images.len() {
                assert_ne!(
                    images[i],
                    images[j],
                    "{} vs {}",
                    states[i].name(),
                    states[j].name()
                );
            }
        }
    }

    #[test]
    fn single_choice_positions() {
        for (i, key) in ["A", "B", "C", "D"].iter().enumerate() {
            let answer = Answer::single(*key);
            let img = render(State::Ready, Some(&answer));
            for (j, x) in CHOICE_X.iter().enumerate() {
                let got = rgb(img.pixel(*x, CHOICE_Y));
                if i == j {
                    assert_eq!(got, rgb(SELECTED), "key={key} x={x}");
                } else {
                    assert_eq!(got, rgb(SOCKET), "key={key} x={x}");
                }
            }
        }
    }

    #[test]
    fn choice_dots_are_same_size() {
        let answer = Answer::single("A");
        let img = render(State::Ready, Some(&answer));
        for y in 10..=12 {
            for x in 1..=3 {
                assert_eq!(rgb(img.pixel(x, y)), rgb(SELECTED));
            }
            for x in 5..=7 {
                assert_eq!(rgb(img.pixel(x, y)), rgb(SOCKET));
            }
        }
    }

    #[test]
    fn boolean_true_left_lit() {
        let answer = Answer::boolean(true);
        let img = render(State::Ready, Some(&answer));
        assert_eq!(rgb(img.pixel(3, 9)), rgb(SELECTED));
        assert_eq!(rgb(img.pixel(8, 9)), rgb(SOCKET));
    }

    #[test]
    fn boolean_false_right_lit() {
        let answer = Answer::boolean(false);
        let img = render(State::Ready, Some(&answer));
        assert_eq!(rgb(img.pixel(3, 9)), rgb(SOCKET));
        assert_eq!(rgb(img.pixel(8, 9)), rgb(SELECTED));
    }

    #[test]
    fn boolean_dots_are_same_size() {
        let answer = Answer::boolean(true);
        let img = render(State::Ready, Some(&answer));
        for y in 9..=13 {
            for x in 3..=7 {
                assert_eq!(rgb(img.pixel(x, y)), rgb(SELECTED), "x={x} y={y}");
            }
            for x in 8..=12 {
                assert_eq!(rgb(img.pixel(x, y)), rgb(SOCKET), "x={x} y={y}");
            }
        }
    }

    #[test]
    fn code_answer_keeps_status_dot() {
        let answer = Answer::code("int main() {}");
        let img = render(State::Ready, Some(&answer));
        assert_eq!(rgb(img.pixel(1, 10)), rgb(CLOUD));
        assert_eq!(rgb(img.pixel(12, 12)), rgb(dot_color(State::Ready)));
    }

    #[test]
    fn answer_row_only_in_ready() {
        let answer = Answer::single("A");
        let img = render(State::Requesting, Some(&answer));
        assert_eq!(rgb(img.pixel(1, 10)), rgb(CLOUD));
        assert_eq!(rgb(img.pixel(12, 12)), rgb(dot_color(State::Requesting)));
    }

    #[test]
    fn four_single_choices_are_unique() {
        let images: std::collections::HashSet<Vec<u8>> = ["A", "B", "C", "D"]
            .iter()
            .map(|k| render(State::Ready, Some(&Answer::single(*k))).into_rgba())
            .collect();
        assert_eq!(images.len(), 4);
    }

    #[test]
    fn remaining_counts_are_distinct_and_never_wrap() {
        let images: std::collections::HashSet<_> =
            (1..=100).map(|n| render_remaining(n).into_rgba()).collect();
        assert_eq!(images.len(), 100);
        assert_eq!(render_remaining(usize::MAX), render_remaining(100));
        let ten = render_remaining(10);
        assert_eq!(ten.pixel(3, 3), WHITE);
        assert_eq!(ten.pixel(9, 3), WHITE);
        for y in 3..=12 {
            assert_eq!(ten.pixel(7, y), ANSWER_SOCKET);
            assert_eq!(ten.pixel(8, y), ANSWER_SOCKET);
        }
    }
}
