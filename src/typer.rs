//! 键盘模拟 —— 对应 main.py 的 `Typer`。
//!
//! - 直接调用 `SendInput` 注入 Unicode 字符；
//! - 输出 `{` 后按 `End` + `Backspace` 删除编辑器自动补全的 `}`；
//! - 输出前强制英文键盘布局，结束后恢复；
//! - 支持可取消的逐字输出（强制重置时中断）。

use crate::config::Config;
use rand::Rng;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_BACK, VK_END,
    VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
};

const EN_US_LAYOUT: isize = 0x0409_0409;
/// 本程序注入键盘事件时附加的 `dwExtraInfo` 标记（"FRK1"），用于钩子区分自身注入与外部虚拟键输入。
pub const SELF_INJECTED_EXTRA_INFO: usize = 0x4652_4B31;

/// 已保存的前台窗口及其原键盘布局句柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedLayout {
    hwnd: isize,
    hkl: isize,
}

/// 前台窗口切到 en-US 布局；已经是英文或前台窗口为空时返回 None。
pub fn switch_to_english_layout() -> Option<SavedLayout> {
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let tid = GetWindowThreadProcessId(hwnd, None);
        if tid == 0 {
            return None;
        }
        let hkl = GetKeyboardLayout(tid).0 as isize;
        if hkl == 0 || hkl == EN_US_LAYOUT {
            return None;
        }
        if let Err(e) = PostMessageW(
            hwnd,
            WM_INPUTLANGCHANGEREQUEST,
            WPARAM(0),
            LPARAM(EN_US_LAYOUT),
        ) {
            log::warn!("Failed to activate US keyboard layout ({:?})", e.code());
            return None;
        }
        Some(SavedLayout {
            hwnd: hwnd.0 as isize,
            hkl,
        })
    }
}

/// 恢复到记录的窗口（而不是当前前台窗口）。
pub fn restore_layout(saved: SavedLayout) {
    if saved.hwnd == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(saved.hwnd as *mut _);
        if let Err(e) = PostMessageW(
            hwnd,
            WM_INPUTLANGCHANGEREQUEST,
            WPARAM(0),
            LPARAM(saved.hkl),
        ) {
            log::warn!("Failed to restore keyboard layout ({:?})", e.code());
        }
    }
}

struct LayoutGuard(Option<SavedLayout>);

impl Drop for LayoutGuard {
    fn drop(&mut self) {
        if let Some(saved) = self.0.take() {
            restore_layout(saved);
        }
    }
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    let mut input: INPUT = unsafe { std::mem::zeroed() };
    input.r#type = INPUT_KEYBOARD;
    input.Anonymous = INPUT_0 {
        ki: KEYBDINPUT {
            wVk: vk,
            wScan: scan,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: SELF_INJECTED_EXTRA_INFO,
        },
    };
    input
}

fn send_inputs(inputs: &[INPUT]) -> bool {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    sent as usize == inputs.len()
}

