//! 输出阶段的热键控制：模拟输出中再次按热键 → 立即终止并回到 IDLE。
//!
//! 用不可调用的假 HTTP 层，确保终止路径绝不会发起网络请求。

use crossbeam_channel::unbounded;
use fuckrank::ai::{AIClient, HttpClient, HttpError, HttpResponse};
use fuckrank::config::Config;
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
    let sm = Arc::new(StateMachine::new());
    assert!(sm.transition(State::Ready));

    let (tray_tx, tray_rx) = unbounded::<TrayCmd>();
    let config = Config {
        // 测试不碰真实剪贴板：标记写入只在监听开启时发生。
        clipboard_watch_enabled: false,
        ..Config::default()
    };
    let ai = Arc::new(AIClient::with_http(config.clone(), Arc::new(PanicHttp), 0));
    let shared = Arc::new(Shared::new(
        config,
        sm.clone(),
        tray_tx,
        ai,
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
    tx.send(WorkerTask::HandleHotkey).unwrap();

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
fn hotkey_outside_typing_is_ignored() {
    let (shared, sm, tx, tray_rx, handle) = start_worker();

    // REQUESTING 下按热键：既不能终止，也不能触发新请求。
    assert!(sm.transition(State::Requesting));
    tx.send(WorkerTask::HandleHotkey).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sm.state(), State::Requesting);
    assert!(shared.cached_answer().is_empty());
    assert!(tray_rx.try_recv().is_err(), "不应有新的托盘命令");

    tx.send(WorkerTask::Quit).unwrap();
    handle.join().unwrap();
}

#[test]
fn marker_is_never_sent_to_the_model() {
    let (shared, sm, tx, tray_rx, handle) = start_worker();

    tx.send(WorkerTask::Request(Some(
        "[[fuckRank-marker]] 123456".to_string(),
    )))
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
