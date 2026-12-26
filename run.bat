@echo off
setlocal
cd /d "%~dp0"

call "%~dp0build.bat"
if errorlevel 1 (
    pause
    exit /b 1
)

start "" "%~dp0fuckRank.exe"
if errorlevel 1 (
    echo [错误] 启动失败。
    pause
    exit /b 1
)
endlocal
