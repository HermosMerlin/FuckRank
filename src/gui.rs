//! Slint 设置窗口按需创建。窗口线程独占界面对象，其他线程只投递事件。

use crate::config::{Config, BUILTIN_LANGUAGES, DEEPSEEK_URL, LOG_LEVELS};
use crate::logging;
use crate::question_client::QuestionClient;
use crate::state::{State, PANEL, PAUSED};
use crate::tasks::{TrayCmd, WorkerTask};
use crate::worker::Shared;
use crossbeam_channel::{bounded, Sender};
use slint::winit_030::WinitWindowAccessor;
use slint::{CloseRequestResponse, Color, ComponentHandle, Model, Weak};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

slint::include_modules!();

pub(crate) struct Panel {
    path: PathBuf,
    shared: Arc<Shared>,
    worker: Sender<WorkerTask>,
    window: Option<Weak<SettingsWindow>>,
}

impl Panel {
    pub fn new(path: PathBuf, shared: Arc<Shared>, worker: Sender<WorkerTask>) -> Self {
        Self {
            path,
            shared,
            worker,
            window: None,
        }
    }

    pub fn needs_setup(&self) -> bool {
        let c = &self.shared.config;
        c.api_key.is_empty() || c.base_url.is_empty() || c.model.is_empty()
    }

    pub fn paused(&self) -> bool {
        self.shared.sm.input_guard() & PAUSED != 0
    }

    pub fn toggle_pause(&self) -> bool {
        self.shared.sm.set_guard(PAUSED, !self.paused())
    }

    pub fn open_log(&self) -> Result<(), String> {
        open_files(&self.path, true)
    }

    pub fn open(&mut self, page: Option<i32>) -> Result<(), String> {
        if !self.shared.sm.set_guard(PANEL, true) {
            return Err("正在处理题目或输出答案，请先结束任务或从托盘强制重置。".into());
        }
        let result = if let Some(weak) = &self.window {
            let sm = self.shared.sm.clone();
            weak.upgrade_in_event_loop(move |ui| {
                if let Some(page) = page {
                    ui.set_page(page);
                }
                if ui.show().is_err() {
                    sm.set_guard(PANEL, false);
                    log::error!("Failed to show settings");
                    return;
                }
                ui.set_panel_open(true);
                if ui.get_page() == 5 {
                    ui.invoke_refresh_log();
                }
                ui.window().with_winit_window(|w| {
                    w.set_minimized(false);
                    w.focus_window();
                });
            })
            .map_err(|e| format!("无法唤起设置窗口：{e}"))
        } else {
            self.start(page.unwrap_or(0))
        };
        if result.is_err() {
            self.shared.sm.set_guard(PANEL, false);
        }
        result
    }

    fn start(&mut self, page: i32) -> Result<(), String> {
        let path = self.path.clone();
        let shared = self.shared.clone();
        let worker = self.worker.clone();
        let (tx, rx) = bounded(1);
        std::thread::Builder::new()
            .name("settings".into())
            .spawn(move || {
                let ui = match create_window(&path, &shared, worker, page) {
                    Ok(ui) => ui,
                    Err(e) => {
                        log::error!("Failed to create settings window");
                        let _ = tx.send(Err(format!("创建设置窗口失败：{e}")));
                        return;
                    }
                };
                if tx.send(Ok(ui.as_weak())).is_err() {
                    return;
                }
                if slint::run_event_loop_until_quit().is_err() {
                    log::error!("Settings event loop failed");
                }
                shared.sm.set_guard(PANEL, false);
            })
            .map_err(|e| format!("无法创建设置线程：{e}"))?;
        self.window = Some(rx.recv().map_err(|_| "设置线程启动失败")??);
        Ok(())
    }

