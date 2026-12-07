#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! The package-named entry point (`cargo build -p rf-app` → `target/debug/rf-app`).
//! The shipped Windows executable keeps its `rustyfiles` name in the other target.

fn main() {
    rf_app::main();
}
