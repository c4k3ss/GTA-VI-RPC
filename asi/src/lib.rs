//! vi_rpc: Discord Rich Presence for GTA VI (the Xbox Series build 1.0.2.1 on a PC runtime), as a plain DLL for any
//! .asi loader (larp's Larp\mods\, VISE's plugins\, ViceASI). It finds the game by its code, reads the game's own clock
//! and the place names its HUD would show (reads only: it patches nothing and calls no game code), and talks to Discord
//! over its local pipe from a thread of its own, with a timeout on every read and write. It updates itself from the
//! project's GitHub releases (update.rs; `auto_update` in vi_rpc.toml).
#![allow(clippy::missing_safety_doc)]
mod discord;
mod game;
mod place;
mod text;
mod update;

use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GetLastError, BOOL, ERROR_ALREADY_EXISTS, HINSTANCE, HMODULE, TRUE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                                                GET_MODULE_HANDLE_EX_FLAG_PIN};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{CreateMutexW, CreateThread};

/// The Discord application "Grand Theft Auto VI" (its art: the large image "game").
const APP_ID: &str = "1575527746090565632";
/// How often the presence is brought up to date. Discord takes at most 5 updates in 20 s.
const TICK: Duration = Duration::from_secs(15);

static mut OUR_MODULE: HMODULE = std::ptr::null_mut();
static STARTED: AtomicBool = AtomicBool::new(false);
static LINES: AtomicUsize = AtomicUsize::new(0);
/// Set when the presence thread ends (a bug of ours that panicked, or a start that stopped): update.rs does not confirm
/// a new version then.
static PRESENCE_DOWN: AtomicBool = AtomicBool::new(false);
const MAX_LINES: usize = 5000;

/// Log file next to the DLL: vi_rpc.log (append; each line cut to 500 characters, at most MAX_LINES lines a session).
/// Over 1 MiB at start-up, it becomes vi_rpc.old.log and a new one begins (rotate_log).
pub fn log(msg: &str) {
    let n = LINES.fetch_add(1, Ordering::Relaxed);
    if n > MAX_LINES { return; }
    let msg = if n == MAX_LINES { "log full for this session: nothing more is written until the game restarts" } else { msg };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(our_dir().join("vi_rpc.log")) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let msg: String = msg.chars().take(500).map(|c| if c.is_control() { ' ' } else { c }).collect(); // one line each
        // the whole line in one write: lines of two threads never interleave
        let _ = f.write_all(format!("{:>6} {}\n", t % 100000, msg).as_bytes());
    }
}

fn rotate_log() {
    let (log, old) = (our_dir().join("vi_rpc.log"), our_dir().join("vi_rpc.old.log"));
    if std::fs::metadata(&log).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&log, &old);
    }
}

