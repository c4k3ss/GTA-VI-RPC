//! v0.4.0 is the last version of this app (the presence is an .asi mod now), so it no longer updates itself. What
//! remains: its version, and the clean-up of the previous exe that the 0.3.x updater left beside it when it swapped
//! this one in.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Removes the previous exe left by an update, if any. Called once this version has run for a while, so a
/// broken update that dies at start leaves the old exe next to it for the user.
pub fn clean_old() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_file_name("vi-rpc.old.exe"));
    }
}
