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

pub const TITLE: &str = "C Helper — Ctrl+Alt+G";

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
                    if next != state {
                        state = next;
                        let _ = tray.set_icon(Some(make_icon(state, answer.as_ref())));
                        let _ = tray.set_tooltip(Some(TITLE));
                    }
                }
                Ok(TrayCmd::SetAnswer(next)) => {
                    answer = next;
                    if state == State::Ready {
                        let _ = tray.set_icon(Some(make_icon(state, answer.as_ref())));
                        let _ = tray.set_tooltip(Some(TITLE));
                    }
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

fn make_icon(state: State, answer: Option<&Answer>) -> Icon {
    let rgba = icon::render(state, answer).into_rgba();
    Icon::from_rgba(rgba, icon::SIZE, icon::SIZE).expect("16x16 RGBA 图标必定合法")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_is_constant_and_matches_python() {
        assert_eq!(TITLE, "C Helper — Ctrl+Alt+G");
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
}
