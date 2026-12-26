//! fuckRank — Rust 重写版。
//!
//! 模块划分对照原 Python 版本：
//!   - [`config`]  ← core.py `Config`
//!   - [`answer`]  ← core.py `Answer` / `AnswerKind` / `parse_answer`
//!   - [`state`]   ← core.py `State` / `StateMachine`
//!   - [`icon`]    ← core.py `IconRenderer`
//!   - [`question_client`] ← 题目提取、分类、作答与 OCR
//!   - [`http`] ← HTTP 传输层
//!   - [`typer`]   ← main.py `Typer`
//!   - [`clipboard`] ← main.py `safe_paste`
//!   - [`tray`]    ← main.py `TrayManager`
//!   - [`worker`]  ← main.py `Worker`
//!   - [`hotkey`]  ← main.py `HotkeyManager`
//!   - [`app`]     ← main.py `App`
//!   - [`clipboard_watch`] ← 新增：剪贴板定时监听
//!   - [`screenshot`]      ← 新增：主屏截图与内存 PNG 编码

pub mod answer;
pub mod config;
pub mod icon;
pub mod state;
pub mod tasks;

#[cfg(windows)]
pub mod app;
#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod clipboard_watch;
#[cfg(windows)]
mod gui;
#[cfg(windows)]
pub mod hotkey;
#[cfg(windows)]
pub mod http;
#[cfg(windows)]
mod logging;
#[cfg(windows)]
mod pta;
#[cfg(windows)]
pub mod question_client;
#[cfg(windows)]
pub mod screenshot;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod typer;
#[cfg(windows)]
pub mod worker;