    pub fn update(&self, state: State) {
        let Some(weak) = &self.window else { return };
        let paused = self.paused();
        if let Err(e) = weak.upgrade_in_event_loop(move |ui| {
            let (title, detail, color) = if paused {
                ("已暂停", "恢复后关闭面板，即可继续接题", 0xf2bf6c)
            } else {
                match state {
                    State::Idle => ("正在连接", "正在检查配置和 API 服务", 0xadc2de),
                    State::Ready => ("服务已就绪", "关闭面板后即可使用快捷键", 0x4adea0),
                    State::Requesting => ("正在请求", "正在等待模型响应", 0x85afff),
                    State::Typing => ("正在输出", "Ctrl + Alt + G 可终止输入", 0xba9dff),
                    State::Error => ("连接异常", "请检查模型连接设置或查看运行日志", 0xff837c),
                }
            };
            ui.set_paused(paused);
            ui.set_status(title.into());
            ui.set_detail(detail.into());
            ui.set_indicator(Color::from_argb_encoded(0xff000000 | color));
        }) {
            log::warn!("Failed to update settings status: {e}");
        }
    }

    pub fn stop(&self) {
        if self.window.is_some() {
            if let Err(e) = slint::quit_event_loop() {
                log::warn!("Failed to close settings: {e}");
            }
        }
    }
}

fn open_files(path: &Path, log: bool) -> Result<(), String> {
    let result = if log {
        let file = path.with_file_name(logging::FILE_NAME);
        if logging::size(&file).map_err(|e| format!("无法读取日志文件：{e}"))? == 0 {
            return Err("暂无日志记录".into());
        }
        Command::new("notepad.exe").arg(file).spawn()
    } else {
        Command::new("explorer.exe")
            .arg(path.parent().ok_or("无法定位程序目录")?)
            .spawn()
    };
    result.map(|_| ()).map_err(|e| format!("打开失败：{e}"))
}

fn message(ui: &SettingsWindow, failed: bool, text: &str) {
    ui.set_failed(failed);
    ui.set_message(text.into());
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let index = bytes.ilog2() / 10;
    let value = bytes as f64 / (1_u64 << (index * 10)) as f64;
    format!("{value:.1} {}", units[index as usize])
}

fn log_index(c: &Config) -> i32 {
    LOG_LEVELS
        .iter()
        .position(|level| *level == c.log_level)
        .unwrap_or(0) as i32
}

fn bind_logging(ui: &SettingsWindow, path: &Path, saved: Rc<RefCell<Config>>) {
    let weak = ui.as_weak();
    let config_file = path.to_owned();
    ui.on_change_log_level(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let mut previous = saved.borrow_mut();
        let Some(&level) = LOG_LEVELS.get(index as usize) else {
            ui.set_log_index(log_index(&previous));
            return;
        };
        // 日志独立保存，不提交其他页面未确认的编辑，也不要求已完成模型配置。
        let mut next = previous.clone();
        next.log_level = level.into();
        if let Err(e) = next.save_changes(&config_file, &previous) {
            ui.set_log_index(log_index(&previous));
            message(&ui, true, &e);
            return;
        }
        *previous = next;
        logging::set_level(level);
        ui.set_log_index(index);
        message(&ui, false, "日志级别已保存并生效");
    });

    let weak = ui.as_weak();
    let log_file = path.with_file_name(logging::FILE_NAME);
    ui.on_refresh_log(move || {
        let Some(ui) = weak.upgrade() else { return };
        match logging::size(&log_file) {
            Ok(bytes) => {
                ui.set_log_size(format_size(bytes).into());
                ui.set_has_log(bytes > 0);
                let error = logging::write_error()
                    .map(|kind| format!("上次写入日志失败：{}", std::io::Error::from(kind)))
                    .unwrap_or_default();
                ui.set_log_error(error.into());
            }
            Err(e) => {
                ui.set_log_size("无法读取".into());
                ui.set_has_log(false);
                ui.set_log_error(format!("无法读取日志文件：{e}").into());
            }
        }
    });
    let weak = ui.as_weak();
    let log_file = path.with_file_name(logging::FILE_NAME);
    ui.on_clear_log(move || {
        let Some(ui) = weak.upgrade() else { return };
        match logging::clear(&log_file) {
            Ok(()) => message(&ui, false, "日志已清空"),
            Err(e) => message(&ui, true, &format!("清空日志失败：{e}")),
        }
        ui.invoke_refresh_log();
    });
}

