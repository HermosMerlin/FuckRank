//! 托盘图标与菜单 —— 对应 main.py 的 `TrayManager`。
//!
//! Windows 要求托盘图标创建与消息循环在同一线程，因此所有命令都通过
//! channel 投递到托盘线程处理，其他线程不直接碰 `TrayIcon`。

use crate::answer::Answer;
use crate::gui::Panel;
use crate::icon;
use crate::state::State;
use crate::tasks::{TrayCmd, WorkerTask};
use crossbeam_channel::{Receiver, Sender};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HANDLE, HWND, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MessageBoxW, PeekMessageW, TranslateMessage, MB_ICONINFORMATION, MB_OK, MSG,
    PM_REMOVE,
};

pub const TITLE: &str = "fuckRank — Ctrl+Alt+G 强制重置";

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

fn notify(text: &str) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("fuckRank"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

pub(crate) fn run(
    rx: Receiver<TrayCmd>,
    worker_tx: Sender<WorkerTask>,
    started: Sender<Result<(), String>>,
    mut panel: Panel,
    signal: OwnedHandle,
) {
    let menu = Menu::new();
    let open_item = MenuItem::new("打开控制面板", true, None);
    let model_item = MenuItem::new("模型连接与测试…", true, None);
    let pause_item = CheckMenuItem::new("暂停服务", true, false, None);
    let log_item = MenuItem::new("查看运行日志", true, None);
    let divider = PredefinedMenuItem::separator();
    let reset_item = MenuItem::new("强制重置为空闲", true, None);
    let restart_item = MenuItem::new("重新部署", true, None);
    let quit_item = MenuItem::new("退出", true, None);
    let separator = PredefinedMenuItem::separator();

    if let Err(e) = menu.append_items(&[
        &open_item,
        &model_item,
        &divider,
        &pause_item,
        &reset_item,
        &log_item,
        &separator,
        &restart_item,
        &quit_item,
    ]) {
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
        .with_menu_on_left_click(false)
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

    let mut open = panel.needs_setup();
    let mut page = open.then_some(1);
    loop {
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                open = true;
            }
        }
        let mut toggle = false;
        // 菜单点击
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *open_item.id() || event.id == *model_item.id() {
                open = true;
                if event.id == *model_item.id() {
                    page = Some(1);
                }
            } else if event.id == *pause_item.id() {
                toggle = true;
            } else if event.id == *log_item.id() {
                if let Err(e) = panel.open_log() {
                    notify(&e);
                }
            } else if event.id == reset_id {
                let _ = worker_tx.send(WorkerTask::ForceReset);
            } else if event.id == *restart_item.id() {
                // 直接重启，不保存面板草稿，以免覆盖用户在外部修改的配置。
                if worker_tx.send(WorkerTask::Restart).is_err() {
                    log::error!("Failed to send restart request to worker");
                    notify("重新部署失败，请退出后手动启动程序。");
                }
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
                TrayCmd::TogglePause => toggle = true,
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
                    panel.stop();
                    let _ = tray.set_visible(false);
                    log::info!("Tray stopped");
                    return;
                }
            }
        }
        if toggle {
            if !panel.toggle_pause() {
                log::info!("Cannot pause during a task");
            }
            pause_item.set_checked(panel.paused());
            changed = true;
        }
        if open {
            if matches!(state, State::Typing | State::Requesting) {
                // 输出时弹窗会抢走焦点，不能让后续文字打进设置窗口。
                page = None;
                log::info!("Cannot open settings during a task");
            } else if let Err(e) = panel.open(page.take()) {
                notify(&e);
            }
            open = false;
            changed = true;
        }
        if changed {
            let available = !matches!(state, State::Typing | State::Requesting);
            open_item.set_enabled(available);
            model_item.set_enabled(available);
            pause_item.set_enabled(available);
            log_item.set_enabled(available);
            panel.update(state);
            let icon = if panel.paused() {
                make_icon(State::Idle, None, None)
            } else {
                make_icon(state, answer.as_ref(), progress)
            };
            let tooltip = if panel.paused() {
                "fuckRank — 已暂停".to_owned()
            } else if progress.is_none() && last_error.is_none() {
                let status = match state {
                    State::Idle => "正在连接",
                    State::Ready => "已就绪 · 左键打开控制面板",
                    State::Requesting => "正在请求 · 任务结束后可打开面板",
                    State::Typing => "正在输出 · 按 Ctrl+Alt+G 可重置",
                    State::Error => "连接异常",
                };
                format!("{TITLE}\n{status}")
            } else {
                progress
                    .map(FillProgress::tooltip)
                    .unwrap_or_else(|| format_tooltip(last_error.as_deref()))
            };
            if tray.set_icon(Some(icon)).is_err() {
                log::warn!("Tray icon update failed");
            }
            if tray.set_tooltip(Some(tooltip)).is_err() {
                log::warn!("Tray tooltip update failed");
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

        match unsafe { WaitForSingleObject(HANDLE(signal.as_raw_handle()), 16) } {
            WAIT_OBJECT_0 => open = true,
            WAIT_FAILED => {
                log::error!(
                    "Failed to wait for settings event ({:?})",
                    std::io::Error::last_os_error().raw_os_error()
                );
                let _ = worker_tx.send(WorkerTask::Quit);
                return;
            }
            _ => {}
        }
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
    fn title_describes_reset() {
        assert_eq!(TITLE, "fuckRank — Ctrl+Alt+G 强制重置");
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
