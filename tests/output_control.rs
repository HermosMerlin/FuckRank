//! 输出阶段的热键控制：模拟输出中再次按热键 → 立即终止并回到 IDLE。
//!
//! 用不可调用的假 HTTP 层，确保终止路径绝不会发起网络请求。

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

struct PanicHttp;

impl HttpClient for PanicHttp {
    fn request(
        &self,
        _method: &str,
        _url: &str,
        _headers: &[(String, String)],
        _body: Option<&str>,
        _connect_timeout_secs: u64,
        _read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        panic!("终止输出不应发起网络请求");
    }
}

type Fixture = (
    Arc<Shared>,
    Arc<StateMachine>,
    crossbeam_channel::Sender<WorkerTask>,
    crossbeam_channel::Receiver<TrayCmd>,
    std::thread::JoinHandle<()>,
);

fn start_worker() -> Fixture {
    start_worker_with(Arc::new(PanicHttp), "auto")
}

fn start_worker_with(http: Arc<dyn HttpClient>, typing_mode: &str) -> Fixture {
    let sm = Arc::new(StateMachine::new());
    assert!(sm.transition(State::Ready));

    let (tray_tx, tray_rx) = unbounded::<TrayCmd>();
    let config = Config {
        // 测试不碰真实剪贴板：标记写入只在监听开启时发生。
        clipboard_watch_enabled: false,
        typing_mode: typing_mode.to_string(),
        ..Config::default()
    };
    let client = Arc::new(QuestionClient::with_http(config.clone(), http, 0));
    let shared = Arc::new(Shared::new(
        config,
        sm.clone(),
        tray_tx,
        client,
        Arc::new(Mutex::new(String::new())),
        Arc::new(AtomicBool::new(true)),
    ));

    let (tx, rx) = unbounded::<WorkerTask>();
    let worker_shared = shared.clone();
    let handle = std::thread::spawn(move || worker::run(worker_shared, rx));
    (shared, sm, tx, tray_rx, handle)
}

fn wait_for_state(sm: &StateMachine, target: State) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && sm.state() != target {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(sm.state(), target);
}

#[test]
fn hotkey_during_typing_aborts_to_idle() {
    let (shared, sm, tx, tray_rx, handle) = start_worker();

    assert!(sm.transition(State::Typing));
    tx.send(WorkerTask::ForceReset).unwrap();

    wait_for_state(&sm, State::Idle);
    assert!(shared.cached_answer().is_empty(), "终止后不应残留答案");

    let mut saw_idle = false;
    let mut saw_clear_answer = false;
    while let Ok(cmd) = tray_rx.try_recv() {
        match cmd {
            TrayCmd::SetState(State::Idle) => saw_idle = true,
            TrayCmd::SetAnswer(None) => saw_clear_answer = true,
            _ => {}
        }
    }
    assert!(saw_idle, "托盘应收到 IDLE");
    assert!(saw_clear_answer, "托盘应清空答案");

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn reset_clears_ready_requesting_and_error_without_network() {
    for state in [State::Ready, State::Requesting, State::Error] {
        let (shared, sm, tx, tray_rx, handle) = start_worker();
        if state == State::Error {
            assert!(sm.transition(State::Requesting));
        }
        if state != State::Ready {
            assert!(sm.transition(state));
        }
        tx.send(WorkerTask::ForceReset).unwrap();
        assert!(matches!(
            tray_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            TrayCmd::SetAnswer(None)
        ));
        wait_for_state(&sm, State::Idle);
        assert!(shared.cached_answer().is_empty());
        tx.send(WorkerTask::Quit).unwrap();
        handle.join().unwrap();
    }
}

#[test]
fn marker_is_never_sent_to_the_model() {
    let (shared, sm, tx, tray_rx, handle) = start_worker();

    tx.send(WorkerTask::Request(
        "[[fuckRank-marker]] 123456".to_string(),
    ))
    .unwrap();

    // 必须完整经历一次 REQUESTING → READY，证明走了请求入口且被拦截。
    let mut saw_requesting = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match tray_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(TrayCmd::SetState(State::Requesting)) => saw_requesting = true,
            Ok(TrayCmd::SetState(State::Ready)) if saw_requesting => break,
            _ => {}
        }
    }
    assert!(saw_requesting, "应进入 REQUESTING");
    assert_eq!(sm.state(), State::Ready);
    assert!(shared.cached_answer().is_empty());

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

struct BlockingHttp {
    started_tx: crossbeam_channel::Sender<()>,
    release_rx: crossbeam_channel::Receiver<()>,
    finished_tx: crossbeam_channel::Sender<()>,
}

impl HttpClient for BlockingHttp {
    fn request(
        &self,
        _method: &str,
        _url: &str,
        _headers: &[(String, String)],
        _body: Option<&str>,
        _connect_timeout_secs: u64,
        _read_timeout_secs: u64,
    ) -> Result<HttpResponse, HttpError> {
        let _ = self.started_tx.send(());
        let _ = self.release_rx.recv_timeout(Duration::from_secs(5));
        let body = serde_json::json!({
            "choices": [{"message": {"content": "int main() { return 0; }"}}]
        })
        .to_string();
        let _ = self.finished_tx.send(());
        Ok(HttpResponse {
            status: 200,
            body,
            retry_after: None,
        })
    }
}

#[test]
fn force_reset_invalidates_in_flight_request() {
    let (started_tx, started_rx) = unbounded::<()>();
    let (release_tx, release_rx) = unbounded::<()>();
    let (finished_tx, finished_rx) = unbounded::<()>();
    let http = Arc::new(BlockingHttp {
        started_tx,
        release_rx,
        finished_tx,
    });
    let (shared, sm, tx, tray_rx, handle) = start_worker_with(http, "manual");

    tx.send(WorkerTask::Request("写一个输出 hello 的程序".to_string()))
        .unwrap();
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("请求线程应进入 HttpClient::request");
    assert_eq!(sm.state(), State::Requesting);

    tx.send(WorkerTask::ForceReset).unwrap();
    wait_for_state(&sm, State::Idle);
    // 排空 ForceReset 之前的托盘命令，后续不应再收到旧请求的任何状态或答案推送。
    while tray_rx.try_recv().is_ok() {}

    release_tx.send(()).unwrap();
    finished_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("HTTP 请求应顺利返回");
    std::thread::sleep(Duration::from_millis(100));

    assert_eq!(sm.state(), State::Idle, "强制重置后旧请求不应改写状态");
    assert!(
        shared.cached_answer().is_empty(),
        "强制重置后旧请求结果不应写入缓存"
    );
    assert!(shared.answer().is_none(), "强制重置后不应残留带类型答案");
    assert!(
        tray_rx.try_recv().is_err(),
        "作废的在途请求不应发送后续托盘命令"
    );

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn start_manual_with_empty_cache_stays_ready() {
    let (shared, sm, tx, tray_rx, handle) = start_worker_with(Arc::new(PanicHttp), "manual");

    assert_eq!(sm.state(), State::Ready);
    assert!(shared.cached_answer().is_empty());

    shared.start_manual(0);
    assert_eq!(sm.state(), State::Ready, "空缓存时不应进入 Typing");
    assert!(tray_rx.try_recv().is_err(), "空缓存时不应发送托盘状态切换");

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}
