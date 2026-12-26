//! 便携版日志。配置加载期间也要能记录诊断信息。

use crate::config::Config;
use log::LevelFilter;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const FILE_NAME: &str = "runtime.log";
// 同一进程只有一份运行日志。写入和清空互斥，保留最近一次写失败的原因供面板提示。
static LOG_IO: Mutex<Option<io::ErrorKind>> = Mutex::new(None);

static SECRETS: OnceLock<[String; 2]> = OnceLock::new();

pub fn set_secrets(config: &Config) -> Result<(), String> {
    // 第三方网关可能在错误详情中回显请求密钥。优先遮盖较长的密钥。
    let mut keys = [config.api_key.clone(), config.ocr_api_key.clone()];
    keys.sort_by_key(|k| std::cmp::Reverse(k.len()));
    SECRETS
        .set(keys)
        .map_err(|_| "日志密钥已初始化".to_string())
}

fn redact(mut message: String, keys: &[String]) -> String {
    for key in keys {
        if !key.is_empty() && message.contains(key) {
            message = message.replace(key, "[REDACTED]");
        }
    }
    message
}

/// 接口错误的原文只用于界面。日志只保留已知类别和状态码，不记录服务端返回的详情。
pub fn api_diagnostic(message: &str) -> String {
    if let Some((_, value)) = message.split_once("状态码 ") {
        if let Some(code @ 100..=599) = value
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u16>().ok())
        {
            return format!("HTTP {code}");
        }
    }
    let category = match message {
        "API 连接超时" => "connection timed out",
        s if s.starts_with("无法连接到 API") => "connection failed",
        s if s.starts_with("API Key 无效") => "authentication or permission denied",
        s if s.starts_with("配置缺少") => "incomplete configuration",
        s if s.starts_with("OCR 缺少") => "missing OCR credentials",
        s if s.starts_with("OCR 识别失败") => "OCR service error",
        s if s.starts_with("HTTP 请求失败") => "HTTP transport error",
        s if s.contains("截断") => "truncated response",
        s if s.contains("JSON") => "invalid JSON response",
        s if s.contains("空 choices") => "empty choices",
        s if s.starts_with("模型列表") || s.starts_with("接口未返回") => {
            "invalid model list"
        }
        _ => "invalid response",
    };
    category.into()
}

pub fn init(path: &Path) -> Result<(), String> {
    file_logger(path)
        .try_init()
        .map_err(|e| format!("日志初始化失败: {e}"))?;
    set_level(crate::config::DEFAULT_LOG_LEVEL);
    Ok(())
}

pub fn set_level(level: &str) {
    log::set_max_level(level.parse().unwrap_or(LevelFilter::Error));
}

struct LogFile(PathBuf);

impl Write for LogFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut last_error = LOG_IO.lock().unwrap_or_else(|e| e.into_inner());
        let result = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .and_then(|mut file| file.write_all(bytes));
        *last_error = result.as_ref().err().map(io::Error::kind);
        result.map(|()| bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn write_error() -> Option<io::ErrorKind> {
    *LOG_IO.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn size(path: &Path) -> io::Result<u64> {
    match std::fs::metadata(path) {
        Ok(info) if info.is_file() => Ok(info.len()),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

pub fn clear(path: &Path) -> io::Result<()> {
    let mut last_error = LOG_IO.lock().unwrap_or_else(|e| e.into_inner());
    match OpenOptions::new().write(true).truncate(true).open(path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    *last_error = None;
    Ok(())
}

fn file_logger(path: &Path) -> env_logger::Builder {
    // 仅记录应用自身的事件，避免依赖库输出 HTTP 头、请求正文等内容。
    let mut builder = env_logger::Builder::new();
    builder
        .filter_level(LevelFilter::Off)
        .filter_module("fuckrank", LevelFilter::Trace)
        .filter_module("fuckRank", LevelFilter::Trace)
        .target(env_logger::Target::Pipe(Box::new(LogFile(path.to_owned()))))
        .format(|buf, record| {
            let mut message = record.args().to_string();
            if let Some(keys) = SECRETS.get() {
                message = redact(message, keys);
            }
            #[cfg(debug_assertions)]
            eprintln!("[{}] {message}", record.level());
            let module = record.target().rsplit("::").next().unwrap_or_default();
            writeln!(
                buf,
                "{} {:5} {module}: {message}",
                buf.timestamp(),
                record.level()
            )
        });
    builder
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::{Level, Log, Record};

    #[test]
    fn diagnostics_never_copy_remote_messages() {
        let error = crate::http::format_api_error("答题请求失败", 429, "private data");
        assert_eq!(api_diagnostic(&error), "HTTP 429");
        assert_eq!(api_diagnostic("API 连接超时"), "connection timed out");
        assert_eq!(
            api_diagnostic("OCR 识别失败: 返回内容"),
            "OCR service error"
        );
        assert_eq!(
            api_diagnostic("状态码 malformed private data"),
            "invalid response"
        );
    }

    #[test]
    fn configured_levels_filter_by_severity() {
        let old = log::max_level();
        for (name, expected) in [
            (crate::config::DEFAULT_LOG_LEVEL, LevelFilter::Error),
            ("warn", LevelFilter::Warn),
            ("info", LevelFilter::Info),
            ("debug", LevelFilter::Debug),
            ("trace", LevelFilter::Trace),
            ("off", LevelFilter::Off),
            ("unknown", LevelFilter::Error),
        ] {
            set_level(name);
            assert_eq!(log::max_level(), expected);
        }
        log::set_max_level(old);
    }

    #[test]
    fn appends_on_demand_across_restarts_and_after_clearing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("运行 日志.log");
        let logger = file_logger(&path).build();
        let event = Record::builder()
            .target("fuckrank::worker")
            .level(Level::Error)
            .args(format_args!("Request failed"))
            .build();
        logger.log(
            &Record::builder()
                .target("ureq")
                .level(Level::Error)
                .args(format_args!("private data"))
                .build(),
        );
        clear(&path).unwrap();
        assert_eq!(size(&path).unwrap(), 0);
        assert!(!path.exists());
        logger.log(&event);
        file_logger(&path).build().log(&event);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert_eq!(text.matches("ERROR worker: Request failed").count(), 2);
        assert_eq!(size(&path).unwrap(), text.len() as u64);
        clear(&path).unwrap();
        assert_eq!(size(&path).unwrap(), 0);
        logger.log(&event);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
    }

    #[test]
    fn reports_unusable_log_path() {
        let dir = tempfile::tempdir().unwrap();
        assert!(clear(dir.path()).is_err());
        assert!(size(dir.path()).is_err());
    }

    #[test]
    fn hides_echoed_keys_and_ignores_unset_keys() {
        let keys = ["example-chat".into(), "example-ocr".into()];
        assert_eq!(
            redact(
                "Request failed example-chat example-ocr example-chat".into(),
                &keys
            ),
            "Request failed [REDACTED] [REDACTED] [REDACTED]"
        );
        assert_eq!(redact("ok".into(), &[String::new()]), "ok");
    }
}
