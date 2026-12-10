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
use crate::typer::SELF_INJECTED_EXTRA_INFO;
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_A, VK_CONTROL, VK_ESCAPE, VK_G, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT, VK_Z,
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
    /// 吞掉按键但不推进输出（如仅 Shift+a–z 或孤立的 keyup）。
    Suppress,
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
    ctrl_or_alt_or_win: bool,
    shift: bool,
) -> ManualHookAction {
    if !manual_mode || injected || state != State::Typing || ctrl_or_alt_or_win {
        return ManualHookAction::Pass;
    }
    let is_escape = vk == VK_ESCAPE.0 as u32;
    let is_az = (VK_A.0 as u32..=VK_Z.0 as u32).contains(&vk);
    if !is_escape && !is_az {
        return ManualHookAction::Pass;
    }
    if !is_keydown {
        return ManualHookAction::Suppress;
    }
    if is_escape {
        return ManualHookAction::SuppressTerminate;
    }
    if shift {
        return ManualHookAction::Suppress;
    }
    ManualHookAction::SuppressNextChar
}

/// 纯逻辑：Ctrl+Alt+G 是否触发。
pub fn is_hotkey(vk: u32, ctrl_down: bool, alt_down: bool) -> bool {
    vk == VK_G.0 as u32 && ctrl_down && alt_down
}

/// 仅把带有本程序专属标记的注入事件视为自身输出；外部虚拟键盘/远程输入仍按真实输入处理。
pub fn is_self_injected(flags: u32, extra_info: usize) -> bool {
    (flags & LLKHF_INJECTED) != 0 && extra_info == SELF_INJECTED_EXTRA_INFO
}

/// 仅非本程序自身注入的 keydown 才允许触发全局热键。
fn is_physical_hotkey(
    vk: u32,
    is_keydown: bool,
    self_injected: bool,
    ctrl_down: bool,
    alt_down: bool,
) -> bool {
    !self_injected && is_keydown && is_hotkey(vk, ctrl_down, alt_down)
}

fn is_key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 }
}

