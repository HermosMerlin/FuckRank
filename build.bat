@echo off
setlocal EnableDelayedExpansion
cd /d "%~dp0"

rem The toolchain may exist without rustup proxy binaries on PATH.
where cargo >nul 2>nul
if errorlevel 1 (
    for /d %%d in ("%USERPROFILE%\.rustup\toolchains\*") do (
        if exist "%%d\bin\cargo.exe" set "PATH=%%d\bin;!PATH!"
    )
)

where cargo >nul 2>nul
if errorlevel 1 (
    echo [ERROR] cargo not found. Install Rust from https://rustup.rs
    exit /b 1
)

echo [INFO] Building fuckRank (Rust release)...
cargo build --release
if errorlevel 1 (
    echo [ERROR] Build failed.
    exit /b 1
)
echo [OK] target\release\fuckRank.exe
endlocal
