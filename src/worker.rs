//! 业务工作线程 —— 对应 main.py 的 `Worker`。
//!
//! 线程模型与原版行为等价：
//!   - Worker 循环只处理轻量任务；
//!   - HTTP 请求与自动输出各自在独立线程执行；
//!   - 强制重置递增 epoch，令在途请求/输出作废，且不会阻塞新请求。

use crate::answer::{parse_answer, Answer, AnswerKind, FillQuestion};
use crate::config::Config;
use crate::question_client::QuestionClient;
use crate::state::{State, StateMachine};
use crate::tasks::{TrayCmd, WorkerTask};
use crate::typer::{
    prepare_output_text, restore_layout, switch_to_english_layout, SavedLayout, Typer,
};
use crossbeam_channel::{Receiver, Sender};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

#[derive(Default)]
struct WorkerState {
    cached_answer: String,
    answer: Option<Answer>,
    manual_chars: Vec<char>,
    manual_idx: usize,
    manual_active: bool,
    manual_layout: Option<SavedLayout>,
}

fn clear_all_ws(ws: &mut WorkerState) -> Option<SavedLayout> {
    ws.cached_answer.clear();
    ws.answer = None;
    ws.manual_chars.clear();
    ws.manual_idx = 0;
    ws.manual_active = false;
    ws.manual_layout.take()
}

pub struct Shared {
    pub config: Config,
    pub sm: Arc<StateMachine>,
    pub tray: Sender<TrayCmd>,
    pub client: Arc<QuestionClient>,
    pub typer: Typer,
    pub last_clip: Arc<Mutex<String>>,
    pub running: Arc<AtomicBool>,
    pub restart: AtomicBool,
    pub main_tid: AtomicU32,
    capture: Box<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>,
    epoch: AtomicU64,
    /// 串行化「epoch 变更（重置/终止/退出）」与「状态迁移 / 答案写入」，避免竞态写歪状态。
    control: Mutex<()>,
    ws: Mutex<WorkerState>,
}

impl Shared {
    pub fn new(
        config: Config,
        sm: Arc<StateMachine>,
        tray: Sender<TrayCmd>,
        client: Arc<QuestionClient>,
        last_clip: Arc<Mutex<String>>,
        running: Arc<AtomicBool>,
    ) -> Self {
        let typer = Typer::new(config.clone());
        Self {
            config,
            sm,
            tray,
            client,
            typer,
            last_clip,
            running,
            restart: AtomicBool::new(false),
            main_tid: AtomicU32::new(0),
            capture: Box::new(crate::screenshot::capture_primary_png),
            epoch: AtomicU64::new(0),
            control: Mutex::new(()),
            ws: Mutex::new(WorkerState::default()),
        }
    }

    /// 替换截图函数（用于离线集成测试）。
    pub fn with_screen_capture(
        mut self,
        f: impl Fn() -> Result<Vec<u8>, String> + Send + Sync + 'static,
    ) -> Self {
        self.capture = Box::new(f);
        self
    }

    fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    fn epoch_unchanged(&self, epoch: u64) -> bool {
        self.current_epoch() == epoch
    }

    fn with_epoch<R>(&self, epoch: u64, f: impl FnOnce() -> R) -> Option<R> {
        let _guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if !self.epoch_unchanged(epoch) {
            return None;
        }
        Some(f())
    }

    fn lock_ws(&self) -> std::sync::MutexGuard<'_, WorkerState> {
        self.ws.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear_answers(&self) {
        let mut ws = self.lock_ws();
        ws.cached_answer.clear();
        ws.answer = None;
    }

    /// 当前缓存答案正文（测试 / 观测用）。
    pub fn cached_answer(&self) -> String {
        self.lock_ws().cached_answer.clone()
    }

    /// 当前带类型答案（测试 / 观测用）。
    pub fn answer(&self) -> Option<Answer> {
        self.lock_ws().answer.clone()
    }

