//! 状态机 —— 对应 core.py 的 `State` / `StateMachine`。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    /// 空闲（灰色）—— 正在检测 API
    Idle,
    /// 请求中（黄色）—— 正在向 AI 请求答案
    Requesting,
    /// 已就绪（绿色）—— 系统就绪 / 答案已缓存
    Ready,
    /// 输出中（蓝色）—— 正在输出答案
    Typing,
    /// 错误（红色）—— API 检测 / 请求失败
    Error,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Idle => "IDLE",
            State::Requesting => "REQUESTING",
            State::Ready => "READY",
            State::Typing => "TYPING",
            State::Error => "ERROR",
        }
    }

    fn can_transition_to(self, target: State) -> bool {
        matches!(
            (self, target),
            (State::Idle, State::Ready)
                | (State::Idle, State::Error)
                | (State::Requesting, State::Ready)
                | (State::Requesting, State::Error)
                | (State::Ready, State::Requesting)
                | (State::Ready, State::Typing)
                | (State::Typing, State::Ready)
                | (State::Typing, State::Idle)
                | (State::Error, State::Idle)
                | (State::Error, State::Ready)
        )
    }
}

type Callback = Arc<dyn Fn(State) + Send + Sync>;

/// 线程安全的状态机。
pub struct StateMachine {
    /// 钩子要在同一次读取中区分代码输出和逐空待命，避免切换时吞错按键。
    state: Mutex<(State, bool)>,
    on_change: Mutex<Option<Callback>>,
    // 低两位分别表示面板打开、手动暂停；高位记录每次变更，防止两次轮询间快速开关。
    input_guard: AtomicU64,
    resume_sequence: AtomicU32,
}

pub(crate) const PANEL: u64 = 1;
pub(crate) const PAUSED: u64 = 2;

impl Default for StateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl StateMachine {
    pub fn new() -> Self {
        Self {
            state: Mutex::new((State::Idle, false)),
            on_change: Mutex::new(None),
            input_guard: AtomicU64::new(0),
            resume_sequence: AtomicU32::new(0),
        }
    }

    pub fn state(&self) -> State {
        self.snapshot().0
    }

    pub(crate) fn input_guard(&self) -> u64 {
        self.input_guard.load(Ordering::Acquire)
    }

    pub(crate) fn input_blocked(&self) -> bool {
        self.input_guard() & (PANEL | PAUSED) != 0
    }

    pub(crate) fn resume_sequence(&self) -> u32 {
        self.resume_sequence.load(Ordering::Acquire)
    }

