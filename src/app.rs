//! 应用入口 —— 对应 main.py 的 `App`。

use crate::clipboard_watch;
use crate::config::Config;
use crate::hotkey;
use crate::question_client::QuestionClient;
use crate::state::{State, StateMachine};
use crate::tasks::{TrayCmd, WorkerTask};
use crate::tray;
use crate::worker::{self, Shared};
use crossbeam_channel::{bounded, unbounded};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, GetCurrentThreadId, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_NOREMOVE, WM_USER};

struct InstanceMutex(HANDLE);

impl Drop for InstanceMutex {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn acquire_instance_mutex(name: PCWSTR) -> Result<Option<InstanceMutex>, String> {
    let handle = unsafe { CreateMutexW(None, true, name) }
        .map_err(|e| format!("创建单实例互斥体失败: {e}"))?;
    let guard = InstanceMutex(handle);
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Ok(None);
    }
    Ok(Some(guard))
}

pub fn run() -> Result<(), String> {
    let signal = unsafe {
        let event = CreateEventW(None, false, false, w!("Local\\fuckRank-open-settings"))
            .map_err(|e| format!("创建设置窗口事件失败：{e}"))?;
        OwnedHandle::from_raw_handle(event.0)
    };
    let Some(instance) = acquire_instance_mutex(w!("Local\\fuckRank-single-instance"))? else {
        return unsafe { SetEvent(HANDLE(signal.as_raw_handle())) }
            .map_err(|e| format!("唤起设置窗口失败：{e}"));
    };

    // 快捷方式、资源管理器和命令行可能使用不同的工作目录。
    let exe = std::env::current_exe().map_err(|e| format!("无法定位程序文件: {e}"))?;
    crate::logging::init(&exe.with_file_name(crate::logging::FILE_NAME))?;
    let path = exe.with_file_name("config.json");
    let config = Config::load(&path);
    crate::logging::set_secrets(&config)?;
    crate::logging::set_level(&config.log_level);
    log::info!("Starting fuckRank {}", env!("CARGO_PKG_VERSION"));
    crate::screenshot::enable_dpi_awareness();
    let sm = Arc::new(StateMachine::new());
    let (tray_tx, tray_rx) = unbounded::<TrayCmd>();
    let (worker_tx, worker_rx) = unbounded::<WorkerTask>();
    let running = Arc::new(AtomicBool::new(true));
    let last_clip = Arc::new(Mutex::new(String::new()));

    // 状态变更联动托盘
    {
        let tx = tray_tx.clone();
        sm.set_on_change(Some(Arc::new(move |state| {
            let _ = tx.send(TrayCmd::SetState(state));
        })));
    }

    let client = Arc::new(QuestionClient::new(config.clone()));
    let shared = Arc::new(Shared::new(
        config.clone(),
        sm.clone(),
        tray_tx.clone(),
        client.clone(),
        last_clip.clone(),
        running.clone(),
    ));
    // 强制创建主线程消息队列后再公开 main_tid，避免早期 Quit 时 PostThreadMessageW 失败
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, HWND::default(), WM_USER, WM_USER, PM_NOREMOVE);
    }
    shared
        .main_tid
        .store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);

    // 先确认托盘可用，避免没有退出入口的后台实例继续注册钩子。
    {
        let tx = worker_tx.clone();
        let (started, status) = bounded(1);
        let panel = crate::gui::Panel::new(path, shared.clone(), tx.clone());
        std::thread::spawn(move || tray::run(tray_rx, tx, started, panel, signal));
        status
            .recv()
            .map_err(|_| "托盘线程在启动时意外退出".to_owned())
            .and_then(|result| result)
            .inspect_err(|_| log::error!("Failed to start the system tray"))?;
    }

    // Worker 线程
    {
        let shared = shared.clone();
        std::thread::spawn(move || worker::run(shared, worker_rx));
    }

    // 后台 API 健康检测
    {
        let shared = shared.clone();
        let running = running.clone();
        std::thread::spawn(move || health_check_loop(shared, running));
    }

    // 新增功能：剪贴板定时监听（config.json 开关）
    if config.clipboard_watch_enabled {
        let sm = sm.clone();
        let tx = worker_tx.clone();
        let running = running.clone();
        let last_clip = last_clip.clone();
        let interval = config.clipboard_watch_interval_ms;
        log::info!("Clipboard polling interval: {} ms", interval);
        let tray = tray_tx.clone();
        std::thread::spawn(move || {
            clipboard_watch::run(sm, tx, tray, interval, running, last_clip)
        });
    } else {
        log::info!("Clipboard monitoring disabled");
    }

    if config.ocr_enabled {
        log::info!("Screenshot OCR enabled (Ctrl+Shift+V)");
    } else {
        log::info!("Screenshot OCR disabled");
    }

    log::info!("Ready for hotkeys (Ctrl+Alt+G to reset)");
    // 主线程：安装钩子并运行消息循环（WH_KEYBOARD_LL 要求）
    let res = hotkey::run(
        sm,
        worker_tx,
        config.typing_mode == "manual",
        config.ocr_enabled,
    )
    .inspect_err(|_| log::error!("Keyboard hook failed"));

    // 无论热键循环正常退出还是出错返回，都执行统一清理
    running.store(false, Ordering::SeqCst);
    let _ = tray_tx.send(TrayCmd::Stop);
    std::thread::sleep(Duration::from_millis(100));
    log::info!("Application stopped");
    if res.is_ok() && shared.restart.load(Ordering::Acquire) {
        drop(instance);
        std::process::Command::new(exe)
            .spawn()
            .inspect_err(|e| log::error!("Restart failed ({:?})", e.kind()))
            .map_err(|e| format!("重新启动失败：{e}"))?;
    }
    res
}

