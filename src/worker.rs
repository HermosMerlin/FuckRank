//! 业务工作线程 —— 对应 main.py 的 `Worker`。
//!
//! 线程模型与原版行为等价：
//!   - Worker 循环只处理轻量任务；
//!   - HTTP 请求与自动输出各自在独立线程执行；
//!   - 强制重置递增 epoch，令在途请求/输出作废，且不会阻塞新请求。

use crate::answer::{parse_answer, Answer, AnswerKind, FillQuestion};
use crate::clipboard::{paste_with_retry, PasteError};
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
            Ok(text) => log::info!(
                "已写入剪贴板标记（{moment}，{} 字符）",
                text.chars().count()
            ),
            Err(e) => log::warn!("写入剪贴板标记失败（{moment}）: {e}"),
        }
    }

    // -----------------------------------------------------------------------
    // 业务动作
    // -----------------------------------------------------------------------

    pub fn handle_hotkey(self: &Arc<Self>) {
        let (epoch, kind, has_cached) = {
            let _guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
            let ws = self.lock_ws();
            (
                self.current_epoch(),
                ws.answer.as_ref().map(|a| a.kind),
                !ws.cached_answer.is_empty(),
            )
        };
        match hotkey_action(self.sm.state(), kind, has_cached, &self.config.typing_mode) {
            HotkeyAction::Request => self.do_request(None),
            HotkeyAction::StartManual => self.start_manual(epoch),
            HotkeyAction::AutoType => self.do_type(epoch),
            HotkeyAction::AbortTyping => self.abort_typing(),
            HotkeyAction::Ignore => log::debug!("当前 {}，忽略热键", self.sm.state().name()),
        }
    }

    pub fn do_request(self: &Arc<Self>, text: Option<String>) {
        let epoch = {
            let _guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
            if !self.sm.transition(State::Requesting) {
                return;
            }
            // 清空旧答案，避免请求期间残留上一题的选择/判断行
            self.clear_answers();
            let _ = self.tray.send(TrayCmd::SetAnswer(None));
            let _ = self.tray.send(TrayCmd::SetState(State::Requesting));
            self.current_epoch()
        };

        let this = Arc::clone(self);
        std::thread::spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                this.request_and_apply(epoch, text);
            }))
            .is_err()
            {
                this.fail_request(epoch, "内部错误：请求线程异常退出");
            }
        });
    }

    /// 新增：剪贴板监听触发的自动检查。
    ///
    /// 先进入 REQUESTING（托盘立刻变黄），再在独立线程里判定题型；
    /// 判定通过后复用 `request_and_apply` 生成答案，否则回到 READY。
    pub fn auto_check(self: &Arc<Self>, text: String) {
        let cur_state = self.sm.state();
        if cur_state != State::Ready {
            log::info!(
                "自动检查：当前状态 {}，跳过（{} 字符）",
                cur_state.name(),
                text.chars().count()
            );
            return;
        }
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
        log::info!(
            "自动检查剪贴板（{} 字符），正在判定题型",
            text.chars().count()
        );

        let this = Arc::clone(self);
        std::thread::spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                this.run_auto_check(epoch, text);
            }))
            .is_err()
            {
                this.fail_request(epoch, "内部错误：请求线程异常退出");
            }
        });
    }

    /// 新增：Ctrl+Shift+V 触发的截屏 OCR 识题流程。
    ///
    /// 全程不读也不写剪贴板：截图 → DeepSeek OCR → 提取题目 → `request_and_apply`。
    pub fn ocr_request(self: &Arc<Self>) {
        let cur_state = self.sm.state();
        if cur_state != State::Ready {
            log::info!("截屏 OCR：当前状态 {}，忽略", cur_state.name());
            return;
        }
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
        log::info!("已触发截屏 OCR 识题");

        let this = Arc::clone(self);
        std::thread::spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                this.run_ocr(epoch);
            }))
            .is_err()
            {
                this.fail_request(epoch, "内部错误：请求线程异常退出");
            }
        });
    }

    fn run_ocr(self: &Arc<Self>, epoch: u64) {
        let png = match (self.capture)() {
            Ok(bytes) => bytes,
            Err(e) => {
                self.fail_request(epoch, &format!("截屏失败: {e}"));
                return;
            }
        };
        if !self.epoch_unchanged(epoch) {
            log::info!("截屏 OCR 已被强制重置取消");
            return;
        }

        let ocr_text = match self.client.ocr_image(&png) {
            Ok(text) => text,
            Err(e) => {
                self.fail_request(epoch, &e);
                return;
            }
        };
        if ocr_text.trim().is_empty() {
            self.reject_fill(epoch, "OCR 未识别到文字");
            return;
        }
        if !self.epoch_unchanged(epoch) {
            log::info!("截屏 OCR 已被强制重置取消");
            return;
        }

        match self.client.extract_question(&ocr_text) {
            Ok(Some(question)) => {
                if self
                    .with_epoch(epoch, || {
                        log::info!(
                            "已从屏幕提取题目（{} 字符），开始生成答案",
                            question.chars().count()
                        );
                    })
                    .is_none()
                {
                    log::info!("截屏 OCR 已被强制重置取消");
                    return;
                }
                self.request_and_apply(epoch, Some(question));
            }
            Ok(None) => {
                self.reject_fill(epoch, "屏幕上未识别到题目");
            }
            Err(e) => {
                self.fail_request(epoch, &e);
            }
        }
    }

    fn run_auto_check(self: &Arc<Self>, epoch: u64, text: String) {
        match self.client.classify(&text) {
            Ok(class) if class.should_answer() => {
                if self
                    .with_epoch(epoch, || {
                        log::info!("题目判定为 {}，开始生成答案", class.name());
                    })
                    .is_none()
                {
                    log::info!("自动检查已被强制重置取消");
                    return;
                }
                self.request_and_apply(epoch, Some(text));
            }
            Ok(class) => {
                if FillQuestion::detect(&text).is_some() {
                    self.reject_fill(epoch, "未找到空位，请复制带有占位符的完整题目");
                    return;
                }
                self.with_epoch(epoch, || {
                    log::info!("题目判定为 {}，不生成答案；回到就绪", class.name());
                    if self.sm.transition_from(State::Requesting, State::Ready) {
                        let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    }
                });
            }
            Err(e) => {
                self.with_epoch(epoch, || {
                    log::warn!("题目判定失败: {e}；回到就绪，可重新复制题目重试");
                    if self.sm.transition_from(State::Requesting, State::Ready) {
                        let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    }
                });
            }
        }
    }

    fn reject_fill(&self, epoch: u64, reason: &str) {
        self.with_epoch(epoch, || {
            log::warn!("{reason}");
            if self.sm.transition_from(State::Requesting, State::Ready) {
                let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                let _ = self.tray.send(TrayCmd::SetError(Some(reason.into())));
            }
        });
    }

    fn request_and_apply(self: &Arc<Self>, epoch: u64, text: Option<String>) {
        let text = match text {
            Some(t) => t,
            None => {
                let t = match paste_with_retry(5, 0.05) {
                    Ok(t) => t,
                    Err(PasteError::Selection(msg)) => {
                        self.reject_fill(epoch, msg);
                        return;
                    }
                    Err(PasteError::Read(msg)) => {
                        self.fail_request(epoch, &msg);
                        return;
                    }
                };
                // 标记为已见，避免剪贴板监听线程对同一内容重复触发。
                if let Ok(mut guard) = self.last_clip.lock() {
                    *guard = t.clone();
                }
                t
            }
        };

        if crate::clipboard::is_marker(&text) {
            // 标记是程序自己写的，不是题目：不要把它送给模型。
            log::warn!("剪贴板内容是程序标记，不发起请求；请先复制题目");
            self.with_epoch(epoch, || {
                if self.sm.transition_from(State::Requesting, State::Ready) {
                    let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                }
            });
            return;
        }

        if text.trim().is_empty() {
            self.fail_request(epoch, "剪贴板为空或无有效内容");
            return;
        }

        let raw = match self.client.ask(&text) {
            Ok(raw) => raw,
            Err(e) => {
                self.fail_request(epoch, &e);
                return;
            }
        };

        // 请求期间被强制重置：丢弃这次结果，不要覆盖 IDLE / 残留答案
        if !self.epoch_unchanged(epoch) {
            log::info!("请求已被强制重置取消，丢弃本次结果");
            return;
        }
        if raw.is_empty() {
            self.fail_request(epoch, "AI 返回空内容");
            return;
        }

        match parse_answer(&raw, &text) {
            None => {
                // 协议不匹配时保持就绪，不打字，可再按热键重试。
                if let Some(fill) = FillQuestion::detect(&text) {
                    let count = fill.count();
                    let reason = if count == 0 {
                        "未找到空位，请复制带有占位符的完整题目".to_owned()
                    } else {
                        format!("未取得 {count} 空的有效答案，请连同题干复制或按热键重试")
                    };
                    self.reject_fill(epoch, &reason);
                    return;
                }
                self.with_epoch(epoch, || {
                    self.clear_answers();
                    let _ = self.tray.send(TrayCmd::SetAnswer(None));
                    if self.sm.transition_from(State::Requesting, State::Ready) {
                        let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    }
                    log::warn!("答案解析失败或不可显示，保持就绪；请重试");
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
                        "答案已就绪: {}，长度 {}",
                        answer.kind.name(),
                        answer.text.chars().count()
                    );
                    true
                });

                // 新行为：程序题答案就绪后直接开始模拟输出，无需再按热键确认；
                // 不想输入时按热键终止（TYPING -> IDLE）。
                if applied == Some(true) && is_code {
                    log::info!("程序题答案已就绪，自动进入模拟输出");
                    self.start_output(epoch);
                }
            }
        }
    }

    fn fail_request(&self, epoch: u64, message: &str) {
        let handled = self.with_epoch(epoch, || {
            log::error!("请求失败: {message}");
            self.clear_answers();
            let _ = self.tray.send(TrayCmd::SetAnswer(None));
            if self.sm.transition_from(State::Requesting, State::Error) {
                let _ = self.tray.send(TrayCmd::SetError(Some(message.to_string())));
                let _ = self.tray.send(TrayCmd::SetState(State::Error));
            }
        });
        if handled.is_none() {
            log::info!("请求已被强制重置取消，忽略异常: {message}");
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
                log::error!("输出线程发生异常，恢复为空闲状态");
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
        log::info!("2 秒后开始输出...");
        if !self.wait_before_typing(epoch, Duration::from_secs(2)) {
            log::info!("输出已被强制重置取消");
            return;
        }

        let text = { self.lock_ws().cached_answer.clone() };
        if text.is_empty() {
            log::warn!("缓存为空，无内容可输出");
        } else {
            let shared = Arc::clone(self);
            let finished = self.typer.type_text(&text, &|| {
                !shared.epoch_unchanged(epoch) || !shared.running.load(Ordering::SeqCst)
            });
            if !finished {
                log::info!("输出已中断，保持空闲");
            }
        }

        let finished_cleanly = self
            .with_epoch(epoch, || {
                self.clear_answers();
                let _ = self.tray.send(TrayCmd::SetAnswer(None));
                if self.sm.transition_from(State::Typing, State::Ready) {
                    let _ = self.tray.send(TrayCmd::SetState(State::Ready));
                    log::info!("输出完成，系统就绪");
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if finished_cleanly {
            self.write_clipboard_marker("答案输出完成");
        }
    }

    /// 输出中再次按热键：终止模拟输出并回到空闲。
    ///
    /// 与托盘「强制重置」不同，这里只终止本次输出；回到 IDLE 后由健康检测
    /// 线程重新拉回 READY，因此不会破坏「健康检测成功后常驻」的设计。
    pub fn abort_typing(&self) {
        let (transitioned, saved_layout) = {
            let _guard = self.control.lock().unwrap_or_else(|e| e.into_inner());

            // 先作废在途输出：type_text 的 cancel 闭包会尽快停止发送按键。
            self.epoch.fetch_add(1, Ordering::SeqCst);

            // 手动输出模式没有后台线程，直接清空进度并取出保存的键盘布局。
            let saved_layout = {
                let mut ws = self.lock_ws();
                ws.manual_chars.clear();
                ws.manual_idx = 0;
                ws.manual_active = false;
                ws.manual_layout.take()
            };

            let transitioned = if !self.sm.transition_from(State::Typing, State::Idle) {
                // 输出刚好自然结束，状态已回到 READY：不要覆盖刚完成的答案。
                log::info!("收到终止请求时输出已结束，忽略");
                false
            } else {
                self.clear_answers();
                let _ = self.tray.send(TrayCmd::SetAnswer(None));
                let _ = self.tray.send(TrayCmd::SetState(State::Idle));
                log::info!("输出已终止，回到空闲");
                true
            };
            (transitioned, saved_layout)
        };
        if let Some(saved) = saved_layout {
            restore_layout(saved);
        }
        if transitioned {
            self.write_clipboard_marker("终止输出");
        }
    }

    pub fn start_manual(&self, epoch: u64) {
        self.with_epoch(epoch, || {
            let text = { self.lock_ws().cached_answer.clone() };
            let text = prepare_output_text(&self.config, &text);
            if text.is_empty() {
                log::warn!("缓存答案为空，无法进入手动输出模式");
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
            log::info!("进入手动输出模式，按 a-z 逐字输出，ESC 终止");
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
                    log::error!("手动输出按键注入失败，目标窗口可能以管理员权限运行或处于安全桌面");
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
        log::info!("填空答案已就绪，共 {total} 空，选好输入框按 F，Esc 取消");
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
            log::error!("填空按键注入失败，已停止，请检查目标窗口后重新请求");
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
            log::info!("手动输出结束");
        }
        drop(guard);
        if let Some(saved) = saved_layout {
            restore_layout(saved);
        }
        if transitioned {
            self.write_clipboard_marker("手动输出完成");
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
        self.write_clipboard_marker("强制重置为空闲");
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
                    log::warn!("向主线程发送 WM_QUIT 失败: {e}");
                }
            }
        }
    }
}

/// Worker 主循环。
pub fn run(shared: Arc<Shared>, rx: Receiver<WorkerTask>) {
    while let Ok(task) = rx.recv() {
        match task {
            WorkerTask::HandleHotkey => shared.handle_hotkey(),
            WorkerTask::OcrCapture => shared.ocr_request(),
            WorkerTask::Request(text) => shared.do_request(text),
            WorkerTask::AutoCheck(text) => shared.auto_check(text),
            WorkerTask::TypeNextChar => shared.type_next_char(),
            WorkerTask::TypeNextBlank => {
                shared.type_next_blank(|text| shared.typer.type_blank(text))
            }
            WorkerTask::TerminateManual => shared.terminate_manual(),
            WorkerTask::ForceReset => shared.force_reset(),
            WorkerTask::Quit => {
                shared.shutdown();
                break;
            }
        }
    }
    log::info!("Worker 线程结束");
}

#[derive(Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    Request,
    StartManual,
    AutoType,
    /// 输出中再次按热键：终止本次模拟输出，回到空闲。
    AbortTyping,
    Ignore,
}

/// 纯决策：热键按下后应该做什么。
pub fn hotkey_action(
    state: State,
    kind: Option<AnswerKind>,
    has_cached: bool,
    typing_mode: &str,
) -> HotkeyAction {
    match state {
        State::Typing => HotkeyAction::AbortTyping,
        State::Ready => {
            if matches!(kind, Some(AnswerKind::Single) | Some(AnswerKind::Boolean)) {
                // 单选题/判断题只显示，第二次热键重新请求，绝不打字
                HotkeyAction::Request
            } else if has_cached {
                if typing_mode == "manual" {
                    HotkeyAction::StartManual
                } else {
                    HotkeyAction::AutoType
                }
            } else {
                HotkeyAction::Request
            }
        }
        _ => HotkeyAction::Ignore,
    }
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
                shared.abort_typing();
            } else {
                shared.type_next_blank(|_| false);
            }
            assert_eq!(shared.sm.snapshot(), (end, false));
            assert!(shared.answer().is_none());
            shared.type_next_blank(|_| panic!("终止后残留了答案"));
        }
    }

    #[test]
    fn hotkey_choice_re_requests() {
        for kind in [AnswerKind::Single, AnswerKind::Boolean] {
            assert_eq!(
                hotkey_action(State::Ready, Some(kind), true, "manual"),
                HotkeyAction::Request
            );
        }
    }

    #[test]
    fn hotkey_code_manual_starts_manual() {
        assert_eq!(
            hotkey_action(State::Ready, Some(AnswerKind::Code), true, "manual"),
            HotkeyAction::StartManual
        );
    }

    #[test]
    fn hotkey_code_auto_types() {
        assert_eq!(
            hotkey_action(State::Ready, Some(AnswerKind::Code), true, "auto"),
            HotkeyAction::AutoType
        );
    }

    #[test]
    fn hotkey_ready_without_cache_requests() {
        assert_eq!(
            hotkey_action(State::Ready, None, false, "manual"),
            HotkeyAction::Request
        );
    }

    #[test]
    fn hotkey_ignored_in_other_states() {
        for state in [State::Idle, State::Requesting, State::Error] {
            assert_eq!(
                hotkey_action(state, Some(AnswerKind::Code), true, "manual"),
                HotkeyAction::Ignore,
                "state={}",
                state.name()
            );
        }
    }

    #[test]
    fn hotkey_during_typing_aborts() {
        for typing_mode in ["manual", "auto"] {
            assert_eq!(
                hotkey_action(State::Typing, Some(AnswerKind::Code), true, typing_mode),
                HotkeyAction::AbortTyping,
                "mode={typing_mode}"
            );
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
