//! Installing from the exe itself: a copy under `%LOCALAPPDATA%\Programs\GTA VI RPC`, a Start Menu shortcut and an
//! entry in Settings > Apps (the HKCU Uninstall key) so it can be removed like any program. No installer file:
//! the one download does it on request, and the auto-updater keeps the installed copy current in place.
//! `--uninstall` undoes it (Settings > Apps runs that).

use std::path::PathBuf;

use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO};

const NAME: &str = "GTA VI RPC";
const EXE: &str = "vi-rpc.exe";
const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\GTA VI RPC";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `%LOCALAPPDATA%\Programs\GTA VI RPC`
pub fn dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join(NAME))
}

pub fn installed_exe() -> Option<PathBuf> {
    Some(dir()?.join(EXE))
}

/// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\GTA VI RPC.lnk`
fn shortcut() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Microsoft").join("Windows").join("Start Menu").join("Programs").join(format!("{NAME}.lnk")))
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Whether this process runs from the installed location.
pub fn running_installed() -> bool {
    match (std::env::current_exe(), installed_exe()) {
        (Ok(me), Some(it)) => same_file(&me, &it),
        _ => false,
    }
}

/// Whether an installed copy exists (this one or another).
pub fn is_installed() -> bool {
    installed_exe().is_some_and(|p| p.is_file())
}

/// The marker for "asked once, said no".
fn declined_marker() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("vi-rpc").join("no-install"))
}

/// On a first interactive start from somewhere else: offers the install once. Returns true when the installed
/// copy was started and this process should exit.
pub fn offer() -> bool {
    if running_installed() || is_installed() || declined_marker().is_some_and(|m| m.exists()) {
        return false;
    }
    let text = wide(&format!(
        "Install {NAME} to your Start Menu?\n\nIt copies itself to %LOCALAPPDATA%\\Programs\\{NAME}, adds a Start Menu shortcut and an entry in Settings > Apps for removal. Updates keep the installed copy current.\n\nNo keeps it running from where it is (asked once; the tray menu can install later)."
    ));
    let caption = wide(NAME);
    // SAFETY: NUL-terminated strings that outlive the call.
    let answer = unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_YESNO | MB_ICONQUESTION) };
    if answer != IDYES {
        if let Some(m) = declined_marker() {
            if let Some(d) = m.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(m, "the Start Menu install was declined once; delete this file to be asked again\r\n");
        }
        return false;
    }
    match install_and_start() {
        Ok(()) => true,
        Err(e) => {
            crate::log::say(format!("vi-rpc: install failed ({e}); running from here"));
            false
        }
    }
}

/// Copies this exe to the install folder, makes the shortcut and the Apps entry, starts the installed copy.
pub fn install_and_start() -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = dir().ok_or("no %LOCALAPPDATA%")?;
    let target = dir.join(EXE);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if !same_file(&me, &target) {
        // an installed copy may be running: rename it aside first (Windows allows that), as the updater does
        let old = dir.join("vi-rpc.old.exe");
        let _ = std::fs::remove_file(&old);
        if target.exists() {
            std::fs::rename(&target, &old).map_err(|e| format!("could not replace the installed copy: {e}"))?;
        }
        std::fs::copy(&me, &target).map_err(|e| e.to_string())?;
        // the config beside this exe, if any, goes along
        if let Ok(cfg) = std::fs::read(me.with_file_name("vi-rpc.toml")) {
            let _ = std::fs::write(dir.join("vi-rpc.toml"), cfg);
        }
    }
    make_shortcut(&target)?;
    register(&target)?;
    crate::log::say(format!("vi-rpc: installed to {}", dir.display()));
    if !same_file(&me, &target) {
        crate::app::release_instance();
        std::process::Command::new(&target).spawn().map_err(|e| format!("the installed copy did not start: {e}"))?;
    }
    Ok(())
}

/// The Start Menu shortcut, through the shell's COM object via PowerShell (part of every Windows).
fn make_shortcut(target: &std::path::Path) -> Result<(), String> {
    let lnk = shortcut().ok_or("no %APPDATA%")?;
    let script = format!(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath = '{}'; $s.WorkingDirectory = '{}'; $s.IconLocation = '{},0'; $s.Description = 'Discord Rich Presence for GTA VI'; $s.Save()",
        lnk.to_string_lossy().replace('\'', "''"),
        target.to_string_lossy().replace('\'', "''"),
        target.parent().map(|p| p.to_string_lossy().replace('\'', "''")).unwrap_or_default(),
        target.to_string_lossy().replace('\'', "''"),
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .output()
        .map_err(|e| format!("powershell: {e}"))?;
    if !out.status.success() || !lnk.is_file() {
        return Err(format!("the shortcut was not made: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// The Settings > Apps entry (HKCU, so no elevation).
fn register(target: &std::path::Path) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ};
    let size_kb = std::fs::metadata(target).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    let exe = target.to_string_lossy().to_string();
    let dir = target.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let strings: [(&str, String); 8] = [
        ("DisplayName", NAME.to_string()),
        ("DisplayVersion", crate::update::VERSION.to_string()),
        ("Publisher", "c4k3ss".to_string()),
        ("DisplayIcon", exe.clone()),
        ("InstallLocation", dir),
        ("UninstallString", format!("\"{exe}\" --uninstall")),
        ("URLInfoAbout", crate::app::REPO_URL.to_string()),
        ("HelpLink", crate::app::REPO_URL.to_string()),
    ];
    let key_name = wide(UNINSTALL_KEY);
    // SAFETY: NUL-terminated names and value buffers whose byte lengths are passed.
    unsafe {
        let mut key = std::ptr::null_mut();
        if RegCreateKeyExW(HKEY_CURRENT_USER, key_name.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, std::ptr::null(), &mut key, std::ptr::null_mut()) != 0 {
            return Err("could not write the Apps entry".to_string());
        }
        for (name, value) in &strings {
            let v = wide(value);
            RegSetValueExW(key, wide(name).as_ptr(), 0, REG_SZ, v.as_ptr() as *const u8, (v.len() * 2) as u32);
        }
        for (name, value) in [("NoModify", 1u32), ("NoRepair", 1), ("EstimatedSize", size_kb)] {
            RegSetValueExW(key, wide(name).as_ptr(), 0, REG_DWORD, &value as *const u32 as *const u8, 4);
        }
        RegCloseKey(key);
    }
    Ok(())
}

/// Removes the shortcut, the Apps entry, the Run entry and the install folder (this exe included, after exit).
pub fn uninstall() {
    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
    let text = wide(&format!("Remove {NAME} from this PC?\n\nThe Start Menu shortcut, the Settings > Apps entry, the start-with-Windows setting and the program folder go; the log and settings under %LOCALAPPDATA%\\vi-rpc stay."));
    let caption = wide(NAME);
    // SAFETY: NUL-terminated strings that outlive the call.
    if unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_YESNO | MB_ICONQUESTION) } != IDYES {
        return;
    }
    if let Some(l) = shortcut() {
        let _ = std::fs::remove_file(l);
    }
    crate::tray::set_start_with_windows(false);
    // SAFETY: a NUL-terminated key name.
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(UNINSTALL_KEY).as_ptr()) };
    if let Some(dir) = dir() {
        // this exe cannot delete itself while it runs: a detached shell removes the folder after a pause
        let script = format!("timeout /t 2 /nobreak >nul & rmdir /s /q \"{}\"", dir.display());
        let _ = std::process::Command::new("cmd").args(["/c", &script]).spawn();
    }
}
