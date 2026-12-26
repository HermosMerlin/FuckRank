//! 端到端验证剪贴板监听的自动检查链路：
//! 检测到变化 → Worker 立即进入 REQUESTING → LLM 判定题型 → 生成答案 / 回到 READY。
//!
//! 用假 HTTP 层替代真实模型，因此测试不联网、不触碰真实键鼠。

use crossbeam_channel::unbounded;
use fuckrank::config::Config;
use fuckrank::http::{HttpClient, HttpError, HttpResponse};
use fuckrank::question_client::QuestionClient;
use fuckrank::state::{State, StateMachine};
use fuckrank::tasks::{TrayCmd, WorkerTask};
use fuckrank::worker::{self, Shared};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct FakeHttp {
    classify_content: &'static str,
    answer_content: &'static str,
}

impl HttpClient for FakeHttp {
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
        // 分类请求的 system prompt 里包含“题目识别器”。
        let content = if request_body.contains("题目识别器") {
            self.classify_content
        } else {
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
}

fn config() -> Config {
    Config {
        api_key: "sk-test".to_string(),
        base_url: "https://example.test/v1".to_string(),
        model: "test-model".to_string(),
        typing_delay_ms: 1,
        typing_jitter: false,
        typing_jitter_range_ms: 0,
        long_pause_enabled: false,
        long_pause_chance: 0.0,
        long_pause_min_ms: 1,
        long_pause_max_ms: 1,
        output_mode: "optimized".to_string(),
        editor_auto_brace: false,
        answer_language: "C++".to_string(),
        custom_languages: vec![],
        typing_mode: "manual".to_string(),
        log_level: "error".to_string(),
        clipboard_watch_enabled: true,
        clipboard_watch_interval_ms: 100,
        ocr_enabled: false,
        ocr_base_url: "https://api.deepseek.com".to_string(),
        ocr_api_key: String::new(),
    }
}

type WorkerFixture = (
    Arc<Shared>,
    Arc<StateMachine>,
    crossbeam_channel::Sender<WorkerTask>,
    crossbeam_channel::Receiver<TrayCmd>,
    std::thread::JoinHandle<()>,
);

fn start_worker(http: FakeHttp) -> WorkerFixture {
    start_worker_with_config(http, config())
}

fn start_worker_with_config(http: FakeHttp, config: Config) -> WorkerFixture {
    let sm = Arc::new(StateMachine::new());
    assert!(sm.transition(State::Ready));

    let (tray_tx, tray_rx) = unbounded::<TrayCmd>();
    let client = Arc::new(QuestionClient::with_http(config.clone(), Arc::new(http), 0));
    let running = Arc::new(AtomicBool::new(true));
    let last_clip = Arc::new(Mutex::new(String::new()));
    let shared = Arc::new(Shared::new(
        config,
        sm.clone(),
        tray_tx,
        client,
        last_clip,
        running,
    ));

    let (tx, rx) = unbounded::<WorkerTask>();
    let worker_shared = shared.clone();
    let handle = std::thread::spawn(move || worker::run(worker_shared, rx));
    (shared, sm, tx, tray_rx, handle)
}

#[test]
fn fill_waits_for_input_in_both_modes_and_esc_clears_it() {
    for mode in ["manual", "auto"] {
        let (shared, sm, tx, rx, handle) = start_worker_with_config(
            FakeHttp {
                classify_content: "[[NO]]",
                answer_content: "[[FILL]]\n[\"int&\", \"int&\"]",
            },
            Config {
                clipboard_watch_enabled: false,
                typing_mode: mode.into(),
                ..config()
            },
        );
        let question = "void exchange(@@ x, @@ y);".to_string();
        let task = if mode == "manual" {
            WorkerTask::AutoCheck(question)
        } else {
            WorkerTask::Request(question)
        };
        tx.send(task).unwrap();
        let wait = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
        loop {
            if let TrayCmd::FillProgress { total, remaining } = wait() {
                assert_eq!((total, remaining), (2, 2));
                break;
            }
        }
        assert_eq!(sm.state(), State::Typing);
        assert!(shared.cached_answer().is_empty());
        assert_eq!(shared.answer().unwrap().blanks, ["int&", "int&"]);
        tx.send(WorkerTask::TerminateManual).unwrap();
        while !matches!(wait(), TrayCmd::SetState(State::Ready)) {}
        assert!(shared.answer().is_none());
        tx.send(WorkerTask::Quit).unwrap();
        handle.join().unwrap();
    }
}

#[test]
fn invalid_fill_never_falls_back_to_typing_code() {
    for answer_content in ["[[CODE]]\nint main() {}", "[[FILL]]\n[\"int&\"]"] {
        let (shared, sm, tx, rx, handle) = start_worker(FakeHttp {
            classify_content: "[[YES:CODE]]",
            answer_content,
        });
        tx.send(WorkerTask::AutoCheck("void f(@@ x, @@ y);".into()))
            .unwrap();
        loop {
            match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                TrayCmd::SetState(State::Ready) => break,
                TrayCmd::SetAnswer(Some(_)) => panic!("不应缓存错标或缺失的答案"),
                _ => {}
            }
        }
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            TrayCmd::SetError(Some(msg)) if msg.contains("2 空")
        ));
        assert_eq!(sm.state(), State::Ready);
        assert!(shared.answer().is_none());
        tx.send(WorkerTask::Quit).unwrap();
        handle.join().unwrap();
    }
}

