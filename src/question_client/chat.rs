//! 题目提取、分类、作答和对话服务探活。

use super::QuestionClient;
use crate::answer::FillQuestion;
use crate::config::Config;
use crate::http::{format_api_error, HttpError, HttpResponse};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

/// 题型协议：由代码追加到内置提示词之后，保证选择题/判断题可解析。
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

const EXTRACT_PROMPT: &str = "你是题目提取器。用户给出的是整块屏幕的 OCR 文字，混有网页导航、题号列表、倒计时、按钮、状态栏等无关内容。\n\
请找出屏幕上当前正在作答的那一道题，只输出这道题的完整内容：题干、全部选项、输入输出格式与样例、代码模板（保留原有换行和缩进，填空位置保持原样）。\n\
不要作答，不要解释，不要添加题目中没有的文字，不要输出 Markdown 代码围栏。\n\
如果屏幕上有多道题，只输出最主要、最完整的一道。\n\
如果屏幕上没有需要作答的题目，只输出 [[NO]]。";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionClass {
    NotQuestion,
    Code,
    Fill,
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
            QuestionClass::Fill => "FILL",
            QuestionClass::Single => "SINGLE",
            QuestionClass::Boolean => "BOOLEAN",
            QuestionClass::Unsupported => "UNSUPPORTED",
        }
    }

    /// 是否需要继续生成答案。
    pub fn should_answer(self) -> bool {
        matches!(
            self,
            QuestionClass::Code
                | QuestionClass::Fill
                | QuestionClass::Single
                | QuestionClass::Boolean
        )
    }
}

impl QuestionClient {
    /// 发送非流式请求，返回清洗后的纯文本。
    pub fn ask(&self, question: &str) -> Result<String, String> {
        let payload = match FillQuestion::detect(question) {
            Some(fill) => {
                let count = fill.count();
                if count == 0 {
                    log::warn!("No blank placeholders found in selection");
                    return Ok("[[UNSUPPORTED]]".into());
                }
                let system = fill_system_content(&self.config, count);
                build_chat_payload(&self.config, &fill.numbered(), &system, 0.2)
            }
            None => build_chat_payload(
                &self.config,
                question,
                &build_system_content(&self.config),
                0.2,
            ),
        };
        let content = self.chat_content(payload, "答题")?;

        if self.config.output_mode == "raw" {
            Ok(extract_raw_answer(&content))
        } else {
            Ok(sanitize(&content))
        }
    }

    /// 新增：判定文本是否为需要作答的题目，以及题型。
    pub fn classify(&self, text: &str) -> Result<QuestionClass, String> {
        // 复制的模板可能只有源码。已知空位时直接作答，不让分类器把它当作无关代码。
        if let Some(fill) = FillQuestion::detect(text) {
            return Ok(if fill.count() == 0 {
                QuestionClass::Unsupported
            } else {
                QuestionClass::Fill
            });
        }
        let payload = build_chat_payload(&self.config, text, CLASSIFIER_PROMPT, 0.0);
        let content = self.chat_content(payload, "题目分类")?;
        Ok(parse_classification(&content))
    }

    /// 从整屏 OCR 文字中筛选出当前正在作答的题目正文。
    pub fn extract_question(&self, ocr_text: &str) -> Result<Option<String>, String> {
        let payload = build_chat_payload(&self.config, ocr_text, EXTRACT_PROMPT, 0.0);
        let content = self.chat_content(payload, "题目提取")?;
        Ok(parse_extracted_question(&content))
    }

    /// 启动时检查 API 可用性。返回 (是否可用, 状态信息)。
    pub fn health_check(&self) -> (bool, String) {
        let mut missing = Vec::new();
        if self.base_url.trim().is_empty() {
            missing.push("base_url");
        }
        if self.config.api_key.trim().is_empty() {
            missing.push("api_key");
        }
        if self.config.model.trim().is_empty() {
            missing.push("model");
        }
        if !missing.is_empty() {
            return (false, format!("配置缺少 {}", missing.join("、")));
        }

        match self.discover_models() {
            Ok(Some(_)) => (true, "API 连接正常".into()),
            Ok(None) => (
                true,
                "接口不支持 /models，使用手填模型，未验证调用权限".into(),
            ),
            Err(e) => (false, e),
        }
    }