fn send_unicode(ch: char) -> bool {
    let mut buf = [0u16; 2];
    for unit in ch.encode_utf16(&mut buf) {
        let down = key_input(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE);
        let up = key_input(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        if !send_inputs(&[down, up]) {
            return false;
        }
    }
    true
}

/// 只生成当前空的 Unicode 按键对，保留首尾空格，禁止控制字符。
fn blank_inputs(text: &str) -> Option<Vec<INPUT>> {
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    let mut inputs = Vec::new();
    for unit in text.encode_utf16() {
        inputs.push(key_input(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE));
        inputs.push(key_input(
            VIRTUAL_KEY(0),
            unit,
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
        ));
    }
    Some(inputs)
}

fn press_vk(vk: VIRTUAL_KEY, extended: bool) -> bool {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let down = key_input(vk, 0, flags);
    let up = key_input(vk, 0, flags | KEYEVENTF_KEYUP);
    send_inputs(&[down, up])
}

/// 单个字符应该用哪种按键方式输出。
#[derive(Debug, PartialEq, Eq)]
enum KeyStroke {
    Unicode(char),
    Enter,
}

/// 换行必须走真实的 Enter 键。
///
/// `KEYEVENTF_UNICODE` 发送 `'\n'`（0x0A）时，绝大多数编辑器不把它当回车，
/// 只会忽略，导致整段代码挤在同一行；只有 `VK_RETURN` 才会真正换行，
/// 并触发编辑器的自动缩进。
fn keystroke_for(ch: char) -> KeyStroke {
    match ch {
        '\n' | '\r' => KeyStroke::Enter,
        other => KeyStroke::Unicode(other),
    }
}

/// 统一换行符，避免 `"\r\n"` 被输出成两次回车。
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// optimized 模式下去掉每行前导空格，让编辑器自动缩进接管。
pub fn prepare_output_text(config: &Config, text: &str) -> String {
    let text = normalize_newlines(text);
    if config.output_mode == "optimized" {
        text.lines()
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text
    }
}

pub struct Typer {
    config: Config,
}

impl Typer {
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// 一次注入一整空，不切换焦点或输入法，不执行编辑器补全处理。
    pub(crate) fn type_blank(&self, text: &str) -> bool {
        blank_inputs(text).is_some_and(|inputs| send_inputs(&inputs))
    }

    /// 输出单个字符，不含延迟和布局切换；注入失败时返回 false。
    pub fn type_char(&self, ch: char) -> bool {
        let ok = match keystroke_for(ch) {
            KeyStroke::Enter => press_vk(VK_RETURN, false),
            KeyStroke::Unicode(ch) => send_unicode(ch),
        };
        if !ok {
            return false;
        }
        // editor_auto_brace：输出 { 后删除编辑器自动补全的 }
        if ch == '{' && self.config.editor_auto_brace {
            return press_vk(VK_END, true) && press_vk(VK_BACK, false);
        }
        true
    }

    /// 在前台窗口模拟逐字输入；`cancel` 返回 true 时立即停止并返回 false。
    pub fn type_text(&self, text: &str, cancel: &dyn Fn() -> bool) -> bool {
        if text.is_empty() {
            return true;
        }

        let prepared = prepare_output_text(&self.config, text);
        let base_delay = self.config.typing_delay_ms as f64 / 1000.0;
        let jitter = if self.config.typing_jitter {
            self.config.typing_jitter_range_ms as f64 / 1000.0
        } else {
            0.0
        };

        let _layout_guard = LayoutGuard(switch_to_english_layout());
        if _layout_guard.0.is_some() {
            std::thread::sleep(Duration::from_millis(50));
        }

        self.type_loop(&prepared, base_delay, jitter, cancel)
    }

    fn type_loop(
        &self,
        text: &str,
        base_delay: f64,
        jitter: f64,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let total = chars.len();
        let mut rng = rand::thread_rng();

        for (i, &ch) in chars.iter().enumerate() {
            if cancel() {
                log::info!("Typing cancelled with {} characters remaining", total - i);
                return false;
            }
            if !self.type_char(ch) {
                log::error!("Key injection failed. Check target window privileges");
                return false;
            }

            let mut delay = base_delay;
            if jitter > 0.0 {
                delay += rng.gen_range(-jitter..jitter);
            }

            // 智能停顿：根据字符类型乘不同倍数
            if ch == '\n' {
                if self.config.long_pause_enabled
                    && rng.gen::<f64>() < self.config.long_pause_chance
                {
                    // 长思考：随机 3–12 秒（模拟停下来想代码结构）
                    let (min_ms, max_ms) = normalized_pause_range(
                        self.config.long_pause_min_ms,
                        self.config.long_pause_max_ms,
                    );
                    let long_ms = rng.gen_range(min_ms..=max_ms);
                    delay = long_ms as f64 / 1000.0;
                    log::debug!("Pausing for {:.1} seconds", delay);
                } else {
                    delay *= 6.0;
                }
            } else if ".}])".contains(ch) {
                delay *= 3.0;
            } else if ",;".contains(ch) {
                delay *= 2.0;
            } else if ch == ' ' {
                delay *= 1.5;
            }

            delay = delay.max(0.01);
            if !sleep_unless_cancelled(delay, cancel) {
                log::info!("Typing cancelled");
                return false;
            }
        }
        true
    }
}

/// 保证长停顿上下界合法；若配置倒置则自动交换，避免 `gen_range` panic。
fn normalized_pause_range(min_ms: u64, max_ms: u64) -> (u64, u64) {
    if min_ms > max_ms {
        (max_ms, min_ms)
    } else {
        (min_ms, max_ms)
    }
}

fn sleep_unless_cancelled(delay: f64, cancel: &dyn Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(delay);
    loop {
        if cancel() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return !cancel();
        }
        let remaining = deadline - now;
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(output_mode: &str) -> Config {
        Config {
            output_mode: output_mode.to_string(),
            ..Config::default()
        }
    }

    #[test]
    fn optimized_strips_leading_whitespace() {
        assert_eq!(
            prepare_output_text(&config("optimized"), "    int a;\n        int b;"),
            "int a;\nint b;"
        );
    }

    #[test]
    fn raw_preserves_leading_whitespace() {
        assert_eq!(
            prepare_output_text(&config("raw"), "    int a;"),
            "    int a;"
        );
    }

    #[test]
    fn optimized_keeps_inner_indentation_only_at_line_start() {
        // 行内空格（单词之间）必须保留，只删行首空白。
        assert_eq!(
            prepare_output_text(&config("optimized"), "  if (a) { b(); }"),
            "if (a) { b(); }"
        );
    }

    #[test]
    fn empty_text_is_prepared_to_empty() {
        assert_eq!(prepare_output_text(&config("optimized"), ""), "");
    }

    #[test]
    fn newline_chars_are_typed_as_enter() {
        // 回归：'\n' 用 KEYEVENTF_UNICODE 发出去编辑器不会换行。
        assert_eq!(keystroke_for('\n'), KeyStroke::Enter);
        assert_eq!(keystroke_for('\r'), KeyStroke::Enter);
        assert_eq!(keystroke_for('a'), KeyStroke::Unicode('a'));
        assert_eq!(keystroke_for('{'), KeyStroke::Unicode('{'));
    }

    #[test]
    fn crlf_becomes_single_newline() {
        assert_eq!(normalize_newlines("a\r\nb\rc\n"), "a\nb\nc\n");
    }

    #[test]
    fn raw_keeps_line_breaks_and_normalizes_crlf() {
        assert_eq!(
            prepare_output_text(&config("raw"), "a\r\n  b\rc"),
            "a\n  b\nc"
        );
    }

    #[test]
    fn optimized_keeps_line_breaks() {
        assert_eq!(
            prepare_output_text(&config("optimized"), "  a\n  b\n  c"),
            "a\nb\nc"
        );
    }

    #[test]
    fn restore_layout_ignores_null_hwnd() {
        let saved = SavedLayout {
            hwnd: 0,
            hkl: EN_US_LAYOUT,
        };
        let guard = LayoutGuard(Some(saved));
        drop(guard);
        restore_layout(saved);
    }

    #[test]
    fn inverted_long_pause_range_is_normalized() {
        assert_eq!(normalized_pause_range(12000, 3000), (3000, 12000));
        assert_eq!(normalized_pause_range(3000, 12000), (3000, 12000));
        assert_eq!(normalized_pause_range(5000, 5000), (5000, 5000));
        let (min_ms, max_ms) = normalized_pause_range(12000, 3000);
        let sample = rand::thread_rng().gen_range(min_ms..=max_ms);
        assert!((3000..=12000).contains(&sample));
    }

    #[test]
    fn blank_preserves_spaces_braces_and_utf16_without_navigation() {
        let text = " {中文😀} ";
        let inputs = blank_inputs(text).unwrap();
        assert_eq!(inputs.len(), 2 * text.encode_utf16().count());
        let pair_flags = [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP];
        for (pair, unit) in inputs.as_chunks::<2>().0.iter().zip(text.encode_utf16()) {
            for (input, flags) in pair.iter().zip(pair_flags) {
                assert_eq!(input.r#type, INPUT_KEYBOARD);
                let key = unsafe { input.Anonymous.ki };
                assert_eq!(key.wVk, VIRTUAL_KEY(0));
                assert_eq!(key.wScan, unit);
                assert_eq!(key.dwFlags, flags);
                assert_eq!(key.dwExtraInfo, SELF_INJECTED_EXTRA_INFO);
            }
        }
    }

    #[test]
    fn blank_rejects_empty_or_control_characters_before_injection() {
        for text in ["", "  ", "x\ty", "x\r", "x\n", "x\0", "x\u{8}", "x\u{1b}"] {
            assert!(blank_inputs(text).is_none());
        }
    }

    #[test]
    fn key_input_marks_self_injected_extra_info() {
        let input = key_input(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0));
        unsafe {
            assert_eq!(input.Anonymous.ki.dwExtraInfo, SELF_INJECTED_EXTRA_INFO);
        }
    }
}
