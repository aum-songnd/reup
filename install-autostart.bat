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
echo WshShell.Run "cmd /c """"%~dp0sync-drive.bat"""" pull", 0, True
echo WshShell.Run """%BIN%"" ui --port 3000", 0, False
) > "%VBS_FILE%"

set "SHUTDOWN_VBS=%~dp0data\shutdown-sync.vbs"
if not exist "%~dp0data" mkdir "%~dp0data"
(
echo Set WshShell = CreateObject("WScript.Shell"^)
echo WshShell.CurrentDirectory = "%~dp0"
echo WshShell.Run "cmd /c """"%~dp0stop.bat"""" --quiet", 0, True
) > "%SHUTDOWN_VBS%"

schtasks /Create /TN "FB-Reup-Shutdown-Sync" /SC ONEVENT /EC System /MO "*[System[(EventID=1074)]]" /TR "wscript.exe \"%SHUTDOWN_VBS%\"" /F >NUL 2>&1
if %ERRORLEVEL%==0 (
    echo Da dang ky tu dong day DB len Google Drive khi Shutdown/Restart Windows!
) else (
    echo [Luu y] Khong dang ky duoc Task Scheduler tu dong khi Shutdown ^(thu chay voi quyen Administrator^).
)

echo Da cai dat tu dong chay ngam khi mo Windows!
echo File: "%VBS_FILE%"
echo Dang khoi dong ngay bay gio...
wscript.exe "%VBS_FILE%"
timeout /t 2 /nobreak >NUL
start "" "http://127.0.0.1:3000"
pause
