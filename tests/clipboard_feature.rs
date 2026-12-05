//! 端到端验证新增的剪贴板监听链路：
//! 剪贴板变化 → LLM 判定为题目 → Worker 生成答案 → 缓存并回到 READY。
//!
//! 用假 HTTP 层替代真实模型，用 `handle_snapshot` 替代真实轮询线程，
//! 因此测试不联网、不触碰真实键鼠。

use c_helper_rust::ai::{AIClient, HttpClient, HttpError, HttpResponse, QuestionClass};
use c_helper_rust::clipboard_watch::{handle_snapshot, WatchDecision};
use c_helper_rust::config::Config;
use c_helper_rust::state::{State, StateMachine};
use c_helper_rust::tasks::{TrayCmd, WorkerTask};
use c_helper_rust::worker::{self, Shared};
use crossbeam_channel::unbounded;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct FakeHttp;

impl HttpClient for FakeHttp {
    fn request(
        &self,
        _method: &str,
        _url: &str,
        _headers: &[(String, String)],
        _body: Option<&str>,
        _connect_timeout_secs: u64,
        _read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            body: r#"{"choices":[{"message":{"content":"int main() { return 0; }"}}]}"#.to_string(),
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
        system_prompt: "test".to_string(),
        typing_mode: "manual".to_string(),
        clipboard_watch_enabled: true,
        clipboard_watch_interval_ms: 100,
    }
}

#[test]
fn clipboard_change_flows_through_classification_and_generation() {
    let sm = Arc::new(StateMachine::new());
    assert!(sm.transition(State::Ready));

    let (tray_tx, tray_rx) = unbounded::<TrayCmd>();
    let ai = Arc::new(AIClient::with_http(config(), Arc::new(FakeHttp), 0));
    let running = Arc::new(AtomicBool::new(true));
    let last_clip = Arc::new(Mutex::new(String::new()));
    let shared = Arc::new(Shared::new(
        config(),
        sm.clone(),
        tray_tx,
        ai,
        last_clip,
        running,
    ));

    let (tx, rx) = unbounded::<WorkerTask>();
    let worker_shared = shared.clone();
    let worker_handle = std::thread::spawn(move || worker::run(worker_shared, rx));

    // 1) 监听线程视角：剪贴板出现变化，分类器判定为代码题。
    let mut last_seen = String::new();
    let decision = handle_snapshot(
        &mut last_seen,
        "写一个 C 程序，输出 hello world",
        sm.state(),
        |_| Ok(QuestionClass::Code),
    );
    let text = match decision {
        WatchDecision::Request(text) => text,
        WatchDecision::Ignore => panic!("应当判定为需要作答的题目"),
    };

    // 2) 把判定结果交给 Worker（与真实监听线程一致）。
    tx.send(WorkerTask::Request(Some(text))).unwrap();

    // 3) 等待生成并缓存答案。
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && shared.cached_answer().is_empty() {
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(shared.cached_answer(), "int main() { return 0; }");
    assert_eq!(sm.state(), State::Ready);
    let answer = shared.answer().expect("应缓存带类型答案");
    assert_eq!(answer.kind, c_helper_rust::answer::AnswerKind::Code);

    // 4) 托盘应收到 REQUESTING → READY 与答案更新。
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
    assert!(saw_answer, "托盘应收到答案");

    tx.send(WorkerTask::Quit).unwrap();
    worker_handle.join().unwrap();
}

#[test]
fn non_question_never_reaches_worker() {
    let sm = Arc::new(StateMachine::new());
    sm.transition(State::Ready);
    let mut last_seen = String::new();
    let decision = handle_snapshot(&mut last_seen, "一段普通的文字", sm.state(), |_| {
        Ok(QuestionClass::NotQuestion)
    });
    assert_eq!(decision, WatchDecision::Ignore);
}
