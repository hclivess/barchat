// no console window behind the GUI on Windows
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    // BARCHAT_SELFTEST=<host:port of a local fake server>: log in, join, talk, drive the real
    // interface without a window, exit 0 on success. Loopback only.
    if let Ok(target) = std::env::var("BARCHAT_SELFTEST") {
        std::process::exit(match barchat::selftest::run(&target) {
            Ok(()) => 0,
            Err(e) => {
                barchat::selftest::report(&format!("self-test FAILED: {e}"));
                1
            }
        });
    }
    // one barchat at a time: two would log in the same account twice and the server drops both
    // in turn. A second start brings the running one to the front and ends.
    if !barchat::single::claim() {
        return;
    }
    #[cfg(windows)]
    set_app_id();
    if let Err(e) = barchat::gui::run() {
        barchat::selftest::report(&format!("barchat could not start: {e}"));
        std::process::exit(1);
    }
}

/// Group our windows and notifications under our own name in the taskbar.
#[cfg(windows)]
fn set_app_id() {
    barchat::desktop::register_app_id(barchat::store::Store::default_location().dir());
    let id: Vec<u16> = barchat::desktop::APP_ID.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated wide string that lives for the call.
    unsafe {
        windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(id.as_ptr());
    }
}