fn fill(ui: &SettingsWindow, c: &Config) {
    apply_saved_form(ui, c);
    ui.set_revision(ui.get_revision().wrapping_add(1));
    ui.set_models(Default::default());
    ui.set_probe_status("".into());
    ui.set_manual_id(false);
    ui.set_probe_error(false);
    ui.set_testing(false);
}

// 保存成功后同步实际写入的值（包括修剪后的字符串和未启用的数值项），保留模型探测结果。
fn apply_saved_form(ui: &SettingsWindow, c: &Config) {
    ui.set_log_index(log_index(c));
    ui.set_endpoint(c.base_url.as_str().into());
    ui.set_api_key(c.api_key.as_str().into());
    ui.set_model(c.model.as_str().into());
    ui.set_custom(!c.is_deepseek() && (!c.base_url.is_empty() || !c.api_key.is_empty()));
    if !ui.get_custom() && c.base_url.is_empty() {
        ui.set_endpoint(DEEPSEEK_URL.into());
    }
    let languages = BUILTIN_LANGUAGES
        .map(String::from)
        .into_iter()
        .chain(c.custom_languages.clone())
        .collect::<Vec<_>>();
    ui.set_adding(false);
    ui.set_new_language("".into());
    ui.set_languages(strings(&languages));
    ui.set_language_index(
        languages
            .iter()
            .position(|s| *s == c.answer_language)
            .unwrap_or(1) as i32,
    );
    ui.set_automatic(c.typing_mode == "auto");
    ui.set_optimized(c.output_mode == "optimized");
    ui.set_auto_brace(c.editor_auto_brace);
    ui.set_delay(c.typing_delay_ms.to_string().into());
    ui.set_jitter(c.typing_jitter);
    ui.set_jitter_range(c.typing_jitter_range_ms.to_string().into());
    ui.set_long_pause(c.long_pause_enabled);
    ui.set_chance(c.long_pause_chance.to_string().into());
    ui.set_pause_min(c.long_pause_min_ms.to_string().into());
    ui.set_pause_max(c.long_pause_max_ms.to_string().into());
    ui.set_watch(c.clipboard_watch_enabled);
    ui.set_interval(c.clipboard_watch_interval_ms.to_string().into());
    ui.set_ocr(c.ocr_enabled);
    ui.set_ocr_endpoint(c.ocr_base_url.as_str().into());
    ui.set_ocr_key(c.ocr_api_key.as_str().into());
    ui.invoke_remember_saved();
}

fn validate_url(address: &str, name: &str) -> Result<(), String> {
    if url::Url::parse(address).is_ok_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }) {
        Ok(())
    } else {
        Err(format!(
            "{name} 应为 HTTP(S) 地址，不能包含账号、查询参数或片段"
        ))
    }
}

fn connection(ui: &SettingsWindow, c: &mut Config) -> Result<(), String> {
    c.base_url = ui.get_endpoint().trim().to_owned();
    c.api_key = ui.get_api_key().trim().to_owned();
    c.model = ui.get_model().trim().to_owned();
    validate_url(&c.base_url, "API 地址")?;
    if ui.get_testing() {
        return Err("请等待模型检测完成".into());
    }
    if ui.get_probe_error() {
        return Err("请检查模型连接并重新测试".into());
    }
    if c.api_key.is_empty() || c.model.is_empty() {
        return Err("请填写 API 密钥并选择模型".into());
    }
    Ok(())
}

fn bounded_number(raw: &str, min: u64, max: u64, name: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| format!("{name}应为 {min} 至 {max} 的整数"))
}

