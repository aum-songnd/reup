@echo off
setlocal enabledelayedexpansion
cd /d "%~dp0"

taskkill /IM fb-reup.exe >NUL 2>&1
timeout /t 2 /nobreak >NUL
taskkill /IM fb-reup.exe /F >NUL 2>&1
if %ERRORLEVEL%==0 (
    echo Da tat FB Reup Studio.
) else (
    echo FB Reup Studio hien khong chay.
)

call "%~dp0sync-drive.bat" push
if /I not "%~1"=="--quiet" pause
