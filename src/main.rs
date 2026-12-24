//! Baryframe: the desktop app. All of it is in the library; on Windows this opens the window (app.py's __main__).
#![cfg_attr(windows, windows_subsystem = "windows")]
fn main() {
    #[cfg(windows)]
    freehand::gui::run();
    #[cfg(not(windows))]
    eprintln!("Baryframe is a Windows desktop app. Build it for x86_64-pc-windows-gnu or -msvc.");
}
