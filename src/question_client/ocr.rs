//! DeepSeek OCR 图片上传、识别结果校验与版面标记清理。

use super::QuestionClient;
use crate::http::{format_api_error, truncate_chars};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

impl QuestionClient {
    /// 调用 DeepSeek 官方 OCR API（`/v1/tools/ocr`）识别图片中的文字。
    pub fn ocr_image(&self, png: &[u8]) -> Result<String, String> {
        let key = self.config.ocr_key();
        if key.is_empty() {
            return Err("OCR 缺少 api_key（ocr_api_key / api_key）".to_string());
        }

        let url = ocr_url(&self.config.ocr_base_url);
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let boundary = format!("----fuckRankBoundary{millis}{:x}", rand::random::<u64>());
        let body = build_multipart(
            &boundary,
            "text_recognition",
            "screen.png",
            "image/png",
            png,
        );
        let headers = vec![
            ("Authorization".to_string(), format!("Bearer {key}")),
            (
                "Content-Type".to_string(),
                format!("multipart/form-data; boundary={boundary}"),
            ),
        ];

        let resp = self
            .http
            .post_bytes(&url, &headers, &body, 10, 180)
            .map_err(|e| e.to_string())?;
        if resp.status != 200 {
            return Err(format_api_error("OCR 请求失败", resp.status, &resp.body));
        }

        let data: Value = serde_json::from_str(&resp.body)
            .map_err(|e| format!("OCR 返回内容不是合法 JSON: {e}"))?;
        // 识别阶段已经发出 HTTP 200，超时等错误只能通过响应体判断。
        if let Some(error) = data.get("error").filter(|v| !v.is_null()) {
            let message = error["message"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("服务未返回错误详情");
            return Err(format!("OCR 识别失败: {}", truncate_chars(message, 200)));
        }
        let pages = data
            .get("pages")
            .and_then(Value::as_array)
            .ok_or_else(|| "OCR 返回缺少 pages 字段".to_string())?;
        if pages.is_empty()
            || data["page_count"]
                .as_u64()
                .is_some_and(|n| n != pages.len() as u64)
        {
            return Err("OCR 返回页数异常，请重新截屏".into());
        }

        let mut parts = Vec::with_capacity(pages.len());
        for (idx, page) in pages.iter().enumerate() {
            let number = idx + 1;
            match page["finish_reason"].as_str() {
                Some("stop") => {}
                Some("length") => {
                    return Err(format!(
                        "OCR 第 {number} 页被截断，请减少屏幕上的无关内容后重试"
                    ))
                }
                _ => return Err(format!("OCR 第 {number} 页缺少有效的完成状态")),
            }
            let text = page["text"]
                .as_str()
                .ok_or_else(|| format!("OCR 第 {number} 页缺少文字字段"))?;
            parts.push(clean_ocr_text(text));
        }
        let cleaned = parts.join("\n");
        log::info!(
            "OCR completed ({} pages, {} characters)",
            pages.len(),
            cleaned.chars().count()
        );
        Ok(cleaned)
    }
}

/// 拼装 DeepSeek 官方 OCR 端点，兼容 base_url 是否带 `/v1` 或末尾 `/`。
pub fn ocr_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/tools/ocr")
    } else {
        format!("{trimmed}/v1/tools/ocr")
    }
}

