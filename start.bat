@echo off
setlocal enabledelayedexpansion
cd /d "%~dp0"

set "BIN=%~dp0fb-reup.exe"
if not exist "%BIN%" set "BIN=%~dp0target\release\fb-reup.exe"
if not exist "%BIN%" set "BIN=%~dp0target\debug\fb-reup.exe"

if not exist "%BIN%" (
    echo [LOI] Khong tim thay fb-reup.exe! Hay chay "cargo build --release" truoc.
    pause
    exit /b 1
)

if not exist "data" mkdir "data"

call "%~dp0sync-drive.bat" pull

tasklist /FI "IMAGENAME eq fb-reup.exe" 2>NUL | find /I "fb-reup.exe" >NUL
if %ERRORLEVEL%==0 (
    echo FB Reup Studio dang chay san. Dang mo trinh duyet...
    start "" "http://127.0.0.1:3000"
    exit /b 0
)

echo Dang khoi dong FB Reup Studio...
start "FB Reup Studio" /B "%BIN%" ui --port 3000 > "data\fb-reup.log" 2>&1
timeout /t 2 /nobreak >NUL
start "" "http://127.0.0.1:3000"
echo Da khoi dong xong! De tat server, hay chay stop.bat.
