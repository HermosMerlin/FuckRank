//! 剪贴板读取/写入 —— 对应 main.py 的 `safe_paste`，另加程序标记写入。

use clipboard_win::formats::{Format, Html, Unicode};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 程序写入的剪贴板标记前缀。监听线程看到它时只更新「已见内容」，不送判定。
pub const MARKER_PREFIX: &str = "[[fuckRank-marker]]";

/// 生成一个唯一的标记内容（前缀 + 毫秒时间戳）。
pub fn marker_text() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{MARKER_PREFIX} {millis}")
}

/// 判断剪贴板内容是否为程序写入的标记。
pub fn is_marker(text: &str) -> bool {
    text.trim_start().starts_with(MARKER_PREFIX)
}

#[derive(Debug)]
pub enum PasteError {
    Read(String),
    Selection(&'static str),
}

impl PasteError {
    pub(crate) fn diagnostic(&self) -> &'static str {
        match self {
            Self::Read(_) => "clipboard unavailable",
            Self::Selection(_) => "incomplete selection",
        }
    }
}

impl std::fmt::Display for PasteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(msg) => f.write_str(msg),
            Self::Selection(msg) => f.write_str(msg),
        }
    }
}

/// 单次读取剪贴板。暂时无法打开时可以重试，选区不完整则需要重新复制。
pub fn try_paste_result() -> Result<String, PasteError> {
    // 一次打开同时取出纯文本和 HTML，避免用户在两次读取之间复制了另一道题。
    let clipboard = clipboard_win::Clipboard::new_attempts(5)
        .map_err(|e| PasteError::Read(format!("打开剪贴板失败: {e}")))?;
    let text: String = clipboard_win::get(Unicode)
        .map_err(|e| PasteError::Read(format!("读取剪贴板文本失败: {e}")))?;
    if text.is_empty() || is_marker(&text) {
        return Ok(text);
    }
    let format = Html::new().ok_or_else(|| PasteError::Read("注册剪贴板 HTML 格式失败".into()))?;
    if !format.is_format_avail() {
        return Ok(text);
    }
    let html: String = clipboard_win::get(format)
        .map_err(|e| PasteError::Read(format!("读取剪贴板 HTML 失败: {e}")))?;
    drop(clipboard);
    Ok(crate::pta::restore_blanks(&text, &html)
        .map_err(PasteError::Selection)?
        .unwrap_or(text))
}

/// 单次读取剪贴板文本；失败返回 `None`。
pub fn try_paste() -> Option<String> {
    try_paste_result().ok()
}

/// 读取剪贴板文本，带指数退避重试。失败返回空串。
pub fn safe_paste(retries: usize, base_delay_secs: f64) -> String {
    paste_with_retry(retries, base_delay_secs).unwrap_or_else(|e| {
        log::error!("Clipboard read failed: {}", e.diagnostic());
        String::new()
    })
}

pub(crate) fn paste_with_retry(retries: usize, base_delay_secs: f64) -> Result<String, PasteError> {
    let mut last_err = PasteError::Read("剪贴板不可用".into());
    for i in 0..retries {
        match try_paste_result() {
            Err(err @ PasteError::Read(_)) => {
                last_err = err;
                if i + 1 < retries {
                    let secs = base_delay_secs * 2f64.powi(i as i32);
                    std::thread::sleep(Duration::from_secs_f64(secs));
                }
            }
            result => return result,
        }
    }
    Err(last_err)
}

/// 写入剪贴板标记，并把 `last_seen` 同步成标记内容。
///
/// 先写剪贴板、再更新 `last_seen`：即使监听线程恰好在两步之间读取，
/// 也能靠 [`is_marker`] 识别并忽略，不会把标记送去判定。
pub fn write_marker(last_seen: &Mutex<String>) -> Result<String, String> {
    const ATTEMPTS: usize = 5;
    let text = marker_text();
    let mut last_err = String::from("写入剪贴板失败");

    for attempt in 0..ATTEMPTS {
        let result = clipboard_win::set_clipboard(Unicode, &text)
            .map_err(|e| format!("写入剪贴板标记失败: {e}"));
        match result {
            Ok(()) => {
                *last_seen.lock().unwrap_or_else(|e| e.into_inner()) = text.clone();
                return Ok(text);
            }
            Err(e) => {
                last_err = e;
                if attempt + 1 < ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_paste_never_panics_and_returns_string() {
        // 不假设剪贴板一定可读；只验证接口稳定。
        let _ = safe_paste(1, 0.0);
        let _ = try_paste();
    }

    #[test]
    fn marker_text_starts_with_prefix() {
        let text = marker_text();
        assert!(text.starts_with(MARKER_PREFIX));
        assert!(is_marker(&text));
    }

    #[test]
    fn regular_question_is_not_marker() {
        assert!(!is_marker("请写一个 C 程序"));
        assert!(!is_marker(""));
    }

    #[test]
    fn marker_with_leading_whitespace_is_still_marker() {
        assert!(is_marker(&format!("  \n{} 42", MARKER_PREFIX)));
    }
}
