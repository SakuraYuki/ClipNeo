$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$dir = Join-Path $PSScriptRoot 'data'
[void][IO.Directory]::CreateDirectory($dir)
$path = Join-Path $dir 'appsettings.json'
if (!(Test-Path -LiteralPath $path)) {
    $config = Get-Content -Raw -Encoding UTF8 -LiteralPath '.\appsettings.example.json' | ConvertFrom-Json
    $bytes = New-Object byte[] 24
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
    $config.AppSettings.Password = [Convert]::ToBase64String($bytes)
    $config | ConvertTo-Json -Depth 4 | Out-File -Encoding utf8 -NoClobber -FilePath $path
    Write-Host 'A password was generated. See data\appsettings.json.'
}
$config = Get-Content -Encoding UTF8 -LiteralPath $path -Raw | ConvertFrom-Json
if ([string]::IsNullOrWhiteSpace($config.AppSettings.UserName) -or [string]::IsNullOrWhiteSpace($config.AppSettings.Password)) {
    throw 'Set AppSettings.UserName and Password in data\appsettings.json.'
}
$env:CLIPNEO_USER = $config.AppSettings.UserName
$env:CLIPNEO_PASSWORD = $config.AppSettings.Password
$env:CLIPNEO_PORT = [string]$config.Port
$env:CLIPNEO_DB = Join-Path $dir 'clipneo.sqlite3'
if ((Test-Path '.\data\server\data\history.db') -and !(Test-Path $env:CLIPNEO_DB)) {
    throw 'Migrate the old server before starting. See README.md.'
}
& "$PSScriptRoot\ClipNeo-Server.exe"
exit $LASTEXITCODE
