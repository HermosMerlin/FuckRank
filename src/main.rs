#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use windows::core::{w, HSTRING};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

fn main() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(location) = info.location() {
            log::error!("Panic at {location}");
        } else {
            log::error!("Panic at unknown location");
        }
        default_hook(info);
    }));

    if let Err(e) = fuckrank::app::run() {
        // 即使已关闭日志，用户也能看到具体的启动错误。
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
