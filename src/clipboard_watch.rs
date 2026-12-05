//! 新增功能：按固定间隔监听剪贴板。
//!
//! 流程：
//!   1. 每隔 `clipboard_watch_interval_ms` 读取一次剪贴板；
//!   2. 与上次内容比较，只有发生变化才继续；
//!   3. 把变化内容交给 Worker；Worker 立即进入 REQUESTING（黄色），
//!      再让 LLM 判定“是否为需要作答的题目 + 题型”；
//!   4. 判定通过后，复用原有请求流程生成答案。
//!
//! 配置：
//!   - `clipboard_watch_enabled`          总开关
//!   - `clipboard_watch_interval_ms`      轮询间隔
//!   - `clipboard_watch_process_existing` 启动时是否立即检查剪贴板现有内容

use crate::clipboard::try_paste_result;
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

/// 监听线程主体。
pub fn run(
    sm: Arc<StateMachine>,
    tx: Sender<WorkerTask>,
    interval_ms: u64,
    running: Arc<AtomicBool>,
    last_clip: Arc<Mutex<String>>,
    process_existing: bool,
) {
    let interval = Duration::from_millis(interval_ms.max(100));

    // 启动基线：
    // - process_existing=true：启动时检查当前剪贴板；若状态还不是 READY，
    //   不写入 last_clip，让下面的轮询在 READY 后处理它。
    // - process_existing=false：直接记为已见，只监听启动后的新变化。
    match try_paste_result() {
        Ok(text) => {
            if process_existing {
                if text.trim().is_empty() {
                    if let Ok(mut guard) = last_clip.lock() {
                        *guard = text;
                    }
                    log::info!(
                        "剪贴板监听已启动（间隔 {}ms）；启动时剪贴板为空",
                        interval.as_millis()
                    );
                } else if sm.state() == State::Ready {
                    if let Ok(mut guard) = last_clip.lock() {
                        *guard = text.clone();
                    }
                    log::info!(
                        "剪贴板监听已启动（间隔 {}ms）；启动时剪贴板 {} 字符，立即检查",
                        interval.as_millis(),
                        text.chars().count()
                    );
                    let _ = tx.send(WorkerTask::AutoCheck(text));
                } else {
                    // 不写入 last_clip：轮询会在状态变为 READY 后把它当作变化处理。
                    log::info!(
                        "剪贴板监听已启动（间隔 {}ms）；启动时状态为 {}，现有剪贴板将在就绪后处理",
                        interval.as_millis(),
                        sm.state().name()
                    );
                }
            } else {
                if let Ok(mut guard) = last_clip.lock() {
                    *guard = text.clone();
                }
                log::info!(
                    "剪贴板监听已启动（间隔 {}ms）；启动时剪贴板 {} 字符已记为已见",
                    interval.as_millis(),
                    text.chars().count()
                );
            }
        }
        Err(e) => log::warn!("启动时读取剪贴板失败: {e}"),
    }

    let mut read_failures: u64 = 0;
    let mut pending_logged: Option<String> = None;
    while running.load(Ordering::Relaxed) {
        std::thread::sleep(interval);
        if !running.load(Ordering::Relaxed) {
            break;
        }

        let snapshot = match try_paste_result() {
            Ok(text) => {
                if read_failures > 0 {
                    log::info!("剪贴板读取已恢复");
                    read_failures = 0;
                }
                text
            }
            Err(e) => {
                read_failures += 1;
                // 首次失败立刻提示，之后每分钟（约 40 次）提示一次，避免刷屏。
                if read_failures == 1 || read_failures.is_multiple_of(40) {
                    log::warn!("读取剪贴板失败（连续 {read_failures} 次）: {e}");
                }
                continue;
            }
        };

        let is_changed = {
            let guard = match last_clip.lock() {
                Ok(g) => g,
                Err(_) => continue,
            };
            guard.as_str() != snapshot
        };
        if !is_changed {
            continue;
        }

        // 非 READY 时不消费这次变化：不更新 last_clip，等状态恢复后再处理。
        if sm.state() != State::Ready {
            if !snapshot.trim().is_empty() && pending_logged.as_deref() != Some(snapshot.as_str()) {
                log::info!(
                    "检测到剪贴板更新（{} 字符），但当前状态为 {}；就绪后处理",
                    snapshot.chars().count(),
                    sm.state().name()
                );
                pending_logged = Some(snapshot.clone());
            }
            continue;
        }
        pending_logged = None;

        if let Ok(mut guard) = last_clip.lock() {
            *guard = snapshot.clone();
        }
        if snapshot.trim().is_empty() {
            continue;
        }

        log::info!(
            "检测到剪贴板更新（{} 字符），交给 Worker 判定题型",
            snapshot.chars().count()
        );
        if tx.send(WorkerTask::AutoCheck(snapshot)).is_err() {
            break;
        }
    }
    log::info!("剪贴板监听已停止");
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
    fn repeated_snapshot_only_triggers_once() {
        let mut last = String::new();
        assert_eq!(detect_change(&mut last, "题目"), Some("题目".to_string()));
        assert_eq!(detect_change(&mut last, "题目"), None);
    }
}
