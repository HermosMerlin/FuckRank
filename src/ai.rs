//! AI 客户端 —— 对应 main.py 的 `AIClient`，并新增题目分类（剪贴板监听用）。
//!
//! HTTP 层通过 [`HttpClient`] 抽象，默认实现用 `ureq`；测试可注入假客户端，
//! 从而在不联网的情况下验证重试、响应解析与分类。

use crate::config::Config;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

/// 题型协议：由代码追加到用户 system_prompt 之后，保证选择题/判断题可解析。
pub const ANSWER_PROTOCOL: &str = "\n\n先判断题目类型，并严格按以下格式回答：\n\
1. 单选题：第一行只输出 [[CHOICE:选项字母]]，例如 [[CHOICE:A]]。\n\
2. 判断题（包括 A. 正确 / B. 错误 形式）：第一行只输出 [[BOOL:T]] 或 [[BOOL:F]]。\n\
3. 多选题：不要作答，第一行只输出 [[UNSUPPORTED]]。\n\
4. 代码题：不要输出任何类型标记，直接按用户要求输出代码。\n\
只支持单选题的 A–D 四个选项；如果题目有 5 个及以上选项，也输出 [[UNSUPPORTED]]。\n\
不要输出选项原文、解释或 Markdown 代码围栏。";

const CLASSIFIER_PROMPT: &str = "你是题目识别器。判断用户文本是否为需要用户作答的题目。\n\
只输出一行标记，不要解释、不要输出任何其他内容：\n\
[[YES:CODE]] 需要编写代码的编程题\n\
[[YES:SINGLE]] 单选题（四个选项里选一个）\n\
[[YES:BOOL]] 判断题（对/错）\n\
[[YES:MULTI]] 多选题（本工具不支持作答）\n\
[[NO]] 不是需要作答的题目";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionClass {
    NotQuestion,
    Code,
    Single,
    Boolean,
    /// 多选题等本工具不支持的题型。
    Unsupported,
}

impl QuestionClass {
    pub fn name(self) -> &'static str {
        match self {
            QuestionClass::NotQuestion => "NOT_QUESTION",
            QuestionClass::Code => "CODE",
            QuestionClass::Single => "SINGLE",
            QuestionClass::Boolean => "BOOLEAN",
            QuestionClass::Unsupported => "UNSUPPORTED",
        }
    }

    /// 是否需要继续生成答案。
    pub fn should_answer(self) -> bool {
        matches!(
            self,
            QuestionClass::Code | QuestionClass::Single | QuestionClass::Boolean
        )
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
    pub retry_after: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum HttpError {
    Timeout,
    Connection(String),
    Other(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Timeout => write!(f, "API 连接超时"),
            HttpError::Connection(e) => {
                write!(f, "无法连接到 API 服务器，请检查网络或 base_url: {e}")
            }
            HttpError::Other(e) => write!(f, "HTTP 请求失败: {e}"),
        }
    }
}

/// 可注入的 HTTP 层。`body` 为 `None` 表示 GET。
pub trait HttpClient: Send + Sync {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&str>,
        connect_timeout_secs: u64,
        read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError>;
}

/// 默认 `ureq` 实现。
pub struct UreqClient;

impl UreqClient {
    pub fn new() -> Self {
        Self
    }
}

impl Default for UreqClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient for UreqClient {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&str>,
        connect_timeout_secs: u64,
        read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(connect_timeout_secs))
            .timeout_read(Duration::from_secs(read_timeout_secs))
            .build();

        let mut req = if method.eq_ignore_ascii_case("GET") {
            agent.get(url)
        } else {
            agent.post(url)
        };
        for (key, value) in headers {
            req = req.set(key, value);
        }

        let result = match body {
            Some(data) => req.send_string(data),
            None => req.call(),
        };

        match result {
            Ok(resp) => Ok(to_response(resp)),
            // ureq 把 4xx/5xx 也当作 Err(Status)，这里统一转成正常响应交给上层判断。
            Err(ureq::Error::Status(_, resp)) => Ok(to_response(resp)),
            Err(ureq::Error::Transport(t)) => {
                let text = t.to_string();
                let lower = text.to_ascii_lowercase();
                if lower.contains("timed out") || lower.contains("timeout") {
                    Err(HttpError::Timeout)
                } else if lower.contains("connection")
                    || lower.contains("dns")
                    || lower.contains("refused")
                    || lower.contains("resolve")
                {
                    Err(HttpError::Connection(text))
                } else {
                    Err(HttpError::Other(text))
                }
            }
        }
    }
}

