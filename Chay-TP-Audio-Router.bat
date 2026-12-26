@echo off
setlocal
cd /d "%~dp0"
if not exist "%~dp0dist\tp-audio-router.exe" (
  echo Khong tim thay dist\tp-audio-router.exe - hay build bang build.ps1
  pause
  exit /b 1
)
start "" "%~dp0dist\tp-audio-router.exe"
endlocal
