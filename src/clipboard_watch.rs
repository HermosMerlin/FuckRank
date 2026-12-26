//! 新增功能：按固定间隔监听剪贴板。
//!
//! 流程：
//!   1. 启动时先把现有剪贴板内容记为基线，**不处理**（只认启动后的新复制）；
//!   2. 每隔 `clipboard_watch_interval_ms` 读取一次剪贴板；
//!   3. 与上次内容比较，只有发生变化才继续；
//!   4. 按当前状态决定怎么处理这次变化：
//!      - READY：立即交给 Worker 判定题型并生成答案；
//!      - REQUESTING / TYPING：正在等答案或正在输出，**忽略本次复制、不排队**，
//!        避免答案返回/输出完成前被新请求覆盖；
//!      - IDLE / ERROR：暂存最新内容，等状态恢复 READY 后再判定。
//!
//! 配置：
//!   - `clipboard_watch_enabled`          总开关
//!   - `clipboard_watch_interval_ms`      轮询间隔

use crate::clipboard::{is_marker, try_paste_result, PasteError};
use crate::state::{State, StateMachine};
use crate::tasks::{TrayCmd, WorkerTask};
use crossbeam_channel::Sender;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;

/// 比较剪贴板快照。返回发生变化且非空的新内容，并更新 `last_seen`。
pub fn detect_change(last_seen: &mut String, snapshot: &str) -> Option<String> {
    if snapshot == last_seen {
        return None;
    }
    *last_seen = snapshot.to_string();
    if snapshot.trim().is_empty() {
        None
    } else {
        Some(snapshot.to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SnapshotAction {
    /// 内容没变化。
    Unchanged,
    /// READY：立即送去判定。
    Dispatch(String),
    /// IDLE / ERROR：暂存，等就绪后再判定。
    Hold(String),
    /// REQUESTING / TYPING：正在等答案或输出，忽略本次复制（不排队）。
    Ignore(String),
    /// 程序自己写入的剪贴板标记：只更新「已见内容」，不送判定。
    Marker,
}

/// 纯逻辑：根据当前状态决定一次剪贴板变化怎么处理。
///
/// 注意：无论哪种结果，`last_seen` 都会更新。因此 REQUESTING/TYPING 期间
/// 被忽略的内容，在答案返回、状态变回 READY 后**不会**再次触发；
/// 程序标记同样只更新基线，用户随后复制同一道题会重新触发。
pub fn process_snapshot(last_seen: &mut String, snapshot: &str, state: State) -> SnapshotAction {
    let Some(changed) = detect_change(last_seen, snapshot) else {
        return SnapshotAction::Unchanged;
    };
    if is_marker(&changed) {
        return SnapshotAction::Marker;
    }
    match state {
        State::Ready => SnapshotAction::Dispatch(changed),
        State::Idle | State::Error => SnapshotAction::Hold(changed),
        State::Requesting | State::Typing => SnapshotAction::Ignore(changed),
    }
}

/// 启动时对现有剪贴板内容的处理方式。
#[derive(Debug, PartialEq, Eq)]
pub enum StartupAction {
    /// 剪贴板为空。
    Empty,
    /// 已经是程序写入的标记。
    Marker,
    /// 普通内容：只记为已见，**不处理**。
    Seen(String),
}

/// 纯逻辑：启动时的剪贴板内容只作为比较基线，绝不触发请求。
///
/// 启动前复制的内容由「健康检查完成」时写入的标记隔离；监听只处理启动
/// 之后真正发生变化的复制动作。
pub fn startup_action(text: &str) -> StartupAction {
    if is_marker(text) {
        StartupAction::Marker
    } else if text.trim().is_empty() {
        StartupAction::Empty
    } else {
        StartupAction::Seen(text.to_string())
    }
}

/// 监听线程主体。
pub fn run(
    sm: Arc<StateMachine>,
    tx: Sender<WorkerTask>,
    tray: Sender<TrayCmd>,
    interval_ms: u64,
    running: Arc<AtomicBool>,
    last_clip: Arc<Mutex<String>>,
) {
    let interval = Duration::from_millis(interval_ms.max(100));

    // 启动后、状态就绪前复制的内容；状态恢复 READY 后再送去判定。
    let mut held: Option<String> = None;

    // 启动基线：只记录现有内容，不处理。启动前复制的内容由健康检查完成
    // 时写入的标记隔离，之后再次复制同一段内容也会被识别为新变化。
    match try_paste_result() {
        Ok(text) => {
            if let Ok(mut guard) = last_clip.lock() {
                *guard = text.clone();
            }
            match startup_action(&text) {
                StartupAction::Marker => log::info!(
                    "Watching clipboard every {} ms, ignoring initial marker",
                    interval.as_millis()
                ),
                StartupAction::Empty => log::info!(
                    "Watching clipboard every {} ms, initially empty",
                    interval.as_millis()
                ),
                StartupAction::Seen(text) => log::info!(
                    "Watching clipboard every {} ms, skipping {} existing characters",
                    interval.as_millis(),
                    text.chars().count()
                ),
            }
        }
        Err(e) => log::warn!("Initial clipboard read failed: {}", e.diagnostic()),
    }

    let mut read_failures: u64 = 0;
    let mut input_guard = 0;
    while running.load(Ordering::Relaxed) {
        std::thread::sleep(interval);
        if !running.load(Ordering::Relaxed) {
            break;
        }

        let guard = sm.input_guard();
        if guard != input_guard {
            held = None;
        }
        if sm.input_blocked() {
            continue;
        }
        // 状态恢复 READY：处理启动后、就绪前暂存的内容。
        if sm.state() == State::Ready {
            if let Some(text) = held.take() {
                if is_marker(&text) {
                    log::debug!("Discarded pending clipboard marker");
                } else {
                    log::info!(
                        "Dispatching pending clipboard text ({} characters)",
                        text.chars().count()
                    );
                    if tx.send(WorkerTask::AutoCheck(text)).is_err() {
                        break;
                    }
                }
            }
        }

        // 序号未变时无需读取用户在面板中复制的内容。拿不到序号时保守重建基线。
        let mut rebase = false;
        if input_guard != guard {
            let sequence = unsafe { GetClipboardSequenceNumber() };
            let resume = sm.resume_sequence();
            if sequence != 0 && sequence == resume {
                continue;
            }
            rebase = sequence == 0 || resume == 0;
        }
        let snapshot = match try_paste_result() {
            Ok(text) => {
                if read_failures > 0 {
                    log::info!("Clipboard access restored");
                    read_failures = 0;
                }
                text
            }
            Err(e) => {
                read_failures += 1;
                // 首次失败立刻提示，之后每分钟（约 40 次）提示一次，避免刷屏。
                if read_failures == 1 || read_failures.is_multiple_of(40) {
                    log::warn!(
                        "Clipboard read failed {read_failures} times: {}",
                        e.diagnostic()
                    );
                    if let PasteError::Selection(msg) = e {
                        if sm.state() == State::Ready {
                            let _ = tray.send(TrayCmd::SetError(Some(msg.into())));
                        }
                    }
                }
                continue;
            }
        };

        if guard != sm.input_guard() {
            continue;
        }
        input_guard = guard;
        if rebase {
            *last_clip.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
            continue;
        }
        let action = {
            let mut guard = match last_clip.lock() {
                Ok(g) => g,
                Err(_) => continue,
            };
            process_snapshot(&mut guard, &snapshot, sm.state())
        };

        match action {
            SnapshotAction::Unchanged => {}
            SnapshotAction::Dispatch(text) => {
                log::info!(
                    "Dispatching clipboard text ({} characters)",
                    text.chars().count()
                );
                if tx.send(WorkerTask::AutoCheck(text)).is_err() {
                    break;
                }
            }
            SnapshotAction::Hold(text) => {
                log::info!(
                    "Holding clipboard text ({} characters) while {}",
                    text.chars().count(),
                    sm.state().name()
                );
                held = Some(text);
            }
            SnapshotAction::Ignore(text) => {
                log::info!(
                    "Discarding clipboard text ({} characters) while {}",
                    text.chars().count(),
                    sm.state().name()
                );
            }
            SnapshotAction::Marker => {
                log::debug!("Clipboard marker acknowledged");
            }
        }
    }
    log::info!("Clipboard monitor stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_snapshot_is_ignored() {
        let mut last = "same".to_string();
        assert_eq!(detect_change(&mut last, "same"), None);
        assert_eq!(last, "same");
    }

    #[test]
    fn changed_snapshot_is_returned_and_remembered() {
        let mut last = "old".to_string();
        assert_eq!(detect_change(&mut last, "new"), Some("new".to_string()));
        assert_eq!(last, "new");
    }

    #[test]
    fn empty_snapshot_is_remembered_but_not_returned() {
        let mut last = "old".to_string();
        assert_eq!(detect_change(&mut last, ""), None);
        assert_eq!(last, "");
    }

    #[test]
    fn whitespace_snapshot_is_not_returned() {
        let mut last = "old".to_string();
        assert_eq!(detect_change(&mut last, "   \n"), None);
    }

    #[test]
    fn ready_dispatches_new_content() {
        let mut last = String::new();
        assert_eq!(
            process_snapshot(&mut last, "题目", State::Ready),
            SnapshotAction::Dispatch("题目".to_string())
        );
        assert_eq!(last, "题目");
    }

    #[test]
    fn requesting_ignores_and_consumes_copy() {
        let mut last = String::new();
        assert_eq!(
            process_snapshot(&mut last, "等待期间复制的题目", State::Requesting),
            SnapshotAction::Ignore("等待期间复制的题目".to_string())
        );
        // 已消费：答案返回后同一个内容不会再次触发
        assert_eq!(
            process_snapshot(&mut last, "等待期间复制的题目", State::Ready),
            SnapshotAction::Unchanged
        );
    }

    #[test]
    fn typing_ignores_and_consumes_copy() {
        let mut last = String::new();
        assert_eq!(
            process_snapshot(&mut last, "输出期间复制的题目", State::Typing),
            SnapshotAction::Ignore("输出期间复制的题目".to_string())
        );
        assert_eq!(
            process_snapshot(&mut last, "输出期间复制的题目", State::Ready),
            SnapshotAction::Unchanged
        );
    }

    #[test]
    fn idle_and_error_hold_content_until_ready() {
        for state in [State::Idle, State::Error] {
            let mut last = String::new();
            assert_eq!(
                process_snapshot(&mut last, "启动前复制的题目", state),
                SnapshotAction::Hold("启动前复制的题目".to_string()),
                "state={}",
                state.name()
            );
            assert_eq!(last, "启动前复制的题目");
        }
    }

    #[test]
    fn copy_after_answer_returns_dispatches_again() {
        let mut last = String::new();
        // 等答案时复制：忽略
        assert_eq!(
            process_snapshot(&mut last, "旧题", State::Requesting),
            SnapshotAction::Ignore("旧题".to_string())
        );
        // 答案返回后复制新题：正常触发
        assert_eq!(
            process_snapshot(&mut last, "新题", State::Ready),
            SnapshotAction::Dispatch("新题".to_string())
        );
    }

    #[test]
    fn repeated_snapshot_only_triggers_once() {
        let mut last = String::new();
        assert_eq!(
            process_snapshot(&mut last, "题目", State::Ready),
            SnapshotAction::Dispatch("题目".to_string())
        );
        assert_eq!(
            process_snapshot(&mut last, "题目", State::Ready),
            SnapshotAction::Unchanged
        );
    }

    #[test]
    fn startup_content_is_seen_but_never_processed() {
        // 回归：启动时剪贴板里的旧题目只作为基线，不能被送去判定。
        match startup_action("启动前复制的旧题目") {
            StartupAction::Seen(text) => assert_eq!(text, "启动前复制的旧题目"),
            other => panic!("启动前内容只能是 Seen，实际 {other:?}"),
        }
        assert_eq!(
            startup_action(&crate::clipboard::marker_text()),
            StartupAction::Marker
        );
        assert_eq!(startup_action("  \n"), StartupAction::Empty);
    }

    #[test]
    fn program_marker_is_ignored_in_every_state() {
        for state in [
            State::Ready,
            State::Requesting,
            State::Typing,
            State::Idle,
            State::Error,
        ] {
            let mut last = "旧题".to_string();
            let marker = crate::clipboard::marker_text();
            assert_eq!(
                process_snapshot(&mut last, &marker, state),
                SnapshotAction::Marker,
                "state={}",
                state.name()
            );
            assert_eq!(last, marker, "标记必须更新为已见内容");
        }
    }

    #[test]
    fn same_question_after_marker_dispatches_again() {
        // 「复制同一道题再抽卡」：标记写入后，同内容也算新变化。
        let mut last = String::new();
        assert_eq!(
            process_snapshot(&mut last, "同一道题", State::Ready),
            SnapshotAction::Dispatch("同一道题".to_string())
        );
        assert_eq!(
            process_snapshot(&mut last, &crate::clipboard::marker_text(), State::Ready),
            SnapshotAction::Marker
        );
        assert_eq!(
            process_snapshot(&mut last, "同一道题", State::Ready),
            SnapshotAction::Dispatch("同一道题".to_string())
        );
    }
}
