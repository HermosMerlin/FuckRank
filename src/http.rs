//! 对话和 OCR 共用的 HTTP 传输层。

use serde_json::Value;
use std::time::Duration;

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

    /// 发送二进制 POST 请求（例如 OCR multipart 上传）。
    fn post_bytes(
        &self,
        _url: &str,
        _headers: &[(String, String)],
        _body: &[u8],
        _connect_timeout_secs: u64,
        _read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Other("当前 HttpClient 不支持二进制请求".into()))
    }
}

/// 默认 `ureq` 实现，复用持久连接池与 TLS 会话。
pub struct UreqClient {
    agent: ureq::Agent,
}

impl UreqClient {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .build();
        Self { agent }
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
        let mut req = if method.eq_ignore_ascii_case("GET") {
            self.agent.get(url)
        } else {
            self.agent.post(url)
        };
        req = req.timeout(Duration::from_secs(
            connect_timeout_secs.saturating_add(read_timeout_secs),
        ));
        for (key, value) in headers {
            req = req.set(key, value);
        }

        let result = match body {
            Some(data) => req.send_string(data),
            None => req.call(),
        };

        map_ureq_result(result)
    }

    fn post_bytes(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &[u8],
        connect_timeout_secs: u64,
        read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        let mut req = self.agent.post(url).timeout(Duration::from_secs(
            connect_timeout_secs.saturating_add(read_timeout_secs),
        ));
        for (key, value) in headers {
            req = req.set(key, value);
        }
        map_ureq_result(req.send_bytes(body))
    }
}

fn map_ureq_result(result: Result<ureq::Response, ureq::Error>) -> Result<HttpResponse, HttpError> {
    match result {
        Ok(resp) => to_response(resp),
        // ureq 把 4xx/5xx 也当作 Err(Status)，这里统一转成正常响应交给上层判断。
        Err(ureq::Error::Status(_, resp)) => to_response(resp),
        Err(ureq::Error::Transport(t)) => {
            let text = t.to_string();
            let lower = text.to_ascii_lowercase();
            match t.kind() {
                ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed => {
                    Err(HttpError::Connection(text))
                }
                _ if lower.contains("timed out") || lower.contains("timeout") => {
                    Err(HttpError::Timeout)
                }
                _ if lower.contains("connection")
                    || lower.contains("dns")
                    || lower.contains("refused")
                    || lower.contains("resolve") =>
                {
                    Err(HttpError::Connection(text))
                }
                _ => Err(HttpError::Other(text)),
            }
        }
    }
}

fn to_response(resp: ureq::Response) -> Result<HttpResponse, HttpError> {
    let status = resp.status();
    let retry_after = resp
        .header("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok());
    let body = resp
        .into_string()
        .map_err(|e| HttpError::Connection(format!("读取响应体失败: {e}")))?;
    Ok(HttpResponse {
        status,
        body,
        retry_after,
    })
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let prefix: String = s.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

pub(crate) fn format_api_error(prefix: &str, status: u16, body: &str) -> String {
    const MAX_ERROR_DETAIL_CHARS: usize = 200;
    let parsed_msg = serde_json::from_str::<Value>(body).ok().and_then(|v| {
        v.get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    });
    let raw_detail = parsed_msg
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| body.trim());
    if raw_detail.is_empty() {
        format!("{prefix}: 状态码 {status}")
    } else {
        let detail = truncate_chars(raw_detail, MAX_ERROR_DETAIL_CHARS);
        format!("{prefix}: 状态码 {status} ({detail})")
    }
}
