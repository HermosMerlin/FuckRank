//! 剪贴板读取 —— 对应 main.py 的 `safe_paste`。

use std::time::Duration;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_paste_never_panics_and_returns_string() {
        // 不假设剪贴板一定可读；只验证接口稳定。
        let _ = safe_paste(1, 0.0);
        let _ = try_paste();
    }
}
