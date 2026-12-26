//! 托盘图标与菜单 —— 对应 main.py 的 `TrayManager`。
//!
//! Windows 要求托盘图标创建与消息循环在同一线程，因此所有命令都通过
//! channel 投递到托盘线程处理，其他线程不直接碰 `TrayIcon`。

use crate::answer::Answer;
use crate::icon;
use crate::state::State;
use crate::tasks::{TrayCmd, WorkerTask};
use crossbeam_channel::{Receiver, Sender};
use std::time::Duration;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
};

pub const TITLE: &str = "fuckRank — Ctrl+Alt+G";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FillProgress {
    total: usize,
    remaining: usize,
}

impl FillProgress {
    fn tooltip(self) -> String {
        format!(
            "{TITLE}\n程序填空共 {} 空，剩余 {} 空\n选好第 {} 个输入框后按 F 填入，Esc 取消",
            self.total,
            self.remaining,
            self.total - self.remaining + 1,
        )
    }
}

fn next_progress(
    current: Option<FillProgress>,
    state: State,
    cmd: &TrayCmd,
) -> Option<FillProgress> {
    match *cmd {
        TrayCmd::FillProgress { total, remaining } => (state == State::Typing
            && (1..=total).contains(&remaining))
        .then_some(FillProgress { total, remaining }),
        TrayCmd::SetState(next) if next != State::Typing => None,
        TrayCmd::SetAnswer(_) | TrayCmd::Stop => None,
        _ => current,
    }
}

pub fn run(
    rx: Receiver<TrayCmd>,
    worker_tx: Sender<WorkerTask>,
    started: Sender<Result<(), String>>,
) {
    let menu = Menu::new();
    let reset_item = MenuItem::new("强制重置为空闲", true, None);
    let quit_item = MenuItem::new("退出", true, None);
    let separator = PredefinedMenuItem::separator();

    if let Err(e) = menu.append_items(&[&reset_item, &separator, &quit_item]) {
        let _ = started.send(Err(format!("创建托盘菜单失败: {e}")));
        return;
    }
    let reset_id = reset_item.id().clone();
    let quit_id = quit_item.id().clone();

    let mut state = State::Idle;
    let mut answer: Option<Answer> = None;
    let mut last_error: Option<String> = None;
    let mut progress = None;

    let tray = match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(TITLE)
        .with_icon(make_icon(state, answer.as_ref(), None))
        .build()
    {
        Ok(tray) => tray,
        Err(e) => {
            let _ = started.send(Err(format!("创建托盘图标失败: {e}")));
            return;
        }
    };
    if started.send(Ok(())).is_err() {
        return;
    }
    drop(started);

    loop {
        // 菜单点击
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == reset_id {
                let _ = worker_tx.send(WorkerTask::ForceReset);
            } else if event.id == quit_id {
                let _ = worker_tx.send(WorkerTask::Quit);
            }
        }

        // 同一轮的状态、答案与进度一起刷新，避免切换时短暂显示上一题的数字。
        let mut changed = false;
        while let Ok(cmd) = rx.try_recv() {
            let next = next_progress(progress, state, &cmd);
            changed |= next != progress;
            progress = next;
            match cmd {
                TrayCmd::SetState(next) => {
                    if should_clear_error(next) {
                        changed |= last_error.take().is_some();
                    }
                    changed |= state != next;
                    state = next;
                }
                TrayCmd::SetAnswer(next) => {
                    answer = next;
                    changed |= state == State::Ready;
                }
                TrayCmd::SetError(err) => {
                    last_error = err.filter(|s| !s.is_empty());
                    changed = true;
                }
                TrayCmd::FillProgress { .. } => {}
                TrayCmd::Stop => {
                    let _ = tray.set_visible(false);
                    log::info!("托盘已停止");
                    return;
                }
            }
        }
        if changed {
            let icon = make_icon(state, answer.as_ref(), progress);
            let tooltip = progress
                .map(FillProgress::tooltip)
                .unwrap_or_else(|| format_tooltip(last_error.as_deref()));
            if let Err(e) = tray.set_icon(Some(icon)) {
                log::warn!("更新托盘图标失败: {e}");
            }
            if let Err(e) = tray.set_tooltip(Some(tooltip)) {
                log::warn!("更新托盘提示失败: {e}");
            }
        }

        // Windows 消息泵：托盘点击 / 菜单事件依赖它
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        std::thread::sleep(Duration::from_millis(16));
    }
}

