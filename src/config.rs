//! 配置加载 —— 对应 core.py 的 `Config`。
//!
//! 行为与原版一致：
//!   - 文件不存在 / 为空 / JSON 损坏时，自动写出完整模板；
//!   - 每个字段读取失败时回退到模板默认值。
//!
//! 新增（剪贴板监听功能）：
//!   - `clipboard_watch_enabled`
//!   - `clipboard_watch_interval_ms`
//!   - `clipboard_watch_process_existing`

use serde_json::{json, Value};
use std::fs;
use std::path::Path;

pub const DEFAULT_SYSTEM_PROMPT: &str =
    "你是一位{answer_language}编程专家。用户会粘贴一道编程题目，\
请直接给出完整、可编译的{answer_language}代码作为答案。\
注意：代码中不要包含任何注释，不要包含解释说明，只输出纯代码。";

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub typing_delay_ms: u64,
    pub typing_jitter: bool,
    pub typing_jitter_range_ms: u64,
    pub long_pause_enabled: bool,
    pub long_pause_chance: f64,
    pub long_pause_min_ms: u64,
    pub long_pause_max_ms: u64,
    pub output_mode: String,
    pub editor_auto_brace: bool,
    pub system_prompt: String,
    /// 输出代码使用的语言，例如 "C"、"C++"、"Python"。
    pub answer_language: String,
    pub typing_mode: String,
    /// 新增：是否启用剪贴板定时监听。
    pub clipboard_watch_enabled: bool,
    /// 新增：剪贴板监听轮询间隔（毫秒）。
    pub clipboard_watch_interval_ms: u64,
    /// 新增：启动时是否立即检查剪贴板现有内容。
    pub clipboard_watch_process_existing: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: String::new(),
            model: String::new(),
            typing_delay_ms: 300,
            typing_jitter: true,
            typing_jitter_range_ms: 100,
            long_pause_enabled: true,
            long_pause_chance: 0.3,
            long_pause_min_ms: 3000,
            long_pause_max_ms: 12000,
            output_mode: "optimized".to_string(),
            editor_auto_brace: true,
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            answer_language: "C++".to_string(),
            typing_mode: "manual".to_string(),
            clipboard_watch_enabled: true,
            clipboard_watch_interval_ms: 1500,
            clipboard_watch_process_existing: true,
        }
    }
}

impl Config {
    /// 模板配置（写盘用）。字段顺序即 JSON 输出顺序。
    pub fn default_value() -> Value {
        json!({
            "api_key": "",
            "base_url": "",
            "model": "",
            "typing_delay_ms": 300,
            "typing_jitter": true,
            "typing_jitter_range_ms": 100,
            "long_pause_enabled": true,
            "long_pause_chance": 0.3,
            "long_pause_min_ms": 3000,
            "long_pause_max_ms": 12000,
            "output_mode": "optimized",
            "editor_auto_brace": true,
            "answer_language": "C++",
            "typing_mode": "manual",
            "clipboard_watch_enabled": true,
            "clipboard_watch_interval_ms": 1500,
            "clipboard_watch_process_existing": true,
            "system_prompt": DEFAULT_SYSTEM_PROMPT,
        })
    }

