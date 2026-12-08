@echo off
setlocal enabledelayedexpansion
cd /d "%~dp0"

set "ACTION=%~1"
if not defined RCLONE_DEST set "RCLONE_DEST=gdrive:fb-reup/data"

where rclone >NUL 2>&1
if not %ERRORLEVEL%==0 exit /b 0

for /f "delims=:" %%R in ("%RCLONE_DEST%") do (
    rclone listremotes 2>NUL | findstr /B /C:"%%R:" >NUL
    if not !ERRORLEVEL!==0 exit /b 0
)

if /I "%ACTION%"=="pull" (
    if not exist "data" mkdir "data"
    echo Dang dong bo du lieu tu Google Drive ^(%RCLONE_DEST%^)...
    rclone copy "%RCLONE_DEST%" "%~dp0data" --update --exclude "*.log" --exclude "*.pid"
    exit /b 0
)

if /I "%ACTION%"=="push" (
    echo Dang day du lieu len Google Drive ^(%RCLONE_DEST%^)...
    rclone copy "%~dp0data" "%RCLONE_DEST%" --exclude "*.log" --exclude "*.pid"
    if !ERRORLEVEL!==0 (
        echo Da dong bo xong len Google Drive.
    ) else (
        echo [Canh bao] Day du lieu len Drive that bai.
    )
    exit /b 0
)

echo Cach dung: %~nx0 {pull^|push}
exit /b 1