fn to_response(resp: ureq::Response) -> HttpResponse {
    let retry_after = resp
        .header("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok());
    HttpResponse {
        status: resp.status(),
        body: resp.into_string().unwrap_or_default(),
        retry_after,
    }
}

pub struct AIClient {
    config: Config,
    base_url: String,
    http: Arc<dyn HttpClient>,
    /// 重试基础退避（毫秒）。测试里可设为 0。
    retry_base_delay_ms: u64,
}

impl AIClient {
    pub fn new(config: Config) -> Self {
        Self::with_http(config, Arc::new(UreqClient::new()), 1000)
    }

    pub fn with_http(config: Config, http: Arc<dyn HttpClient>, retry_base_delay_ms: u64) -> Self {
        let base_url = config.api_base();
        Self {
            config,
            base_url,
            http,
            retry_base_delay_ms,
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// 发送非流式请求，返回清洗后的纯文本。
    pub fn ask(&self, question: &str) -> Result<String, String> {
        let system_content = build_system_content(&self.config);
        let payload = build_chat_payload(&self.config, question, &system_content, 0.2);
        let body = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        let url = format!("{}/chat/completions", self.base_url);

        let resp = self.post_with_retry(&url, &body)?;
        if resp.status != 200 {
            return Err(format!("API 请求失败: 状态码 {}", resp.status));
        }

        let data: Value = serde_json::from_str(&resp.body)
            .map_err(|e| format!("AI 返回内容不是合法 JSON: {e}"))?;
        let choices = data
            .get("choices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if choices.is_empty() {
            return Err("AI 返回空 choices".to_string());
        }
        let content = choices[0]
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if self.config.output_mode == "raw" {
            Ok(content.trim().to_string())
        } else {
            Ok(sanitize(&content))
        }
    }

    /// 新增：判定文本是否为需要作答的题目，以及题型。
    pub fn classify(&self, text: &str) -> Result<QuestionClass, String> {
        let payload = build_chat_payload(&self.config, text, CLASSIFIER_PROMPT, 0.0);
        let body = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        let url = format!("{}/chat/completions", self.base_url);

        let resp = self.post_with_retry(&url, &body)?;
        if resp.status != 200 {
            return Err(format!("题目分类请求失败: 状态码 {}", resp.status));
        }
        let data: Value = serde_json::from_str(&resp.body)
            .map_err(|e| format!("题目分类返回内容不是合法 JSON: {e}"))?;
        let choices = data
            .get("choices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if choices.is_empty() {
            return Err("题目分类返回空 choices".to_string());
        }
        let content = choices[0]
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(parse_classification(content))
    }

    /// 启动时检查 API 可用性。返回 (是否可用, 状态信息)。
    pub fn health_check(&self) -> (bool, String) {
        let url = format!("{}/models", self.base_url);
        let headers = vec![(
            "Authorization".to_string(),
            format!("Bearer {}", self.config.api_key),
        )];
        match self.http.request("GET", &url, &headers, None, 5, 10) {
            Ok(resp) if resp.status == 200 => (true, "API 连接正常".to_string()),
            Ok(resp) if resp.status == 401 => (false, "API Key 无效或已过期".to_string()),
            Ok(resp) => (false, format!("API 返回状态码 {}", resp.status)),
            Err(HttpError::Connection(_)) => (
                false,
                "无法连接到 API 服务器，请检查网络或 base_url".to_string(),
            ),
            Err(HttpError::Timeout) => (false, "API 连接超时".to_string()),
            Err(e) => (false, format!("API 检查失败: {e}")),
        }
    }

    fn post_with_retry(&self, url: &str, body: &str) -> Result<HttpResponse, String> {
        const MAX_RETRIES: u32 = 3;
        const RETRYABLE: &[u16] = &[429, 500, 502, 503, 504];
        let headers = vec![
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.config.api_key),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
        ];

        for attempt in 0..=MAX_RETRIES {
            match self.http.request("POST", url, &headers, Some(body), 5, 60) {
                Ok(resp) if RETRYABLE.contains(&resp.status) && attempt < MAX_RETRIES => {
                    self.sleep_backoff(attempt, resp.retry_after);
                }
                Ok(resp) => return Ok(resp),
                Err(_) if attempt < MAX_RETRIES => {
                    self.sleep_backoff(attempt, None);
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("请求重试后仍然失败".to_string())
    }

    fn sleep_backoff(&self, attempt: u32, retry_after: Option<u64>) {
        let delay_ms = match retry_after {
            Some(secs) => secs.saturating_mul(1000),
            None => self
                .retry_base_delay_ms
                .saturating_mul(1u64 << attempt.min(10)),
        };
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    }
}

/// 组装 system 内容：用户 prompt → （optimized 时）K&R 要求 →
/// 输出语言指令 → 题型协议（最后一条指令）。
pub fn build_system_content(config: &Config) -> String {
    let language = {
        let trimmed = config.answer_language.trim();
        if trimmed.is_empty() {
            "C++"
        } else {
            trimmed
        }
    };

    // system_prompt 可以用 {answer_language} 占位符引用配置字段。
    let mut system_content = config.system_prompt.replace("{answer_language}", language);

    if config.output_mode == "optimized" {
        system_content.push_str(
            "\n\n格式要求：使用K&R风格大括号（左大括号不换行，紧跟在控制语句同一行末尾），\
输出代码时不要包含任何前导空格或缩进，所有代码顶格输出，让编辑器自动处理缩进。",
        );
    }

    // 即使旧配置的 system_prompt 写死了 C 语言，也以这里为准。
    system_content.push_str(&format!(
        "\n\n重要：无论上面的 system_prompt 如何描述，所有编程题都必须使用 {language} 语言输出代码；如有冲突，以此处为准。"
    ));
    system_content.push_str(ANSWER_PROTOCOL);
    system_content
}

fn build_chat_payload(config: &Config, question: &str, system: &str, temperature: f64) -> Value {
    json!({
        "model": config.model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": question},
        ],
        "temperature": temperature,
    })
}

fn classification_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\[\[\s*(?:(?:YES\s*:\s*(CODE|SINGLE|CHOICE|BOOL|BOOLEAN|MULTI))|NO)\s*\]\]",
        )
        .unwrap()
    })
}