fn should_clear_error(state: State) -> bool {
    matches!(state, State::Ready | State::Requesting | State::Typing)
}

fn format_tooltip(error: Option<&str>) -> String {
    match error {
        Some(msg) if !msg.is_empty() => {
            let full = format!("{TITLE}\n错误：{msg}");
            if full.chars().count() <= 120 {
                full
            } else {
                full.chars().take(120).collect()
            }
        }
        _ => TITLE.to_string(),
    }
}

fn make_icon(state: State, answer: Option<&Answer>, progress: Option<FillProgress>) -> Icon {
    let rgba = match progress {
        Some(p) => icon::render_remaining(p.remaining),
        None => icon::render(state, answer),
    }
    .into_rgba();
    Icon::from_rgba(rgba, icon::SIZE, icon::SIZE).expect("16x16 RGBA 图标必定合法")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_is_constant_and_matches_python() {
        assert_eq!(TITLE, "fuckRank — Ctrl+Alt+G");
    }

    #[test]
    fn make_icon_accepts_all_states() {
        for state in [
            State::Idle,
            State::Requesting,
            State::Ready,
            State::Typing,
            State::Error,
        ] {
            let _ = make_icon(state, None, None);
        }
    }

    #[test]
    fn fill_progress_tracks_remaining_and_clears_with_output() {
        let cmd = TrayCmd::FillProgress {
            total: 12,
            remaining: 5,
        };
        let progress = next_progress(None, State::Typing, &cmd);
        let tip = progress.unwrap().tooltip();
        assert!(tip.contains("共 12 空，剩余 5 空"));
        assert!(tip.contains("第 8 个输入框"));
        assert!(tip.contains("按 F") && tip.contains("Esc 取消"));
        assert_eq!(
            next_progress(progress, State::Typing, &TrayCmd::SetState(State::Typing)),
            progress
        );
        for state in [State::Ready, State::Idle, State::Error, State::Requesting] {
            assert_eq!(next_progress(None, state, &cmd), None);
            assert_eq!(
                next_progress(progress, State::Typing, &TrayCmd::SetState(state)),
                None
            );
        }
        assert_eq!(
            next_progress(progress, State::Typing, &TrayCmd::SetAnswer(None)),
            None
        );
        for remaining in [0, 13] {
            let cmd = TrayCmd::FillProgress {
                total: 12,
                remaining,
            };
            assert_eq!(next_progress(progress, State::Typing, &cmd), None);
        }
    }

    #[test]
    fn format_tooltip_without_error_returns_title() {
        assert_eq!(format_tooltip(None), TITLE);
        assert_eq!(format_tooltip(Some("")), TITLE);
    }

    #[test]
    fn format_tooltip_with_error_appends_and_truncates() {
        let short = format_tooltip(Some("连接超时"));
        assert_eq!(short, format!("{TITLE}\n错误：连接超时"));

        let long_msg = "错".repeat(150);
        let truncated = format_tooltip(Some(&long_msg));
        assert_eq!(truncated.chars().count(), 120);
        assert!(truncated.starts_with(TITLE));
    }

    #[test]
    fn error_cleared_only_on_active_states() {
        assert!(should_clear_error(State::Ready));
        assert!(should_clear_error(State::Requesting));
        assert!(should_clear_error(State::Typing));
        assert!(!should_clear_error(State::Idle));
        assert!(!should_clear_error(State::Error));
    }
}
