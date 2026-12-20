@echo off
setlocal
cd /d "%~dp0.."
cargo build --release --locked --target x86_64-pc-windows-msvc
if errorlevel 1 exit /b 1
if not exist "dist\ClipNeo-0.7.0" mkdir "dist\ClipNeo-0.7.0"
copy /Y "target\x86_64-pc-windows-msvc\release\clipneo.exe" "dist\ClipNeo-0.7.0\ClipNeo.exe" >nul
if errorlevel 1 exit /b 1
copy /Y "src\panel\files\LICENSE" "dist\ClipNeo-0.7.0\file-icons-LICENSE.txt" >nul
if errorlevel 1 exit /b 1
echo Built dist\ClipNeo-0.7.0\ClipNeo.exe
