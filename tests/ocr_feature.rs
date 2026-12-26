//! 端到端验证 Ctrl+Shift+V 截屏 OCR 识题链路：
//! 截图 → DeepSeek OCR → 提取题目 → 走已有 `request_and_apply` 流程。
//!
//! 用假截图函数与假 HTTP 层替代真实环境，因此测试不触碰桌面、不联网、不碰剪贴板。

use crossbeam_channel::unbounded;
use fuckrank::answer::AnswerKind;
use fuckrank::config::Config;
use fuckrank::http::{HttpClient, HttpError, HttpResponse};
use fuckrank::question_client::QuestionClient;
use fuckrank::state::{State, StateMachine};
use fuckrank::tasks::{TrayCmd, WorkerTask};
use fuckrank::worker::{self, Shared};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct FakeOcrHttp {
    ocr_response: serde_json::Value,
    extracted_content: &'static str,
    answer_content: &'static str,
    extraction_calls: AtomicUsize,
    answer_calls: AtomicUsize,
}

impl FakeOcrHttp {
    fn new(
        ocr_text: &'static str,
        extracted_content: &'static str,
        answer_content: &'static str,
    ) -> Arc<Self> {
        Arc::new(Self {
            ocr_response: serde_json::json!({
                "pages": [{"index": 0, "text": ocr_text, "finish_reason": "stop"}]
            }),
            extracted_content,
            answer_content,
            extraction_calls: AtomicUsize::new(0),
            answer_calls: AtomicUsize::new(0),
        })
    }
}

impl HttpClient for FakeOcrHttp {
    fn request(
        &self,
        _method: &str,
        _url: &str,
        _headers: &[(String, String)],
        body: Option<&str>,
        _connect_timeout_secs: u64,
        _read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        let request_body = body.unwrap_or("");
        let content = if request_body.contains("题目提取器") {
            self.extraction_calls.fetch_add(1, Ordering::SeqCst);
            self.extracted_content
        } else {
            self.answer_calls.fetch_add(1, Ordering::SeqCst);
            self.answer_content
        };
        let body = serde_json::json!({
            "choices": [{"message": {"content": content}}]
        })
        .to_string();
        Ok(HttpResponse {
            status: 200,
            body,
            retry_after: None,
        })
    }

    fn post_bytes(
        &self,
        url: &str,
        _headers: &[(String, String)],
        _body: &[u8],
        _connect_timeout_secs: u64,
        _read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        assert!(
            url.ends_with("/v1/tools/ocr"),
            "OCR 请求地址应以 /v1/tools/ocr 结尾，实际: {url}"
        );
        Ok(HttpResponse {
            status: 200,
            body: self.ocr_response.to_string(),
            retry_after: None,
        })
    }
}

fn ocr_config() -> Config {
    Config {
        api_key: "sk-test".to_string(),
        base_url: "https://example.test/v1".to_string(),
        model: "test-model".to_string(),
        typing_mode: "manual".to_string(),
        clipboard_watch_enabled: false,
        ..Config::default()
    }
}

type Fixture = (
    Arc<Shared>,
    Arc<StateMachine>,
    crossbeam_channel::Sender<WorkerTask>,
    crossbeam_channel::Receiver<TrayCmd>,
    std::thread::JoinHandle<()>,
);

fn start_worker(
    http: Arc<FakeOcrHttp>,
    initial_state: State,
    capture: impl Fn() -> Result<Vec<u8>, String> + Send + Sync + 'static,
) -> Fixture {
    let sm = Arc::new(StateMachine::new());
    if initial_state != State::Idle {
        assert!(sm.transition(State::Ready));
        if initial_state != State::Ready {
            assert!(sm.transition(initial_state));
        }
    }

    let (tray_tx, tray_rx) = unbounded::<TrayCmd>();
    let config = ocr_config();
    let client = Arc::new(QuestionClient::with_http(config.clone(), http, 0));
    let shared = Arc::new(
        Shared::new(
            config,
            sm.clone(),
            tray_tx,
            client,
            Arc::new(Mutex::new(String::new())),
            Arc::new(AtomicBool::new(true)),
        )
        .with_screen_capture(capture),
    );

    let (tx, rx) = unbounded::<WorkerTask>();
    let worker_shared = shared.clone();
    let handle = std::thread::spawn(move || worker::run(worker_shared, rx));
    (shared, sm, tx, tray_rx, handle)
}