    /// 往剪贴板写入程序标记，并同步监听线程的「已见内容」。
    ///
    /// 标记的作用：把「上一次复制的内容」从比较基线里挤掉，这样用户随后
    /// 复制同一道题也会被识别为变化（重新抽卡），启动前复制的内容也不会
    /// 被当作新复制动作。
    pub fn write_clipboard_marker(&self, moment: &str) {
        // 标记只服务于剪贴板监听；监听关闭时不要动用户的剪贴板。
        if !self.config.clipboard_watch_enabled {
            return;
        }
        match crate::clipboard::write_marker(&self.last_clip) {
            Ok(text) => log::debug!(
                "Wrote clipboard marker after {moment} ({} characters)",
                text.chars().count()
            ),
            Err(_) => log::warn!("Failed to write clipboard marker after {moment}"),
        }
    }

    // -----------------------------------------------------------------------
    // 业务动作
    // -----------------------------------------------------------------------

    pub fn do_request(self: &Arc<Self>, text: String) {
        self.start_request(move |this, epoch| this.request_and_apply(epoch, text));
    }

    /// 剪贴板监听先判定题型，确认后再请求答案。
    pub fn auto_check(self: &Arc<Self>, text: String) {
        self.start_request(move |this, epoch| {
            log::info!(
                "Classifying clipboard text ({} characters)",
                text.chars().count()
            );
            this.run_auto_check(epoch, text);
        });
    }

    /// 从主屏提取题目，不通过剪贴板传递截图或识别结果。
    pub fn ocr_request(self: &Arc<Self>) {
        if self.config.ocr_enabled {
            self.start_request(Self::run_ocr);
        }
    }

