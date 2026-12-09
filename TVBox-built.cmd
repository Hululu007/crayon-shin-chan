@echo off
title TVBox Rust 0.1.15 - Built
cd /d "%~dp0"
if not exist "%~dp0native-rust\target\debug\crayon-rust.exe" (
  echo [TVBox] Rust desktop executable not found.
  echo [TVBox] Build first: cd native-rust ^&^& cargo xtask build
  exit /b 1
)
"%~dp0native-rust\target\debug\crayon-rust.exe" %*
exit /b %errorlevel%