    /// 无需预先指定模型。仅自定义网关的 404/405 表示可退回手动输入。
    pub fn discover_models(&self) -> Result<Option<Vec<String>>, String> {
        if self.base_url.is_empty() || self.config.api_key.trim().is_empty() {
            return Err("请填写 API 地址和密钥".into());
        }
        let url = format!("{}/models", self.base_url);
        let headers = [(
            "Authorization".to_string(),
            format!("Bearer {}", self.config.api_key),
        )];
        let resp = self
            .http
            .request("GET", &url, &headers, None, 5, 10)
            .map_err(|e| match e {
                HttpError::Timeout => "API 连接超时",
                _ => "无法连接到 API 服务器，请检查地址或网络",
            })?;
        match resp.status {
            401 | 403 => return Err("API Key 无效或已过期，或没有访问权限".into()),
            404 | 405 if !self.config.is_deepseek() => return Ok(None),
            200 => {}
            status => return Err(format!("/models 返回状态码 {status}")),
        }
        let data: Value = serde_json::from_str(&resp.body).map_err(|_| "模型列表不是有效 JSON")?;
        let rows = data["data"].as_array().ok_or("模型列表缺少 data 数组")?;
        let mut ids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for id in rows.iter().filter_map(|m| m["id"].as_str()).map(str::trim) {
            if !id.is_empty() && seen.insert(id) {
                ids.push(id.to_string());
            }
        }
        if ids.is_empty() {
            return Err("接口未返回可用的模型 ID".into());
        }
        Ok(Some(ids))
    }

    /// 三类请求都不能把被截断的回复交给后续解析或键盘输出。
    fn chat_content(&self, payload: Value, task: &str) -> Result<String, String> {
        let url = format!("{}/chat/completions", self.base_url);
        let resp = self.send_chat_request(&url, payload)?;
        if resp.status != 200 {
            return Err(format_api_error(
                &format!("{task}请求失败"),
                resp.status,
                &resp.body,
            ));
        }
        let data: Value = serde_json::from_str(&resp.body)
            .map_err(|e| format!("{task}返回内容不是合法 JSON: {e}"))?;
        let choice = data["choices"]
            .get(0)
            .ok_or_else(|| format!("{task}返回空 choices"))?;
        if choice["finish_reason"] == "length" {
            return Err(format!("{task}结果被截断，请缩短题目后重试"));
        }
        Ok(message_text(choice))
    }

    fn send_chat_request(&self, url: &str, mut payload: Value) -> Result<HttpResponse, String> {
        let body = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        let resp = self.post_with_retry(url, &body)?;
        if resp.status == 400
            && resp.body.to_ascii_lowercase().contains("temperature")
            && payload
                .as_object_mut()
                .and_then(|obj| obj.remove("temperature"))
                .is_some()
        {
            let retry_body = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
            return self.post_with_retry(url, &retry_body);
        }
        Ok(resp)
    }

    fn post_with_retry(&self, url: &str, body: &str) -> Result<HttpResponse, String> {
        const MAX_RETRIES: u32 = 3;
        const MAX_TIMEOUT_RETRIES: u32 = 1;
        const RETRYABLE: &[u16] = &[429, 500, 502, 503, 504];
        let headers = vec![
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.config.api_key),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
        ];