    /// 在 Worker 消费任务时再次检查就绪状态，统一清理旧答案并启动可重置的请求。
    fn start_request(self: &Arc<Self>, run: impl FnOnce(&Arc<Self>, u64) + Send + 'static) {
        let epoch = {
            let _guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
            if !self.sm.transition_from(State::Ready, State::Requesting) {
                return;
            }
            self.clear_answers();
            let _ = self.tray.send(TrayCmd::SetAnswer(None));
            let _ = self.tray.send(TrayCmd::SetState(State::Requesting));
            self.current_epoch()
        };

        let this = Arc::clone(self);
        std::thread::spawn(move || {
            if !this.epoch_unchanged(epoch) {
                return;
            }
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&this, epoch))).is_err()
            {
                this.fail_request(
                    epoch,
                    "Request thread panicked",
                    "内部错误：请求线程异常退出",
                );
            }
        });
    }

    fn run_ocr(self: &Arc<Self>, epoch: u64) {
        log::info!("Starting screenshot OCR");
        let png = match (self.capture)() {
            Ok(bytes) => bytes,
            Err(e) => {
                self.fail_request(
                    epoch,
                    "Screenshot capture failed",
                    &format!("截屏失败: {e}"),
                );
                return;
            }
        };
        if !self.epoch_unchanged(epoch) {
            log::info!("Screenshot OCR cancelled by reset");
            return;
        }

        let result = self.client.ocr_image(&png);
        drop(png);
        let ocr_text = match result {
            Ok(text) => text,
            Err(e) => {
                self.fail_request(
                    epoch,
                    &format!("OCR failed: {}", crate::logging::api_diagnostic(&e)),
                    &e,
                );
                return;
            }
        };
        if ocr_text.trim().is_empty() {
            self.reject_request(epoch, "OCR returned no text", "OCR 未识别到文字");
            return;
        }
        if !self.epoch_unchanged(epoch) {
            log::info!("Screenshot OCR cancelled by reset");
            return;
        }

        match self.client.extract_question(&ocr_text) {
            Ok(Some(question)) => {
                if self
                    .with_epoch(epoch, || {
                        log::info!(
                            "Extracted question ({} characters), requesting answer",
                            question.chars().count()
                        );
                    })
                    .is_none()
                {
                    log::info!("Screenshot OCR cancelled by reset");
                    return;
                }
                self.request_and_apply(epoch, question);
            }
            Ok(None) => {
                self.reject_request(
                    epoch,
                    "no question detected on screen",
                    "屏幕上未识别到题目",
                );
            }
            Err(e) => {
                self.fail_request(
                    epoch,
                    &format!(
                        "Question extraction failed: {}",
                        crate::logging::api_diagnostic(&e)
                    ),
                    &e,
                );
            }
        }
    }

    fn run_auto_check(self: &Arc<Self>, epoch: u64, text: String) {
        match self.client.classify(&text) {
            Ok(class) if class.should_answer() => {
                if self
                    .with_epoch(epoch, || {
                        log::info!("Detected {}, requesting answer", class.name());
                    })
                    .is_none()
                {
                    log::info!("Classification cancelled by reset");
                    return;
                }
                self.request_and_apply(epoch, text);
            }
            Ok(class) => {
                if FillQuestion::detect(&text).is_some() {
                    self.reject_request(
                        epoch,
                        "no blank placeholders found",
                        "未找到空位，请复制带有占位符的完整题目",
                    );
                    return;
                }
                self.with_epoch(epoch, || {
                    log::info!("Skipping {} question", class.name());
                    if self.sm.transition_from(State::Requesting, State::Ready) {
                        let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    }
                });
            }
            Err(e) => {
                self.with_epoch(epoch, || {
                    log::warn!(
                        "Classification failed: {}",
                        crate::logging::api_diagnostic(&e)
                    );
                    if self.sm.transition_from(State::Requesting, State::Ready) {
                        let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    }
                });
            }
        }
    }

    fn reject_request(&self, epoch: u64, diagnostic: &str, reason: &str) {
        self.with_epoch(epoch, || {
            log::warn!("Input rejected: {diagnostic}");
            if self.sm.transition_from(State::Requesting, State::Ready) {
                let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                let _ = self.tray.send(TrayCmd::SetError(Some(reason.into())));
            }
        });
    }

    fn request_and_apply(self: &Arc<Self>, epoch: u64, text: String) {
        if crate::clipboard::is_marker(&text) {
            // 标记是程序自己写的，不是题目：不要把它送给模型。
            log::warn!("Skipping clipboard marker");
            self.with_epoch(epoch, || {
                if self.sm.transition_from(State::Requesting, State::Ready) {
                    let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                }
            });
            return;
        }

        if text.trim().is_empty() {
            self.fail_request(epoch, "Empty clipboard input", "剪贴板为空或无有效内容");
            return;
        }

        let raw = match self.client.ask(&text) {
            Ok(raw) => raw,
            Err(e) => {
                self.fail_request(
                    epoch,
                    &format!(
                        "Answer request failed: {}",
                        crate::logging::api_diagnostic(&e)
                    ),
                    &e,
                );
                return;
            }
        };

        // 请求期间被强制重置：丢弃这次结果，不要覆盖 IDLE / 残留答案
        if !self.epoch_unchanged(epoch) {
            log::info!("Discarding response after reset");
            return;
        }
        if raw.is_empty() {
            self.fail_request(epoch, "Empty model response", "AI 返回空内容");
            return;
        }

        match parse_answer(&raw, &text) {
            None => {
                // 协议不匹配时保持就绪，不打字，可重新复制或截屏重试。
                if let Some(fill) = FillQuestion::detect(&text) {
                    let count = fill.count();
                    let reason = if count == 0 {
                        "未找到空位，请复制带有占位符的完整题目".to_owned()
                    } else {
                        format!("未取得 {count} 空的有效答案，请连同题干重新复制或截屏")
                    };
                    self.reject_request(epoch, "missing or invalid blank answers", &reason);
                    return;
                }
                self.with_epoch(epoch, || {
                    self.clear_answers();
                    let _ = self.tray.send(TrayCmd::SetAnswer(None));
                    if self.sm.transition_from(State::Requesting, State::Ready) {
                        let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    }
                    log::warn!("No usable answer in response");
                });
            }
            Some(answer) => {
                let is_code = answer.kind == AnswerKind::Code;
                let applied = self.with_epoch(epoch, || {
                    {
                        let mut ws = self.lock_ws();
                        ws.cached_answer = answer.text.clone();
                        ws.answer = Some(answer.clone());
                    }
                    let _ = self.tray.send(TrayCmd::SetAnswer(Some(answer.clone())));
                    if !self.sm.transition_from(State::Requesting, State::Ready) {
                        return false;
                    }
                    let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    if answer.kind == AnswerKind::Fill {
                        return self.start_fill_locked(answer.blanks.len());
                    }
                    log::info!(
                        "Answer ready (type={}, {} characters)",
                        answer.kind.name(),
                        answer.text.chars().count()
                    );
                    true
                });

                // 新行为：程序题答案就绪后直接开始模拟输出，无需再按热键确认；
                // 不想输入时按热键终止（TYPING -> IDLE）。
                if applied == Some(true) && is_code {
                    log::info!("Starting code output");
                    self.start_output(epoch);
                }
            }
        }
    }

    fn fail_request(&self, epoch: u64, diagnostic: &str, message: &str) {
        let handled = self.with_epoch(epoch, || {
            log::error!("{diagnostic}");
            self.clear_answers();
            let _ = self.tray.send(TrayCmd::SetAnswer(None));
            if self.sm.transition_from(State::Requesting, State::Error) {
                let _ = self.tray.send(TrayCmd::SetError(Some(message.to_string())));
                let _ = self.tray.send(TrayCmd::SetState(State::Error));
            }
        });
        if handled.is_none() {
            log::info!("Ignoring request failure after reset");
        }
    }

    /// 按 `typing_mode` 开始模拟输出（auto = 立即逐字输出，manual = 逐字待命）。
    fn start_output(self: &Arc<Self>, epoch: u64) {
        if self.config.typing_mode == "manual" {
            self.start_manual(epoch);
        } else {
            self.do_type(epoch);
        }
    }

    fn wait_before_typing(&self, epoch: u64, total: Duration) -> bool {
        let deadline = std::time::Instant::now() + total;
        loop {
            if !self.epoch_unchanged(epoch) || !self.running.load(Ordering::SeqCst) {
                return false;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return self.epoch_unchanged(epoch) && self.running.load(Ordering::SeqCst);
            }
            let remaining = deadline - now;
            std::thread::sleep(remaining.min(Duration::from_millis(100)));
        }
    }

    pub fn do_type(self: &Arc<Self>, epoch: u64) {
        let started = self
            .with_epoch(epoch, || {
                if !self.sm.transition_from(State::Ready, State::Typing) {
                    return false;
                }
                let _ = self.tray.send(TrayCmd::SetState(State::Typing));
                true
            })
            .unwrap_or(false);
        if !started {
            return;
        }

        let this = Arc::clone(self);
        std::thread::spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                this.run_auto_type(epoch);
            }))
            .is_err()
            {
                log::error!("Typing thread panicked, returning to idle");
                this.with_epoch(epoch, || {
                    this.clear_answers();
                    let _ = this.tray.send(TrayCmd::SetAnswer(None));
                    if this.sm.transition_from(State::Typing, State::Idle) {
                        let _ = this.tray.send(TrayCmd::SetState(State::Idle));
                    }
                });
            }
        });
    }

    fn run_auto_type(self: &Arc<Self>, epoch: u64) {
        // 给输入法/焦点切换留出 2 秒缓冲，避免首字符丢失
        log::info!("Typing starts in 2 seconds");
        if !self.wait_before_typing(epoch, Duration::from_secs(2)) {
            log::info!("Typing cancelled by reset");
            return;
        }

        let text = { self.lock_ws().cached_answer.clone() };
        if text.is_empty() {
            log::warn!("No cached answer to type");
        } else {
            let shared = Arc::clone(self);
            let finished = self.typer.type_text(&text, &|| {
                !shared.epoch_unchanged(epoch) || !shared.running.load(Ordering::SeqCst)
            });
            if !finished {
                log::info!("Typing interrupted");
            }
        }

        let finished_cleanly = self
            .with_epoch(epoch, || {
                self.clear_answers();
                let _ = self.tray.send(TrayCmd::SetAnswer(None));
                if self.sm.transition_from(State::Typing, State::Ready) {
                    let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    log::info!("Typing completed");
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if finished_cleanly {
            self.write_clipboard_marker("typing");
        }
    }

    pub fn start_manual(&self, epoch: u64) {
        self.with_epoch(epoch, || {
            let text = { self.lock_ws().cached_answer.clone() };
            let text = prepare_output_text(&self.config, &text);
            if text.is_empty() {
                log::warn!("Cannot start manual typing without a cached answer");
                return;
            }
            if !self.sm.transition_from(State::Ready, State::Typing) {
                return;
            }
            let _ = self.tray.send(TrayCmd::SetState(State::Typing));
            let saved_layout = switch_to_english_layout();
            let chars: Vec<char> = text.chars().collect();
            let prev_layout = {
                let mut ws = self.lock_ws();
                ws.manual_chars = chars;
                ws.manual_idx = 0;
                ws.manual_active = true;
                std::mem::replace(&mut ws.manual_layout, saved_layout)
            };
            if let Some(prev) = prev_layout {
                restore_layout(prev);
            }
            log::info!("Manual typing started");
        });
    }

    pub fn type_next_char(&self) {
        let next = {
            let mut ws = self.lock_ws();
            if !ws.manual_active || ws.manual_chars.is_empty() {
                return;
            }
            let mut idx = ws.manual_idx;
            let next = advance_manual(&ws.manual_chars, &mut idx);
            ws.manual_idx = idx;
            next
        };

        match next {
            None => self.terminate_manual(),
            Some(ch) => {
                if !self.typer.type_char(ch) {
                    log::error!("Manual key injection failed. Check target window privileges");
                    self.terminate_manual();
                    return;
                }
                let done = {
                    let ws = self.lock_ws();
                    ws.manual_idx >= ws.manual_chars.len()
                };
                if done {
                    self.terminate_manual();
                }
            }
        }
    }

    /// 持有 control 时调用。任何打字模式都只进入待命，不切输入法或自动输出。
    fn start_fill_locked(&self, total: usize) -> bool {
        if !self.sm.start_fill() {
            self.clear_answers();
            let _ = self.tray.send(TrayCmd::SetAnswer(None));
            return false;
        }
        let mut ws = self.lock_ws();
        ws.manual_active = true;
        ws.manual_idx = 0;
        let _ = self.tray.send(TrayCmd::SetState(State::Typing));
        let _ = self.tray.send(TrayCmd::FillProgress {
            total,
            remaining: total,
        });
        log::info!("Ready to fill {total} blanks");
        true
    }

    /// 一次按键只向当前焦点发送一空。发送失败时停止，避免后续答案错位。
    fn type_next_blank(&self, send: impl FnOnce(&str) -> bool) {
        let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if !self.sm.snapshot().1 {
            return;
        }
        let mut ws = self.lock_ws();
        let Some(answer) = &ws.answer else { return };
        let Some(blank) = answer.blanks.get(ws.manual_idx) else {
            return;
        };
        let total = answer.blanks.len();
        if send(blank) {
            ws.manual_idx += 1;
            let remaining = total - ws.manual_idx;
            let _ = self.tray.send(TrayCmd::FillProgress { total, remaining });
            if remaining > 0 {
                return;
            }
        } else {
            log::error!("Key injection failed while filling a blank. Output stopped");
        }
        drop(ws);
        self.finish_manual(guard);
    }

    pub fn terminate_manual(&self) {
        let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        self.finish_manual(guard);
    }

    fn finish_manual(&self, guard: std::sync::MutexGuard<'_, ()>) {
        let saved_layout = {
            let mut ws = self.lock_ws();
            if !ws.manual_active {
                return;
            }
            clear_all_ws(&mut ws)
        };
        let _ = self.tray.send(TrayCmd::SetAnswer(None));
        let transitioned = self.sm.transition_from(State::Typing, State::Ready);
        if transitioned {
            let _ = self.tray.send(TrayCmd::SetState(State::Ready));
            log::info!("Manual typing finished");
        }
        drop(guard);
        if let Some(saved) = saved_layout {
            restore_layout(saved);
        }
        if transitioned {
            self.write_clipboard_marker("manual typing");
        }
    }

    pub fn force_reset(&self) {
        let saved_layout = {
            let _guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
            self.epoch.fetch_add(1, Ordering::SeqCst);
            let saved_layout = {
                let mut ws = self.lock_ws();
                clear_all_ws(&mut ws)
            };
            let _ = self.tray.send(TrayCmd::SetAnswer(None));
            self.sm.force_reset();
            let _ = self.tray.send(TrayCmd::SetState(State::Idle));
            saved_layout
        };
        if let Some(saved) = saved_layout {
            restore_layout(saved);
        }
        self.write_clipboard_marker("reset");
    }

    /// 退出：停止所有后台循环，并让主线程的消息循环退出。
    pub fn shutdown(&self) {
        let saved_layout = {
            let _guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
            self.running.store(false, Ordering::SeqCst);
            self.epoch.fetch_add(1, Ordering::SeqCst);
            let saved_layout = {
                let mut ws = self.lock_ws();
                clear_all_ws(&mut ws)
            };
            self.sm.force_reset();
            saved_layout
        };
        if let Some(saved) = saved_layout {
            restore_layout(saved);
        }
        let _ = self.tray.send(TrayCmd::Stop);
        let tid = self.main_tid.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                if let Err(e) = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) {
                    log::warn!("Failed to send WM_QUIT to main thread ({:?})", e.code());
                }
            }
        }
    }
}