    // 在允许接题前记下序号，避免把恢复后新复制的第一道题当成旧内容。
    fn mark_clipboard_baseline(&self) {
        #[cfg(windows)]
        self.resume_sequence.store(
            unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() },
            Ordering::Release,
        );
    }

    /// 与请求、打字的开始互斥，避免面板抢走正在输出的焦点。
    pub(crate) fn set_guard(&self, flag: u64, enabled: bool) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if enabled && matches!(state.0, State::Requesting | State::Typing) {
            return false;
        }
        let old = self.input_guard();
        let new = if enabled { old | flag } else { old & !flag };
        if old != new {
            if new & (PANEL | PAUSED) == 0 {
                self.mark_clipboard_baseline();
            }
            self.input_guard
                .store(new.wrapping_add(4), Ordering::Release);
        }
        true
    }

    pub(crate) fn snapshot(&self) -> (State, bool) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 尝试状态转换，成功返回 true。
    pub fn transition(&self, target: State) -> bool {
        self.transition_inner(None, target, false)
    }

    /// 仅当当前状态等于 `expected` 且迁移合法时执行状态转换，成功返回 true。
    pub fn transition_from(&self, expected: State, target: State) -> bool {
        self.transition_inner(Some(expected), target, false)
    }

    pub(crate) fn start_fill(&self) -> bool {
        self.transition_inner(Some(State::Ready), State::Typing, true)
    }

    fn transition_inner(&self, expected: Option<State>, target: State, filling: bool) -> bool {
        let result = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let from = guard.0;
            if expected.is_some_and(|exp| from != exp)
                || !from.can_transition_to(target)
                || (matches!(target, State::Requesting | State::Typing) && self.input_blocked())
            {
                Err(from)
            } else {
                *guard = (target, filling);
                Ok(())
            }
        };
        match result {
            Ok(()) => {
                log::debug!("State changed to {}", target.name());
                self.notify(target);
                true
            }
            Err(from) => {
                if let Some(exp) = expected {
                    if from != exp {
                        log::debug!(
                            "Skipped transition to {2}: expected {0}, found {1}",
                            exp.name(),
                            from.name(),
                            target.name()
                        );
                        return false;
                    }
                }
                log::debug!("Invalid transition: {} -> {}", from.name(), target.name());
                false
            }
        }
    }

    pub fn set_on_change(&self, callback: Option<Callback>) {
        *self.on_change.lock().unwrap_or_else(|e| e.into_inner()) = callback;
    }

    /// 强制回到 IDLE（灰色，重新检测）。
    pub fn force_reset(&self) {
        let old = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let old = guard.0;
            // 丢弃健康检查前暂存的旧题，避免重置后重新派发。
            self.mark_clipboard_baseline();
            self.input_guard.fetch_add(4, Ordering::Release);
            *guard = (State::Idle, false);
            old
        };
        log::info!("Forced reset: {} -> IDLE", old.name());
        self.notify(State::Idle);
    }

    fn notify(&self, state: State) {
        // 先克隆出 Arc 再释放锁，回调里即使再次访问状态机也不会死锁。
        let callback = self
            .on_change
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = callback {
            cb(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_and_pause_block_input_independently_without_interrupting_work() {
        let sm = StateMachine::new();
        assert!(sm.transition(State::Ready));
        assert!(sm.set_guard(PANEL, true));
        assert!(sm.set_guard(PAUSED, true));
        assert!(!sm.transition(State::Requesting));
        assert!(sm.set_guard(PANEL, false));
        assert!(!sm.start_fill());
        assert!(sm.set_guard(PAUSED, false));
        assert!(!sm.input_blocked());
        assert_ne!(sm.input_guard(), 0);
        assert!(sm.transition(State::Requesting));
        assert!(!sm.set_guard(PANEL, true));
        assert!(sm.transition(State::Ready));
        assert!(sm.transition(State::Typing));
        assert!(!sm.set_guard(PAUSED, true));
    }

    #[test]
    fn fill_mode_stays_scoped_to_one_typing_session() {
        let sm = StateMachine::new();
        assert!(!sm.start_fill());
        assert!(sm.transition(State::Ready));
        assert!(sm.start_fill());
        assert_eq!(sm.snapshot(), (State::Typing, true));
        assert!(sm.transition(State::Ready));
        assert!(sm.transition(State::Typing));
        assert_eq!(sm.snapshot(), (State::Typing, false));
        assert!(sm.transition(State::Ready));
        assert!(sm.start_fill());
        sm.force_reset();
        assert_eq!(sm.snapshot(), (State::Idle, false));
    }

    #[test]
    fn idle_to_ready() {
        let sm = StateMachine::new();
        assert_eq!(sm.state(), State::Idle);
        assert!(sm.transition(State::Ready));
        assert_eq!(sm.state(), State::Ready);
    }

    #[test]
    fn idle_to_error() {
        let sm = StateMachine::new();
        assert!(sm.transition(State::Error));
    }

    #[test]
    fn error_to_idle() {
        let sm = StateMachine::new();
        sm.transition(State::Error);
        assert!(sm.transition(State::Idle));
    }

    #[test]
    fn error_to_ready_after_health_recovers() {
        // 请求失败进入 ERROR 后，健康检测成功应能直接恢复 READY，
        // 否则状态机会永远停在红色。
        let sm = StateMachine::new();
        sm.transition(State::Error);
        assert!(sm.transition(State::Ready));
        assert_eq!(sm.state(), State::Ready);
    }

    #[test]
    fn requesting_to_ready() {
        let sm = StateMachine::new();
        sm.transition(State::Ready);
        sm.transition(State::Requesting);
        assert!(sm.transition(State::Ready));
    }

    #[test]
    fn ready_to_requesting() {
        let sm = StateMachine::new();
        sm.transition(State::Ready);
        assert!(sm.transition(State::Requesting));
    }

    #[test]
    fn ready_to_typing() {
        let sm = StateMachine::new();
        sm.transition(State::Ready);
        assert!(sm.transition(State::Typing));
    }

    #[test]
    fn typing_to_ready() {
        let sm = StateMachine::new();
        sm.transition(State::Ready);
        sm.transition(State::Typing);
        assert!(sm.transition(State::Ready));
    }

    #[test]
    fn typing_to_idle() {
        // 输出中再次按热键：终止输出，直接回到空闲（随后由健康检测拉回就绪）。
        let sm = StateMachine::new();
        sm.transition(State::Ready);
        sm.transition(State::Typing);
        assert!(sm.transition(State::Idle));
        assert_eq!(sm.state(), State::Idle);
    }

    #[test]
    fn idle_cannot_requesting() {
        let sm = StateMachine::new();
        assert!(!sm.transition(State::Requesting));
        assert_eq!(sm.state(), State::Idle);
    }

    #[test]
    fn requesting_to_error() {
        let sm = StateMachine::new();
        sm.transition(State::Ready);
        sm.transition(State::Requesting);
        assert!(sm.transition(State::Error));
    }

    #[test]
    fn force_reset_to_idle() {
        let sm = StateMachine::new();
        sm.transition(State::Error);
        sm.force_reset();
        assert_eq!(sm.state(), State::Idle);
    }

    #[test]
    fn on_change_callback() {
        let changes = Arc::new(Mutex::new(Vec::new()));
        let sink = changes.clone();
        let sm = StateMachine::new();
        sm.set_on_change(Some(Arc::new(move |s| sink.lock().unwrap().push(s))));
        sm.transition(State::Ready);
        sm.transition(State::Requesting);
        assert_eq!(
            *changes.lock().unwrap(),
            vec![State::Ready, State::Requesting]
        );
    }

    #[test]
    fn transition_from_succeeds_when_expected_and_valid() {
        let sm = StateMachine::new();
        assert!(sm.transition_from(State::Idle, State::Ready));
        assert_eq!(sm.state(), State::Ready);
    }

    #[test]
    fn transition_from_fails_when_expected_mismatches() {
        let sm = StateMachine::new();
        assert!(!sm.transition_from(State::Error, State::Ready));
        assert_eq!(sm.state(), State::Idle);
    }

    #[test]
    fn transition_from_fails_when_transition_invalid() {
        let sm = StateMachine::new();
        assert!(!sm.transition_from(State::Idle, State::Requesting));
        assert_eq!(sm.state(), State::Idle);
    }
}
