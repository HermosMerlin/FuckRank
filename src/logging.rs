//! 便携版日志。配置加载期间也要能记录诊断信息。

use crate::config::Config;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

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
            message = message.replace(key, "[已隐藏]");
        }
    }
    message
}

pub fn init(path: &Path) -> Result<(), String> {
    file_logger(path)?
        .try_init()
        .map_err(|e| format!("日志初始化失败: {e}"))
}

fn file_logger(path: &Path) -> Result<env_logger::Builder, String> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| {
            format!(
                "无法打开日志文件 {}：{e}\n请将程序放在可写目录中。",
                path.display()
            )
        })?;
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    builder
        .target(env_logger::Target::Pipe(Box::new(file)))
        .format(|buf, record| {
            let mut message = record.args().to_string();
            if let Some(keys) = SECRETS.get() {
                message = redact(message, keys);
            }
            #[cfg(debug_assertions)]
            eprintln!("[{}] {message}", record.level());
            writeln!(
                buf,
                "[{} {} {}] {message}",
                buf.timestamp(),
                record.level(),
                record.target()
            )
        });
    Ok(builder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::{Level, Log, Record};

    #[test]
    fn appends_utf8_logs_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("运行 日志.log");
        for _ in 0..2 {
            let logger = file_logger(&path)
                .unwrap()
                .filter_level(log::LevelFilter::Info)
                .build();
            logger.log(
                &Record::builder()
                    .level(Level::Info)
                    .args(format_args!("启动测试"))
                    .build(),
            );
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("启动测试").count(), 2);
    }

    #[test]
    fn reports_unusable_log_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("不存在").join("runtime.log");
        let error = file_logger(&path).unwrap_err();
        assert!(error.contains("runtime.log"));
    }

    #[test]
    fn hides_echoed_keys_and_ignores_unset_keys() {
        let keys = ["example-chat".into(), "example-ocr".into()];
        assert_eq!(
            redact(
                "请求失败 example-chat example-ocr example-chat".into(),
                &keys
            ),
            "请求失败 [已隐藏] [已隐藏] [已隐藏]"
        );
        assert_eq!(redact("正常".into(), &[String::new()]), "正常");
    }
}
