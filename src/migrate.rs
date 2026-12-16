//! v0.4.0, the last version of this app: GTA VI RPC is now an .asi mod that runs inside the game. One box says so and
//! offers to uninstall this app (and opens the release page with the mod), or to keep it. "Don't ask again" with Keep
//! stops the box for good; Keep alone, or closing the box, asks again at the next start.
//!
//! The box waits while the game runs (an update can land mid-session), never blocks the presence or the tray, and is
//! not shown at all with `--no-tray` (a launcher's bundle promises an invisible app; this only logs there).

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::app;

pub const RELEASE_URL: &str = "https://github.com/c4k3ss/GTA-VI-RPC/releases/latest";
const NAME: &str = "GTA VI RPC";

const TITLE: &str = "GTA VI RPC is now a game mod";
const TEXT: &str = "From v0.4.0, GTA VI RPC runs inside the game as an .asi mod (for larp, VODKA, VISE and other loaders that load .asi files), and it shows where you are: the area, the building you are in and the street.\n\nThis app gets no more updates. Uninstall removes it and opens the release page, where you download vi_rpc.asi and see how to install it. Keep this version and it goes on working as before.";
const BUTTON_UNINSTALL: i32 = 100;
const BUTTON_KEEP: i32 = 101;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `%LOCALAPPDATA%\vi-rpc\asi-notice-off`: "Keep, don't ask again" was chosen.
fn marker() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("vi-rpc").join("asi-notice-off"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Uninstall,
    /// Keep; `true` = don't ask again.
    Keep(bool),
}

/// The choice for a pressed button and the tick box (anything but Uninstall keeps: the box closed, Escape).
fn choice(button: i32, dont_ask: bool) -> Choice {
    if button == BUTTON_UNINSTALL { Choice::Uninstall } else { Choice::Keep(button == BUTTON_KEEP && dont_ask) }
}

type TaskDialogIndirectFn = unsafe extern "system" fn(
    *const windows_sys::Win32::UI::Controls::TASKDIALOGCONFIG,
    *mut i32,
    *mut i32,
    *mut i32,
) -> i32;

/// The box: a task dialog (two buttons and the tick box), or a Yes/No/Cancel message box where Common Controls 6
/// is not there (the exe's manifest asks for it; looked up at run time, so a missing one cannot stop the exe).
pub fn ask() -> Choice {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::UI::Controls::{TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TD_INFORMATION_ICON};
    let caption = wide(NAME);
    let title = wide(TITLE);
    let text = wide(TEXT);
    let uninstall = wide("Uninstall");
    let keep = wide("Keep this version");
    let tick = wide("Don't ask again");
    let lib = wide("comctl32.dll");
    // SAFETY: comctl32 is a system DLL; the pointer is only used as the documented TaskDialogIndirect signature, and
    // every string and the button array outlive the call.
    unsafe {
        let module = LoadLibraryW(lib.as_ptr());
        let proc = if module.is_null() { None } else { GetProcAddress(module, b"TaskDialogIndirect\0".as_ptr()) };
        if let Some(p) = proc {
            let f: TaskDialogIndirectFn = std::mem::transmute(p);
            let buttons = [
                TASKDIALOG_BUTTON { nButtonID: BUTTON_UNINSTALL, pszButtonText: uninstall.as_ptr() },
                TASKDIALOG_BUTTON { nButtonID: BUTTON_KEEP, pszButtonText: keep.as_ptr() },
            ];
            let mut cfg: TASKDIALOGCONFIG = std::mem::zeroed();
            cfg.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as u32;
            cfg.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW;
            cfg.pszWindowTitle = caption.as_ptr();
            cfg.Anonymous1.pszMainIcon = TD_INFORMATION_ICON;
            cfg.pszMainInstruction = title.as_ptr();
            cfg.pszContent = text.as_ptr();
            cfg.cButtons = buttons.len() as u32;
            cfg.pButtons = buttons.as_ptr();
            cfg.nDefaultButton = BUTTON_UNINSTALL;
            cfg.pszVerificationText = tick.as_ptr();
            let (mut button, mut radio, mut ticked) = (0i32, 0i32, 0i32);
            if f(&cfg, &mut button, &mut radio, &mut ticked) >= 0 {
                return choice(button, ticked != 0);
            }
        }
        // no task dialog (or it failed): the same three choices in a message box
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDNO, IDYES, MB_ICONINFORMATION, MB_YESNOCANCEL};
        let text = wide(&format!("{TITLE}\n\n{TEXT}\n\nYes: uninstall this app and open the release page.\nNo: keep this version (then choose whether to ask again).\nCancel: close this note (asked again next time)."));
        match MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_YESNOCANCEL | MB_ICONINFORMATION) {
            IDYES => Choice::Uninstall,
            IDNO => {
                let text = wide("Keep this version and don't ask again?");
                Choice::Keep(MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_YESNOCANCEL | MB_ICONINFORMATION) == IDYES)
            }
            _ => Choice::Keep(false),
        }
    }
}

