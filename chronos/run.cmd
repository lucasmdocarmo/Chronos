@echo off
rem Builds Chronos if needed, starts it and opens the dashboard.
cd /d "%~dp0"
where cargo >nul 2>nul || (echo Rust is not installed. Get it from https://rustup.rs and run this again. & pause & exit /b 1)
cargo run --release -- %*
if errorlevel 1 pause
