//! 配置加载 —— 对应 core.py 的 `Config`。
//!
//! 行为约定：
//!   - 文件不存在或为空白时，自动写出完整模板；
//!   - 读取失败或 JSON 损坏时，保持原文件不动并回退到默认配置；
//!   - 每个字段读取失败时回退到模板默认值。
//!
//! 新增（剪贴板监听功能）：
//!   - `clipboard_watch_enabled`
//!   - `clipboard_watch_interval_ms`

use serde_json::{json, Value};
use std::fs;
use std::path::Path;

pub const BUILTIN_LANGUAGES: [&str; 3] = ["C", "C++", "Python"];

fn custom_languages(v: &Value) -> Vec<String> {
    let mut result = Vec::new();
    let selected = v["answer_language"].as_str().into_iter();
    for name in v["custom_languages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .chain(selected)
        .map(str::trim)
    {
        if !name.is_empty()
            && !BUILTIN_LANGUAGES.contains(&name)
            && !result.iter().any(|s| s == name)
        {
            result.push(name.to_owned());
        }
    }
    result
}

pub const LOG_LEVELS: [&str; 6] = ["error", "warn", "info", "debug", "trace", "off"];
pub const DEFAULT_LOG_LEVEL: &str = LOG_LEVELS[0];

pub const DEEPSEEK_URL: &str = "https://api.deepseek.com";

#[derive(Clone, PartialEq, serde::Serialize)]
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
    /// 输出代码使用的语言，例如 "C"、"C++"、"Python"。
    pub answer_language: String,
    pub custom_languages: Vec<String>,
    pub typing_mode: String,
    pub log_level: String,
    /// 新增：是否启用剪贴板定时监听。
    pub clipboard_watch_enabled: bool,
    /// 新增：剪贴板监听轮询间隔（毫秒）。
    pub clipboard_watch_interval_ms: u64,
    /// 新增：是否启用 Ctrl+Shift+V 截屏 OCR 模式。
    pub ocr_enabled: bool,
    /// 新增：DeepSeek 官方 OCR API 基础地址。
    pub ocr_base_url: String,
    /// 新增：OCR 专用 API Key；留空时复用 `api_key`。
    pub ocr_api_key: String,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let masked_key = if self.api_key.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        let masked_ocr_key = if self.ocr_api_key.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        f.debug_struct("Config")
            .field("api_key", &masked_key)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("typing_delay_ms", &self.typing_delay_ms)
            .field("typing_jitter", &self.typing_jitter)
            .field("typing_jitter_range_ms", &self.typing_jitter_range_ms)
            .field("long_pause_enabled", &self.long_pause_enabled)
            .field("long_pause_chance", &self.long_pause_chance)
            .field("long_pause_min_ms", &self.long_pause_min_ms)
            .field("long_pause_max_ms", &self.long_pause_max_ms)
            .field("output_mode", &self.output_mode)
            .field("editor_auto_brace", &self.editor_auto_brace)
            .field("answer_language", &self.answer_language)
            .field("custom_languages", &self.custom_languages)
            .field("typing_mode", &self.typing_mode)
            .field("log_level", &self.log_level)
            .field("clipboard_watch_enabled", &self.clipboard_watch_enabled)
            .field(
                "clipboard_watch_interval_ms",
                &self.clipboard_watch_interval_ms,
            )
            .field("ocr_enabled", &self.ocr_enabled)
            .field("ocr_base_url", &self.ocr_base_url)
            .field("ocr_api_key", &masked_ocr_key)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: DEEPSEEK_URL.into(),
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
            answer_language: "C++".to_string(),
            custom_languages: vec![],
            typing_mode: "manual".to_string(),
            log_level: DEFAULT_LOG_LEVEL.into(),
            clipboard_watch_enabled: true,
            clipboard_watch_interval_ms: 1500,
            ocr_enabled: true,
            ocr_base_url: "https://api.deepseek.com".to_string(),
            ocr_api_key: String::new(),
        }
    }
}

