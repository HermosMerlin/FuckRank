#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use windows::core::{w, HSTRING};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

fn main() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("未捕获 panic: {info}");
        default_hook(info);
    }));

    if let Err(e) = fuckrank::app::run() {
        log::error!("程序启动或运行失败: {e}");
        // 日志文件本身无法打开时，仍要让用户看到失败原因。
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(e),
                w!("fuckRank"),
                MB_OK | MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }
}