fn read_form(ui: &SettingsWindow, mut c: Config) -> Result<Config, String> {
    connection(ui, &mut c)?;
    if ui.get_adding() {
        return Err("请先确认添加语言，或取消添加".into());
    }
    c.custom_languages = ui
        .get_languages()
        .iter()
        .skip(BUILTIN_LANGUAGES.len())
        .map(|s| s.to_string())
        .collect();
    c.answer_language = ui.get_language().trim().to_owned();
    if c.answer_language.is_empty() {
        return Err("请填写答案语言".into());
    }
    c.typing_mode = if ui.get_automatic() { "auto" } else { "manual" }.into();
    c.output_mode = if ui.get_optimized() {
        "optimized"
    } else {
        "raw"
    }
    .into();
    c.editor_auto_brace = ui.get_auto_brace();
    c.typing_delay_ms = bounded_number(&ui.get_delay(), 0, 5000, "输入间隔")?;
    c.typing_jitter = ui.get_jitter();
    if c.typing_jitter {
        c.typing_jitter_range_ms = bounded_number(&ui.get_jitter_range(), 0, 5000, "抖动范围")?;
    }
    c.long_pause_enabled = ui.get_long_pause();
    if c.long_pause_enabled {
        c.long_pause_chance = ui
            .get_chance()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| (0.0..=1.0).contains(n))
            .ok_or("停顿概率应在 0 到 1 之间")?;
        c.long_pause_min_ms = bounded_number(&ui.get_pause_min(), 0, 120_000, "最短停顿")?;
        c.long_pause_max_ms = bounded_number(&ui.get_pause_max(), 0, 120_000, "最长停顿")?;
        if c.long_pause_min_ms > c.long_pause_max_ms {
            return Err("最短停顿不能超过最长停顿".into());
        }
    }
    c.clipboard_watch_enabled = ui.get_watch();
    if c.clipboard_watch_enabled {
        c.clipboard_watch_interval_ms = ui
            .get_interval()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n >= 100)
            .ok_or("轮询间隔应为不小于 100 的整数")?;
    }
    c.ocr_enabled = ui.get_ocr();
    c.ocr_base_url = ui.get_ocr_endpoint().trim().to_owned();
    if c.ocr_enabled {
        validate_url(&c.ocr_base_url, "OCR 地址")?;
    }
    c.ocr_api_key = ui.get_ocr_key().trim().to_owned();
    Ok(c)
}

fn strings(items: &[String]) -> slint::ModelRc<slint::SharedString> {
    let rows = items.iter().map(|s| s.as_str().into()).collect::<Vec<_>>();
    slint::ModelRc::new(slint::VecModel::from(rows))
}

fn apply_models(ui: &SettingsWindow, mut ids: Vec<String>, elapsed: u128, immediate: bool) {
    let selected = ui.get_model();
    let mut status = format!(
        "连接成功  ·  {elapsed} ms  ·  已获取 {} 个模型，未验证调用权限",
        ids.len()
    );
    if !ids.iter().any(|s| s == selected.as_str()) {
        if immediate || ui.get_connection_edits() > 0 {
            ui.set_model(ids[0].as_str().into());
        } else {
            // 进入页面或撤销会自动探测，不能因此改掉已保存的选择或让撤销按钮重新亮起。
            status = if selected.is_empty() {
                "已获取模型列表，请选择模型 ID。".into()
            } else {
                ids.insert(0, selected.to_string());
                "接口未列出已保存的模型，已保留原选择。可从列表中选择其他模型。".into()
            };
        }
    }
    ui.set_models(strings(&ids));
    ui.set_probe_status(status.into());
}

fn lookup(ui: &SettingsWindow, timer: &slint::Timer, immediate: bool) {
    timer.stop();
    let revision = ui.get_revision().wrapping_add(1);
    ui.set_revision(revision);
    ui.set_models(Default::default());
    ui.set_manual_id(false);
    ui.set_testing(false);
    ui.set_probe_error(false);
    ui.set_probe_status("".into());
    if !immediate && ui.get_api_key().trim().is_empty() {
        return;
    }
    ui.set_testing(true);
    let weak = ui.as_weak();
    timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_millis(if immediate { 0 } else { 700 }),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if revision != ui.get_revision() {
                return;
            }
            let config = Config {
                base_url: ui.get_endpoint().trim().to_owned(),
                api_key: ui.get_api_key().trim().to_owned(),
                ..Config::default()
            };
            if let Err(e) = validate_url(&config.base_url, "API 地址") {
                ui.set_testing(false);
                ui.set_probe_error(true);
                ui.set_probe_status(e.into());
                return;
            }
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let start = Instant::now();
                let result = QuestionClient::new(config).discover_models();
                let elapsed = start.elapsed().as_millis();
                if let Err(e) = weak.upgrade_in_event_loop(move |ui| {
                    if revision != ui.get_revision() {
                        return;
                    }
                    ui.set_testing(false);
                    match result {
                        Ok(Some(ids)) => apply_models(&ui, ids, elapsed, immediate),
                        Ok(None) => {
                            ui.set_manual_id(true);
                            ui.set_probe_status(
                                "网关不支持 /models，请手动输入模型 ID。密钥和模型权限尚未验证。"
                                    .into(),
                            );
                        }
                        Err(e) => {
                            ui.set_probe_error(true);
                            ui.set_probe_status(e.into());
                        }
                    }
                }) {
                    log::warn!("Failed to deliver connection test result: {e}");
                }
            });
        },
    );
}

