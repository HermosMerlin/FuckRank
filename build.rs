fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let config = slint_build::CompilerConfiguration::new()
            .with_style("fluent-light".into())
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
        slint_build::compile_with_config("ui/settings.slint", config)
            .map_err(std::io::Error::other)?;
        // 文件版本和产品版本由 winresource 从 Cargo 包版本生成。
        winresource::WindowsResource::new()
            .set_icon("assets/app.ico")
            .set_language(0x0804)
            .set("FileDescription", "fuckRank 托盘助手")
            .set("OriginalFilename", "fuckRank.exe")
            .set("InternalName", "fuckRank")
            .compile_for("fuckRank")?;
    }
    Ok(())
}
