//! 题目客户端。对话和截屏 OCR 共用配置与 HTTP 连接池。

mod chat;
mod ocr;
#[cfg(test)]
mod test_support;

use crate::config::Config;
use crate::http::{HttpClient, UreqClient};
pub use chat::{
    build_system_content, parse_classification, parse_extracted_question, sanitize, strip_think,
    QuestionClass, ANSWER_PROTOCOL,
};
pub use ocr::{clean_ocr_text, ocr_url};
use std::sync::Arc;

pub struct QuestionClient {
    config: Config,
    base_url: String,
    http: Arc<dyn HttpClient>,
    /// 重试基础退避（毫秒）。测试里可设为 0。
    retry_base_delay_ms: u64,
}

impl QuestionClient {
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
}