    pub fn load<P: AsRef<Path>>(path: P) -> Config {
        let p = path.as_ref();
        let mut data: Option<Value> = None;

        if p.exists() {
            match fs::read_to_string(p) {
                Ok(raw) if !raw.trim().is_empty() => match serde_json::from_str::<Value>(&raw) {
                    Ok(v) => data = Some(v),
                    Err(e) => {
                        log::warn!("配置文件 JSON 损坏，将重写为模板: {} ({})", p.display(), e)
                    }
                },
                Ok(_) => {}
                Err(e) => log::warn!("读取配置文件失败，将重写为模板: {} ({})", p.display(), e),
            }
        }

        if data.is_none() {
            let template = Self::default_value();
            match serde_json::to_string_pretty(&template) {
                Ok(text) => {
                    if let Err(e) = fs::write(p, format!("{text}\n")) {
                        log::error!("写出配置模板失败: {} ({})", p.display(), e);
                    } else {
                        log::warn!("已自动生成配置模板: {}", p.display());
                    }
                }
                Err(e) => log::error!("序列化配置模板失败: {e}"),
            }
            data = Some(template);
        }

        let mut data = data.unwrap_or_else(Self::default_value);

        // 向后兼容：旧版 config.json 没有剪贴板监听字段，读入时补齐并写回。
        if let Value::Object(map) = &mut data {
            let template = Self::default_value();
            let mut changed = false;
            for key in [
                "answer_language",
                "clipboard_watch_enabled",
                "clipboard_watch_interval_ms",
                "clipboard_watch_process_existing",
            ] {
                if !map.contains_key(key) {
                    if let Some(value) = template.get(key) {
                        map.insert(key.to_string(), value.clone());
                        changed = true;
                    }
                }
            }
            if changed {
                match serde_json::to_string_pretty(&data) {
                    Ok(text) => {
                        if let Err(e) = fs::write(p, format!("{text}\n")) {
                            log::error!("补充配置字段后写盘失败: {} ({})", p.display(), e);
                        } else {
                            log::info!("已为配置文件补充剪贴板监听字段: {}", p.display());
                        }
                    }
                    Err(e) => log::error!("补充配置字段后序列化失败: {e}"),
                }
            }
        }

        Self::from_value(&data)
    }

    pub fn from_value(v: &Value) -> Config {
        let d = Config::default();
        Config {
            api_key: get_str(v, "api_key", &d.api_key),
            base_url: get_str(v, "base_url", &d.base_url),
            model: get_str(v, "model", &d.model),
            typing_delay_ms: get_u64(v, "typing_delay_ms", d.typing_delay_ms),
            typing_jitter: get_bool(v, "typing_jitter", d.typing_jitter),
            typing_jitter_range_ms: get_u64(v, "typing_jitter_range_ms", d.typing_jitter_range_ms),
            long_pause_enabled: get_bool(v, "long_pause_enabled", d.long_pause_enabled),
            long_pause_chance: get_f64(v, "long_pause_chance", d.long_pause_chance),
            long_pause_min_ms: get_u64(v, "long_pause_min_ms", d.long_pause_min_ms),
            long_pause_max_ms: get_u64(v, "long_pause_max_ms", d.long_pause_max_ms),
            output_mode: get_str(v, "output_mode", &d.output_mode),
            editor_auto_brace: get_bool(v, "editor_auto_brace", d.editor_auto_brace),
            system_prompt: get_str(v, "system_prompt", &d.system_prompt),
            answer_language: get_str(v, "answer_language", &d.answer_language),
            typing_mode: get_str(v, "typing_mode", &d.typing_mode),
            clipboard_watch_enabled: get_bool(
                v,
                "clipboard_watch_enabled",
                d.clipboard_watch_enabled,
            ),
            clipboard_watch_interval_ms: get_u64(
                v,
                "clipboard_watch_interval_ms",
                d.clipboard_watch_interval_ms,
            ),
            clipboard_watch_process_existing: get_bool(
                v,
                "clipboard_watch_process_existing",
                d.clipboard_watch_process_existing,
            ),
        }
    }

    /// 统一去掉末尾 `/`，与 Python `config.base_url.rstrip("/")` 一致。
    pub fn api_base(&self) -> String {
        self.base_url.trim_end_matches('/').to_string()
    }
}

fn get_str(v: &Value, key: &str, default: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| default.to_string())
}

fn get_u64(v: &Value, key: &str, default: u64) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn get_f64(v: &Value, key: &str, default: f64) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(default)
}

