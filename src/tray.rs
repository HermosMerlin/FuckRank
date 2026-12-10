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

pub fn run(rx: Receiver<TrayCmd>, reset_tx: Sender<WorkerTask>, quit_tx: Sender<WorkerTask>) {
    let menu = Menu::new();
    let reset_item = MenuItem::new("强制重置为空闲", true, None);
    let quit_item = MenuItem::new("退出", true, None);
    let separator = PredefinedMenuItem::separator();

    let _ = menu.append(&reset_item);
    let _ = menu.append(&separator);
    let _ = menu.append(&quit_item);
    let reset_id = reset_item.id().clone();
    let quit_id = quit_item.id().clone();

    let mut state = State::Idle;
    let mut answer: Option<Answer> = None;
    let mut last_error: Option<String> = None;

    let tray = match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(TITLE)
        .with_icon(make_icon(state, answer.as_ref()))
        .build()
    {
        Ok(tray) => tray,
        Err(e) => {
            log::error!("创建托盘图标失败: {e}");
            return;
        }
    };

    loop {
        // 菜单点击
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == reset_id {
                let _ = reset_tx.send(WorkerTask::ForceReset);
            } else if event.id == quit_id {
                let _ = quit_tx.send(WorkerTask::Quit);
            }
        }

        // 状态 / 答案更新
        loop {
            match rx.try_recv() {
                Ok(TrayCmd::SetState(next)) => {
                    let cleared = should_clear_error(next) && last_error.take().is_some();
                    if next != state {
                        state = next;
                        let _ = tray.set_icon(Some(make_icon(state, answer.as_ref())));
                        let _ = tray.set_tooltip(Some(format_tooltip(last_error.as_deref())));
                    } else if cleared {
                        let _ = tray.set_tooltip(Some(format_tooltip(last_error.as_deref())));
                    }
                }
                Ok(TrayCmd::SetAnswer(next)) => {
                    answer = next;
                    if state == State::Ready {
                        let _ = tray.set_icon(Some(make_icon(state, answer.as_ref())));
                        let _ = tray.set_tooltip(Some(format_tooltip(last_error.as_deref())));
                    }
                }
                Ok(TrayCmd::SetError(err)) => {
                    last_error = err.filter(|s| !s.is_empty());
                    let _ = tray.set_tooltip(Some(format_tooltip(last_error.as_deref())));
                }
                Ok(TrayCmd::Stop) => {
                    let _ = tray.set_visible(false);
                    log::info!("托盘已停止");
                    return;
                }
                Err(_) => break,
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

fn make_icon(state: State, answer: Option<&Answer>) -> Icon {
    let rgba = icon::render(state, answer).into_rgba();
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
            let _ = make_icon(state, None);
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
