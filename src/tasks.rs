//! 线程间消息类型。

use crate::answer::Answer;
use crate::state::State;

/// 投递给 Worker 线程的任务。
#[derive(Debug, Clone)]
pub enum WorkerTask {
    /// 热键 Ctrl+Alt+G 触发。
    HandleHotkey,
    /// 热键 Ctrl+Shift+V 触发：截取主屏并走 DeepSeek OCR 识题。
    OcrCapture,
    /// 发起一次请求。`None` 表示重新读取剪贴板；`Some(text)` 表示使用监听线程传来的文本。
    Request(Option<String>),
    /// 新增：剪贴板监听检测到变化。立即进入 REQUESTING（黄色），
    /// 先让 LLM 判定题型，判定通过后再生成答案。
    AutoCheck(String),
    /// 手动打字模式：输出下一个字符。
    TypeNextChar,
    /// 填空时单按 F，只向当前焦点发送一个答案。
    TypeNextBlank,
    /// 手动打字模式：ESC 终止。
    TerminateManual,
    /// 强制重置为空闲。
    ForceReset,
    /// 退出程序。
    Quit,
}

/// 投递给托盘线程的命令。
#[derive(Debug, Clone)]
pub enum TrayCmd {
    TogglePause,
    SetState(State),
    SetAnswer(Option<Answer>),
    FillProgress { total: usize, remaining: usize },
    SetError(Option<String>),
    Stop,
}
