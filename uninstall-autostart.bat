@echo off
set "VBS_FILE=%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\FB-Reup-Studio.vbs"
if exist "%VBS_FILE%" del /F /Q "%VBS_FILE%"
schtasks /Delete /TN "FB-Reup-Shutdown-Sync" /F >NUL 2>&1
taskkill /IM fb-reup.exe /F >NUL 2>&1
echo Da go bo tu dong chay va tat FB Reup Studio.
pause
