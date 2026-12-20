@echo off
setlocal
cd /d "%~dp0" || exit /b 1
if not exist "data\" mkdir "data"
cd "data" || exit /b 1
if not exist "appsettings.json" (
    powershell.exe -NoProfile -NonInteractive -Command "$ErrorActionPreference='Stop'; $cfg=Get-Content -Raw -LiteralPath '..\appsettings.example.json' | ConvertFrom-Json; $bytes=New-Object byte[] 24; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes); $cfg.AppSettings.Password=[Convert]::ToBase64String($bytes); $cfg | ConvertTo-Json -Depth 8 | Out-File -Encoding utf8 -NoClobber -FilePath 'appsettings.json'"
    if errorlevel 1 goto fail
    echo A unique password was generated. See AppSettings in data\appsettings.json.
)
powershell.exe -NoProfile -NonInteractive -Command "$ErrorActionPreference='Stop'; $cfg=Get-Content -Encoding UTF8 -Raw -LiteralPath 'appsettings.json' | ConvertFrom-Json; if ([string]::IsNullOrWhiteSpace($cfg.AppSettings.Password) -or [string]::IsNullOrWhiteSpace($cfg.AppSettings.UserName)) { throw 'Set UserName and Password in data\appsettings.json' }"
if errorlevel 1 goto fail
"..\app\SyncClipboard.Server.exe"
if errorlevel 1 goto fail
exit /b 0
:fail
echo Server startup failed. Check the configuration and port.
pause
exit /b 1
