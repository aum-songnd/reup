@echo off
setlocal
cd /d "%~dp0"

set "BIN=%~dp0fb-reup.exe"
if not exist "%BIN%" set "BIN=%~dp0target\release\fb-reup.exe"
if not exist "%BIN%" (
    echo [LOI] Khong tim thay fb-reup.exe! Hay chay "cargo build --release" truoc.
    pause
    exit /b 1
)

set "STARTUP_DIR=%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup"
set "VBS_FILE=%STARTUP_DIR%\FB-Reup-Studio.vbs"

(
echo Set WshShell = CreateObject("WScript.Shell"^)
echo WshShell.CurrentDirectory = "%~dp0"
echo WshShell.Run """%BIN%"" ui --port 3000", 0, False
) > "%VBS_FILE%"

echo Da cai dat tu dong chay ngam khi mo Windows!
echo File: "%VBS_FILE%"
echo Dang khoi dong ngay bay gio...
wscript.exe "%VBS_FILE%"
timeout /t 2 /nobreak >NUL
start "" "http://127.0.0.1:3000"
pause
