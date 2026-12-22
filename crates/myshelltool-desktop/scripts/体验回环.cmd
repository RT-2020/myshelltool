@echo off
setlocal
set "MYSHELLTOOL_LOOPBACK_EXE=%~dp0..\target\debug\myshelltool-desktop.exe"
if not exist "%MYSHELLTOOL_LOOPBACK_EXE%" (
    echo Build the desktop prototype with Build-NativeDesktop.ps1 first.
    pause
    exit /b 1
)
start "" /b "%MYSHELLTOOL_LOOPBACK_EXE%" --test-profile native-loopback
