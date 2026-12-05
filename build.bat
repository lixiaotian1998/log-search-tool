@echo off
setlocal
chcp 65001 >nul
cd /d "%~dp0"
where cargo.exe >nul 2>nul || goto wsl_build
set "CARGO_TARGET_DIR=%CD%\build\rust"
cargo build --locked --release --target x86_64-pc-windows-msvc --manifest-path src-tauri\Cargo.toml
if errorlevel 1 goto wsl_build
if not exist dist mkdir dist
set "RELEASE_STAGE=dist\.logsearch-%RANDOM%-%RANDOM%.exe"
copy /b /y "%CARGO_TARGET_DIR%\x86_64-pc-windows-msvc\release\logsearch-desktop.exe" "%RELEASE_STAGE%" >nul
if errorlevel 1 exit /b 1
move /y "%RELEASE_STAGE%" "dist\日志检索工具.exe" >nul
if errorlevel 1 exit /b 1
echo 已生成 dist\日志检索工具.exe
exit /b 0

:wsl_build
wsl -- bash packaging/build-windows.sh
exit /b %ERRORLEVEL%