        let mut timeout_retries = 0u32;
        for attempt in 0..=MAX_RETRIES {
            match self.http.request("POST", url, &headers, Some(body), 5, 60) {
                Ok(resp) if RETRYABLE.contains(&resp.status) && attempt < MAX_RETRIES => {
                    self.sleep_backoff(attempt, resp.retry_after);
                }
                Ok(resp) => return Ok(resp),
                Err(HttpError::Timeout) => {
                    if timeout_retries < MAX_TIMEOUT_RETRIES && attempt < MAX_RETRIES {
                        timeout_retries += 1;
                        self.sleep_backoff(attempt, None);
                    } else {
                        return Err(HttpError::Timeout.to_string());
                    }
                }
                Err(err @ HttpError::Connection(_)) if attempt < MAX_RETRIES => {
                    let _ = err;
                    self.sleep_backoff(attempt, None);
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("请求重试后仍然失败".to_string())
    }

    fn sleep_backoff(&self, attempt: u32, retry_after: Option<u64>) {
        if self.retry_base_delay_ms == 0 {
            return;
        }
        let delay_ms = backoff_delay_ms(self.retry_base_delay_ms, attempt, retry_after);
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    }
}

fn backoff_delay_ms(base_delay_ms: u64, attempt: u32, retry_after: Option<u64>) -> u64 {
    const MAX_RETRY_AFTER_SECS: u64 = 30;
    match retry_after {
        Some(secs) => secs.min(MAX_RETRY_AFTER_SECS).saturating_mul(1000),
        None => base_delay_ms.saturating_mul(1u64 << attempt.min(10)),
    }
}

/// 解析筛选题目模型的输出；无题返回 `None`。
pub fn parse_extracted_question(raw: &str) -> Option<String> {
    let stripped = strip_think(raw);
    let trimmed = stripped.trim();
    let trimmed = unwrap_single_fence(trimmed).unwrap_or(trimmed).trim();

    let first = trimmed
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let normalized: String = first.nfkc().collect();
    let cleaned_first =
        normalized.trim_matches(|c: char| c.is_whitespace() || c == '`' || c == '*');
    if cleaned_first.to_ascii_uppercase().starts_with("[[NO]]") {
        return None;
    }

    Some(trimmed.to_string())
}

fn unwrap_single_fence(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("```")?;
    let newline_idx = rest.find('\n')?;
    let body = &rest[newline_idx + 1..];
    let body = body.trim_end_matches([' ', '\t', '\r', '\n']);
    let inner = body.strip_suffix("```")?;
    let inner = inner.trim_end_matches(['\r', '\n']);
    if inner.contains("```") {
        return None;
    }
    Some(inner)
}

fn language_instruction(config: &Config) -> String {
    let language = config.answer_language.trim();
    let language = if language.is_empty() { "C++" } else { language };
    format!(
        "\n\n请使用 {language} 语言解答并输出代码；如果题目示例中的代码语言，或题目要求使用的语言，与 {language} 不同，一律以 {language} 为准。"
    )
}

fn fill_system_content(config: &Config, count: usize) -> String {
    format!(
        "请解答填空题。{}\n\
题面有 {count} 个空，用 [[空1]] 到 [[空{count}]] 标出。按编号顺序只给出各空需要填入的原文。\n\
保留必要的空格，不重复空外的引号、分号或代码。函数体也写在一行内。不要输出完整程序、解释、编号或 Markdown。\n\
第一行只写 [[FILL]]，下一行写恰好 {count} 个非空字符串组成的 JSON 数组。按 JSON 规则转义引号和反斜杠。\
字符串中不得有实际的换行、制表符或其他控制字符。如果题干不足以确定答案，只输出 [[UNSUPPORTED]]。",
        language_instruction(config)
    )
}

/// 组装常规题目的系统提示词，最后追加题目类型协议。
pub fn build_system_content(config: &Config) -> String {
    // 提示词是内置的，配置里只保留 answer_language。
    let mut system_content =
        "你是一位编程专家。请解答用户给出的题目，直接输出答案，不要输出解释说明。".to_string();

    if config.output_mode == "optimized" {
        system_content.push_str(
            "\n\n格式要求：使用K&R风格大括号（左大括号不换行，紧跟在控制语句同一行末尾），\
输出代码时不要包含任何前导空格或缩进，所有代码顶格输出，让编辑器自动处理缩进。",
        );
    }

    // 语言段用配置值填充；题目示例/要求与之冲突时，以配置为准。
    system_content.push_str(&language_instruction(config));
    system_content.push_str(ANSWER_PROTOCOL);
    system_content
}

fn message_text(choice: &Value) -> String {
    let Some(content) = choice.get("message").and_then(|m| m.get("content")) else {
        return String::new();
    };
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                }
            }
            out
        }
        _ => String::new(),
    }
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
    let cleaned = strip_think(raw);
    for line in cleaned.lines() {
        let normalized: String = line.nfkc().collect();
        let trimmed = normalized.trim_matches(|c: char| c.is_whitespace() || c == '`' || c == '*');
        if trimmed.is_empty() {
            continue;
        }
        if let Some(caps) = classification_re().captures(trimmed) {
            return match caps.get(1).map(|m| m.as_str().to_uppercase()).as_deref() {
                Some("CODE") => QuestionClass::Code,
                Some("SINGLE" | "CHOICE") => QuestionClass::Single,
                Some("BOOL" | "BOOLEAN") => QuestionClass::Boolean,
                Some("MULTI") => QuestionClass::Unsupported,
                _ => QuestionClass::NotQuestion,
            };
        }
    }
    QuestionClass::NotQuestion
}

fn think_closed_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<think>.*?</think>").unwrap())
}

fn think_unclosed_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<think>.*$").unwrap())
}

fn first_fence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*```[^\r\n]*\r?\n([\s\S]*?)^[ \t]*```[ \t]*\r?$").unwrap()
    })
}

fn fence_open_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^```[^\r\n]*\s*").unwrap())
}

fn fence_close_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s*```\s*$").unwrap())
}

/// 删除推理模型输出的 `<think>...</think>` 思考块（含未闭合尾部）。
pub fn strip_think(text: &str) -> String {
    let without_closed = think_closed_re().replace_all(text, "");
    think_unclosed_re()
        .replace(&without_closed, "")
        .into_owned()
}