fn get_bool(v: &Value, key: &str, default: bool) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, text: &str) {
        let mut f = fs::File::create(path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn load_defaults_from_empty_object() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        write(&path, "{}");
        let cfg = Config::load(&path);
        assert_eq!(cfg.base_url, "");
        assert_eq!(cfg.model, "");
        assert_eq!(cfg.typing_mode, "manual");
        assert_eq!(cfg.typing_delay_ms, 300);
        assert!(cfg.typing_jitter);
        assert_eq!(cfg.typing_jitter_range_ms, 100);
        assert!(cfg.system_prompt.contains("{answer_language}"));
        assert_eq!(cfg.answer_language, "C++");
        assert!(cfg.clipboard_watch_enabled);
        assert_eq!(cfg.clipboard_watch_interval_ms, 1500);
        assert!(cfg.clipboard_watch_process_existing);
    }

    #[test]
    fn load_custom_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        write(
            &path,
            r#"{
                "api_key": "sk-test",
                "base_url": "http://localhost:11434/v1",
                "model": "llama3",
                "answer_language": "Python",
                "typing_mode": "auto",
                "typing_delay_ms": 50,
                "typing_jitter": false,
                "typing_jitter_range_ms": 10,
                "clipboard_watch_enabled": true,
                "clipboard_watch_interval_ms": 800,
                "clipboard_watch_process_existing": false
            }"#,
        );
        let cfg = Config::load(&path);
        assert_eq!(cfg.api_key, "sk-test");
        assert_eq!(cfg.base_url, "http://localhost:11434/v1");
        assert_eq!(cfg.typing_mode, "auto");
        assert_eq!(cfg.answer_language, "Python");
        assert!(!cfg.typing_jitter);
        assert_eq!(cfg.typing_delay_ms, 50);
        assert!(cfg.clipboard_watch_enabled);
        assert_eq!(cfg.clipboard_watch_interval_ms, 800);
        assert!(!cfg.clipboard_watch_process_existing);
    }

    #[test]
    fn missing_file_creates_template() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        assert!(!path.exists());
        let cfg = Config::load(&path);
        assert!(path.exists());
        assert_eq!(cfg.api_key, "");
        assert_eq!(cfg.typing_mode, "manual");
    }

    #[test]
    fn empty_file_creates_template_with_all_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        write(&path, "");
        let cfg = Config::load(&path);
        let data: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let keys: std::collections::BTreeSet<_> =
            data.as_object().unwrap().keys().cloned().collect();
        let expected: std::collections::BTreeSet<String> = [
            "api_key",
            "base_url",
            "model",
            "typing_mode",
            "typing_delay_ms",
            "typing_jitter",
            "typing_jitter_range_ms",
            "long_pause_enabled",
            "long_pause_chance",
            "long_pause_min_ms",
            "long_pause_max_ms",
            "output_mode",
            "editor_auto_brace",
            "system_prompt",
            "answer_language",
            "clipboard_watch_enabled",
            "clipboard_watch_interval_ms",
            "clipboard_watch_process_existing",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(keys, expected);
        assert_eq!(cfg.typing_delay_ms, 300);
        assert_eq!(cfg.typing_jitter_range_ms, 100);
    }

    #[test]
    fn invalid_json_creates_template() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        write(&path, "garbage{{{ not json");
        let cfg = Config::load(&path);
        let data: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(data.get("system_prompt").is_some());
        assert_eq!(cfg.base_url, "");
        assert_eq!(cfg.model, "");
    }

    #[test]
    fn existing_config_gets_new_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        write(&path, r#"{"api_key": "sk-keep", "typing_mode": "auto"}"#);
        let cfg = Config::load(&path);

        // 原有字段不丢
        assert_eq!(cfg.api_key, "sk-keep");
        assert_eq!(cfg.typing_mode, "auto");
        // 新字段补进文件，并生效
        let data: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(data["answer_language"], "C++");
        assert_eq!(cfg.answer_language, "C++");
        assert_eq!(data["clipboard_watch_enabled"], true);
        assert_eq!(data["clipboard_watch_interval_ms"], 1500);
        assert_eq!(data["clipboard_watch_process_existing"], true);
        assert!(cfg.clipboard_watch_enabled);
        assert_eq!(cfg.clipboard_watch_interval_ms, 1500);
        assert!(cfg.clipboard_watch_process_existing);

        // 再次读取不应改动文件（幂等）
        let before = fs::read_to_string(&path).unwrap();
        let _ = Config::load(&path);
        assert_eq!(before, fs::read_to_string(&path).unwrap());
    }

    #[test]
    fn base_url_trailing_slash_removed() {
        let cfg = Config {
            base_url: "https://api.openai.com/v1/".to_string(),
            ..Config::default()
        };
        assert_eq!(cfg.api_base(), "https://api.openai.com/v1");
    }
}
