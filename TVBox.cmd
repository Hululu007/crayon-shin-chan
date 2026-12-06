@echo off
title TVBox Rust 0.1.14 - Development
cd /d "%~dp0"
cargo run --locked --manifest-path native-rust/xtask/Cargo.toml -- run %*
exit /b %errorlevel%
