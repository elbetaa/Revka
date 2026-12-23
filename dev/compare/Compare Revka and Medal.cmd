@echo off
rem Double-click: compares Revka and Medal for 60 seconds. Or: "Compare Revka and Medal.cmd" 300 "Rob Run recording"
set SECS=%~1
if "%SECS%"=="" set SECS=60
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Compare-Revka-Medal.ps1" -Seconds %SECS% -Label "%~2"
echo.
pause
