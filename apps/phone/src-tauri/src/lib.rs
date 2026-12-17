//! The Ocadox phone app. All of Ocadox runs on your PC, with your models; this
//! app pairs with it (by scanning the code under Limits > Phone access) and
//! shows the same page phone access serves, adding what a browser can't:
//! a home-screen app that remembers your PCs, tries your home network and
//! then Tailscale, and native notifications when a task finishes, fails or
//! needs you. Nothing goes through a cloud service.

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default().plugin(tauri_plugin_notification::init());
    #[cfg(mobile)]
    let app = app.plugin(tauri_plugin_barcode_scanner::init());
    if let Err(e) = app.run(tauri::generate_context!()) {
        eprintln!("Ocadox couldn't start: {e}");
    }
}
