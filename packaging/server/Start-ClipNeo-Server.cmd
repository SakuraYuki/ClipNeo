@echo off
setlocal
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%~dp0Start-ClipNeo-Server.ps1"
exit /b %errorlevel%