fn wait_error_backoff(sm: &StateMachine, running: &AtomicBool, total: Duration) -> bool {
    let deadline = std::time::Instant::now() + total;
    loop {
        if !running.load(Ordering::SeqCst) || sm.state() != State::Error {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return true;
        }
        let remaining = deadline - now;
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
}

fn health_check_loop(shared: Arc<Shared>, running: Arc<AtomicBool>) {
    let mut last_failure = None;
    while running.load(Ordering::SeqCst) {
        let state = shared.sm.state();
        // 只在灰色(IDLE)或红色(ERROR)时执行检测，避免干扰业务
        if state != State::Idle && state != State::Error {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }

        log::debug!("Checking API connection");
        let (ok, message) = shared.client.health_check();
        if !running.load(Ordering::SeqCst) {
            break;
        }
        if ok {
            last_failure = None;
            log::info!("API connection check passed");
            // 检测成功后不能退出：强制重置会把状态打回 IDLE，
            // 而 IDLE -> READY 只能由这里驱动。
            // 进入 READY 后写标记，把启动前复制的内容从比较基线里隔离掉。
            if shared.sm.transition_from(state, State::Ready) {
                shared.write_clipboard_marker("API check");
            }
        } else {
            // 连接未配置是首次启动的正常状态。同一故障持续重试时只记录一次。
            let failure = crate::logging::api_diagnostic(&message);
            if last_failure.as_ref() != Some(&failure) {
                if shared.config.api_key.trim().is_empty()
                    || shared.config.model.trim().is_empty()
                    || shared.config.base_url.trim().is_empty()
                {
                    log::warn!("API setup incomplete");
                } else {
                    log::error!("API check failed: {failure}");
                }
                last_failure = Some(failure);
            } else {
                log::debug!("API check still failing: {failure}");
            }
            let entered_error = shared.sm.transition_from(state, State::Error);
            if entered_error || (state == State::Error && shared.sm.state() == State::Error) {
                let _ = shared.tray.send(TrayCmd::SetError(Some(message)));
            }
            log::debug!("Retrying in 10 seconds");
            if wait_error_backoff(&shared.sm, &running, Duration::from_secs(10)) {
                shared.sm.transition_from(State::Error, State::Idle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_mutex_blocks_second_acquire_until_dropped() {
        let name = w!("Local\\fuckRank-single-instance-unit-test");
        let first = acquire_instance_mutex(name).expect("首次创建互斥体应成功");
        let second = acquire_instance_mutex(name);
        assert!(second.unwrap().is_none(), "重复创建同名互斥体应被拒绝");
        drop(first);
        let third = acquire_instance_mutex(name);
        assert!(third.unwrap().is_some(), "释放后应允许重新获取互斥体");
    }
}