/// 构造官方 OCR 接口要求的 `multipart/form-data` 请求体（仅含 `purpose` 与 `file`）。
fn build_multipart(
    boundary: &str,
    purpose: &str,
    filename: &str,
    content_type: &str,
    data: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(data.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"purpose\"\r\n\r\n\
             {purpose}\r\n\
             --{boundary}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// 保留 ref 内的识别文字，仅删除坐标和特殊标记。
pub fn clean_ocr_text(raw: &str) -> String {
    // 旧版 det 前的 title/text 是版面类型。新版 box 前的 ref 则是正文。
    static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?s)(?:<[|｜]ref[|｜]>(?:title|text)<[|｜]/ref[|｜]>)?<[|｜]det[|｜]>.*?<[|｜]/det[|｜]>",
            r"|<[|｜]box[|｜]>.*?<[|｜]/box[|｜]>",
            r"|<[|｜][^>]*?[|｜]>",
        )).unwrap()
    });
    MARKUP.replace_all(raw, "").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::http::HttpResponse;
    use serde_json::json;
    #[test]
    fn ocr_url_normalizes_trailing_slash_and_v1() {
        assert_eq!(
            ocr_url("https://api.deepseek.com"),
            "https://api.deepseek.com/v1/tools/ocr"
        );
        assert_eq!(
            ocr_url("https://api.deepseek.com/"),
            "https://api.deepseek.com/v1/tools/ocr"
        );
        assert_eq!(
            ocr_url("https://api.deepseek.com/v1"),
            "https://api.deepseek.com/v1/tools/ocr"
        );
        assert_eq!(
            ocr_url("  https://api.deepseek.com/v1/  "),
            "https://api.deepseek.com/v1/tools/ocr"
        );
    }

    #[test]
    fn build_multipart_contains_only_purpose_and_file() {
        let png = [0x89u8, 0x50, 0x4E, 0x47];
        let body = build_multipart(
            "TESTBOUNDARY",
            "text_recognition",
            "screen.png",
            "image/png",
            &png,
        );
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("--TESTBOUNDARY\r\n"));
        assert!(text.contains("name=\"purpose\"\r\n\r\ntext_recognition\r\n"));
        assert!(text
            .contains("name=\"file\"; filename=\"screen.png\"\r\nContent-Type: image/png\r\n\r\n"));
        assert!(text.ends_with("\r\n--TESTBOUNDARY--\r\n"));
        assert_eq!(text.matches("Content-Disposition:").count(), 2);
        assert!(body.windows(png.len()).any(|w| w == png));
    }

    #[test]
    fn clean_ocr_text_strips_det_blocks_and_tags() {
        let raw = "  <|ref|>title<|/ref|><|det|>[[10,20,30,40]]<|/det|>题目：1+1=？\n<｜ref｜>text<｜/ref｜><｜det｜>[[1,2]]<｜/det｜>A. 2  ";
        assert_eq!(clean_ocr_text(raw), "题目：1+1=？\nA. 2");
    }

    #[test]
    fn preserves_recognized_text_and_only_removes_tagged_coordinates() {
        let raw = "<｜ref｜>标题<｜/ref｜><｜box｜>[[52, 40, 948, 96]]<｜/box｜>\n<|ref|>A. [[1,2]]<|/ref|><|box|>[[1,2,3,4]]<|/box|>";
        assert_eq!(clean_ocr_text(raw), "标题\nA. [[1,2]]");
        assert_eq!(
            clean_ocr_text("<|ref|>题干<|/ref|><|det|>[[1,2]]<|/det|>"),
            "题干"
        );
        assert_eq!(
            clean_ocr_text("<|ref|>text<|/ref|><|box|>[[1,2]]<|/box|>"),
            "text"
        );
    }

    #[test]
    fn ocr_rejects_service_errors_and_partial_pages_even_with_http_200() {
        for (body, reason) in [
            (
                json!({"error":{"message":"OCR did not finish in time"}}),
                "did not finish in time",
            ),
            (
                json!({"pages":[{"text":"第一行","finish_reason":"stop"},{"text":"残缺","finish_reason":"length"}]}),
                "第 2 页被截断",
            ),
            (json!({"pages":[{"finish_reason":"stop"}]}), "缺少文字"),
            (
                json!({"page_count":2,"pages":[{"text":"第一页","finish_reason":"stop"}]}),
                "页数异常",
            ),
        ] {
            let http = FakeHttp::new(vec![ok_json(&body.to_string())]);
            let client = QuestionClient::with_http(config(), http, 0);
            let err = client.ocr_image(b"png").unwrap_err();
            assert!(err.contains(reason), "{err}");
        }
    }

    #[test]
    fn ocr_image_joins_pages_and_checks_key_and_status() {
        let body = "\n\n".to_string()
            + &json!({
                "pages": [
                    {"index": 0, "text": "<|det|>[[0]]<|/det|>第一页", "finish_reason": "stop"},
                    {"index": 1, "text": "第二页", "finish_reason": "stop"}
                ]
            })
            .to_string();
        let http = FakeHttp::new(vec![ok_json(&body)]);
        let mut cfg = config();
        cfg.ocr_api_key = "sk-ocr-only".to_string();
        let client = QuestionClient::with_http(cfg, http.clone(), 0);
        let text = client.ocr_image(b"\x89PNG").unwrap();
        assert_eq!(text, "第一页\n第二页");

        let byte_calls = http.byte_calls.lock().unwrap();
        assert_eq!(byte_calls.len(), 1);
        assert!(byte_calls[0].body.windows(4).any(|w| w == b"\x89PNG"));
        assert_eq!(byte_calls[0].url, "https://api.deepseek.com/v1/tools/ocr");
        assert!(byte_calls[0]
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "Bearer sk-ocr-only"));
        drop(byte_calls);

        let err_http = FakeHttp::new(vec![Ok(HttpResponse {
            status: 500,
            body: r#"{"error":{"message":"ocr boom"}}"#.to_string(),
            retry_after: None,
        })]);
        let client_err = QuestionClient::with_http(config(), err_http, 0);
        let err = client_err.ocr_image(b"png").unwrap_err();
        assert!(err.contains("500") && err.contains("ocr boom"), "err={err}");

        let mut no_key_cfg = config();
        no_key_cfg.api_key.clear();
        no_key_cfg.ocr_api_key.clear();
        let no_key_http = FakeHttp::new(vec![]);
        let client_no_key = QuestionClient::with_http(no_key_cfg, no_key_http.clone(), 0);
        assert!(client_no_key.ocr_image(b"png").is_err());
        assert!(no_key_http.byte_calls.lock().unwrap().is_empty());
    }
}
