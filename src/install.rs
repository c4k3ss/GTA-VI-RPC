//! Installing from the exe itself: a copy under `%LOCALAPPDATA%\Programs\GTA VI RPC`, a Start Menu shortcut and an
//! entry in Settings > Apps (the HKCU Uninstall key) so it can be removed like any program. No installer file:
//! the one download does it on request, and the auto-updater keeps the installed copy current in place.
//! `--uninstall` undoes it (Settings > Apps runs that): it asks the running copy to quit first.
//!
//! Paths never go into a script's text: PowerShell reads them from environment variables, so a folder name with
//! quotes, `$` or `%` in it is just a name.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO};

use crate::app;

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

fn same_file(a: &Path, b: &Path) -> bool {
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

fn ask(text: &str) -> bool {
    let text = wide(text);
    let caption = wide(NAME);
    // SAFETY: NUL-terminated strings that outlive the call.
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

/// On a first interactive start from somewhere else: offers the install once. Returns true when the installed
/// copy was started and this process should exit.
pub fn offer() -> bool {
    if running_installed() || is_installed() || declined_marker().is_some_and(|m| m.exists()) {
        return false;
    }
    let yes = ask(&format!(
        "Install {NAME} to your Start Menu?\n\nIt copies itself to %LOCALAPPDATA%\\Programs\\{NAME}, adds a Start Menu shortcut and an entry in Settings > Apps for removal. Updates keep the installed copy current.\n\nNo keeps it running from where it is (asked once; the tray menu can install later)."
    ));
    if !yes {
        if let Some(m) = declined_marker() {
            if let Some(d) = m.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(m, "the Start Menu install was declined once; delete this file to be asked again\r\n");
        }
        return false;
    }
    match install_and_start() {
        Ok(true) => true,
        Ok(false) => false,
        Err(e) => {
            crate::log::say(format!("GTA VI RPC: install failed ({e}); running from here"));
            false
        }
    }
}

/// Copies this exe to the install folder, makes the shortcut and the Apps entry, and starts the installed copy
/// with this process's arguments. Returns whether the installed copy was started (so this one should exit).
/// Holds the swap lock, so it never interleaves with an update's exe swap.
pub fn install_and_start() -> Result<bool, String> {
    let _swap = app::SWAP.lock().unwrap_or_else(|e| e.into_inner());
    if app::STOP.load(Ordering::SeqCst) {
        return Err("stopping".to_string());
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = dir().ok_or("no %LOCALAPPDATA%")?;
    let target = dir.join(EXE);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let here = same_file(&me, &target);
    if !here {
        // an installed copy may exist: rename it aside first (Windows allows that, even while it runs), and put
        // it back if the copy fails
        let old = dir.join("vi-rpc.old.exe");
        let _ = std::fs::remove_file(&old);
        let had_old = target.exists();
        if had_old {
            std::fs::rename(&target, &old).map_err(|e| format!("could not replace the installed copy: {e}"))?;
        }
        if let Err(e) = std::fs::copy(&me, &target) {
            let _ = std::fs::remove_file(&target);
            if had_old {
                let _ = std::fs::rename(&old, &target);
            }
            return Err(format!("copy failed: {e}"));
        }
        // the config beside this exe, if any, goes along
        if let Ok(cfg) = std::fs::read(me.with_file_name("vi-rpc.toml")) {
            let _ = std::fs::write(dir.join("vi-rpc.toml"), cfg);
        }
    }
    make_shortcut(&target)?;
    register(&target)?;
    crate::log::say(format!("GTA VI RPC: installed to {}", dir.display()));
    if here {
        return Ok(false);
    }
    // hand over: let go of the single-instance mutex, start the installed copy with the same arguments; if it
    // does not start, take the mutex back and go on from here
    app::release_instance();
    match std::process::Command::new(&target).args(std::env::args().skip(1)).spawn() {
        Ok(_) => Ok(true),
        Err(e) => {
            if !app::claim_instance() {
                app::STOP.store(true, Ordering::SeqCst);
            }
            Err(format!("the installed copy did not start: {e}"))
        }
    }
}

/// Runs a PowerShell one-liner (part of every Windows) with values passed as environment variables.
fn powershell(script: &str, env: &[(&str, &Path)]) -> Result<(), String> {
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().map_err(|e| format!("powershell: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

/// The Start Menu shortcut, through the shell's COM object.
fn make_shortcut(target: &Path) -> Result<(), String> {
    let lnk = shortcut().ok_or("no %APPDATA%")?;
    let dir = target.parent().ok_or("no folder")?.to_path_buf();
    powershell(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:VI_RPC_LNK); $s.TargetPath = $env:VI_RPC_EXE; $s.WorkingDirectory = $env:VI_RPC_DIR; $s.IconLocation = $env:VI_RPC_EXE + ',0'; $s.Description = 'Discord Rich Presence for GTA VI'; $s.Save()",
        &[("VI_RPC_LNK", &lnk), ("VI_RPC_EXE", target), ("VI_RPC_DIR", &dir)],
    )
    .map_err(|e| format!("the shortcut was not made: {e}"))?;
    if !lnk.is_file() {
        return Err("the shortcut was not made".to_string());
    }
    Ok(())
}

/// The Settings > Apps entry (HKCU, so no elevation).
fn register(target: &Path) -> Result<(), String> {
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
        ("URLInfoAbout", app::REPO_URL.to_string()),
        ("HelpLink", app::REPO_URL.to_string()),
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

/// Removes the shortcut, the Apps entry, the Run entry and the install folder. A running copy is asked to quit
/// first (the quit event) and given a few seconds; the folder goes after this process has exited too, since
/// this exe is usually the installed one.
pub fn uninstall() {
    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
    if !ask(&format!("Remove {NAME} from this PC?\n\nThe Start Menu shortcut, the Settings > Apps entry, the start-with-Windows setting and the program folder go; the log and settings under %LOCALAPPDATA%\\vi-rpc stay.")) {
        return;
    }
    app::request_quit();
    let t0 = Instant::now();
    let mut alone = false;
    while t0.elapsed() < Duration::from_secs(8) {
        if app::claim_instance() {
            alone = true; // the running copy is gone (or there was none)
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if !alone {
        let text = wide(&format!("{NAME} is still running and did not stop. Quit it from the tray, then remove it again."));
        let caption = wide(NAME);
        // SAFETY: NUL-terminated strings that outlive the call.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), 0) };
        return;
    }
    if let Some(l) = shortcut() {
        let _ = std::fs::remove_file(l);
    }
    crate::tray::set_start_with_windows(false);
    // SAFETY: a NUL-terminated key name.
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(UNINSTALL_KEY).as_ptr()) };
    if let Some(dir) = dir() {
        // this exe cannot delete itself while it runs: a detached PowerShell removes the folder after a pause,
        // retrying while the exe is still locked
        let script = "Start-Sleep -Seconds 2; for ($i = 0; $i -lt 20; $i++) { try { Remove-Item -LiteralPath $env:VI_RPC_DIR -Recurse -Force -ErrorAction Stop; break } catch { Start-Sleep -Milliseconds 500 } }";
        // (its working directory outside the folder: Windows keeps a process's current directory locked)
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-ExecutionPolicy", "Bypass", "-Command", script])
            .env("VI_RPC_DIR", &dir)
            .current_dir(std::env::temp_dir())
            .spawn();
    }
}
