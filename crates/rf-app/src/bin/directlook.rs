#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! DirectLook: Hızlı Bakış, rustyfiles'tan ayrı süreç.

#[cfg(windows)]
fn main() {
    rf_app::look::app::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("directlook: the Linux port is not complete yet");
}
