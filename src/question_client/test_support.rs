//! 对话和 OCR 单元测试共用的离线请求记录器。

use crate::config::Config;
use crate::http::{HttpClient, HttpError, HttpResponse};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;

pub(super) fn config() -> Config {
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
        answer_language: "C++".to_string(),
        custom_languages: vec![],
        typing_mode: "manual".to_string(),
        log_level: "error".to_string(),
        clipboard_watch_enabled: false,
        clipboard_watch_interval_ms: 1500,
        ocr_enabled: true,
        ocr_base_url: "https://api.deepseek.com".to_string(),
        ocr_api_key: String::new(),
    }
}

pub(super) struct ByteCall {
    pub(super) url: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

pub(super) struct FakeHttp {
    responses: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
    pub(super) calls: Mutex<Vec<(String, String, Option<String>)>>,
    pub(super) byte_calls: Mutex<Vec<ByteCall>>,
}

impl FakeHttp {
    pub(super) fn new(responses: Vec<Result<HttpResponse, HttpError>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
            byte_calls: Mutex::new(Vec::new()),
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

    fn post_bytes(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &[u8],
        _connect_timeout_secs: u64,
        _read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        self.byte_calls.lock().unwrap().push(ByteCall {
            url: url.to_string(),
            headers: headers.to_vec(),
            body: body.to_vec(),
        });
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(HttpError::Other("no more fake responses".into())))
    }
}

pub(super) fn ok_json(body: &str) -> Result<HttpResponse, HttpError> {
    Ok(HttpResponse {
        status: 200,
        body: body.to_string(),
        retry_after: None,
    })
}

pub(super) fn chat_body(content: &str) -> String {
    json!({"choices": [{"message": {"content": content}}]}).to_string()
}