/// 解析分类器输出。
pub fn parse_classification(raw: &str) -> QuestionClass {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let normalized: String = first.nfkc().collect();
    let upper = normalized.to_uppercase();

    if upper.contains("[[NO]]") {
        return QuestionClass::NotQuestion;
    }

    match classification_re().captures(&normalized) {
        Some(caps) => match caps.get(1).map(|m| m.as_str().to_uppercase()) {
            Some(kind) => match kind.as_str() {
                "CODE" => QuestionClass::Code,
                "SINGLE" | "CHOICE" => QuestionClass::Single,
                "BOOL" | "BOOLEAN" => QuestionClass::Boolean,
                "MULTI" => QuestionClass::Unsupported,
                _ => QuestionClass::NotQuestion,
            },
            None => QuestionClass::NotQuestion,
        },
        None => QuestionClass::NotQuestion,
    }
}

/// 清洗 AI 返回的 Markdown / 网页编辑器污染。
pub fn sanitize(text: &str) -> String {
    let mut text = text.trim().to_string();

    // 1. 去掉 Markdown 围栏代码块标记
    text = Regex::new(r"^```\w*\s*")
        .unwrap()
        .replace(&text, "")
        .to_string();
    text = Regex::new(r"\s*```\s*$")
        .unwrap()
        .replace(&text, "")
        .to_string();

    // 2. 去掉末尾空行和反引号残留
    let mut lines: Vec<String> = text.lines().map(ToOwned::to_owned).collect();
    while let Some(last) = lines.last() {
        let t = last.trim();
        if t.is_empty() || t == "```" || t == "`" {
            lines.pop();
        } else {
            break;
        }
    }

    // 3. 大括号平衡检查：从末尾逐个去掉导致不平衡的孤立 "}"
    while lines.last().map(|line| line.trim() == "}").unwrap_or(false) {
        let joined = lines.join("\n");
        let open = joined.matches('{').count();
        let close = joined.matches('}').count();
        if close > open {
            lines.pop();
        } else {
            break;
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    fn config() -> Config {
        Config {
            api_key: "sk-test".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-4".to_string(),
            typing_delay_ms: 80,
            typing_jitter: true,
            typing_jitter_range_ms: 20,
            long_pause_enabled: false,
            long_pause_chance: 0.0,
            long_pause_min_ms: 3000,
            long_pause_max_ms: 12000,
            output_mode: "optimized".to_string(),
            editor_auto_brace: false,
            system_prompt: "test".to_string(),
            answer_language: "C++".to_string(),
            typing_mode: "manual".to_string(),
            clipboard_watch_enabled: false,
            clipboard_watch_interval_ms: 1500,
            clipboard_watch_process_existing: true,
        }
    }

    struct FakeHttp {
        responses: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
        calls: Mutex<Vec<(String, String, Option<String>)>>,
    }

    impl FakeHttp {
        fn new(responses: Vec<Result<HttpResponse, HttpError>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            })
        }
    }

    impl HttpClient for FakeHttp {
        fn request(
            &self,
            method: &str,
            url: &str,
            _headers: &[(String, String)],
            body: Option<&str>,
            _connect_timeout_secs: u64,
            _read_timeout_secs: u64,
        ) -> Result<HttpResponse, HttpError> {
            self.calls.lock().unwrap().push((
                method.to_string(),
                url.to_string(),
                body.map(ToOwned::to_owned),
            ));
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(HttpError::Other("no more fake responses".into())))
        }
    }

    fn ok_json(body: &str) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            body: body.to_string(),
            retry_after: None,
        })
    }

    fn chat_body(content: &str) -> String {
        json!({"choices": [{"message": {"content": content}}]}).to_string()
    }

    #[test]
    fn sanitize_removes_markdown_fence() {
        let raw = "```c\nint main() {}\n```";
        assert_eq!(sanitize(raw), "int main() {}");
    }

    #[test]
    fn sanitize_fixes_extra_braces() {
        let raw =
            "#include <stdio.h>\n\nint main() {\n        int a = 1;\n        return 0;\n}\n}\n}";
        let result = sanitize(raw);
        assert_eq!(result.matches('{').count(), result.matches('}').count());
        assert!(result.ends_with('}'));
        let lines: Vec<_> = result.lines().collect();
        assert_eq!(lines.last().unwrap().trim(), "}");
        assert_eq!(lines[lines.len() - 2].trim(), "return 0;");
    }

    #[test]
    fn sanitize_preserves_indent() {
        let raw =
            "int main() {\n        int a;\n        if (1) {\n                int b;\n        }\n}";
        let result = sanitize(raw);
        let lines: Vec<_> = result.lines().collect();
        assert_eq!(lines[1], "        int a;");
        assert_eq!(lines[3], "                int b;");
    }

    #[test]
    fn system_content_has_protocol_last() {
        let cfg = config();
        let system = build_system_content(&cfg);
        assert!(system.contains("[[CHOICE:"));
        assert!(!system.contains("[[MULTI:"));
        assert!(system.contains("[[BOOL:"));
        assert!(system.contains("[[UNSUPPORTED]]"));
        assert!(system.contains("多选题"));
        let kr = system.find("K&R").unwrap();
        let language = system.find("所有编程题都必须使用").unwrap();
        let protocol = system.find("先判断题目类型").unwrap();
        assert!(language > kr, "语言指令应在 K&R 之后");
        assert!(protocol > language, "协议必须是最后一条指令");
        assert!(system.contains("C++"));
    }

    #[test]
    fn language_placeholder_is_substituted() {
        let mut cfg = config();
        cfg.answer_language = "Python".to_string();
        cfg.system_prompt = "你是{answer_language}专家".to_string();
        let system = build_system_content(&cfg);
        assert!(system.contains("你是Python专家"));
        assert!(!system.contains("{answer_language}"));
        assert!(system.contains("必须使用 Python 语言"));
    }

    #[test]
    fn empty_language_falls_back_to_cpp() {
        let mut cfg = config();
        cfg.answer_language = "".to_string();
        let system = build_system_content(&cfg);
        assert!(system.contains("C++"));
    }

    #[test]
    fn ask_sends_answer_language() {
        let http = FakeHttp::new(vec![ok_json(&chat_body("print('hi')"))]);
        let mut cfg = config();
        cfg.answer_language = "Python".to_string();
        let client = AIClient::with_http(cfg, http.clone(), 0);
        let _ = client.ask("写一个程序");
        let calls = http.calls.lock().unwrap();
        let sent: Value = serde_json::from_str(calls[0].2.as_ref().unwrap()).unwrap();
        let system = sent["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Python"));
        assert!(!system.contains("{answer_language}"));
    }

    #[test]
    fn ask_success() {
        let http = FakeHttp::new(vec![ok_json(&chat_body("  int main() {}  "))]);
        let client = AIClient::with_http(config(), http.clone(), 0);
        let result = client.ask("hello").unwrap();
        assert_eq!(result, "int main() {}");
        let calls = http.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "POST");
        assert!(calls[0].1.ends_with("/chat/completions"));
        let sent: Value = serde_json::from_str(calls[0].2.as_ref().unwrap()).unwrap();
        assert_eq!(sent["model"], "gpt-4");
        assert_eq!(sent["temperature"], 0.2);
    }

    #[test]
    fn ask_empty_choices_errors() {
        let http = FakeHttp::new(vec![ok_json(r#"{"choices": []}"#)]);
        let client = AIClient::with_http(config(), http, 0);
        let err = client.ask("hello").unwrap_err();
        assert!(err.contains("空 choices"), "err={err}");
    }

    #[test]
    fn ask_retries_on_500_then_succeeds() {
        let http = FakeHttp::new(vec![
            Ok(HttpResponse {
                status: 500,
                body: String::new(),
                retry_after: None,
            }),
            ok_json(&chat_body("int main() {}")),
        ]);
        let client = AIClient::with_http(config(), http.clone(), 0);
        assert_eq!(client.ask("q").unwrap(), "int main() {}");
        assert_eq!(http.calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn ask_gives_up_after_retries() {
        let http = FakeHttp::new(vec![
            Ok(HttpResponse {
                status: 503,
                body: String::new(),
                retry_after: None,
            });
            4
        ]);
        let client = AIClient::with_http(config(), http.clone(), 0);
        let err = client.ask("q").unwrap_err();
        assert!(err.contains("503"), "err={err}");
        assert_eq!(http.calls.lock().unwrap().len(), 4);
    }

    #[test]
    fn health_check_ok_and_unauthorized() {
        let ok = FakeHttp::new(vec![ok_json("{}")]);
        let client = AIClient::with_http(config(), ok, 0);
        assert_eq!(client.health_check(), (true, "API 连接正常".to_string()));

        let unauthorized = FakeHttp::new(vec![Ok(HttpResponse {
            status: 401,
            body: String::new(),
            retry_after: None,
        })]);
        let client = AIClient::with_http(config(), unauthorized, 0);
        let (ok, msg) = client.health_check();
        assert!(!ok);
        assert_eq!(msg, "API Key 无效或已过期");
    }

    #[test]
    fn health_check_timeout_and_connection() {
        let timeout = FakeHttp::new(vec![Err(HttpError::Timeout)]);
        let client = AIClient::with_http(config(), timeout, 0);
        assert_eq!(client.health_check(), (false, "API 连接超时".to_string()));

        let conn = FakeHttp::new(vec![Err(HttpError::Connection("refused".into()))]);
        let client = AIClient::with_http(config(), conn, 0);
        let (ok, msg) = client.health_check();
        assert!(!ok);
        assert!(msg.contains("无法连接到 API 服务器"), "msg={msg}");
    }

    #[test]
    fn parse_classification_variants() {
        let cases = [
            ("[[YES:CODE]]", QuestionClass::Code),
            ("[[YES:SINGLE]]", QuestionClass::Single),
            ("[[YES:CHOICE]]", QuestionClass::Single),
            ("[[YES:BOOL]]", QuestionClass::Boolean),
            ("[[YES:BOOLEAN]]", QuestionClass::Boolean),
            ("[[YES:MULTI]]", QuestionClass::Unsupported),
            ("[[NO]]", QuestionClass::NotQuestion),
            ("［［ＹＥＳ：ＳＩＮＧＬＥ］］", QuestionClass::Single),
            ("废话", QuestionClass::NotQuestion),
            ("", QuestionClass::NotQuestion),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_classification(raw), expected, "raw={raw}");
        }
    }

    #[test]
    fn classify_sends_temperature_zero_and_parses() {
        let http = FakeHttp::new(vec![ok_json(&chat_body("[[YES:SINGLE]]"))]);
        let client = AIClient::with_http(config(), http.clone(), 0);
        assert_eq!(
            client.classify("单选题 A.1 B.2").unwrap(),
            QuestionClass::Single
        );
        let calls = http.calls.lock().unwrap();
        let sent: Value = serde_json::from_str(calls[0].2.as_ref().unwrap()).unwrap();
        assert_eq!(sent["temperature"], 0.0);
        assert!(sent["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("题目识别器"));
    }

    #[test]
    fn should_answer_gate() {
        assert!(QuestionClass::Code.should_answer());
        assert!(QuestionClass::Single.should_answer());
        assert!(QuestionClass::Boolean.should_answer());
        assert!(!QuestionClass::Unsupported.should_answer());
        assert!(!QuestionClass::NotQuestion.should_answer());
    }
}
