// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // When ssh starts the app to ask for a server's password (VPS connect), answer and exit.
    ocadox_core::askpass::answer_if_asked();
    ocadox_app_lib::run();
}
