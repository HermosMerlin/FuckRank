//! 剪贴板读取/写入 —— 对应 main.py 的 `safe_paste`，另加程序标记写入。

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

/// 单次读取剪贴板文本，失败时返回带原因的字符串（用于日志）。
pub fn try_paste_result() -> Result<String, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败: {e}"))?;
    clipboard
        .get_text()
        .map_err(|e| format!("读取剪贴板文本失败: {e}"))
}

/// 单次读取剪贴板文本；失败返回 `None`。
pub fn try_paste() -> Option<String> {
    try_paste_result().ok()
}

/// 读取剪贴板文本，带指数退避重试。失败返回空串。
pub fn safe_paste(retries: usize, base_delay_secs: f64) -> String {
    let mut last_err: Option<String> = None;
    for i in 0..retries {
        match try_paste() {
            Some(text) => return text,
            None => {
                last_err = Some("剪贴板不可用".to_string());
                if i + 1 < retries {
                    let secs = base_delay_secs * 2f64.powi(i as i32);
                    std::thread::sleep(Duration::from_secs_f64(secs));
                }
            }
        }
    }
    log::error!("读取剪贴板失败: {:?}", last_err);
    String::new()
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
        let result = arboard::Clipboard::new()
            .map_err(|e| format!("打开剪贴板失败: {e}"))
            .and_then(|mut clipboard| {
                clipboard
                    .set_text(text.clone())
                    .map_err(|e| format!("写入剪贴板文本失败: {e}"))
            });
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
