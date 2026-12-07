@echo off
taskkill /IM fb-reup.exe /F >NUL 2>&1
if %ERRORLEVEL%==0 (
    echo Da tat FB Reup Studio.
) else (
    echo FB Reup Studio hien khong chay.
)
pause