fn is_non_code_marker_first_line(text: &str) -> bool {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let normalized: String = first.nfkc().collect();
    let trimmed = normalized.trim_matches(|c: char| c.is_whitespace() || c == '`' || c == '*');
    let upper = trimmed.to_ascii_uppercase();
    upper.starts_with("[[") && !upper.starts_with("[[CODE]]")
}

fn extract_first_fence(text: &str) -> Option<&str> {
    first_fence_re()
        .captures(text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str())
}

fn extract_raw_answer(text: &str) -> String {
    let stripped = strip_think(text);
    let trimmed = stripped.trim();
    if is_non_code_marker_first_line(trimmed) {
        return trimmed.to_string();
    }
    if let Some(code) = extract_first_fence(&stripped) {
        return code.trim_matches(['\r', '\n']).to_string();
    }
    trimmed.to_string()
}

/// 清洗 AI 返回的 Markdown / 网页编辑器污染。
pub fn sanitize(text: &str) -> String {
    let stripped = strip_think(text);
    let trimmed = stripped.trim();
    if is_non_code_marker_first_line(trimmed) {
        return trimmed.to_string();
    }

    // 1. 去掉 Markdown 围栏代码块标记
    let text = if let Some(code) = extract_first_fence(&stripped) {
        code.trim().to_string()
    } else {
        let opened = fence_open_re().replace(trimmed, "");
        fence_close_re().replace(&opened, "").into_owned()
    };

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

    // 3. 大括号平衡检查：跳过字符串、字符字面量与注释后，从末尾逐个去掉孤立 "}"
    while lines.last().map(|line| line.trim() == "}").unwrap_or(false) {
        let joined = lines.join("\n");
        let (open, close) = count_code_braces(&joined);
        if close > open {
            lines.pop();
        } else {
            break;
        }
    }

    lines.join("\n")
}