/// This DLL's file (vi_rpc.asi).
pub fn our_path() -> std::path::PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(OUR_MODULE, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

pub fn our_dir() -> std::path::PathBuf {
    our_path().parent().map(|d| d.to_path_buf()).unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// A path as the log shows it, without the player's Windows user name (logs get pasted into public issues): the profile
/// folder reads %USERPROFILE%, and the name reads <user> wherever else it shows (C:\Users\<name>, Wine's \home\<name>,
/// or any folder named like the profile).
pub fn log_path(p: &std::path::Path) -> String {
    let user = std::env::var("USERNAME").ok();
    hide_user(p, std::env::var_os("USERPROFILE").map(std::path::PathBuf::from).as_deref(), user.as_deref())
}

fn hide_user(p: &std::path::Path, home: Option<&std::path::Path>, user: Option<&str>) -> String {
    use std::path::{Component, Prefix};
    // \\?\C: is C: and \\?\UNC\server\share is \\server\share: the same folder either way
    let key = |c: &Component| match c {
        Component::Prefix(x) => match x.kind() {
            Prefix::VerbatimDisk(d) | Prefix::Disk(d) => format!("{}:", (d as char).to_ascii_lowercase()),
            Prefix::VerbatimUNC(s, h) | Prefix::UNC(s, h) => format!(r"\\{}\{}", s.to_string_lossy(), h.to_string_lossy()).to_lowercase(),
            _ => c.as_os_str().to_string_lossy().to_lowercase(),
        },
        _ => c.as_os_str().to_string_lossy().to_lowercase(),
    };
    let parts: Vec<Component> = p.components().collect();
    let hs: Vec<Component> = home.map(|h| h.components().collect()).unwrap_or_default();
    // the profile's own folder name; a home of only a drive (or nothing) would match every path on it
    let name = match hs.last() { Some(c @ Component::Normal(_)) => Some(key(c)), _ => None };
    // the profile folder's name and the account name: they differ after a rename, or as C:\Users\Bob.PC
    let names: Vec<String> = name.iter().cloned().chain(user.map(str::to_lowercase)).filter(|n| !n.is_empty()).collect();
    let named = |n: &str| names.iter().any(|x| x == n);
    let inside = name.is_some() && parts.len() >= hs.len() && parts.iter().zip(&hs).all(|(a, b)| key(a) == key(b));
    let (mut out, skip) = if inside { (std::path::PathBuf::from("%USERPROFILE%"), hs.len()) } else { (std::path::PathBuf::new(), 0) };
    let (mut normal, mut users) = (0, false);
    for c in &parts[skip..] {
        if let Component::Prefix(x) = c {
            if let Prefix::UNC(s, h) | Prefix::VerbatimUNC(s, h) = x.kind() {
                // a server or share named like the user: \\server\Bob
                let hide = |n: &std::ffi::OsStr| {
                    let n = n.to_string_lossy();
                    if named(&n.to_lowercase()) { "<user>".to_string() } else { n.into_owned() }
                };
                out.push(format!(r"\\{}\{}", hide(s), hide(h)));
                continue;
            }
        }
        if let Component::Normal(_) = c {
            normal += 1;
            let k = key(c);
            if (normal == 2 && users) || named(&k) { out.push("<user>"); continue; }
            if normal == 1 && !inside { users = k == "users" || k == "home"; }
        }
        out.push(c.as_os_str());
    }
    out.display().to_string()
}

/// The presence thread still runs (update.rs: a new version is confirmed only then).
pub fn presence_alive() -> bool { !PRESENCE_DOWN.load(Ordering::SeqCst) }

/// rundll32 hosts only helpers (update.rs vi_box: the update boxes); any other host is a game runtime or something that
/// loads .asi files.
fn host_is_rundll32() -> bool {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    String::from_utf16_lossy(&buf[..n]).to_lowercase().ends_with("\\rundll32.exe")
}

/// A bug of ours that panics is logged and ends only the presence thread; the game goes on (Cargo.toml: unwind).
fn log_panics() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log(&format!("BUG (please report it with this log): {info}"));
        print(info);
    }));
}