impl Config {
    /// 只合并面板中修改过的字段。外部编辑和损坏的配置必须由用户确认后再处理。
    pub fn save_changes(&self, path: &Path, previous: &Config) -> Result<(), String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("无法读取配置：{e}"))?;
        let mut data: Value =
            serde_json::from_str(&raw).map_err(|_| "配置文件损坏，请先修复 config.json")?;
        if !data.is_object() {
            return Err("配置文件必须是 JSON 对象，请先修复 config.json".into());
        }
        if &Self::from_value(&data) != previous {
            return Err("配置已在外部修改，请重新启动后再编辑".into());
        }
        let old = serde_json::to_value(previous).map_err(|e| e.to_string())?;
        let new = serde_json::to_value(self).map_err(|e| e.to_string())?;
        for (key, value) in new.as_object().ok_or("无法序列化配置")? {
            if old[key] != *value {
                data[key] = value.clone();
            }
        }
        let text = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
        write_atomic(path, &format!("{text}\n")).map_err(|e| format!("无法保存配置：{e}"))
    }

    /// 模板配置（写盘用）。字段顺序即 JSON 输出顺序。
    pub fn default_value() -> Value {
        json!({
            "api_key": "",
            "base_url": DEEPSEEK_URL,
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
            "custom_languages": [],
            "typing_mode": "manual",
            "log_level": DEFAULT_LOG_LEVEL,
            "clipboard_watch_enabled": true,
            "clipboard_watch_interval_ms": 1500,
            "ocr_enabled": true,
            "ocr_base_url": "https://api.deepseek.com",
            "ocr_api_key": "",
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
                        log::error!(
                            "配置文件 JSON 损坏，已保持原文件不变并回退默认配置: {} ({})",
                            p.display(),
                            e
                        );
                        return Config::default();
                    }
                },
                Ok(_) => {}
                Err(e) => {
                    log::error!(
                        "读取配置文件失败，已保持原文件不变并回退默认配置: {} ({})",
                        p.display(),
                        e
                    );
                    return Config::default();
                }
            }
        }

        if data.is_none() {
            let template = Self::default_value();
            match serde_json::to_string_pretty(&template) {
                Ok(text) => {
                    if let Err(e) = write_atomic(p, &format!("{text}\n")) {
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

        // 向后兼容：
        // - 移除已废弃字段（system_prompt / clipboard_watch_process_existing）。
        if let Value::Object(map) = &mut data {
            let template = Self::default_value();
            let mut changed = false;
            for key in [
                "answer_language",
                "custom_languages",
                "log_level",
                "clipboard_watch_enabled",
                "clipboard_watch_interval_ms",
                "ocr_enabled",
                "ocr_base_url",
                "ocr_api_key",
            ] {
                if !map.contains_key(key) {
                    if let Some(value) = template.get(key) {
                        map.insert(key.to_string(), value.clone());
                        changed = true;
                    }
                }
            }
            let normalized = json!(custom_languages(&Value::Object(map.clone())));
            if map.get("custom_languages") != Some(&normalized) {
                map.insert("custom_languages".into(), normalized);
                changed = true;
            }
            for key in [
                "health_check_mode",
                "system_prompt",
                "clipboard_watch_process_existing",
            ] {
                if map.remove(key).is_some() {
                    changed = true;
                }
            }
            if changed {
                match serde_json::to_string_pretty(&data) {
                    Ok(text) => {
                        if let Err(e) = write_atomic(p, &format!("{text}\n")) {
                            log::error!("更新配置字段后写盘失败: {} ({})", p.display(), e);
                        } else {
                            log::info!("已更新配置文件字段: {}", p.display());
                        }
                    }
                    Err(e) => log::error!("更新配置字段后序列化失败: {e}"),
                }
            }
        }

        Self::from_value(&data)
    }

    pub fn from_value(v: &Value) -> Config {
        let d = Config::default();
        let raw_chance = get_f64(v, "long_pause_chance", d.long_pause_chance);
        let long_pause_chance = if raw_chance.is_finite() {
            raw_chance.clamp(0.0, 1.0)
        } else {
            d.long_pause_chance
        };

        let mut long_pause_min_ms = get_u64(v, "long_pause_min_ms", d.long_pause_min_ms);
        let mut long_pause_max_ms = get_u64(v, "long_pause_max_ms", d.long_pause_max_ms);
        if long_pause_min_ms > long_pause_max_ms {
            std::mem::swap(&mut long_pause_min_ms, &mut long_pause_max_ms);
        }
        long_pause_max_ms = long_pause_max_ms.min(120_000);
        long_pause_min_ms = long_pause_min_ms.min(long_pause_max_ms);

        Config {
            api_key: get_str(v, "api_key", &d.api_key).trim().to_string(),
            // 旧配置若只写了密钥，不能将它自动交给新默认服务商。
            base_url: get_str(
                v,
                "base_url",
                if get_str(v, "api_key", "").trim().is_empty() {
                    DEEPSEEK_URL
                } else {
                    ""
                },
            )
            .trim()
            .to_string(),
            model: get_str(v, "model", &d.model).trim().to_string(),
            typing_delay_ms: get_u64(v, "typing_delay_ms", d.typing_delay_ms).min(5000),
            typing_jitter: get_bool(v, "typing_jitter", d.typing_jitter),
            typing_jitter_range_ms: get_u64(v, "typing_jitter_range_ms", d.typing_jitter_range_ms)
                .min(5000),
            long_pause_enabled: get_bool(v, "long_pause_enabled", d.long_pause_enabled),
            long_pause_chance,
            long_pause_min_ms,
            long_pause_max_ms,
            output_mode: normalize_enum(
                "output_mode",
                get_str(v, "output_mode", &d.output_mode),
                &["optimized", "raw"],
                &d.output_mode,
            ),
            editor_auto_brace: get_bool(v, "editor_auto_brace", d.editor_auto_brace),
            answer_language: v["answer_language"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("C++")
                .to_string(),
            custom_languages: custom_languages(v),
            typing_mode: normalize_enum(
                "typing_mode",
                get_str(v, "typing_mode", &d.typing_mode),
                &["manual", "auto"],
                &d.typing_mode,
            ),
            log_level: normalize_enum(
                "log_level",
                get_str(v, "log_level", &d.log_level),
                &LOG_LEVELS,
                &d.log_level,
            ),
            clipboard_watch_enabled: get_bool(
                v,
                "clipboard_watch_enabled",
                d.clipboard_watch_enabled,
            ),
            clipboard_watch_interval_ms: get_u64(
                v,
                "clipboard_watch_interval_ms",
                d.clipboard_watch_interval_ms,
            )
            .max(100),
            ocr_enabled: get_bool(v, "ocr_enabled", d.ocr_enabled),
            ocr_base_url: get_str(v, "ocr_base_url", &d.ocr_base_url)
                .trim()
                .to_string(),
            ocr_api_key: get_str(v, "ocr_api_key", &d.ocr_api_key).trim().to_string(),
        }
    }

    /// 统一去掉末尾 `/`，与 Python `config.base_url.rstrip("/")` 一致。
    pub fn api_base(&self) -> String {
        self.base_url.trim_end_matches('/').to_string()
    }

    pub fn is_deepseek(&self) -> bool {
        let base = self.base_url.trim_end_matches('/');
        base.eq_ignore_ascii_case(DEEPSEEK_URL)
            || base.eq_ignore_ascii_case("https://api.deepseek.com/v1")
    }

    /// 返回 OCR 使用的 API Key；未单独配置 `ocr_api_key` 时回退到 `api_key`。
    pub fn ocr_key(&self) -> &str {
        if !self.ocr_api_key.is_empty() {
            &self.ocr_api_key
        } else {
            &self.api_key
        }
    }
}

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.json");
    let tmp_path = path.with_file_name(format!("{file_name}.tmp"));
    fs::write(&tmp_path, content)?;
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

fn normalize_enum(key: &str, raw: String, allowed: &[&str], default: &str) -> String {
    let norm = raw.trim().to_ascii_lowercase();
    if allowed.contains(&norm.as_str()) {
        norm
    } else {
        log::warn!("配置项 {key} 值无效 ({raw:?})，已回退默认值 {default:?}");
        default.to_string()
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

    #[test]
    fn settings_preserve_unknown_fields_and_reject_external_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(
            &path,
            r#"{"custom":123,"model":"old","typing_delay_ms":50000}"#,
        )
        .unwrap();
        let old = Config::load(&path);
        let mut updated = old.clone();
        updated.model = "new".into();
        updated.ocr_enabled = false;
        updated.save_changes(&path, &old).unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["custom"], 123);
        assert_eq!(saved["typing_delay_ms"], 50000);
        assert_eq!(Config::load(&path), updated);
        assert!(old.save_changes(&path, &old).is_err());
        for raw in ["{", "[]", "null"] {
            fs::write(&path, raw).unwrap();
            assert!(updated.save_changes(&path, &old).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }
    }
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
        assert_eq!(cfg.base_url, DEEPSEEK_URL);
        assert_eq!(cfg.model, "");
        assert_eq!(cfg.typing_mode, "manual");
        assert_eq!(cfg.typing_delay_ms, 300);
        assert!(cfg.typing_jitter);
        assert_eq!(cfg.typing_jitter_range_ms, 100);
        assert_eq!(cfg.answer_language, "C++");
        assert!(cfg.clipboard_watch_enabled);
        assert_eq!(cfg.clipboard_watch_interval_ms, 1500);
        assert!(cfg.ocr_enabled);
        assert_eq!(cfg.ocr_base_url, "https://api.deepseek.com");
        assert_eq!(cfg.ocr_api_key, "");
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
                "ocr_enabled": false,
                "ocr_base_url": "https://ocr.example.com",
                "ocr_api_key": "sk-ocr"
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
        assert!(!cfg.ocr_enabled);
        assert_eq!(cfg.ocr_base_url, "https://ocr.example.com");
        assert_eq!(cfg.ocr_api_key, "sk-ocr");
        assert_eq!(cfg.ocr_key(), "sk-ocr");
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
    fn log_level_defaults_to_errors_and_accepts_known_levels() {
        assert_eq!(Config::default().log_level, "error");
        for level in LOG_LEVELS {
            let input = json!({"log_level": format!(" {} ", level.to_uppercase())});
            assert_eq!(Config::from_value(&input).log_level, level);
        }
        for input in [
            json!({}),
            json!({"log_level":"verbose"}),
            json!({"log_level":123}),
        ] {
            assert_eq!(Config::from_value(&input).log_level, "error");
        }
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
            "log_level",
            "typing_delay_ms",
            "typing_jitter",
            "typing_jitter_range_ms",
            "long_pause_enabled",
            "long_pause_chance",
            "long_pause_min_ms",
            "long_pause_max_ms",
            "output_mode",
            "editor_auto_brace",
            "answer_language",
            "custom_languages",
            "clipboard_watch_enabled",
            "clipboard_watch_interval_ms",
            "ocr_enabled",
            "ocr_base_url",
            "ocr_api_key",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(keys, expected);
        assert_eq!(cfg.typing_delay_ms, 300);
        assert_eq!(cfg.typing_jitter_range_ms, 100);
    }

    #[test]
    fn invalid_json_preserves_file_and_returns_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let broken = r#"{"api_key": "sk-keep-me", broken"#;
        write(&path, broken);
        let cfg = Config::load(&path);
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        assert_eq!(cfg, Config::default());
        assert!(!dir.path().join("config.json.tmp").exists());
    }

    #[test]
    fn unreadable_path_preserves_entry_and_returns_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::create_dir(&path).unwrap();
        let cfg = Config::load(&path);
        assert!(path.is_dir());
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn language_list_migrates_and_survives_switching() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        write(
            &path,
            r#"{"answer_language":"Rust 2024","custom_languages":[" C ","Java","Java","",3]}"#,
        );
        let cfg = Config::load(&path);
        assert_eq!(cfg.custom_languages, ["Java", "Rust 2024"]);
        let mut changed = cfg.clone();
        changed.answer_language = "Python".into();
        changed.save_changes(&path, &cfg).unwrap();
        assert_eq!(Config::load(&path), changed);
        changed.custom_languages.remove(0);
        changed.save_changes(&path, &Config::load(&path)).unwrap();
        assert_eq!(Config::load(&path).custom_languages, ["Rust 2024"]);
    }

    #[test]
    fn existing_config_gets_new_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        write(
            &path,
            r#"{"health_check_mode":"passive","api_key": "sk-keep", "typing_mode": "auto", "system_prompt": "old prompt", "clipboard_watch_process_existing": true}"#,
        );
        let cfg = Config::load(&path);

        // 原有字段不丢
        assert_eq!(cfg.api_key, "sk-keep");
        assert_eq!(cfg.typing_mode, "auto");
        // 新字段补进文件，并生效
        let data: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(data["answer_language"], "C++");
        assert_eq!(cfg.answer_language, "C++");
        assert!(data.get("health_check_mode").is_none());
        assert!(cfg.base_url.is_empty());
        assert!(data.get("system_prompt").is_none(), "废弃字段应被移除");
        assert!(
            data.get("clipboard_watch_process_existing").is_none(),
            "启动时处理现有内容已废弃，旧字段应被移除"
        );
        assert_eq!(data["log_level"], "error");
        assert_eq!(cfg.log_level, "error");
        assert_eq!(data["clipboard_watch_enabled"], true);
        assert_eq!(data["clipboard_watch_interval_ms"], 1500);
        assert!(cfg.clipboard_watch_enabled);
        assert_eq!(cfg.clipboard_watch_interval_ms, 1500);
        assert_eq!(data["ocr_enabled"], true);
        assert_eq!(data["ocr_base_url"], "https://api.deepseek.com");
        assert_eq!(data["ocr_api_key"], "");
        assert!(cfg.ocr_enabled);
        assert_eq!(cfg.ocr_base_url, "https://api.deepseek.com");
        assert_eq!(cfg.ocr_api_key, "");
        assert_eq!(cfg.ocr_key(), "sk-keep");

        // 再次读取不应改动文件（幂等），且不应残留临时文件
        let before = fs::read_to_string(&path).unwrap();
        let _ = Config::load(&path);
        assert_eq!(before, fs::read_to_string(&path).unwrap());
        assert!(!dir.path().join("config.json.tmp").exists());
    }

    #[test]
    fn from_value_validates_and_normalizes_fields() {
        let v = json!({
            "api_key": "  sk-trim  ",
            "base_url": " https://api.example.com/v1 ",
            "model": "  gpt-4o ",
            "typing_mode": "  AUTO ",
            "output_mode": "  RAW ",
            "long_pause_chance": 2.5,
            "long_pause_min_ms": 150000,
            "long_pause_max_ms": 5000,
            "typing_delay_ms": 99999,
            "typing_jitter_range_ms": 8888,
            "clipboard_watch_interval_ms": 10
        });
        let cfg = Config::from_value(&v);
        assert_eq!(cfg.api_key, "sk-trim");
        assert_eq!(cfg.base_url, "https://api.example.com/v1");
        assert_eq!(cfg.model, "gpt-4o");
        assert_eq!(cfg.typing_mode, "auto");
        assert_eq!(cfg.output_mode, "raw");
        assert_eq!(cfg.long_pause_chance, 1.0);
        assert_eq!(cfg.long_pause_min_ms, 5000);
        assert_eq!(cfg.long_pause_max_ms, 120_000);
        assert_eq!(cfg.typing_delay_ms, 5000);
        assert_eq!(cfg.typing_jitter_range_ms, 5000);
        assert_eq!(cfg.clipboard_watch_interval_ms, 100);

        let invalid = json!({
            "typing_mode": "bogus",
            "output_mode": "fancy",
            "long_pause_chance": -0.4
        });
        let cfg2 = Config::from_value(&invalid);
        assert_eq!(cfg2.typing_mode, "manual");
        assert_eq!(cfg2.output_mode, "optimized");
        assert_eq!(cfg2.long_pause_chance, 0.0);
    }

    #[test]
    fn debug_redacts_non_empty_api_key() {
        let cfg = Config {
            api_key: "sk-super-secret-value".to_string(),
            ocr_api_key: "sk-ocr-super-secret".to_string(),
            ..Config::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("sk-super-secret-value"));
        assert!(!rendered.contains("sk-ocr-super-secret"));
        assert_eq!(rendered.matches("[REDACTED]").count(), 2);

        let empty_cfg = Config::default();
        assert!(!format!("{empty_cfg:?}").contains("[REDACTED]"));
    }

    #[test]
    fn ocr_key_falls_back_to_api_key() {
        let fallback = Config {
            api_key: "sk-main".to_string(),
            ocr_api_key: String::new(),
            ..Config::default()
        };
        assert_eq!(fallback.ocr_key(), "sk-main");

        let dedicated = Config {
            api_key: "sk-main".to_string(),
            ocr_api_key: "sk-ocr".to_string(),
            ..Config::default()
        };
        assert_eq!(dedicated.ocr_key(), "sk-ocr");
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
