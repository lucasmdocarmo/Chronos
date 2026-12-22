#!/bin/sh
# Builds Chronos if needed, starts it and opens the dashboard.
cd "$(dirname "$0")" || exit 1
command -v cargo >/dev/null || { echo "Rust is not installed. Get it from https://rustup.rs and run this again."; exit 1; }
exec cargo run --release -- "$@"