unsafe extern "system" fn main_thread(_: *mut core::ffi::c_void) -> u32 {
    log_panics();
    let r = std::panic::catch_unwind(run);
    PRESENCE_DOWN.store(true, Ordering::SeqCst);
    match r { Ok(()) => 0, Err(_) => 1 }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The names at the player's place, per slot of place.rs (None: empty, skipped, or no name found), and the street.
#[derive(Default)]
struct Here { slots: [Option<String>; place::SLOT_COUNT], street: Option<String> }

/// Slots that name the building or room the player is in, first one wins (the HUD shows 9 before 11; a business,
/// slot 11, reads better on its own line than a room in it).
const BUILDING: [usize; 2] = [11, 9];
/// Slots that name the area, finest first, as the HUD picks them (it leaves slot 10 out).
const AREA: [usize; 9] = [8, 7, 6, 5, 4, 3, 2, 1, 0];
/// Slots that can follow the area as the wider place (neighbourhood, city, sub-county, county); state level left out.
const WIDER: [usize; 4] = [5, 4, 3, 1];

fn same(a: &str, b: &str) -> bool { a.to_lowercase() == b.to_lowercase() }
fn inside(outer: &str, inner: &str) -> bool { outer.to_lowercase().contains(&inner.to_lowercase()) }

/// The first line for a place: "In <building>, <area>", "Exploring <area>, <wider>" or "Exploring <area>"; None when
/// no slot has a name.
fn place_line(here: &Here) -> Option<String> {
    let building = BUILDING.iter().find_map(|&i| here.slots[i].as_deref());
    let area = AREA.iter().find_map(|&i| here.slots[i].as_deref().map(|n| (i, n)));
    match (building, area) {
        (Some(b), Some((_, a))) if !same(a, b) => Some(format!("In {b}, {a}")),
        (Some(b), _) => Some(format!("In {b}")),
        (None, Some((ai, a))) => {
            // the next coarser level, unless its name is already in the area's (a sub-county named after its county)
            let wider = WIDER.iter().filter(|&&i| i < ai).find_map(|&i| here.slots[i].as_deref().filter(|w| !inside(a, w)));
            Some(match wider { Some(w) => format!("Exploring {a}, {w}"), None => format!("Exploring {a}") })
        }
        (None, None) => None,
    }
}

/// Discord takes at most 128 characters a line.
fn cut(s: String) -> String { if s.chars().count() <= 128 { s } else { s.chars().take(127).chain(Some('…')).collect() } }

/// What the presence says: (details, state, what the log names: the place and street, without the clock).
fn presence_text(clock: Option<game::Clock>, here: Option<&Here>) -> (String, String, String) {
    let Some(c) = clock else { return ("Loading".into(), String::new(), String::new()) };
    let time = c.text_12h();
    match here.and_then(|h| place_line(h).map(|l| (l, h.street.clone()))) {
        Some((line, street)) => {
            let shown = format!("{line} | {}", street.as_deref().unwrap_or("-"));
            let state = match street { Some(s) => format!("{s} · {time}"), None => time };
            (cut(line), cut(state), shown)
        }
        None => ("Playing Story Mode".into(), format!("Somewhere in Leonida · {time}"), "Playing Story Mode | -".into()),
    }
}

/// The names at the player's place now; None when the place cannot be read.
unsafe fn here_now(image: usize, names: &mut text::Names) -> Option<(place::Place, Here)> {
    let p = place::read(image)?;
    let mut h = Here { street: names.get(image, p.street), ..Default::default() };
    for &i in BUILDING.iter().chain(&AREA) { h.slots[i] = names.get(image, p.slots[i]); }
    Some((p, h))
}

fn activity(details: &str, state: &str, start: i64) -> serde_json::Value {
    let mut a = serde_json::json!({
        "details": details,
        "timestamps": { "start": start },
        "assets": { "large_image": "game", "large_text": "Grand Theft Auto VI" },
    });
    if !state.is_empty() { a["state"] = state.into(); } // Discord wants 2 to 128 characters, or no state at all
    a
}

fn run() {
    rotate_log();
    log(&format!("vi_rpc {} loaded from {}", env!("CARGO_PKG_VERSION"), log_path(&our_dir())));
    // one active copy per game process (a second one, e.g. in two loaders' folders, stays idle)
    let name: Vec<u16> = format!("Local\\vi_rpc_{}", std::process::id()).encode_utf16().chain(Some(0)).collect();
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if h.is_null() || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        log("another vi_rpc is already running in this game; this copy stays idle");
        return;
    }
    // the elapsed time counts from the game's start (this DLL loads with it)
    let start = unix_now();
    // the game image, by its code. A process with none (a launcher that also loads .asi files) never gets past this and
    // is not counted as a start by the updater.
    let t0 = Instant::now();
    let mut other_since: Option<Instant> = None;
    let mut waited_logged = false;
    let mut booted = false;
    let (image, size) = loop {
        let scan = unsafe { game::scan_modules() };
        if !booted && !matches!(scan, game::Scan::Nothing) {
            booted = true;
            // a just-updated version that keeps failing: the previous one is back from the next start (update.rs)
            if !update::on_boot() { return; }
            // the update check (vi_rpc.toml auto_update / auto_update_rc) on its own thread: nothing waits for it
            update::launch();
        }
        match scan {
            game::Scan::Game { base, size, name, sig } => {
                log(&format!("game image {name} at {base:#x}: code of build 1.0.2.1 ({}/{} sites)", sig.0, sig.1));
                break (base, size);
            }
            game::Scan::Other { name, sig } => {
                if other_since.get_or_insert_with(Instant::now).elapsed().as_secs() >= 60 {
                    log(&format!("unsupported game build: {name} has other code ({}/{} sites of the Xbox build 1.0.2.1); \
                                  no presence", sig.0, sig.1));
                    update::on_unsupported();
                    return;
                }
            }
            game::Scan::Nothing => other_since = None,
        }
        if !waited_logged && t0.elapsed().as_secs() >= 60 { log("waiting for the game image (none loaded yet)"); waited_logged = true; }
        std::thread::sleep(Duration::from_secs(1));
    };
    if !unsafe { game::copy(image + game::CLOCK, &mut [0u8; 24]) } { log("the clock is not readable; no presence"); return; }
    // the place: decided once the clock runs (the world is loaded, the code long in place), and only where every piece
    // of code that uses its data is as expected
    let mut place_on: Option<bool> = None;
    let mut names = text::Names::default();
    let mut last_slots: Option<[u32; place::SLOT_COUNT]> = None;
    let mut place_readable: Option<bool> = None;
    let mut last_logged = String::new();

    let pid = std::process::id();
    let mut ipc: Option<discord::Client> = None;
    let mut next_try = Instant::now();
    let mut backoff = 5u64;
    let mut last_err = String::new();
    let mut sent = false;
    let mut last_clock: Option<game::Clock> = None;
    let mut clock_running: Option<bool> = None;
    let mut started = false;
    loop {
        let clock = unsafe { game::clock(image) };
        // research for the next step (paused / cutscene): does the clock stop? Logged when that changes.
        if let (Some(a), Some(b)) = (last_clock, clock) {
            let running = a != b;
            if clock_running != Some(running) {
                log(&format!("game clock {} ({})", if running { "running" } else { "stopped" }, b.text_12h()));
                clock_running = Some(running);
            }
        }
        // the clock runs: the game is in the world. A just-updated version counts this start (update.rs) and, once it has
        // run a minute from here, is confirmed.
        if matches!((last_clock, clock), (Some(a), Some(b)) if a != b) && !started {
            started = true;
            if !update::on_start() { return; }
            update::start();
        }
        if matches!((last_clock, clock), (Some(a), Some(b)) if a != b) && place_on.is_none() {
            let off = unsafe { game::differing(image, size, &place::SITES) };
            let (hits, sites) = (place::SITES.len() - off.len(), place::SITES.len());
            place_on = Some(off.is_empty());
            if off.is_empty() { log(&format!("place names on ({hits}/{sites} code sites)")); }
            else {
                log(&format!("place names off: {hits}/{sites} code sites match (another build, or a mod changed that code)"));
                // one line each (a log line is cut at 500 characters)
                for o in &off { log(&format!("place code site different: {o}")); }
            }
        }
        last_clock = clock;
        let here = if place_on == Some(true) && clock.is_some() { unsafe { here_now(image, &mut names) } } else { None };
        if place_on == Some(true) && clock.is_some() && place_readable != Some(here.is_some()) {
            log(if here.is_some() { "place readable" } else { "place not readable (no player ped, or its place data does not check out)" });
            place_readable = Some(here.is_some());
        }
        if let Some((p, _)) = &here {
            if last_slots != Some(p.slots) {
                let keys: Vec<String> = p.slots.iter().enumerate().filter(|(_, &k)| k != 0).map(|(i, k)| format!("{i}:{k:08x}")).collect();
                log(&format!("place keys {}", keys.join(" ")));
                last_slots = Some(p.slots);
            }
        }
        let (details, state, place) = presence_text(clock, here.as_ref().map(|(_, h)| h));
        // what is shown, logged when it changes (Discord connected or not; the clock is left out)
        let shown = if place.is_empty() { details.clone() } else { place };
        if shown != last_logged { log(&format!("presence: {shown}")); last_logged = shown; }
        if ipc.is_none() && Instant::now() >= next_try {
            match discord::Client::connect(APP_ID) {
                Ok(c) => { log("connected to Discord"); ipc = Some(c); backoff = 5; last_err.clear(); sent = false; }
                Err(e) => {
                    if e != last_err { log(&format!("Discord not reachable: {e} (trying again every minute at most)")); last_err = e; }
                    next_try = Instant::now() + Duration::from_secs(backoff);
                    backoff = (backoff * 2).min(60);
                }
            }
        }
        if let Some(c) = ipc.as_mut() {
            match c.set_activity(pid, Some(activity(&details, &state, start))) {
                Ok(()) => { if !sent { log(&format!("presence sent to Discord: {last_logged}")); sent = true; } }
                Err(discord::Error::Rejected(m)) => {
                    let e = format!("Discord rejected the presence: {m}");
                    if e != last_err { log(&e); last_err = e; }
                }
                Err(e) => {
                    log(&format!("Discord: {e}; connecting again"));
                    ipc = None;
                    next_try = Instant::now() + Duration::from_secs(5);
                }
            }
        }
        std::thread::sleep(TICK);
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(hinst: HINSTANCE, reason: u32, _: *mut core::ffi::c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        OUR_MODULE = hinst as HMODULE;
        if host_is_rundll32() { return TRUE; }
        if !STARTED.swap(true, Ordering::SeqCst) {
            // pinned: the presence thread runs our code until the process ends, so the DLL must never be unloaded
            let mut pinned: HMODULE = std::ptr::null_mut();
            GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, DllMain as *const u16, &mut pinned);
            let _ = CreateThread(std::ptr::null(), 0, Some(main_thread), std::ptr::null(), 0, std::ptr::null_mut());
        }
    }
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presence_lines() {
        let c = game::Clock { day: 21, month: 6, year: 2019, hour: 17, minute: 17, second: 0 };
        let (d, s, p) = presence_text(Some(c), None);
        assert_eq!((d.as_str(), s.as_str(), p.as_str()), ("Playing Story Mode", "Somewhere in Leonida · 5:17 PM", "Playing Story Mode | -"));
        assert_eq!(presence_text(None, None), ("Loading".to_string(), String::new(), String::new()));
        // a place with no names at all reads like no place
        assert_eq!(presence_text(Some(c), Some(&Here::default())).0, "Playing Story Mode");
        let a = activity("Loading", "", 100);
        assert!(a.get("state").is_none());
        assert_eq!(a["assets"]["large_image"], "game");
    }

    /// Made-up names (no game text in the repo).
    fn here(slots: &[(usize, &str)], street: Option<&str>) -> Here {
        let mut h = Here { street: street.map(String::from), ..Default::default() };
        for &(i, n) in slots { h.slots[i] = Some(n.to_string()); }
        h
    }
    #[test]
    fn place_layout() {
        let c = game::Clock { day: 1, month: 1, year: 2020, hour: 17, minute: 17, second: 0 };
        let show = |h: &Here| { let (d, s, _) = presence_text(Some(c), Some(h)); (d, s) };
        // a neighbourhood in a city, on a street
        let city = here(&[(0, "Statia"), (1, "Bay County"), (4, "Port Mira"), (5, "Old Mill")], Some("NE 2nd St"));
        assert_eq!(show(&city), ("Exploring Old Mill, Port Mira".into(), "NE 2nd St · 5:17 PM".into()));
        // inside a business: indoors there is no street
        let mut shop = here(&[(0, "Statia"), (4, "Port Mira"), (5, "Old Mill"), (11, "Dot Gallery")], None);
        assert_eq!(show(&shop), ("In Dot Gallery, Old Mill".into(), "5:17 PM".into()));
        // a business beats a room (slot 9) for the line
        shop.slots[9] = Some("Back Room".into());
        assert_eq!(show(&shop).0, "In Dot Gallery, Old Mill");
        shop.slots[11] = None;
        assert_eq!(show(&shop).0, "In Back Room, Old Mill");
        // countryside: a sub-county named after its county reads once
        let country = here(&[(0, "Statia"), (1, "Reed County"), (3, "North Reed County")], None);
        assert_eq!(show(&country).0, "Exploring North Reed County");
        // ...but another county name is kept
        let other = here(&[(0, "Statia"), (1, "Reed County"), (3, "Lowlands")], None);
        assert_eq!(show(&other).0, "Exploring Lowlands, Reed County");
        // only the state
        assert_eq!(show(&here(&[(0, "Statia")], None)).0, "Exploring Statia");
        // a building named like its area reads once
        assert_eq!(show(&here(&[(5, "Old Mill"), (11, "old mill")], None)).0, "In old mill");
        // Discord's 128 characters
        let (long_a, long_w) = ("a".repeat(100), "w".repeat(100));
        let (d, _) = show(&here(&[(4, &long_w), (5, &long_a)], None));
        assert_eq!(d.chars().count(), 128);
        assert!(d.ends_with('…'));
    }
}