/// 统计代码中的 `{` 和 `}` 数量，跳过字符串、字符字面量与注释。
fn count_code_braces(text: &str) -> (usize, usize) {
    #[derive(Clone, Copy)]
    enum ScanState {
        Code,
        SingleQuote,
        DoubleQuote,
        LineComment,
        BlockComment,
    }

    let bytes = text.as_bytes();
    let mut i = 0;
    let mut open = 0usize;
    let mut close = 0usize;
    let mut state = ScanState::Code;

    while i < bytes.len() {
        let b = bytes[i];
        match state {
            ScanState::Code => match b {
                b'"' => {
                    state = ScanState::DoubleQuote;
                    i += 1;
                }
                b'\'' => {
                    // 跳过 C++14 数字分隔符（如 1'000'000、0xFF'FF），但保留 u8'x' 字符字面量。
                    let prev_hex = i > 0 && bytes[i - 1].is_ascii_hexdigit();
                    let next_hex = bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit);
                    let is_u8_prefix = i >= 2 && &bytes[i - 2..i] == b"u8";
                    if !(prev_hex && next_hex && !is_u8_prefix) {
                        state = ScanState::SingleQuote;
                    }
                    i += 1;
                }
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    state = ScanState::LineComment;
                    i += 2;
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    state = ScanState::BlockComment;
                    i += 2;
                }
                b'{' => {
                    open += 1;
                    i += 1;
                }
                b'}' => {
                    close += 1;
                    i += 1;
                }
                _ => i += 1,
            },
            ScanState::DoubleQuote => {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    if b == b'"' {
                        state = ScanState::Code;
                    }
                    i += 1;
                }
            }
            ScanState::SingleQuote => {
                if b == b'\n' {
                    state = ScanState::Code;
                    i += 1;
                } else if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    if b == b'\'' {
                        state = ScanState::Code;
                    }
                    i += 1;
                }
            }
            ScanState::LineComment => {
                if b == b'\n' {
                    state = ScanState::Code;
                }
                i += 1;
            }
            ScanState::BlockComment => {
                if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    state = ScanState::Code;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        }
    }

    (open, close)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    #[test]
    fn sanitize_removes_markdown_fence() {
        let raw = "```c\nint main() {}\n```";
        assert_eq!(sanitize(raw), "int main() {}");
    }

    #[test]
    fn sanitize_removes_non_word_fences_and_prose() {
        assert_eq!(sanitize("```c++\nint main() {}\n```"), "int main() {}");
        assert_eq!(
            sanitize("```c#\nConsole.WriteLine();\n```"),
            "Console.WriteLine();"
        );
        let with_prose =
            "下面是参考代码：\n```c++\nint a = 1;\n```\n说明完毕。\n```python\nprint(2)\n```";
        assert_eq!(sanitize(with_prose), "int a = 1;");

        let code_marker_with_fence = "[[code]]\n```cpp\nint main() {}\n```";
        assert_eq!(sanitize(code_marker_with_fence), "int main() {}");

        let choice_marker = "[[CHOICE:A]]\n```text\nunused\n```";
        assert_eq!(sanitize(choice_marker), choice_marker);

        for decorated in [
            "`[[CHOICE:A]]`\n```c\nint x = 1;\n```",
            "**[[choice:b]]**\n```c\nint x = 1;\n```",
            "［［ＣＨＯＩＣＥ：Ａ］］\n```c\nint x = 1;\n```",
        ] {
            assert_eq!(sanitize(decorated), decorated, "decorated={decorated}");
        }

        let decorated_code_marker = "**[[code]]**\n```cpp\nint main() {}\n```";
        assert_eq!(sanitize(decorated_code_marker), "int main() {}");
    }

    #[test]
    fn strip_think_and_raw_mode_preserve_indent() {
        assert_eq!(
            strip_think("<think>先思考\n再决定</think>\nint main() {}"),
            "\nint main() {}"
        );
        assert_eq!(
            strip_think("int main() {}\n<THINK>未闭合思考"),
            "int main() {}\n"
        );
        assert_eq!(
            sanitize("<think>推理过程</think>\n```c++\nint main() {}\n```"),
            "int main() {}"
        );

        let raw_body =
            "<think>推理</think>\n说明：\n```python\n    def f():\n        return 1\n}\n```";
        let http = FakeHttp::new(vec![ok_json(&chat_body(raw_body))]);
        let mut cfg = config();
        cfg.output_mode = "raw".to_string();
        let client = QuestionClient::with_http(cfg, http, 0);
        assert_eq!(
            client.ask("q").unwrap(),
            "    def f():\n        return 1\n}"
        );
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
    fn sanitize_ignores_braces_in_literals_and_comments() {
        let raw = concat!(
            "int f(char c) {\n",
            "    if (c == '}' || c == '\\'') {\n",
            "        const char *s = \"}\\\"\";\n",
            "        // }\n",
            "        /* } } */\n",
            "        return 1;\n",
            "    }\n",
            "    return 0;\n",
            "}"
        );
        assert_eq!(sanitize(raw), raw);

        let with_extra = format!("{raw}\n}}");
        assert_eq!(sanitize(&with_extra), raw);

        let cpp_digit_sep = concat!(
            "const int MOD = 1'000'000'007;\n",
            "int main() {\n",
            "    int x = 100'000;\n",
            "    int hex = 0xFF'FF;\n",
            "    char b = u8'}';\n",
            "    return 0;\n",
            "}"
        );
        assert_eq!(sanitize(cpp_digit_sep), cpp_digit_sep);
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
        let language = system.find("请使用").unwrap();
        let protocol = system.find("先判断题目类型").unwrap();
        assert!(language > kr, "语言指令应在 K&R 之后");
        assert!(protocol > language, "协议必须是最后一条指令");
        assert!(system.contains("C++"));
    }

    #[test]
    fn configured_language_is_in_fixed_prompt() {
        let mut cfg = config();
        cfg.answer_language = "Python".to_string();
        let system = build_system_content(&cfg);
        assert!(system.contains("请使用 Python 语言解答并输出代码"));
        assert!(system.contains("题目示例中的代码语言"));
        assert!(system.contains("一律以 Python 为准"));
        assert!(!system.contains("{answer_language}"));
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
        let client = QuestionClient::with_http(cfg, http.clone(), 0);
        let _ = client.ask("写一个程序");
        let calls = http.calls.lock().unwrap();
        let sent: Value = serde_json::from_str(calls[0].2.as_ref().unwrap()).unwrap();
        let system = sent["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Python"));
        assert!(!system.contains("{answer_language}"));
    }

    #[test]
    fn fill_numbers_every_gap_and_skips_remote_classification() {
        let raw = "[[FILL]]\n[\"friend\", \"ostream&\"]";
        for mode in ["raw", "optimized"] {
            let http = FakeHttp::new(vec![ok_json(&chat_body(raw))]);
            let mut cfg = config();
            cfg.output_mode = mode.to_string();
            let client = QuestionClient::with_http(cfg, http.clone(), 0);
            let question = "@@ istream& operator>>();\nfriend @@ operator<<();";
            let class = client.classify(question).unwrap();
            assert_eq!(class, QuestionClass::Fill);
            assert!(class.should_answer());
            assert_eq!(client.ask(question).unwrap(), raw);
            let calls = http.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let payload: Value = serde_json::from_str(calls[0].2.as_ref().unwrap()).unwrap();
            let system = payload["messages"][0]["content"].as_str().unwrap();
            assert!(system.contains("[[FILL]]"));
            assert!(system.contains("2 个空"));
            assert!(system.contains("C++"));
            assert!(!system.contains("K&R"));
            assert_eq!(
                payload["messages"][1]["content"],
                "[[空1]] istream& operator>>();\nfriend [[空2]] operator<<();"
            );
        }
    }

    #[test]
    fn fill_without_positions_never_asks_for_a_program() {
        let http = FakeHttp::new(vec![]);
        let client = QuestionClient::with_http(config(), http.clone(), 0);
        let text = "程序填空题，请填空使下面代码满足题意。";
        assert_eq!(client.classify(text).unwrap(), QuestionClass::Unsupported);
        assert_eq!(client.ask(text).unwrap(), "[[UNSUPPORTED]]");
        assert!(http.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn ask_success() {
        let http = FakeHttp::new(vec![ok_json(&chat_body("  int main() {}  "))]);
        let client = QuestionClient::with_http(config(), http.clone(), 0);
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
        let client = QuestionClient::with_http(config(), http, 0);
        let err = client.ask("hello").unwrap_err();
        assert!(err.contains("空 choices"), "err={err}");
    }

    #[test]
    fn message_text_handles_array_null_and_ignores_reasoning() {
        let array_resp = json!({
            "choices": [{
                "message": {
                    "reasoning_content": "[[NO]] 不应被读取",
                    "content": [
                        {"type": "text", "text": "int main() "},
                        {"type": "image_url", "url": "ignored"},
                        {"type": "text", "text": "{ return 0; }"}
                    ]
                }
            }]
        })
        .to_string();
        let null_resp = json!({
            "choices": [{
                "message": {
                    "reasoning_content": "[[YES:CODE]]",
                    "content": null
                }
            }]
        })
        .to_string();
        let classify_array = json!({
            "choices": [{
                "message": {
                    "reasoning_content": "思考内容",
                    "content": [
                        {"type": "text", "text": "[[YES:"},
                        {"type": "text", "text": "CODE]]"}
                    ]
                }
            }]
        })
        .to_string();

        let http = FakeHttp::new(vec![
            ok_json(&array_resp),
            ok_json(&null_resp),
            ok_json(&classify_array),
            ok_json(&null_resp),
        ]);
        let client = QuestionClient::with_http(config(), http, 0);
        assert_eq!(client.ask("q").unwrap(), "int main() { return 0; }");
        assert_eq!(client.ask("q").unwrap(), "");
        assert_eq!(client.classify("q").unwrap(), QuestionClass::Code);
        assert_eq!(client.classify("q").unwrap(), QuestionClass::NotQuestion);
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
        let client = QuestionClient::with_http(config(), http.clone(), 0);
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
        let client = QuestionClient::with_http(config(), http.clone(), 0);
        let err = client.ask("q").unwrap_err();
        assert!(err.contains("503"), "err={err}");
        assert_eq!(http.calls.lock().unwrap().len(), 4);
    }

    #[test]
    fn retry_policy_handles_timeout_other_connection_and_retry_after() {
        // Timeout 最多重试 1 次（共 2 次请求）
        let timeout_http = FakeHttp::new(vec![Err(HttpError::Timeout), Err(HttpError::Timeout)]);
        let client = QuestionClient::with_http(config(), timeout_http.clone(), 0);
        assert!(client.ask("q").is_err());
        assert_eq!(timeout_http.calls.lock().unwrap().len(), 2);

        // Other 不重试（仅 1 次请求）
        let other_http = FakeHttp::new(vec![Err(HttpError::Other("bad tls".into()))]);
        let client = QuestionClient::with_http(config(), other_http.clone(), 0);
        let err = client.ask("q").unwrap_err();
        assert!(err.contains("bad tls"), "err={err}");
        assert_eq!(other_http.calls.lock().unwrap().len(), 1);

        // Connection 最多重试 3 次（共 4 次请求）
        let conn_http = FakeHttp::new(vec![
            Err(HttpError::Connection("c1".into())),
            Err(HttpError::Connection("c2".into())),
            Err(HttpError::Connection("c3".into())),
            Err(HttpError::Connection("c4".into())),
        ]);
        let client = QuestionClient::with_http(config(), conn_http.clone(), 0);
        assert!(client.ask("q").is_err());
        assert_eq!(conn_http.calls.lock().unwrap().len(), 4);

        // 429 + Retry-After 可重试恢复，且 Retry-After 上限为 30 秒
        assert_eq!(backoff_delay_ms(1000, 0, Some(120)), 30_000);
        assert_eq!(backoff_delay_ms(1000, 0, Some(5)), 5_000);
        let rate_limited = FakeHttp::new(vec![
            Ok(HttpResponse {
                status: 429,
                body: String::new(),
                retry_after: Some(120),
            }),
            ok_json(&chat_body("int main() {}")),
        ]);
        let client = QuestionClient::with_http(config(), rate_limited.clone(), 0);
        assert_eq!(client.ask("q").unwrap(), "int main() {}");
        assert_eq!(rate_limited.calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn non_200_surfaces_server_error_message_and_truncates() {
        let json_err = json!({"error": {"message": "invalid model specified"}}).to_string();
        let long_cn = "错误".repeat(150); // 300 字符，测试安全截断
        let http = FakeHttp::new(vec![
            Ok(HttpResponse {
                status: 404,
                body: json_err,
                retry_after: None,
            }),
            Ok(HttpResponse {
                status: 403,
                body: long_cn,
                retry_after: None,
            }),
        ]);
        let client = QuestionClient::with_http(config(), http, 0);

        let err1 = client.ask("q").unwrap_err();
        assert!(err1.contains("404"), "err1={err1}");
        assert!(err1.contains("invalid model specified"), "err1={err1}");

        let err2 = client.classify("q").unwrap_err();
        assert!(err2.contains("403"), "err2={err2}");
        let detail = err2.split('(').nth(1).unwrap().trim_end_matches(')');
        assert!(
            detail.chars().count() <= 200,
            "detail len={}",
            detail.chars().count()
        );
    }

    #[test]
    fn http_400_with_temperature_retries_without_temperature() {
        let http = FakeHttp::new(vec![
            Ok(HttpResponse {
                status: 400,
                body:
                    r#"{"error":{"message":"Unsupported parameter: Temperature is not supported"}}"#
                        .to_string(),
                retry_after: None,
            }),
            ok_json(&chat_body("int main() {}")),
            Ok(HttpResponse {
                status: 400,
                body: r#"{"error":{"message":"bad request"}}"#.to_string(),
                retry_after: None,
            }),
        ]);
        let client = QuestionClient::with_http(config(), http.clone(), 0);
        assert_eq!(client.ask("q").unwrap(), "int main() {}");

        let err = client.ask("q").unwrap_err();
        assert!(err.contains("400"), "err={err}");

        let calls = http.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        let first: Value = serde_json::from_str(calls[0].2.as_ref().unwrap()).unwrap();
        let second: Value = serde_json::from_str(calls[1].2.as_ref().unwrap()).unwrap();
        assert!(first.get("temperature").is_some());
        assert!(second.get("temperature").is_none());
    }

    #[test]
    fn health_check_ok_and_unauthorized() {
        let ok = FakeHttp::new(vec![ok_json(r#"{"data":[{"id":"test"}]}"#)]);
        let client = QuestionClient::with_http(config(), ok, 0);
        assert_eq!(client.health_check(), (true, "API 连接正常".to_string()));

        let unauthorized = FakeHttp::new(vec![Ok(HttpResponse {
            status: 401,
            body: String::new(),
            retry_after: None,
        })]);
        let client = QuestionClient::with_http(config(), unauthorized, 0);
        let (ok, msg) = client.health_check();
        assert!(!ok);
        assert!(msg.contains("API Key 无效"));
    }

    #[test]
    fn health_check_timeout_and_connection() {
        let timeout = FakeHttp::new(vec![Err(HttpError::Timeout)]);
        let client = QuestionClient::with_http(config(), timeout, 0);
        assert_eq!(client.health_check(), (false, "API 连接超时".to_string()));

        let conn = FakeHttp::new(vec![Err(HttpError::Connection("refused".into()))]);
        let client = QuestionClient::with_http(config(), conn, 0);
        let (ok, msg) = client.health_check();
        assert!(!ok);
        assert!(msg.contains("无法连接到 API 服务器"), "msg={msg}");
    }

    #[test]
    fn health_check_requires_credentials_and_only_falls_back_for_custom_404_405() {
        let mut missing_cfg = config();
        missing_cfg.api_key.clear();
        missing_cfg.model.clear();
        let http = FakeHttp::new(vec![]);
        let client = QuestionClient::with_http(missing_cfg, http.clone(), 0);
        let (ok, msg) = client.health_check();
        assert!(!ok);
        assert!(msg.contains("配置缺少"), "msg={msg}");
        assert!(
            msg.contains("api_key") && msg.contains("model"),
            "msg={msg}"
        );
        assert!(http.calls.lock().unwrap().is_empty());

        for status in [401, 403, 404, 405, 429, 500] {
            for base in [
                crate::config::DEEPSEEK_URL,
                "https://api.deepseek.com/v1/",
                "https://example.org/v1",
            ] {
                let http = FakeHttp::new(vec![Ok(HttpResponse {
                    status,
                    body: String::new(),
                    retry_after: None,
                })]);
                let cfg = Config {
                    base_url: base.into(),
                    ..config()
                };
                let client = QuestionClient::with_http(cfg, http, 0);
                assert_eq!(
                    client.health_check().0,
                    base.contains("example.org") && matches!(status, 404 | 405)
                );
            }
        }
    }

    #[test]
    fn discovers_unique_model_ids_without_a_selected_model() {
        let cfg = Config {
            model: String::new(),
            ..config()
        };
        let http = FakeHttp::new(vec![
            ok_json(r#"{"data":[{"id":" a "},{"id":"a"},{"id":""},{},{"id":"b"}]}"#),
            ok_json("{}"),
            ok_json(r#"{"data":[]}"#),
        ]);
        let client = QuestionClient::with_http(cfg, http, 0);
        assert_eq!(client.discover_models().unwrap().unwrap(), ["a", "b"]);
        assert!(client.discover_models().is_err());
        assert!(client.discover_models().is_err());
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
    fn parse_classification_handles_reasoning_decorations_and_multiline() {
        let cases = [
            (
                "<think>先分析题型\n不是[[NO]]</think>\n[[YES:CODE]]",
                QuestionClass::Code,
            ),
            ("<THINK>unclosed", QuestionClass::NotQuestion),
            ("**`[[YES:SINGLE]]`**", QuestionClass::Single),
            (
                "分析如下：\n* `[[YES:BOOL]]` *\n补充说明",
                QuestionClass::Boolean,
            ),
            (
                "推理说明：\n[[NO]]\n[[YES:CODE]]",
                QuestionClass::NotQuestion,
            ),
            ("说明文字\n  [[YES:MULTI]]  ", QuestionClass::Unsupported),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_classification(raw), expected, "raw={raw}");
        }
    }

    #[test]
    fn classify_sends_temperature_zero_and_parses() {
        let http = FakeHttp::new(vec![ok_json(&chat_body("[[YES:SINGLE]]"))]);
        let client = QuestionClient::with_http(config(), http.clone(), 0);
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

    #[test]
    fn parse_extracted_question_variants() {
        assert_eq!(parse_extracted_question("[[NO]]"), None);
        assert_eq!(parse_extracted_question("```text\n[[NO]]\n```"), None);
        assert_eq!(parse_extracted_question("```\r\n**[[no]]**\r\n```"), None);
        assert_eq!(parse_extracted_question("**[[no]]**"), None);
        assert_eq!(parse_extracted_question("`[[NO]]`\n无题目"), None);
        assert_eq!(parse_extracted_question("   \n  "), None);
        assert_eq!(
            parse_extracted_question("<think>分析</think>\n[[NO]]"),
            None
        );
        assert_eq!(
            parse_extracted_question("<think>分析</think>\n题目正文\nA. 1"),
            Some("题目正文\nA. 1".to_string())
        );
        assert_eq!(
            parse_extracted_question("```text\n题目正文\nA. 1\n```"),
            Some("题目正文\nA. 1".to_string())
        );
        assert_eq!(
            parse_extracted_question("写一个函数\n```\nint f();\n```\n要求 O(n)"),
            Some("写一个函数\n```\nint f();\n```\n要求 O(n)".to_string())
        );
    }

    #[test]
    fn truncated_chat_content_cannot_be_used_for_extraction_or_output() {
        let body = r#"{"choices":[{"message":{"content":"int main("},"finish_reason":"length"}]}"#;
        let http = FakeHttp::new(vec![ok_json(body), ok_json(body)]);
        let client = QuestionClient::with_http(config(), http, 0);
        assert!(client
            .extract_question("题目")
            .unwrap_err()
            .contains("截断"));
        assert!(client.ask("编程题").unwrap_err().contains("截断"));
    }

    #[test]
    fn extract_question_uses_extract_prompt_and_returns_option() {
        let http = FakeHttp::new(vec![
            ok_json(&chat_body("单选题\nA. 1\nB. 2")),
            ok_json(&chat_body("[[NO]]")),
        ]);
        let client = QuestionClient::with_http(config(), http.clone(), 0);
        assert_eq!(
            client
                .extract_question("导航 倒计时 单选题 A. 1 B. 2")
                .unwrap(),
            Some("单选题\nA. 1\nB. 2".to_string())
        );
        assert_eq!(client.extract_question("桌面图标").unwrap(), None);

        let calls = http.calls.lock().unwrap();
        let sent: Value = serde_json::from_str(calls[0].2.as_ref().unwrap()).unwrap();
        assert_eq!(sent["temperature"], 0.0);
        let system = sent["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("题目提取器"));
        assert!(!system.contains("题目识别器"));
    }
}
