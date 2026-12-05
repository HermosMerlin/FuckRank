//! 新增功能：按固定间隔监听剪贴板。
//!
//! 流程：
//!   1. 每隔 `clipboard_watch_interval_ms` 读取一次剪贴板；
//!   2. 与上次内容比较，只有发生变化才继续；
//!   3. 让 LLM 判定“是否为需要作答的题目 + 题型”；
//!   4. 判定通过后，向 Worker 投递 `Request(Some(text))`，复用原有请求流程生成答案。
//!
//! 仅在 READY 状态下触发，避免打断请求/输出，也避免 API 未就绪时浪费调用。

use crate::ai::{AIClient, QuestionClass};
use crate::clipboard::try_paste;
use crate::state::{State, StateMachine};
use crate::tasks::WorkerTask;
use crossbeam_channel::Sender;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
pub enum WatchDecision {
    Ignore,
    Request(String),
}

/// 纯逻辑：给定一次剪贴板快照，决定是否要发起请求。
pub fn handle_snapshot<F>(
    last_seen: &mut String,
    snapshot: &str,
    state: State,
    classify: F,
) -> WatchDecision
where
    F: FnOnce(&str) -> Result<QuestionClass, String>,
{
    let Some(changed) = detect_change(last_seen, snapshot) else {
        return WatchDecision::Ignore;
    };
    if state != State::Ready {
        log::debug!("剪贴板有更新，但状态为 {}，跳过", state.name());
        return WatchDecision::Ignore;
    }
    match classify(&changed) {
        Ok(class) if class.should_answer() => {
            log::info!("剪贴板题目判定为 {}，开始生成答案", class.name());
            WatchDecision::Request(changed)
        }
        Ok(class) => {
            log::debug!("剪贴板内容判定为 {}，不生成答案", class.name());
            WatchDecision::Ignore
        }
        Err(e) => {
            log::warn!("剪贴板题目判定失败: {e}");
            WatchDecision::Ignore
        }
    }
}

/// 监听线程主体。
pub fn run(
    ai: Arc<AIClient>,
    sm: Arc<StateMachine>,
    tx: Sender<WorkerTask>,
    interval_ms: u64,
    running: Arc<AtomicBool>,
    last_clip: Arc<Mutex<String>>,
) {
    let interval = Duration::from_millis(interval_ms.max(100));

    // 启动时把当前剪贴板记为“已见”，避免一启动就自动作答启动前残留的内容。
    if let Some(text) = try_paste() {
        if let Ok(mut guard) = last_clip.lock() {
            *guard = text;
        }
    }

    log::info!("剪贴板监听已启动，间隔 {}ms", interval.as_millis());
    while running.load(Ordering::Relaxed) {
        std::thread::sleep(interval);
        if !running.load(Ordering::Relaxed) {
            break;
        }
        let Some(snapshot) = try_paste() else {
            continue;
        };
        let decision = {
            let mut guard = match last_clip.lock() {
                Ok(g) => g,
                Err(_) => continue,
            };
            handle_snapshot(&mut guard, &snapshot, sm.state(), |text| ai.classify(text))
        };
        if let WatchDecision::Request(text) = decision {
            if tx.send(WorkerTask::Request(Some(text))).is_err() {
                break;
            }
        }
    }
    log::info!("剪贴板监听已停止");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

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
    fn changed_and_ready_and_question_requests() {
        let mut last = String::new();
        let decision = handle_snapshot(&mut last, "写一个 C 程序", State::Ready, |_| {
            Ok(QuestionClass::Code)
        });
        assert_eq!(
            decision,
            WatchDecision::Request("写一个 C 程序".to_string())
        );
    }

    #[test]
    fn non_question_does_not_request() {
        let mut last = String::new();
        let called = Cell::new(false);
        let decision = handle_snapshot(&mut last, "随便一段文字", State::Ready, |_| {
            called.set(true);
            Ok(QuestionClass::NotQuestion)
        });
        assert_eq!(decision, WatchDecision::Ignore);
        assert!(called.get(), "分类器应被调用");
    }

    #[test]
    fn unsupported_question_does_not_request() {
        let mut last = String::new();
        let decision = handle_snapshot(&mut last, "多选题", State::Ready, |_| {
            Ok(QuestionClass::Unsupported)
        });
        assert_eq!(decision, WatchDecision::Ignore);
    }

    #[test]
    fn classifies_single_and_boolean() {
        for class in [QuestionClass::Single, QuestionClass::Boolean] {
            let mut last = String::new();
            let decision = handle_snapshot(&mut last, "题目", State::Ready, move |_| Ok(class));
            assert!(matches!(decision, WatchDecision::Request(_)));
        }
    }

    #[test]
    fn skips_classification_when_not_ready() {
        for state in [State::Idle, State::Requesting, State::Typing, State::Error] {
            let mut last = String::new();
            let called = Cell::new(false);
            let decision = handle_snapshot(&mut last, "题目", state, |_| {
                called.set(true);
                Ok(QuestionClass::Code)
            });
            assert_eq!(decision, WatchDecision::Ignore, "state={}", state.name());
            assert!(
                !called.get(),
                "非 READY 不应调用分类器，state={}",
                state.name()
            );
        }
    }

    #[test]
    fn classifier_error_does_not_request() {
        let mut last = String::new();
        let decision = handle_snapshot(&mut last, "题目", State::Ready, |_| {
            Err("network down".to_string())
        });
        assert_eq!(decision, WatchDecision::Ignore);
    }

    #[test]
    fn repeated_snapshot_only_triggers_once() {
        let mut last = String::new();
        assert!(matches!(
            handle_snapshot(&mut last, "题目", State::Ready, |_| Ok(
                QuestionClass::Code
            )),
            WatchDecision::Request(_)
        ));
        assert_eq!(
            handle_snapshot(&mut last, "题目", State::Ready, |_| Ok(
                QuestionClass::Code
            )),
            WatchDecision::Ignore
        );
    }
}