#[cfg(test)]
mod log_path_tests {
    use super::hide_user;
    use std::path::Path;
    #[test]
    fn the_user_name_stays_out_of_the_log() {
        let home = Some(Path::new(r"C:\Users\Bob"));
        let cases = [
            (r"C:\Users\Bob\AppData\Local\AmericasLauncher\plugins", home, r"%USERPROFILE%\AppData\Local\AmericasLauncher\plugins"),
            (r"c:\users\BOB\mods", home, r"%USERPROFILE%\mods"),
            (r"C:\Users\Bob", home, "%USERPROFILE%"),
            (r"\\?\C:\Users\Bob\Games\mods", home, r"%USERPROFILE%\Games\mods"),
            (r"\\?\D:\Profiles\Bob\Games\mods", Some(Path::new(r"D:\Profiles\Bob\")), r"%USERPROFILE%\Games\mods"),
            (r"\\?\UNC\server\share\Bob\mods", Some(Path::new(r"\\server\share\Bob")), r"%USERPROFILE%\mods"),
            (r"C:\Users\Bobby\mods", home, r"C:\Users\<user>\mods"),
            (r"\\?\C:\Users\Alice\mods", home, r"\\?\C:\Users\<user>\mods"),
            (r"C:\Users\Alice\Games\mods", None, r"C:\Users\<user>\Games\mods"),
            (r"D:\Games\bob\mods", home, r"D:\Games\<user>\mods"),
            (r"\\server\Bob\Games\mods", home, r"\\server\<user>\Games\mods"),
            (r"\\?\UNC\nas\Bob\mods", home, r"\\nas\<user>\mods"),
            (r"\\server\share\mods", home, r"\\server\share\mods"),
            (r"Z:\home\deck\.wine\drive_c\users\deck\Games\mods", Some(Path::new(r"C:\users\deck")),
             r"Z:\home\<user>\.wine\drive_c\users\<user>\Games\mods"),
            (r"D:\Portfolio\vodka-release\v0.5.5\mods", home, r"D:\Portfolio\vodka-release\v0.5.5\mods"),
            (r"D:\Games\Users\mods", home, r"D:\Games\Users\mods"),
            (r"C:\Users\Bob\mods", Some(Path::new(r"C:\")), r"C:\Users\<user>\mods"),
            (r"C:\Users\Bob\mods", Some(Path::new("")), r"C:\Users\<user>\mods"),
        ];
        for (p, h, want) in cases { assert_eq!(hide_user(Path::new(p), h, None), want, "{p}"); }
        // the account name, when the profile folder is named otherwise
        let pc = Some(Path::new(r"C:\Users\Bob.PC"));
        assert_eq!(hide_user(Path::new(r"D:\Music\Bob\broken.flac"), pc, Some("Bob")), r"D:\Music\<user>\broken.flac");
        assert_eq!(hide_user(Path::new(r"C:\Users\Bob.PC\mods"), pc, Some("Bob")), r"%USERPROFILE%\mods");
        assert_eq!(hide_user(Path::new(r"\\bob\share\mods"), None, Some("Bob")), r"\\<user>\share\mods");
        assert_eq!(hide_user(Path::new(r"D:\Games\mods"), None, Some("")), r"D:\Games\mods");
    }
}
