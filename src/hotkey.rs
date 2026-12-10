//! 全局热键 —— 对应 main.py 的 `HotkeyManager`。
//!
//! 使用 `WH_KEYBOARD_LL` 低级键盘钩子，必须运行在拥有消息循环的线程上。
//! 钩子回调只做两件事：
//!   1. 识别 Ctrl+Alt+G（带 300ms 防抖）；
//!   2. 手动打字模式下拦截 a–z / ESC（返回 1 吞掉按键），其余按键放行。
//!
//! 回调绝不执行阻塞操作，只向 Worker 投递轻量任务。

use crate::state::{State, StateMachine};
use crate::tasks::WorkerTask;
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_A, VK_CONTROL, VK_ESCAPE, VK_G, VK_MENU, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

const LLKHF_INJECTED: u32 = 0x10;
const DEBOUNCE: Duration = Duration::from_millis(300);

struct HookCtx {
    sm: Arc<StateMachine>,
    tx: Sender<WorkerTask>,
    manual_mode: bool,
    last_trigger: Mutex<Option<Instant>>,
}

static HOOK_CTX: OnceLock<HookCtx> = OnceLock::new();

impl HookCtx {
    fn trigger(&self) {
        let now = Instant::now();
        let mut last = self.last_trigger.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = *last {
            if now.duration_since(prev) < DEBOUNCE {
                return;
            }
        }
        *last = Some(now);
        let _ = self.tx.send(WorkerTask::HandleHotkey);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ManualHookAction {
    /// 拦截 ESC 并终止手动输出。
    SuppressTerminate,
    /// 拦截 a–z 并输出下一个字符。
    SuppressNextChar,
    /// 放行。
    Pass,
}

/// 纯逻辑：手动模式下如何处理某个按键事件。
pub fn classify_manual_key(
    vk: u32,
    is_keydown: bool,
    injected: bool,
    manual_mode: bool,
    state: State,
) -> ManualHookAction {
    if !manual_mode || !is_keydown || injected || state != State::Typing {
        return ManualHookAction::Pass;
    }
    if vk == VK_ESCAPE.0 as u32 {
        return ManualHookAction::SuppressTerminate;
    }
    if (VK_A.0 as u32..=VK_Z.0 as u32).contains(&vk) {
        return ManualHookAction::SuppressNextChar;
    }
    ManualHookAction::Pass
}

/// 纯逻辑：Ctrl+Alt+G 是否触发。
pub fn is_hotkey(vk: u32, ctrl_down: bool, alt_down: bool) -> bool {
    vk == VK_G.0 as u32 && ctrl_down && alt_down
}

/// 仅物理按键的 keydown 才允许触发全局热键，注入事件绝不触发。
fn is_physical_hotkey(
    vk: u32,
    is_keydown: bool,
    injected: bool,
    ctrl_down: bool,
    alt_down: bool,
) -> bool {
    !injected && is_keydown && is_hotkey(vk, ctrl_down, alt_down)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(ctx) = HOOK_CTX.get() {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let message = wparam.0 as u32;
            let is_keydown = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            let injected = (kb.flags.0 & LLKHF_INJECTED) != 0;

            if !injected && is_keydown && kb.vkCode == VK_G.0 as u32 {
                let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                if is_physical_hotkey(kb.vkCode, is_keydown, injected, ctrl, alt) {
                    ctx.trigger();
                    return LRESULT(1);
                }
            }

            let action = classify_manual_key(
                kb.vkCode,
                is_keydown,
                injected,
                ctx.manual_mode,
                ctx.sm.state(),
            );
            match action {
                ManualHookAction::SuppressTerminate => {
                    let _ = ctx.tx.send(WorkerTask::TerminateManual);
                    return LRESULT(1);
                }
                ManualHookAction::SuppressNextChar => {
                    let _ = ctx.tx.send(WorkerTask::TypeNextChar);
                    return LRESULT(1);
                }
                ManualHookAction::Pass => {}
            }
        }
    }
    CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam)
}

/// 安装钩子并进入消息循环，阻塞直到收到 WM_QUIT。
pub fn run(sm: Arc<StateMachine>, tx: Sender<WorkerTask>, manual_mode: bool) -> Result<(), String> {
    HOOK_CTX
        .set(HookCtx {
            sm,
            tx,
            manual_mode,
            last_trigger: Mutex::new(None),
        })
        .map_err(|_| "热键钩子已初始化".to_string())?;

    unsafe {
        let hmod = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map_err(|e| format!("GetModuleHandleW 失败: {e}"))?;
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), hmod, 0)
            .map_err(|e| format!("注册热键钩子失败: {e}"))?;
        log::info!("热键 Ctrl+Alt+G 已注册");

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0);
            if ret.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnhookWindowsHookEx(hook);
        log::info!("热键监听已结束");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_requires_ctrl_alt_g() {
        assert!(is_hotkey(VK_G.0 as u32, true, true));
        assert!(!is_hotkey(VK_G.0 as u32, true, false));
        assert!(!is_hotkey(VK_G.0 as u32, false, true));
        assert!(!is_hotkey(VK_A.0 as u32, true, true));
    }

    #[test]
    fn injected_hotkey_never_triggers() {
        assert!(!is_physical_hotkey(VK_G.0 as u32, true, true, true, true));
        assert!(!is_physical_hotkey(VK_G.0 as u32, false, false, true, true));
        assert!(is_physical_hotkey(VK_G.0 as u32, true, false, true, true));
    }

    #[test]
    fn manual_mode_suppresses_az() {
        for vk in [VK_A.0 as u32, 0x4D, VK_Z.0 as u32] {
            assert_eq!(
                classify_manual_key(vk, true, false, true, State::Typing),
                ManualHookAction::SuppressNextChar,
                "vk={vk}"
            );
        }
    }

    #[test]
    fn manual_mode_suppresses_escape() {
        assert_eq!(
            classify_manual_key(VK_ESCAPE.0 as u32, true, false, true, State::Typing),
            ManualHookAction::SuppressTerminate
        );
    }

    #[test]
    fn enter_and_other_keys_pass_through() {
        for vk in [0x0D, 0x08, 0x27] {
            assert_eq!(
                classify_manual_key(vk, true, false, true, State::Typing),
                ManualHookAction::Pass,
                "vk={vk}"
            );
        }
    }

    #[test]
    fn injected_events_pass_through() {
        assert_eq!(
            classify_manual_key(VK_A.0 as u32, true, true, true, State::Typing),
            ManualHookAction::Pass
        );
    }

    #[test]
    fn auto_mode_never_suppresses() {
        assert_eq!(
            classify_manual_key(VK_A.0 as u32, true, false, false, State::Typing),
            ManualHookAction::Pass
        );
    }

    #[test]
    fn non_typing_state_never_suppresses() {
        for state in [State::Idle, State::Requesting, State::Ready, State::Error] {
            assert_eq!(
                classify_manual_key(VK_A.0 as u32, true, false, true, state),
                ManualHookAction::Pass,
                "state={}",
                state.name()
            );
        }
    }

    #[test]
    fn keyup_passes_through() {
        assert_eq!(
            classify_manual_key(VK_A.0 as u32, false, false, true, State::Typing),
            ManualHookAction::Pass
        );
    }
}