/// Starts the box on a thread of its own, once the game is not running; nothing when "don't ask again" was chosen
/// or with `--no-tray`.
pub fn spawn(no_tray: bool) {
    if marker().is_some_and(|m| m.exists()) {
        return;
    }
    if no_tray {
        crate::log::say(format!("GTA VI RPC: this app gets no more updates; the presence is now an .asi mod: {RELEASE_URL}"));
        return;
    }
    let _ = std::thread::Builder::new().name("asi-notice".into()).spawn(|| {
        let mut said = false;
        loop {
            if app::STOP.load(Ordering::Relaxed) {
                return;
            }
            if crate::layer::find().is_none() {
                break;
            }
            if !said {
                crate::log::say("GTA VI RPC: a note about the new .asi mod waits until the game is closed");
                said = true;
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        let c = ask();
        crate::log::say(format!("GTA VI RPC: .asi notice: {c:?}"));
        match c {
            Choice::Uninstall => uninstall_now(),
            Choice::Keep(true) => {
                if let Some(m) = marker() {
                    if let Some(d) = m.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    let _ = std::fs::write(m, "the note about the .asi mod was dismissed for good; delete this file to see it again\r\n");
                }
            }
            Choice::Keep(false) => {}
        }
    });
}

/// Uninstall chosen in the box: this running copy clears Discord and leaves; the Start Menu shortcut, the Settings >
/// Apps entry and the start-with-Windows entry go, then the installed folder, or this exe where it was not installed
/// (and the update leftovers beside it), once the process has exited. The release page opens. The log and settings
/// under %LOCALAPPDATA%\vi-rpc stay, as with `--uninstall`.
fn uninstall_now() {
    // Take the shutdown lock before STOP: main must not exit before removal has been scheduled.
    let _swap = app::SWAP.lock().unwrap_or_else(|e| e.into_inner());
    if app::STOP.load(Ordering::SeqCst) {
        return;
    }
    app::STOP.store(true, Ordering::SeqCst);
    let t0 = Instant::now();
    while !app::WORKER_DONE.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    crate::install::unregister();
    crate::tray::set_start_with_windows(false);
    let mut files: Vec<PathBuf> = Vec::new();
    let dir = crate::install::dir().filter(|d| d.is_dir());
    if !crate::install::running_installed() {
        if let Ok(me) = std::env::current_exe() {
            files.push(me.with_file_name("vi-rpc.old.exe"));
            files.push(me.with_file_name("vi-rpc.new.exe"));
            files.push(me);
        }
    }
    crate::install::remove_after_exit(dir.as_deref(), &files);
    crate::tray::open_url(RELEASE_URL);
    crate::log::say("GTA VI RPC: uninstalled from the .asi notice; the release page is open");
    // Keep the single-instance handle until process exit, including while removal is being scheduled.
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn choices() {
        assert_eq!(choice(BUTTON_UNINSTALL, false), Choice::Uninstall);
        assert_eq!(choice(BUTTON_UNINSTALL, true), Choice::Uninstall);
        assert_eq!(choice(BUTTON_KEEP, false), Choice::Keep(false));
        assert_eq!(choice(BUTTON_KEEP, true), Choice::Keep(true));
        assert_eq!(choice(2 /* IDCANCEL: the box closed */, false), Choice::Keep(false));
        assert_eq!(choice(2, true), Choice::Keep(false));
    }
}
