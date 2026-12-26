@echo off
setlocal DisableDelayedExpansion
chcp 65001 >nul
cd /d "%~dp0" || exit /b 1

rem 某些环境已安装工具链，但 PATH 中没有 rustup 代理。
where cargo >nul 2>nul
if errorlevel 1 (
    for /d %%d in ("%USERPROFILE%\.rustup\toolchains\*") do (
        if exist "%%d\bin\cargo.exe" set "PATH=%%d\bin;%PATH%"
    )
)

where cargo >nul 2>nul
if errorlevel 1 (
    echo [错误] 未找到 cargo。请从 https://rustup.rs 安装 Rust。
    exit /b 1
)

echo [信息] 正在构建 fuckRank 发布版...
cargo build --release
if errorlevel 1 (
    echo [错误] 构建失败。
    exit /b 1
)
rem 只复制程序，继续使用仓库根目录已有的配置。
copy /Y /B "target\release\fuckRank.exe" "fuckRank.exe" >nul
if errorlevel 1 (
    echo [错误] 无法更新 fuckRank.exe，请退出正在运行的实例并检查目录写入权限。
    exit /b 1
)
echo [完成] 可直接双击根目录的 fuckRank.exe。
endlocal