/// Worker 主循环。
pub fn run(shared: Arc<Shared>, rx: Receiver<WorkerTask>) {
    while let Ok(task) = rx.recv() {
        match task {
            WorkerTask::OcrCapture => shared.ocr_request(),
            WorkerTask::Request(text) => shared.do_request(text),
            WorkerTask::AutoCheck(text) => shared.auto_check(text),
            WorkerTask::TypeNextChar => shared.type_next_char(),
            WorkerTask::TypeNextBlank => {
                shared.type_next_blank(|text| shared.typer.type_blank(text))
            }
            WorkerTask::TerminateManual => shared.terminate_manual(),
            WorkerTask::ForceReset => shared.force_reset(),
            WorkerTask::Restart | WorkerTask::Quit => {
                shared
                    .restart
                    .store(matches!(task, WorkerTask::Restart), Ordering::Release);
                shared.shutdown();
                break;
            }
        }
    }
    log::info!("Worker stopped");
}

/// 纯逻辑：手动模式取下一个字符。
pub fn advance_manual(chars: &[char], idx: &mut usize) -> Option<char> {
    if *idx >= chars.len() {
        return None;
    }
    let ch = chars[*idx];
    *idx += 1;
    Some(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filling_worker() -> (Shared, Receiver<TrayCmd>) {
        let config = Config {
            clipboard_watch_enabled: false,
            ..Config::default()
        };
        let sm = Arc::new(StateMachine::new());
        assert!(sm.transition(State::Ready));
        let (tx, rx) = crossbeam_channel::unbounded();
        let shared = Shared::new(
            config.clone(),
            sm,
            tx,
            Arc::new(QuestionClient::new(config)),
            Arc::new(Mutex::new(String::new())),
            Arc::new(AtomicBool::new(true)),
        );
        shared.with_epoch(0, || {
            shared.lock_ws().answer = parse_answer("[[FILL]]\n[\" {x} \",\"int &\"]", "f(@@, @@);");
            assert!(shared.start_fill_locked(2));
        });
        (shared, rx)
    }

    #[test]
    fn restart_and_quit_both_stop_output_but_only_restart_relaunches() {
        for (task, restart) in [(WorkerTask::Restart, true), (WorkerTask::Quit, false)] {
            let (shared, tray) = filling_worker();
            let shared = Arc::new(shared);
            let (tx, rx) = crossbeam_channel::unbounded();
            tx.send(task).unwrap();
            drop(tx);
            run(shared.clone(), rx);

            assert_eq!(shared.restart.load(Ordering::Acquire), restart);
            assert!(!shared.running.load(Ordering::SeqCst));
            assert_eq!(shared.sm.snapshot(), (State::Idle, false));
            assert!(shared.answer().is_none());
            assert!(matches!(tray.try_iter().last(), Some(TrayCmd::Stop)));
        }
    }

    #[test]
    fn each_press_delivers_exactly_one_blank_and_finishes_once() {
        let (shared, rx) = filling_worker();
        let mut sent = Vec::new();
        for (idx, expected) in [" {x} ", "int &"].iter().enumerate() {
            assert_eq!(shared.sm.snapshot(), (State::Typing, true));
            shared.type_next_char();
            shared.type_next_blank(|text| {
                sent.push(text.to_owned());
                true
            });
            assert_eq!(sent.len(), idx + 1);
            assert_eq!(&sent[idx], expected);
        }
        assert_eq!(shared.sm.snapshot(), (State::Ready, false));
        assert!(shared.answer().is_none());
        shared.type_next_blank(|_| panic!("不能在末空后再次输出"));
        let progress: Vec<_> = rx
            .try_iter()
            .filter_map(|cmd| match cmd {
                TrayCmd::FillProgress { total, remaining } => Some((total, remaining)),
                _ => None,
            })
            .collect();
        assert_eq!(progress, [(2, 2), (2, 1), (2, 0)]);
    }

    #[test]
    fn cancelled_or_failed_fill_discards_all_remaining_blanks() {
        for end in [State::Idle, State::Ready] {
            let (shared, _rx) = filling_worker();
            if end == State::Idle {
                shared.type_next_blank(|_| true);
                shared.force_reset();
            } else {
                shared.type_next_blank(|_| false);
            }
            assert_eq!(shared.sm.snapshot(), (end, false));
            assert!(shared.answer().is_none());
            shared.type_next_blank(|_| panic!("终止后残留了答案"));
        }
    }

    #[test]
    fn advance_manual_returns_chars_in_order() {
        let chars: Vec<char> = "abc".chars().collect();
        let mut idx = 0;
        assert_eq!(advance_manual(&chars, &mut idx), Some('a'));
        assert_eq!(idx, 1);
        assert_eq!(advance_manual(&chars, &mut idx), Some('b'));
        assert_eq!(advance_manual(&chars, &mut idx), Some('c'));
        assert_eq!(idx, 3);
        assert_eq!(advance_manual(&chars, &mut idx), None);
        assert_eq!(idx, 3);
    }

    #[test]
    fn advance_manual_handles_multibyte() {
        let chars: Vec<char> = "中a".chars().collect();
        let mut idx = 0;
        assert_eq!(advance_manual(&chars, &mut idx), Some('中'));
        assert_eq!(advance_manual(&chars, &mut idx), Some('a'));
        assert_eq!(advance_manual(&chars, &mut idx), None);
    }
}