#[test]
fn ocr_single_choice_reaches_ready_with_single_answer() {
    let http = FakeOcrHttp::new(
        "导航栏 倒计时 10:00\n单选题 1+1=?\nA. 1\nB. 2\nC. 3\nD. 4",
        "单选题 1+1=?\nA. 1\nB. 2\nC. 3\nD. 4",
        "[[CHOICE:B]]",
    );
    let (shared, sm, tx, tray_rx, handle) =
        start_worker(http.clone(), State::Ready, || Ok(vec![1, 2, 3]));

    tx.send(WorkerTask::OcrCapture).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && (shared.answer().is_none() || sm.state() != State::Ready) {
        std::thread::sleep(Duration::from_millis(15));
    }

    assert_eq!(sm.state(), State::Ready);
    let answer = shared.answer().expect("应缓存单选题答案");
    assert_eq!(answer.kind, AnswerKind::Single);
    assert_eq!(answer.text, "B");
    assert_eq!(http.answer_calls.load(Ordering::SeqCst), 1);

    let mut saw_requesting = false;
    while let Ok(cmd) = tray_rx.try_recv() {
        if matches!(cmd, TrayCmd::SetState(State::Requesting)) {
            saw_requesting = true;
        }
    }
    assert!(saw_requesting, "OCR 流程应进入 REQUESTING");

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn ocr_no_question_returns_to_ready_without_calling_answer() {
    let http = FakeOcrHttp::new(
        "桌面图标 回收站",
        "```text\n[[NO]]\n```",
        "不应调用答题接口",
    );
    let (shared, sm, tx, tray_rx, handle) =
        start_worker(http.clone(), State::Ready, || Ok(vec![1, 2, 3]));

    tx.send(WorkerTask::OcrCapture).unwrap();

    let mut saw_requesting = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match tray_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(TrayCmd::SetState(State::Requesting)) => saw_requesting = true,
            Ok(TrayCmd::SetState(State::Ready)) if saw_requesting => break,
            _ => {}
        }
    }

    assert!(saw_requesting, "应先进入 REQUESTING");
    assert_eq!(sm.state(), State::Ready);
    assert!(shared.answer().is_none());
    assert!(shared.cached_answer().is_empty());
    assert_eq!(http.extraction_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        http.answer_calls.load(Ordering::SeqCst),
        0,
        "无题时不应调用答题接口"
    );

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn ocr_service_error_or_truncation_stops_before_chat_and_reports_the_reason() {
    for (response, reason) in [
        (
            serde_json::json!({"error":{"message":"OCR did not finish in time"}}),
            "did not finish in time",
        ),
        (
            serde_json::json!({"pages":[{"text":"残缺的题目","finish_reason":"length"}]}),
            "截断",
        ),
    ] {
        let mut http = FakeOcrHttp::new("", "编程题", "不应输出");
        Arc::get_mut(&mut http).unwrap().ocr_response = response;
        let (shared, sm, tx, tray, handle) =
            start_worker(http.clone(), State::Ready, || Ok(vec![1]));
        tx.send(WorkerTask::OcrCapture).unwrap();
        let mut error = None;
        loop {
            match tray.recv_timeout(Duration::from_secs(3)).unwrap() {
                TrayCmd::SetError(message) => error = message,
                TrayCmd::SetState(State::Error) => break,
                _ => {}
            }
        }
        assert!(error.unwrap().contains(reason));
        assert_eq!(sm.state(), State::Error);
        assert!(shared.answer().is_none());
        assert_eq!(http.extraction_calls.load(Ordering::SeqCst), 0);
        assert_eq!(http.answer_calls.load(Ordering::SeqCst), 0);
        tx.send(WorkerTask::Quit).unwrap();
        handle.join().unwrap();
    }
}

#[test]
fn ocr_capture_failure_transitions_to_error() {
    let http = FakeOcrHttp::new("unused", "unused", "unused");
    let (shared, sm, tx, _tray_rx, handle) =
        start_worker(http, State::Ready, || Err("GDI 截屏失败".to_string()));

    tx.send(WorkerTask::OcrCapture).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && sm.state() != State::Error {
        std::thread::sleep(Duration::from_millis(15));
    }

    assert_eq!(sm.state(), State::Error);
    assert!(shared.answer().is_none());

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn ocr_capture_ignored_when_not_ready() {
    let http = FakeOcrHttp::new("unused", "unused", "unused");
    let (_shared, sm, tx, tray_rx, handle) =
        start_worker(http, State::Requesting, || panic!("非 READY 状态不应截屏"));

    tx.send(WorkerTask::OcrCapture).unwrap();
    std::thread::sleep(Duration::from_millis(100));

    assert_eq!(sm.state(), State::Requesting);
    assert!(
        tray_rx.try_recv().is_err(),
        "非 READY 状态不应发送任何托盘命令"
    );

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn ocr_code_answer_enters_manual_typing() {
    let http = FakeOcrHttp::new(
        "网页标题 编程题：输出 hello",
        "编程题：输出 hello",
        "int main() { return 0; }",
    );
    let (shared, sm, tx, _tray_rx, handle) = start_worker(http, State::Ready, || Ok(vec![1, 2, 3]));

    tx.send(WorkerTask::OcrCapture).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && (shared.cached_answer().is_empty() || sm.state() != State::Typing)
    {
        std::thread::sleep(Duration::from_millis(15));
    }

    assert_eq!(sm.state(), State::Typing);
    assert_eq!(shared.cached_answer(), "int main() { return 0; }");
    assert_eq!(shared.answer().unwrap().kind, AnswerKind::Code);

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}
