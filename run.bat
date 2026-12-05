@echo off
setlocal EnableDelayedExpansion
cd /d "%~dp0"

call "%~dp0build.bat"
if errorlevel 1 (
    pause
    exit /b 1
)

if not exist "config.json" (
    echo [INFO] config.json not found, it will be auto-generated on first run.
    echo [INFO] After startup, edit config.json to fill in your api_key,
    echo [INFO] then right-click the tray icon and select reset-to-idle.
)

echo.
echo [INFO] Starting fuckRank (Rust)...
echo [INFO] Press Ctrl+Alt+G to trigger, right-click tray icon to exit.
echo.

target\release\fuckRank.exe
set EXITCODE=%errorlevel%

echo.
echo [INFO] Program exited with code: %EXITCODE%
if %EXITCODE% neq 0 (
    echo [ERROR] Abnormal exit. Check error message above.
)
pause
endlocal