#[test]
fn auto_check_question_generates_answer() {
    let (shared, sm, tx, tray_rx, handle) = start_worker(FakeHttp {
        classify_content: "[[YES:CODE]]",
        answer_content: "int main() { return 0; }",
    });

    tx.send(WorkerTask::AutoCheck(
        "写一个 C 程序，输出 hello world".to_string(),
    ))
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && (shared.cached_answer().is_empty() || sm.state() != State::Typing)
    {
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(shared.cached_answer(), "int main() { return 0; }");
    // 新行为：程序题答案就绪后自动进入模拟输出（manual 模式为逐字待命）。
    assert_eq!(sm.state(), State::Typing);
    assert_eq!(
        shared.answer().expect("应缓存带类型答案").kind,
        fuckrank::answer::AnswerKind::Code
    );

    let mut states = Vec::new();
    let mut saw_answer = false;
    while let Ok(cmd) = tray_rx.try_recv() {
        match cmd {
            TrayCmd::SetState(state) => states.push(state),
            TrayCmd::SetAnswer(Some(_)) => saw_answer = true,
            _ => {}
        }
    }
    assert!(states.contains(&State::Requesting), "states={states:?}");
    assert!(states.contains(&State::Ready), "states={states:?}");
    assert!(states.contains(&State::Typing), "states={states:?}");
    assert!(saw_answer, "托盘应收到答案");

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn choice_answer_does_not_start_typing() {
    let (shared, sm, tx, _tray_rx, handle) = start_worker(FakeHttp {
        classify_content: "[[YES:SINGLE]]",
        answer_content: "[[CHOICE:A]]",
    });

    tx.send(WorkerTask::AutoCheck("单选题 A.1 B.2 C.3 D.4".to_string()))
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && (shared.answer().is_none() || sm.state() != State::Ready) {
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(sm.state(), State::Ready, "选择题只显示答案，不进入输出");
    assert_eq!(
        shared.answer().expect("应缓存选择题答案").kind,
        fuckrank::answer::AnswerKind::Single
    );

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn auto_check_non_question_returns_to_ready_without_answer() {
    let (shared, sm, tx, tray_rx, handle) = start_worker(FakeHttp {
        classify_content: "[[NO]]",
        answer_content: "SHOULD NOT BE USED",
    });

    tx.send(WorkerTask::AutoCheck("一段普通的文字".to_string()))
        .unwrap();

    // Worker 会先发 REQUESTING（黄色），判定 NO 后再发 READY。
    let mut saw_requesting = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match tray_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(TrayCmd::SetState(State::Requesting)) => saw_requesting = true,
            Ok(TrayCmd::SetState(State::Ready)) if saw_requesting => break,
            _ => {}
        }
    }

    assert!(saw_requesting, "自动检查必须立刻进入 REQUESTING");
    assert!(shared.cached_answer().is_empty());
    assert_eq!(sm.state(), State::Ready);

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn auto_check_multi_choice_is_not_answered() {
    let (shared, sm, tx, tray_rx, handle) = start_worker(FakeHttp {
        classify_content: "[[YES:MULTI]]",
        answer_content: "SHOULD NOT BE USED",
    });

    tx.send(WorkerTask::AutoCheck("多选题".to_string()))
        .unwrap();

    let mut saw_requesting = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match tray_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(TrayCmd::SetState(State::Requesting)) => saw_requesting = true,
            Ok(TrayCmd::SetState(State::Ready)) if saw_requesting => break,
            _ => {}
        }
    }

    assert!(saw_requesting);
    assert!(shared.cached_answer().is_empty());
    assert_eq!(sm.state(), State::Ready);

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}
