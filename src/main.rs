fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("未捕获 panic: {info}");
        default_hook(info);
    }));

    if let Err(e) = fuckrank::app::run() {
        log::error!("Fatal error: {e}");
        std::process::exit(1);
    }
}