fn create_window(
    path: &Path,
    shared: &Arc<Shared>,
    worker: Sender<WorkerTask>,
    page: i32,
) -> Result<SettingsWindow, slint::PlatformError> {
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attrs| {
            attrs.with_theme(Some(slint::winit_030::winit::window::Theme::Dark))
        })
        .select()?;
    let ui = SettingsWindow::new()?;
    ui.set_deepseek_url(DEEPSEEK_URL.into());
    ui.on_model_index(|ids, model| {
        ids.iter()
            .position(|id| id == model)
            .map_or(-1, |i| i as i32)
    });
    ui.on_same_languages(|current, saved| current.iter().eq(saved.iter()));
    let config = &shared.config;
    fill(&ui, config);
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_page(page);
    ui.set_running_model(
        if config.model.is_empty() {
            "未配置"
        } else {
            &config.model
        }
        .into(),
    );
    ui.set_running_language(config.answer_language.as_str().into());
    ui.set_running_output(
        if config.typing_mode == "auto" {
            "全自动输入"
        } else {
            "按键替换输入"
        }
        .into(),
    );
    ui.set_running_ocr(config.ocr_enabled);
    let weak = ui.as_weak();
    ui.on_edit_language(move |add| {
        let Some(ui) = weak.upgrade() else { return };
        let mut list = ui
            .get_languages()
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        let index = if add {
            let name = ui.get_new_language().trim().to_owned();
            if name.is_empty() {
                message(&ui, true, "语言名称不能为空");
                return;
            }
            ui.set_adding(false);
            list.iter().position(|s| s == &name).unwrap_or_else(|| {
                list.push(name);
                list.len() - 1
            })
        } else {
            let i = ui.get_language_index() as usize;
            if i < BUILTIN_LANGUAGES.len() || i >= list.len() {
                return;
            }
            list.remove(i);
            1
        };
        ui.set_languages(strings(&list));
        ui.set_language_index(index as i32);
        message(&ui, false, "");
    });
    let saved = Rc::new(RefCell::new(config.clone()));
    bind_logging(&ui, path, saved.clone());
    let weak = ui.as_weak();
    let previous = saved.clone();
    let file = path.to_owned();
    ui.on_save(move |restart| {
        let Some(ui) = weak.upgrade() else { return };
        let result = read_form(&ui, previous.borrow().clone()).and_then(|next| {
            next.save_changes(&file, &previous.borrow())?;
            Ok(next)
        });
        match result {
            Err(e) => message(&ui, true, &e),
            Ok(next) => {
                apply_saved_form(&ui, &next);
                *previous.borrow_mut() = next;
                message(&ui, false, "配置已保存，重启后生效");
                if restart && worker.send(WorkerTask::Restart).is_err() {
                    message(&ui, true, "配置已保存，请手动重新启动");
                }
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_revert(move || {
        if let Some(ui) = weak.upgrade() {
            fill(&ui, &saved.borrow());
            if ui.get_page() == 1 && !ui.get_api_key().is_empty() {
                ui.invoke_lookup(false);
            }
            message(&ui, false, "已还原为上次保存的配置");
        }
    });
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    ui.on_lookup(move |immediate| {
        if let Some(ui) = weak.upgrade() {
            lookup(&ui, &timer, immediate);
        }
    });
    let weak = ui.as_weak();
    let file = path.to_owned();
    ui.on_open_files(move |log| {
        if let (Err(e), Some(ui)) = (open_files(&file, log), weak.upgrade()) {
            message(&ui, true, &e);
        }
    });
    let tray = shared.tray.clone();
    ui.on_toggle_pause(move || {
        if tray.send(TrayCmd::TogglePause).is_err() {
            log::error!("Tray thread unavailable");
        }
    });
    let sm = shared.sm.clone();
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_panel_open(false);
        }
        sm.set_guard(PANEL, false);
        CloseRequestResponse::HideWindow
    });
    ui.show()?;
    ui.set_panel_open(true);
    Ok(ui)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_size_uses_binary_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(1024 * 1024), "1.0 MiB");
        assert_eq!(format_size(u64::MAX), "16.0 EiB");
    }

    fn snapshot(ui: &SettingsWindow, page: i32) {
        let Some(out) = std::env::var_os("FUCKRANK_TEST_SNAPSHOTS") else {
            return;
        };
        let snap = ui.window().take_snapshot().unwrap();
        let file =
            std::fs::File::create(Path::new(&out).join(format!("panel-{page}.png"))).unwrap();
        let mut encoder = png::Encoder::new(file, snap.width(), snap.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(snap.as_bytes())
            .unwrap();
    }

    fn click(ui: &SettingsWindow, x: f32, y: f32) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    fn key(ui: &SettingsWindow, key: slint::platform::Key) {
        use slint::platform::WindowEvent;
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }

    fn check_dropdowns(ui: &SettingsWindow) {
        use slint::platform::Key;
        ui.set_page(2);
        click(ui, 420., 96.);
        snapshot(ui, 10);
        key(ui, Key::DownArrow);
        key(ui, Key::Escape);
        assert_eq!(ui.get_language(), "C++");
        assert!(!ui.get_can_revert());
        click(ui, 420., 96.);
        key(ui, Key::End);
        key(ui, Key::Return);
        assert_eq!(ui.get_language(), "Python");
        assert_eq!(ui.get_edit_count(), 1);
        click(ui, 420., 96.);
        click(ui, 420., 174.);
        assert_eq!(ui.get_language(), "C++");
        assert!(!ui.get_can_revert());

        ui.set_page(5);
        click(ui, 605., 96.);
        snapshot(ui, 11);
        key(ui, Key::DownArrow);
        key(ui, Key::Escape);
        assert_eq!(ui.get_log_index(), 0);

        ui.set_page(1);
        let ids = (1..=12).map(|i| format!("model-{i}")).collect();
        apply_models(ui, ids, 10, true);
        click(ui, 460., 242.);
        key(ui, Key::End);
        snapshot(ui, 12);
        key(ui, Key::Return);
        assert_eq!(ui.get_model(), "model-12");
        click(ui, 465., 96.);
        snapshot(ui, 13);
        click(ui, 455., 139.);
        assert!(!ui.get_custom());
        assert!(ui.get_api_key().is_empty());
        ui.set_page(0);
        ui.invoke_revert();
        assert!(!ui.get_can_revert());
    }

    fn check_form_changes(ui: &SettingsWindow) {
        assert!(!ui.get_can_revert());
        // 未修改时实际点击灰色按钮不会触发还原。
        ui.set_page(2);
        click(ui, 240., 540.);
        assert_eq!(ui.get_message(), "");
        apply_models(ui, vec!["other-model".into()], 10, false);
        assert!(!ui.get_can_revert());
        assert_eq!(ui.get_model(), "gpt-4.1-mini");
        ui.set_adding(true);
        ui.set_new_language("Rust".into());
        assert_eq!(ui.get_output_edits(), 1);
        ui.invoke_edit_language(true);
        ui.set_language_index(1);
        assert_eq!(ui.get_output_edits(), 1); // 选回 C++ 后，新增的语言仍未保存
        ui.set_language_index(3);
        ui.invoke_edit_language(false);
        assert!(!ui.get_can_revert());
        ui.set_watch(false);
        ui.set_ocr_key("test-value".into());
        ui.set_optimized(false);
        ui.set_delay("180".into());
        ui.set_api_key("".into());
        assert_eq!(ui.get_watch_edits(), 2);
        assert_eq!(ui.get_output_edits(), 1);
        assert_eq!(ui.get_timing_edits(), 1);
        assert_eq!(ui.get_connection_edits(), 1);
        assert_eq!(ui.get_edit_count(), 5);
        snapshot(ui, 7);
        ui.set_page(3);
        snapshot(ui, 8);
        ui.set_page(4);
        snapshot(ui, 9);
        click(ui, 240., 540.);
        assert!(!ui.get_can_revert());
        assert_eq!(ui.get_edit_count(), 0);
        assert!(ui.get_watch());
        assert!(ui.get_optimized());
        assert!(ui.get_ocr_key().is_empty());
        assert_eq!(ui.get_delay(), "300");
        ui.set_delay("".into());
        assert!(ui.get_can_revert());
        ui.set_delay("300".into());
        assert!(!ui.get_can_revert());
    }

    #[test]
    #[ignore = "需要 Windows 桌面；仅使用临时配置与本机模拟接口"]
    fn panel_smoke() {
        use crate::state::StateMachine;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{atomic::AtomicBool, Mutex};
        use std::time::Duration;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1", server.local_addr().unwrap());
        let response = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut bytes = [0u8; 4096];
            let n = stream.read(&mut bytes).unwrap();
            assert!(bytes[..n].starts_with(b"GET /v1/models "));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"data\":[{\"id\":\"gpt-4.1-mini\"}]}")
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let cfg = Config {
            api_key: "fixture-only".into(),
            base_url: endpoint,
            model: "gpt-4.1-mini".into(),
            ..Config::default()
        };
        std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        let (tray, commands) = crossbeam_channel::unbounded();
        let (worker, tasks) = crossbeam_channel::unbounded();
        let app = Arc::new(Shared::new(
            cfg.clone(),
            Arc::new(StateMachine::new()),
            tray,
            Arc::new(QuestionClient::new(cfg.clone())),
            Arc::new(Mutex::new(String::new())),
            Arc::new(AtomicBool::new(true)),
        ));
        let mut panel = Panel::new(path.clone(), app.clone(), worker);
        panel.open(None).unwrap();
        panel.update(State::Ready);
        let weak = panel.window.clone().unwrap();
        let log_file = dir.path().join(logging::FILE_NAME);
        let config_file = path.clone();
        let (done, result) = bounded(1);
        weak.upgrade_in_event_loop(move |ui| {
            assert_eq!(read_form(&ui, Config::default()).unwrap(), cfg);
            ui.invoke_refresh_log();
            assert_eq!(ui.get_log_size(), "0 B");
            assert!(!ui.get_has_log());
            assert!(!log_file.exists());
            std::fs::write(&log_file, vec![b'x'; 1536]).unwrap();
            ui.invoke_refresh_log();
            assert!(ui.get_has_log());
            assert_eq!(ui.get_log_size(), "1.5 KiB");
            if std::env::var_os("FUCKRANK_TEST_SNAPSHOTS").is_some() {
                for page in 0..7 {
                    ui.set_automatic(page == 5);
                    ui.set_page(match page {
                        5 => 2,
                        6 => 5,
                        _ => page,
                    });
                    snapshot(&ui, page);
                }
            }
            check_form_changes(&ui);
            check_dropdowns(&ui);
            ui.set_page(5);
            ui.invoke_clear_log();
            assert!(!ui.get_failed());
            assert_eq!(ui.get_log_size(), "0 B");
            assert_eq!(std::fs::metadata(&log_file).unwrap().len(), 0);
            assert_eq!(ui.get_log_index(), 0);
            ui.set_api_key("".into());
            click(&ui, 605., 96.);
            click(&ui, 605., 174.);
            assert_eq!(ui.get_log_index(), 1);
            assert_eq!(ui.get_edit_count(), 1);
            let after = Config::load(&config_file);
            assert_eq!(after.log_level, "warn");
            assert_eq!(after.api_key, cfg.api_key);
            assert_eq!(log::max_level(), log::LevelFilter::Warn);
            // 模拟外部修改。保存失败必须同时保留磁盘、下拉框和正在使用的级别。
            let mut external = after.clone();
            external.log_level = "off".into();
            external.save_changes(&config_file, &after).unwrap();
            click(&ui, 605., 96.);
            click(&ui, 605., 208.);
            assert!(ui.get_failed());
            assert_eq!(ui.get_log_index(), 1);
            assert_eq!(log::max_level(), log::LevelFilter::Warn);
            assert_eq!(Config::load(&config_file).log_level, "off");
            after.save_changes(&config_file, &external).unwrap();
            ui.invoke_revert();
            assert_eq!(ui.get_log_index(), 1);
            ui.set_page(2);
            ui.set_automatic(true);
            assert_eq!(
                read_form(&ui, Config::default()).unwrap().typing_mode,
                "auto"
            );
            ui.set_new_language("Rust".into());
            ui.invoke_edit_language(true);
            assert_eq!(ui.get_language(), "Rust");
            ui.invoke_edit_language(false);
            assert_eq!(ui.get_language(), "C++");
            ui.set_chance("NaN".into());
            ui.invoke_save(false);
            assert!(ui.get_failed());
            assert_eq!(ui.get_edit_count(), 2);
            ui.invoke_revert();
            assert_eq!(ui.get_language(), "C++");
            ui.set_new_language("Rust".into());
            ui.invoke_edit_language(true);
            ui.set_delay("0150".into());
            ui.invoke_save(false);
            assert!(!ui.get_failed());
            assert!(!ui.get_can_revert());
            assert_eq!(ui.get_delay(), "150");
            ui.set_delay("300".into());
            assert_eq!(ui.get_edit_count(), 1);
            ui.invoke_revert();
            assert_eq!(ui.get_delay(), "150");
            assert!(!ui.get_can_revert());
            ui.invoke_toggle_pause();
            click(&ui, 86., 158.);
            assert_eq!(ui.get_page(), 1);
            done.send(()).unwrap();
        })
        .unwrap();
        result.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(Config::load(&path).answer_language, "Rust");
        assert_eq!(Config::load(&path).log_level, "warn");
        assert!(matches!(commands.try_recv(), Ok(TrayCmd::TogglePause)));
        let (tx, rx) = bounded(1);
        for _ in 0..60 {
            let tx = tx.clone();
            weak.upgrade_in_event_loop(move |ui| {
                if !ui.get_testing() && !ui.get_probe_status().is_empty() {
                    assert_eq!(ui.get_models().row_count(), 1, "{}", ui.get_probe_status());
                    ui.invoke_save(false);
                    assert_eq!(ui.get_models().row_count(), 1);
                    ui.window()
                        .dispatch_event(slint::platform::WindowEvent::CloseRequested);
                    tx.send(ui.get_probe_status().contains("连接成功")).unwrap();
                }
            })
            .unwrap();
            if let Ok(ok) = rx.recv_timeout(Duration::from_millis(100)) {
                assert!(ok);
                response.join().unwrap();
                assert!(!app.sm.input_blocked());
                panel.open(Some(1)).unwrap();
                assert!(app.sm.input_blocked());
                weak.upgrade_in_event_loop(|ui| {
                    assert_eq!(ui.get_page(), 1);
                    ui.invoke_save(true);
                })
                .unwrap();
                assert!(matches!(
                    tasks.recv_timeout(Duration::from_secs(3)),
                    Ok(WorkerTask::Restart)
                ));
                panel.stop();
                return;
            }
        }
        panic!("连接测试超时");
    }

    #[test]
    fn rejects_invalid_endpoints_and_timings() {
        for url in [
            "",
            "file:///test",
            "https://person:pass@example.com",
            "http://test/?key=abc",
        ] {
            assert!(validate_url(url, "API").is_err());
        }
        for url in ["http://localhost:8000/v1", "https://example.com/v1/"] {
            assert!(validate_url(url, "API").is_ok());
        }
        for bad in ["99", "100.5", "", "5001"] {
            assert!(bounded_number(bad, 100, 5000, "延迟").is_err());
        }
        assert_eq!(bounded_number("100", 100, 5000, "延迟").unwrap(), 100);
    }
}