unsafe fn hook_proc_inner(code: i32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if code < 0 || lparam.0 == 0 {
        return None;
    }
    let ctx = HOOK_CTX.get()?;
    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    let message = wparam.0 as u32;
    let is_keydown = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
    let injected = (kb.flags.0 & LLKHF_INJECTED) != 0;
    let self_injected = is_self_injected(kb.flags.0, kb.dwExtraInfo);

    if !self_injected && is_keydown && kb.vkCode == VK_G.0 as u32 {
        let ctrl = is_key_down(VK_CONTROL);
        let alt = is_key_down(VK_MENU);
        if is_physical_hotkey(kb.vkCode, is_keydown, self_injected, ctrl, alt) {
            ctx.trigger();
            return Some(LRESULT(1));
        }
    }

    let state = ctx.sm.state();
    let (ctrl_or_alt_or_win, shift) = if ctx.manual_mode && state == State::Typing {
        (
            is_key_down(VK_CONTROL)
                || is_key_down(VK_MENU)
                || is_key_down(VK_LWIN)
                || is_key_down(VK_RWIN),
            is_key_down(VK_SHIFT),
        )
    } else {
        (false, false)
    };

    let action = classify_manual_key(
        kb.vkCode,
        is_keydown,
        self_injected,
        ctx.manual_mode,
        state,
        ctrl_or_alt_or_win,
        shift,
    );
    if state == State::Typing || kb.vkCode == VK_G.0 as u32 {
        log::debug!(
            "hook: vk=0x{:02X} keydown={} self_injected={} (raw_injected={}, extra=0x{:X}) manual={} state={} mod={} shift={} action={:?}",
            kb.vkCode,
            is_keydown,
            self_injected,
            injected,
            kb.dwExtraInfo,
            ctx.manual_mode,
            state.name(),
            ctrl_or_alt_or_win,
            shift,
            action
        );
    }
    match action {
        ManualHookAction::SuppressTerminate => {
            let _ = ctx.tx.send(WorkerTask::TerminateManual);
            Some(LRESULT(1))
        }
        ManualHookAction::SuppressNextChar => {
            let _ = ctx.tx.send(WorkerTask::TypeNextChar);
            Some(LRESULT(1))
        }
        ManualHookAction::Suppress => Some(LRESULT(1)),
        ManualHookAction::Pass => None,
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hook_proc_inner(code, wparam, lparam)
    })) {
        Ok(res) => res,
        Err(_) => {
            log::error!("键盘钩子回调发生 panic，已回退放行");
            None
        }
    };
    match handled {
        Some(res) => res,
        None => CallNextHookEx(HHOOK(std::ptr::null_mut()), code, wparam, lparam),
    }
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
        log::info!("热键 Ctrl+Alt+G 已注册（manual_mode={manual_mode}）");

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
                classify_manual_key(vk, true, false, true, State::Typing, false, false),
                ManualHookAction::SuppressNextChar,
                "vk={vk}"
            );
        }
    }

    #[test]
    fn manual_mode_suppresses_escape() {
        assert_eq!(
            classify_manual_key(
                VK_ESCAPE.0 as u32,
                true,
                false,
                true,
                State::Typing,
                false,
                false
            ),
            ManualHookAction::SuppressTerminate
        );
    }

    #[test]
    fn enter_and_other_keys_pass_through() {
        for vk in [0x0D, 0x08, 0x27] {
            assert_eq!(
                classify_manual_key(vk, true, false, true, State::Typing, false, false),
                ManualHookAction::Pass,
                "vk={vk}"
            );
        }
    }

    #[test]
    fn injected_events_pass_through() {
        assert_eq!(
            classify_manual_key(
                VK_A.0 as u32,
                true,
                true,
                true,
                State::Typing,
                false,
                false
            ),
            ManualHookAction::Pass
        );
    }

    #[test]
    fn auto_mode_never_suppresses() {
        assert_eq!(
            classify_manual_key(
                VK_A.0 as u32,
                true,
                false,
                false,
                State::Typing,
                false,
                false
            ),
            ManualHookAction::Pass
        );
    }

    #[test]
    fn non_typing_state_never_suppresses() {
        for state in [State::Idle, State::Requesting, State::Ready, State::Error] {
            assert_eq!(
                classify_manual_key(VK_A.0 as u32, true, false, true, state, false, false),
                ManualHookAction::Pass,
                "state={}",
                state.name()
            );
        }
    }

    #[test]
    fn keyup_suppresses_az_and_escape_without_advancing() {
        for vk in [VK_A.0 as u32, VK_G.0 as u32, VK_Z.0 as u32, VK_ESCAPE.0 as u32] {
            assert_eq!(
                classify_manual_key(vk, false, false, true, State::Typing, false, false),
                ManualHookAction::Suppress,
                "vk={vk}"
            );
            assert_eq!(
                classify_manual_key(vk, false, false, true, State::Typing, false, true),
                ManualHookAction::Suppress,
                "shift vk={vk}"
            );
        }
        // 非 a-z/ESC 的 keyup（如 Enter）照常放行
        assert_eq!(
            classify_manual_key(0x0D, false, false, true, State::Typing, false, false),
            ManualHookAction::Pass
        );
        // 带 Ctrl/Alt/Win 的组合键 keyup 也放行，保证与 keydown 配对
        assert_eq!(
            classify_manual_key(VK_A.0 as u32, false, false, true, State::Typing, true, false),
            ManualHookAction::Pass
        );
    }

    #[test]
    fn modifier_shortcuts_pass_through() {
        for vk in [VK_A.0 as u32, 0x43, VK_Z.0 as u32, VK_ESCAPE.0 as u32] {
            assert_eq!(
                classify_manual_key(vk, true, false, true, State::Typing, true, false),
                ManualHookAction::Pass,
                "vk={vk}"
            );
            assert_eq!(
                classify_manual_key(vk, true, false, true, State::Typing, true, true),
                ManualHookAction::Pass,
                "ctrl+shift vk={vk}"
            );
        }
    }

    #[test]
    fn shift_only_az_is_suppressed_without_typing() {
        for vk in [VK_A.0 as u32, 0x4D, VK_Z.0 as u32] {
            assert_eq!(
                classify_manual_key(vk, true, false, true, State::Typing, false, true),
                ManualHookAction::Suppress,
                "vk={vk}"
            );
        }
        // 仅按 Shift+ESC 仍应终止手动输出
        assert_eq!(
            classify_manual_key(
                VK_ESCAPE.0 as u32,
                true,
                false,
                true,
                State::Typing,
                false,
                true
            ),
            ManualHookAction::SuppressTerminate
        );
    }

    #[test]
    fn hotkey_g_never_becomes_suppress_next_char() {
        assert!(is_physical_hotkey(VK_G.0 as u32, true, false, true, true));
        assert_eq!(
            classify_manual_key(VK_G.0 as u32, true, false, true, State::Typing, true, false),
            ManualHookAction::Pass
        );
    }

    #[test]
    fn self_injected_requires_flag_and_marker() {
        assert!(is_self_injected(LLKHF_INJECTED, SELF_INJECTED_EXTRA_INFO));
        assert!(!is_self_injected(0, SELF_INJECTED_EXTRA_INFO));
        assert!(!is_self_injected(LLKHF_INJECTED, 0));
        assert!(!is_self_injected(LLKHF_INJECTED, 0x1234));
    }

    #[test]
    fn external_injected_keys_still_work_for_hotkey_and_manual_typing() {
        let external = is_self_injected(LLKHF_INJECTED, 0);
        assert!(!external);
        assert!(is_physical_hotkey(
            VK_G.0 as u32,
            true,
            external,
            true,
            true
        ));
        assert_eq!(
            classify_manual_key(
                VK_A.0 as u32,
                true,
                external,
                true,
                State::Typing,
                false,
                false
            ),
            ManualHookAction::SuppressNextChar
        );
        assert_eq!(
            classify_manual_key(
                VK_ESCAPE.0 as u32,
                true,
                external,
                true,
                State::Typing,
                false,
                false
            ),
            ManualHookAction::SuppressTerminate
        );
    }
}
