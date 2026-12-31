//! vi_rpc: Discord Rich Presence for GTA VI (the Xbox Series build 1.0.2.1 on a PC runtime), as a plain DLL for any
//! .asi loader (larp's Larp\mods\, VISE's plugins\, ViceASI). It finds the game by its code, reads the game's own clock
//! and the place names its HUD would show (reads only: it patches nothing and calls no game code), and talks to Discord
//! over its local pipe from a thread of its own, with a timeout on every read and write. It updates itself from the
//! project's GitHub releases (update.rs; `auto_update` in vi_rpc.toml).
#![allow(clippy::missing_safety_doc)]
mod discord;
mod game;
mod lang;
mod place;
mod player;
mod radio;
#[cfg(feature = "research")]
mod research;
mod settings;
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
/// How often the game is read. Discord takes at most 5 updates in 20 s: something new goes out at once, but no sooner
/// than MIN_GAP after the last update, and the same presence goes out again every TICK.
const SAMPLE: Duration = Duration::from_secs(2);
/// How long an existing vi_rpc.toml that cannot be read holds the first presence back.
const UNREADABLE_WAIT: Duration = Duration::from_secs(10);
const MIN_GAP: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_secs(15);
/// The clock counts as stopped once it has not moved for this long (it may move in steps longer than SAMPLE).
const STOPPED_AFTER: Duration = Duration::from_secs(6);
/// The project's page, for the optional button.
const PAGE: &str = "https://github.com/c4k3ss/GTA-VI-RPC";

static mut OUR_MODULE: HMODULE = std::ptr::null_mut();
static STARTED: AtomicBool = AtomicBool::new(false);
// The updater and the presence thread share this switch. Stay quiet until startup reads it.
static LOGGING_ENABLED: AtomicBool = AtomicBool::new(false);
static LINES: AtomicUsize = AtomicUsize::new(0);
/// Held for each line and while logging is switched (set_logging): no thread writes after the line that says it is off.
static LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Set when the presence thread ends (a bug of ours that panicked, or a start that stopped): update.rs does not confirm
/// a new version then.
static PRESENCE_DOWN: AtomicBool = AtomicBool::new(false);
const MAX_LINES: usize = 5000;

/// Log file next to the DLL: vi_rpc.log (append; each line cut to 500 characters, at most MAX_LINES lines a session).
/// Nothing is written with `logging = off` (vi_rpc.toml). Over 1 MiB at the first write of a session, even one that
/// begins mid-session, it becomes vi_rpc.old.log and a new one begins (rotate_log).
pub fn log(msg: &str) {
    let _held = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !LOGGING_ENABLED.load(Ordering::Relaxed) { return; }
    write_line(msg);
}

/// vi_rpc.toml's `logging` (read again): a last line before it goes quiet, so that a log which stops says why, and a
/// first one when it comes back.
fn set_logging(enabled: bool) {
    let _held = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let was = LOGGING_ENABLED.swap(enabled, Ordering::Relaxed);
    if was && !enabled { write_line("logging off (vi_rpc.toml)"); }
    if enabled && !was { write_line("logging on (vi_rpc.toml)"); }
}

/// One line into vi_rpc.log, under LOG_LOCK.
fn write_line(msg: &str) {
    static ROTATE: std::sync::Once = std::sync::Once::new();
    ROTATE.call_once(rotate_log);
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
#[derive(Default, Clone)]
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

/// What the player does: the first line has its own words for each (lang.rs).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Doing { Foot, Drive, Ride, Cycle, Fly, Sail, Swim }

/// "a" or "an" before a vehicle's name, as it is said: an Annis, a Nagasaki; a '90 ("ninety"), an '80 ("eighty"), an
/// '07 ("oh-seven"), an '11 ("eleven").
fn article(name: &str) -> &'static str {
    let c: Vec<char> = name.chars().take(3).collect();
    match c.as_slice() {
        ['\'', a, b] if a.is_ascii_digit() && b.is_ascii_digit() =>
            if *a == '8' || *a == '0' || (*a == '1' && (*b == '1' || *b == '8')) { "an" } else { "a" },
        [first, ..] if "AEIOUÜaeiouü".contains(*first) => "an",
        _ => "a",
    }
}

/// A vehicle as the presence names it: its maker before its name, after the year if the name starts with one
/// ("'90 Elegy" by Annis: "'90 Annis Elegy"); the name alone when there is no maker or the name already has it.
fn vehicle_name(name: &str, maker: Option<&str>) -> String {
    let Some(m) = maker.filter(|m| !m.is_empty() && !inside(name, m)) else { return name.to_string() };
    match name.split_once(' ') {
        Some((year, rest)) if year.len() == 3 && year.starts_with('\'') && year[1..].bytes().all(|b| b.is_ascii_digit()) =>
            format!("{year} {m} {rest}"),
        _ => format!("{m} {name}"),
    }
}

/// What the presence is made of, read each SAMPLE. None: not known (that part is off, or cannot be read now).
#[derive(Default)]
struct View {
    clock: Option<game::Clock>,
    here: Option<Here>,
    doing: Option<Doing>,
    /// the vehicle's name, as vehicle_name gives it
    vehicle: Option<String>,
    /// the radio station's name
    station: Option<String>,
    lead: Option<player::Lead>,
    wanted: Option<u32>,
}

/// Where the player is, as the first line names it.
enum Spot { Building { name: String, area: Option<String> }, Area(String) }

/// The place for the first line: on foot the building and its area, else "<area>, <wider>" or "<area>" (`city` off: no
/// wider place); None when no slot has a name.
fn spot(here: &Here, on_foot: bool, city: bool) -> Option<Spot> {
    let building = BUILDING.iter().find_map(|&i| here.slots[i].as_deref()).filter(|_| on_foot);
    let area = AREA.iter().find_map(|&i| here.slots[i].as_deref().map(|n| (i, n)));
    match (building, area) {
        (Some(b), a) => Some(Spot::Building { name: b.into(), area: a.map(|(_, a)| a).filter(|a| !same(a, b)).map(String::from) }),
        (None, Some((ai, a))) => {
            // the next coarser level, unless its name is already in the area's (a sub-county named after its county)
            let wider = WIDER.iter().filter(|&&i| city && i < ai).find_map(|&i| here.slots[i].as_deref().filter(|w| !inside(a, w)));
            Some(Spot::Area(match wider { Some(w) => format!("{a}, {w}"), None => a.to_string() }))
        }
        (None, None) => None,
    }
}

/// Discord takes at most 128 characters a line.
fn cut(s: String) -> String { if s.chars().count() <= 128 { s } else { s.chars().take(127).chain(Some('…')).collect() } }

/// The big image's text when it names no place.
const GAME: &str = "Grand Theft Auto VI";

/// What the presence says: (details, state, the big image's text, and the same without the in-game time: what the log
/// shows, and what tells whether there is anything new to send). Short lines, the most telling part first: Discord cuts
/// a line at its card's width (about 25 to 30 characters in a profile's popup), so a cut loses the least. The first line
/// says what the player does and where (the area, or on foot the building); the second has the vehicle, the street or
/// station, the time, the wanted stars and Jason or Lucia; the area with its city shows on hovering the big image.
fn presence_text(v: &View, s: &settings::Settings) -> (String, String, String, String) {
    let t = s.language.lines();
    let Some(c) = v.clock else { return (t.loading.into(), String::new(), GAME.into(), t.loading.into()) };
    let doing = v.doing.unwrap_or(Doing::Foot);
    let act = t.doing(doing);
    // the vehicle's name: in a vehicle only, not one just left, and with what the player does
    let vehicle = v.vehicle.as_deref().filter(|_| s.vehicle && s.activity).zip(act.vehicle);
    let place = v.here.as_ref().filter(|_| s.place).and_then(|h| spot(h, doing == Doing::Foot, false));
    // the vehicle opens the second line, or without a place goes into the first: "Driving a '90 Annis Elegy"
    let mut vehicle_second = vehicle.map(|(n, _)| n.to_string());
    let details = cut(match place {
        Some(Spot::Building { name, area: Some(a) }) => lang::fill(t.building_area, &[("building", &name), ("area", &a)]),
        Some(Spot::Building { name, area: None }) => lang::fill(t.building, &[("building", &name)]),
        Some(Spot::Area(a)) if s.activity => lang::fill(act.place, &[("place", &a)]),
        Some(Spot::Area(a)) => a,
        None => match vehicle {
            Some((n, alone)) => {
                vehicle_second = None;
                lang::fill(alone, &[("vehicle", &s.language.vehicle(n))])
            }
            None if s.activity => lang::fill(act.place, &[("place", "Leonida")]),
            None => t.story.into(),
        },
    });
    // the area with its city or county; the game's name when that says no more than the first line
    let large = v.here.as_ref().filter(|_| s.place && s.city).and_then(|h| {
        let area = |city| match spot(h, false, city) { Some(Spot::Area(a)) => Some(a), _ => None };
        area(true).filter(|full| area(false).as_ref() != Some(full))
    }).map(cut).unwrap_or_else(|| GAME.into());
    let lead = v.lead.filter(|_| s.character).map(|l| l.name().to_string());
    // the station the player listens to takes the street's place: one or the other keeps the line short
    let station = v.station.as_ref().filter(|_| s.radio).map(|n| format!("♪ {n}"));
    let street = station.or_else(|| v.here.as_ref().and_then(|h| h.street.clone()).filter(|_| s.street));
    let wanted = v.wanted.filter(|&w| w > 0 && s.wanted).map(|w| lang::fill(t.wanted, &[("stars", &"★".repeat(w as usize))]));
    let time = s.time.then(|| if s.clock_24h { c.text_24h() } else { c.text_12h() });
    let line2 = |time: Option<String>| {
        [vehicle_second.clone(), street.clone(), time, wanted.clone(), lead.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    };
    let mut key = match line2(None) { k if k.is_empty() => format!("{details} | -"), k => format!("{details} | {k}") };
    if large != GAME { key = format!("{key} | {large}"); }
    (details, cut(line2(time)), large, key)
}

/// The names at the player's place now; None when the place cannot be read.
unsafe fn here_now(image: usize, names: &mut text::Names) -> Option<(place::Place, Here)> {
    let p = place::read(image)?;
    let mut h = Here { street: names.get(image, p.street), ..Default::default() };
    for &i in BUILDING.iter().chain(&AREA) { h.slots[i] = names.get(image, p.slots[i]); }
    Some((p, h))
}

/// Which parts the presence may read: each only where all the game code that uses its data is as build 1.0.2.1 has
/// it. Decided once, when the clock first runs (the world is loaded, the code long in place).
struct Gates { ped: bool, place: bool, lead: bool, wanted: bool, vehicle: bool, names: bool, swim: bool, radio: bool }

impl Gates {
    unsafe fn check(image: usize, size: usize) -> Gates {
        // the ped's code and the text's, which several parts need: what differs there is logged once (one line each:
        // a log line is cut at 500 characters)
        let ped_off = game::differing(image, size, &player::PED_SITES);
        for o in &ped_off { log(&format!("player code site different: {o}")); }
        let text_off = game::differing(image, size, &text::SITES);
        for o in &text_off { log(&format!("text code site different: {o}")); }
        let gate = |what: &str, ped: bool, text: bool, own: &[&[game::Site]]| {
            let own: Vec<game::Site> = own.concat();
            let off = game::differing(image, size, &own);
            let mut n = own.len();
            let mut bad = off.len();
            if ped { n += player::PED_SITES.len(); bad += ped_off.len(); }
            if text { n += text::SITES.len(); bad += text_off.len(); }
            let hits = n - bad;
            if bad == 0 { log(&format!("{what} on ({hits}/{n} code sites)")); } else {
                log(&format!("{what} off: {hits}/{n} code sites match (another build, or a mod changed that code)"));
                for o in &off { log(&format!("{what} code site different: {o}")); }
            }
            bad == 0
        };
        Gates {
            ped: ped_off.is_empty(),
            place: gate("place names", true, true, &[&place::SITES]),
            lead: gate("character", false, false, &[&player::LEAD_SITES]),
            wanted: gate("wanted level", true, false, &[&player::WANTED_SITES]),
            vehicle: gate("vehicle", true, false, &[&player::VEHICLE_SITES]),
            names: gate("vehicle names", true, true, &[&player::VEHICLE_SITES, &player::NAME_SITES]),
            swim: gate("swimming", true, false, &[&player::SWIM_SITES]),
            radio: gate("radio station", false, true, &[&radio::SITES]),
        }
    }
}

/// What the player does now, and the vehicle they sit in; None when it cannot be told (its parts are off, or the
/// vehicle cannot be read).
unsafe fn doing(image: usize, ped: usize, g: &Gates) -> Option<(Doing, Option<usize>)> {
    let swims = || g.swim && player::swimming(image, ped) == Some(true);
    if !g.vehicle { return swims().then_some((Doing::Swim, None)); }
    Some(match player::vehicle(image, ped)? {
        Some((v, kind)) => (match player::travel(kind) {
            player::Travel::Land => Doing::Drive,
            player::Travel::Bike => Doing::Ride,
            player::Travel::Bicycle => Doing::Cycle,
            player::Travel::Air => Doing::Fly,
            player::Travel::Water => Doing::Sail,
        }, Some(v)),
        None if swims() => (Doing::Swim, None),
        None => (Doing::Foot, None),
    })
}

/// A vehicle's name from the game's text; None when its model or either name cannot be read.
unsafe fn vehicle_now(image: usize, vehicle: usize, names: &mut text::Names) -> Option<String> {
    let (name, maker) = player::vehicle_keys(image, vehicle)?;
    let name = names.get(image, name)?;
    // a maker key the text has no name for: the name alone
    let maker = if maker == 0 { None } else { names.get(image, maker) };
    Some(vehicle_name(&name, maker.as_deref()))
}

fn activity(details: &str, state: &str, large: &str, start: Option<i64>, button: Option<&str>) -> serde_json::Value {
    let mut a = serde_json::json!({
        "details": details,
        "assets": { "large_image": "game", "large_text": large },
    });
    if let Some(t) = start { a["timestamps"] = serde_json::json!({ "start": t }); }
    if !state.is_empty() { a["state"] = state.into(); } // Discord wants 2 to 128 characters, or no state at all
    if let Some(label) = button { a["buttons"] = serde_json::json!([{ "label": label, "url": PAGE }]); }
    a
}

fn run() {
    let toml = our_dir().join("vi_rpc.toml");
    LOGGING_ENABLED.store(settings::logging_at_start(&toml), Ordering::Relaxed);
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
    let mut gates: Option<Gates> = None;
    let mut names = text::Names::default();
    let mut last_slots: Option<[u32; place::SLOT_COUNT]> = None;
    let mut place_readable: Option<bool> = None;
    let mut last_logged = String::new();
    // vi_rpc.toml, read again when its time or size changes. Until it has been read (or found missing), nothing
    // is shown: the first presence is in the language set, and a streamer's file that cannot be read yet never falls
    // back to the default look.
    let mut cfg = settings::Settings::of(settings::Look::Streamer);
    // the file as last seen: None missing, else its time and size
    type Stamp = Option<(Option<std::time::SystemTime>, u64)>;
    let mut toml_seen: Option<Stamp> = None;
    let mut toml_last: Option<Stamp> = None;
    let mut toml_unreadable = false;
    // since when the file is there but cannot be read: after UNREADABLE_WAIT the streamer look is shown meanwhile
    let mut unreadable_since: Option<Instant> = None;

    let pid = std::process::id();
    let mut ipc: Option<discord::Client> = None;
    let mut next_try = Instant::now();
    let mut backoff = 5u64;
    let mut last_err = String::new();
    let mut sent = false;
    // what Discord was last sent (without the in-game time), and when
    let mut sent_key: Option<String> = None;
    let mut sent_at: Option<Instant> = None;
    let mut last_clock: Option<game::Clock> = None;
    let mut clock_running: Option<bool> = None;
    let mut clock_moved: Option<Instant> = None;
    let mut started = false;
    loop {
        let look = |p: &std::path::Path| -> Option<Stamp> {
            match std::fs::metadata(p) {
                Ok(m) => Some(Some((m.modified().ok(), m.len()))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
                Err(_) => None, // cannot tell now: looked at again next time
            }
        };
        let stamp = look(&toml);
        if stamp.is_none() && toml_seen.is_none() {
            // its details cannot be looked at either: counts as unreadable for the start-up wait
            if !toml_unreadable {
                log("vi_rpc.toml cannot be looked at; trying again; nothing is shown for 10 s, then the streamer look until it is read");
                toml_unreadable = true;
            }
            unreadable_since.get_or_insert_with(Instant::now);
        }
        // a change counts once the file has stayed the same for one SAMPLE: a file being saved (empty for a moment, or
        // gone while an editor replaces it) is never taken half-written, which could show a streamer's place
        let settled = stamp.is_some() && toml_last == stamp;
        toml_last = stamp;
        if let Some(stamp) = stamp.filter(|s| settled && toml_seen.as_ref() != Some(s)) {
            // a file that cannot be read now is read again next time
            let text = match stamp {
                None => Some(String::new()),
                Some(_) => match std::fs::read(&toml).map(|b| settings::decode(&b)) {
                    // the file as read must still be the one that stayed the same: one saved (or emptied) between the
                    // look and the read waits for the next settled look
                    Ok(t) if look(&toml) == Some(stamp) => Some(t),
                    Ok(_) => { toml_last = None; None }
                    Err(e) => {
                        if !toml_unreadable {
                            log(&format!("vi_rpc.toml cannot be read ({e}); trying again{}", if toml_seen.is_none() {
                                "; nothing is shown for 10 s, then the streamer look until it is read" } else { "" }));
                            toml_unreadable = true;
                        }
                        unreadable_since.get_or_insert_with(Instant::now);
                        None
                    }
                },
            };
            if let Some(text) = text {
                toml_unreadable = false;
                unreadable_since = None;
                // Apply this before reporting other settings. A logging change alone leaves sent_key intact.
                let (enabled, bad_logging) = settings::logging(&text);
                set_logging(enabled);
                if let Some(b) = bad_logging { log(&format!("vi_rpc.toml: \"{b}\" is not a value it takes; logging stays on")); }
                let (s, bad) = settings::parse(&text);
                for b in &bad { log(&format!("vi_rpc.toml: \"{b}\" is not a value it takes; the look's own is used")); }
                if settings::damaged(&text) {
                    log("vi_rpc.toml has a setting line with characters that cannot be read (save it as UTF-8); place, city and street are not shown");
                }
                if toml_seen.is_none() || s != cfg { log(&format!("presence settings: {}", s.summary())); sent_key = None; }
                cfg = s;
                toml_seen = Some(stamp);
            }
        }
        let clock = unsafe { game::clock(image) };
        let moved = matches!((last_clock, clock), (Some(a), Some(b)) if a != b);
        // research for a later step (paused / cutscene): does the clock stop? Logged when that changes. Stopped = not
        // moved for STOPPED_AFTER (the reads come faster than it may step).
        if moved { clock_moved = Some(Instant::now()); }
        if let (Some(_), Some(b)) = (last_clock, clock) {
            let running = clock_moved.is_some_and(|t| t.elapsed() < STOPPED_AFTER);
            if clock_running != Some(running) {
                log(&format!("game clock {} ({})", if running { "running" } else { "stopped" }, b.text_12h()));
                clock_running = Some(running);
            }
        } else if clock.is_none() {
            clock_running = None;
        }
        // the clock runs: the game is in the world. A just-updated version counts this start (update.rs) and, once it has
        // run a minute from here, is confirmed.
        if moved && !started {
            started = true;
            #[cfg(feature = "research")]
            research::start(image, size);
            if !update::on_start() { return; }
            update::start();
        }
        if moved && gates.is_none() { gates = Some(unsafe { Gates::check(image, size) }); }
        last_clock = clock;
        let g = gates.as_ref().filter(|_| clock.is_some());
        let place_on = g.is_some_and(|g| g.place);
        let here = if place_on { unsafe { here_now(image, &mut names) } } else { None };
        if place_on && place_readable != Some(here.is_some()) {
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
        let ped = g.filter(|g| g.ped).and_then(|_| unsafe { player::ped(image) });
        let now = match (g, ped) { (Some(g), Some(p)) => unsafe { doing(image, p, g) }, _ => None };
        let vehicle = match (g, now) {
            (Some(g), Some((_, Some(v)))) if g.names && cfg.vehicle => unsafe { vehicle_now(image, v, &mut names) },
            _ => None,
        };
        let view = View {
            clock,
            here: here.map(|(_, h)| h),
            doing: now.map(|n| n.0),
            vehicle,
            // only in a vehicle: on foot or swimming no radio is heard, whatever the radio object still holds
            station: match (g, now) {
                (Some(g), Some((d, _))) if g.radio && cfg.radio && !matches!(d, Doing::Foot | Doing::Swim) => unsafe {
                    radio::station_key(image).and_then(|k| {
                        if k == radio::OURS { Some(radio::OURS_NAME.to_string()) } else { names.get(image, k) }
                    })
                },
                _ => None,
            },
            lead: g.filter(|g| g.lead).and_then(|_| unsafe { player::lead(image) }),
            wanted: match (g, ped) { (Some(g), Some(p)) if g.wanted => unsafe { player::wanted(image, p) }, _ => None },
        };
        // the settings are not known yet: no presence, not even "Loading" (it would be in English). A file that stays
        // unreadable (locked, no access) does not keep the presence off for good: the streamer look shows meanwhile.
        if toml_seen.is_none() && !unreadable_since.is_some_and(|t| t.elapsed() >= UNREADABLE_WAIT) {
            std::thread::sleep(SAMPLE);
            continue;
        }
        let (details, state, large, key) = presence_text(&view, &cfg);
        // what is shown, logged when it changes (Discord connected or not; the clock is left out)
        if key != last_logged { log(&format!("presence: {key}")); last_logged = key.clone(); }
        if ipc.is_none() && Instant::now() >= next_try {
            match discord::Client::connect(APP_ID) {
                Ok(c) => {
                    log("connected to Discord");
                    ipc = Some(c); backoff = 5; last_err.clear(); sent = false; sent_at = None; sent_key = None;
                }
                Err(e) => {
                    if e != last_err { log(&format!("Discord not reachable: {e} (trying again every minute at most)")); last_err = e; }
                    next_try = Instant::now() + Duration::from_secs(backoff);
                    backoff = (backoff * 2).min(60);
                }
            }
        }
        // something new goes out at once (at most one update every MIN_GAP); the same again every TICK, which keeps the
        // in-game time current and notices a Discord that has gone
        let due = match sent_at {
            None => true,
            Some(t) => t.elapsed() >= TICK || (sent_key.as_deref() != Some(key.as_str()) && t.elapsed() >= MIN_GAP),
        };
        if let Some(c) = ipc.as_mut().filter(|_| due) {
            sent_at = Some(Instant::now());
            sent_key = Some(key);
            match c.set_activity(pid, Some(activity(&details, &state, &large, cfg.elapsed.then_some(start), cfg.button.then_some(cfg.language.lines().button)))) {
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
        std::thread::sleep(SAMPLE);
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
    use settings::Settings;
    const C: game::Clock = game::Clock { day: 21, month: 6, year: 2019, hour: 17, minute: 17, second: 0 };
    fn view(clock: Option<game::Clock>, here: Option<Here>) -> View { View { clock, here, ..Default::default() } }

    #[test]
    fn presence_lines() {
        let d = Settings::default();
        assert_eq!(presence_text(&view(Some(C), None), &d),
                   ("Exploring Leonida".into(), "5:17 PM".into(), GAME.into(), "Exploring Leonida | -".into()));
        assert_eq!(presence_text(&view(None, None), &d), ("Loading".into(), String::new(), GAME.into(), "Loading".into()));
        // a place with no names at all reads like no place
        assert_eq!(presence_text(&view(Some(C), Some(Here::default())), &d).0, "Exploring Leonida");
        // no activity and no place
        let (s, _) = settings::parse("show_activity = off");
        assert_eq!(presence_text(&view(Some(C), None), &s).0, "Playing Story Mode");
        let a = activity("Loading", "", GAME, Some(100), None);
        assert!(a.get("state").is_none() && a.get("buttons").is_none());
        assert_eq!((&a["assets"]["large_image"], &a["assets"]["large_text"]), (&serde_json::json!("game"), &serde_json::json!(GAME)));
        assert_eq!(a["timestamps"]["start"], 100);
        let a = activity("Exploring Old Mill", "5:17 PM", "Old Mill, Port Mira", None, Some(Settings::default().language.lines().button));
        assert!(a.get("timestamps").is_none());
        assert_eq!(a["assets"]["large_text"], "Old Mill, Port Mira");
        assert_eq!((a["buttons"][0]["label"].as_str(), a["buttons"][0]["url"].as_str()), (Some("Get the mod"), Some(PAGE)));
    }

    /// Made-up names (no game text in the repo).
    fn here(slots: &[(usize, &str)], street: Option<&str>) -> Here {
        let mut h = Here { street: street.map(String::from), ..Default::default() };
        for &(i, n) in slots { h.slots[i] = Some(n.to_string()); }
        h
    }
    #[test]
    fn place_layout() {
        let show = |h: &Here| { let (d, s, l, _) = presence_text(&view(Some(C), Some(h.clone())), &Settings::default()); (d, s, l) };
        // a neighbourhood in a city, on a street: the area on the first line, with its city on hovering the big image
        let city = here(&[(0, "Statia"), (1, "Bay County"), (4, "Port Mira"), (5, "Old Mill")], Some("NE 2nd St"));
        assert_eq!(show(&city), ("Exploring Old Mill".into(), "NE 2nd St · 5:17 PM".into(), "Old Mill, Port Mira".into()));
        // inside a business: indoors there is no street
        let mut shop = here(&[(0, "Statia"), (4, "Port Mira"), (5, "Old Mill"), (11, "Dot Gallery")], None);
        assert_eq!(show(&shop), ("In Dot Gallery, Old Mill".into(), "5:17 PM".into(), "Old Mill, Port Mira".into()));
        // a business beats a room (slot 9) for the line
        shop.slots[9] = Some("Back Room".into());
        assert_eq!(show(&shop).0, "In Dot Gallery, Old Mill");
        shop.slots[11] = None;
        assert_eq!(show(&shop).0, "In Back Room, Old Mill");
        // countryside: a sub-county named after its county reads once, so the big image keeps the game's name
        let country = here(&[(0, "Statia"), (1, "Reed County"), (3, "North Reed County")], None);
        assert_eq!((show(&country).0, show(&country).2), ("Exploring North Reed County".into(), GAME.into()));
        // ...but another county name is kept
        let other = here(&[(0, "Statia"), (1, "Reed County"), (3, "Lowlands")], None);
        assert_eq!((show(&other).0, show(&other).2), ("Exploring Lowlands".into(), "Lowlands, Reed County".into()));
        // only the state
        assert_eq!((show(&here(&[(0, "Statia")], None)).0, show(&here(&[(0, "Statia")], None)).2), ("Exploring Statia".into(), GAME.into()));
        // a building named like its area reads once
        assert_eq!(show(&here(&[(5, "Old Mill"), (11, "old mill")], None)).0, "In old mill");
        // Discord's 128 characters, on the line and on the big image
        let (long_a, long_w) = ("a".repeat(130), "w".repeat(100));
        let (d, _, l) = show(&here(&[(4, &long_w), (5, &long_a)], None));
        assert_eq!((d.chars().count(), l.chars().count()), (128, 128));
        assert!(d.ends_with('…') && l.ends_with('…'));
    }

    #[test]
    fn what_the_player_does_and_the_looks() {
        use player::Lead::{Jason, Lucia};
        let city = here(&[(4, "Port Mira"), (5, "Old Mill"), (11, "Dot Gallery")], Some("NE 2nd St"));
        let v = |doing, lead, wanted| View {
            clock: Some(C), here: Some(city.clone()), doing: Some(doing), lead, wanted, vehicle: None, station: None
        };
        let d = Settings::default();
        let line = |v: &View, s: &Settings| presence_text(v, s).0;
        // on foot the building; in a vehicle or the water, the area
        assert_eq!(line(&v(Doing::Foot, None, None), &d), "In Dot Gallery, Old Mill");
        assert_eq!(line(&v(Doing::Drive, None, None), &d), "Driving through Old Mill");
        assert_eq!(line(&v(Doing::Fly, None, None), &d), "Flying over Old Mill");
        assert_eq!(line(&v(Doing::Sail, None, None), &d), "Sailing in Old Mill");
        assert_eq!(line(&v(Doing::Swim, None, None), &d), "Swimming in Old Mill");
        assert_eq!(line(&v(Doing::Ride, None, None), &d), "Riding through Old Mill");
        assert_eq!(line(&v(Doing::Cycle, None, None), &d), "Cycling through Old Mill");
        // the second line: street, time, wanted, lead; the key leaves the time out and has the big image's place
        let (_, s, l, k) = presence_text(&v(Doing::Drive, Some(Lucia), Some(2)), &d);
        assert_eq!(s, "NE 2nd St · 5:17 PM · Wanted ★★ · Lucia");
        assert_eq!(l, "Old Mill, Port Mira");
        assert_eq!(k, "Driving through Old Mill | NE 2nd St · Wanted ★★ · Lucia | Old Mill, Port Mira");
        assert_eq!(presence_text(&v(Doing::Foot, Some(Jason), Some(0)), &d).1, "NE 2nd St · 5:17 PM · Jason");
        // minimal: the area and what the player does
        let (m, _) = settings::parse("look = minimal");
        assert_eq!(presence_text(&v(Doing::Drive, Some(Jason), Some(2)), &m),
                   ("Driving through Old Mill".into(), String::new(), GAME.into(), "Driving through Old Mill | -".into()));
        // streamer: never where, not even on the big image
        let (st, _) = settings::parse("look = streamer");
        assert_eq!(presence_text(&v(Doing::Drive, Some(Jason), Some(1)), &st),
                   ("Driving through Leonida".into(), "5:17 PM · Wanted ★ · Jason".into(), GAME.into(),
                    "Driving through Leonida | Wanted ★ · Jason".into()));
        assert_eq!(line(&v(Doing::Foot, None, None), &st), "Exploring Leonida");
        // the city off: the big image keeps the game's name
        let (nc, _) = settings::parse("show_city = off");
        assert_eq!(presence_text(&v(Doing::Drive, None, None), &nc).2, GAME);
        // 24 h, and no activity: the place alone
        let (t, _) = settings::parse("clock = 24h\nshow_activity = off");
        assert_eq!(presence_text(&v(Doing::Drive, None, None), &t).0, "Old Mill");
        assert_eq!(presence_text(&v(Doing::Drive, None, None), &t).1, "NE 2nd St · 17:17");
    }

    #[test]
    fn in_french() {
        let (fr, bad) = settings::parse("language = fr");
        assert!(bad.is_empty());
        let city = here(&[(4, "Port Mira"), (5, "Old Mill")], Some("NE 2nd St"));
        let v = |doing, vehicle: Option<&str>, here: Option<&Here>| View {
            clock: Some(C), here: here.cloned(), doing: Some(doing), vehicle: vehicle.map(String::from), ..Default::default()
        };
        let line = |v: &View| presence_text(v, &fr).0;
        for (doing, place, alone) in [
            (Doing::Drive, "Traverse Old Mill en voiture", "Roule en '90 Brava Comet"),
            (Doing::Ride, "Traverse Old Mill à moto", "Roule en '90 Brava Comet"),
            (Doing::Cycle, "Traverse Old Mill à vélo", "Roule en '90 Brava Comet"),
            (Doing::Fly, "Survole Old Mill", "Vole en '90 Brava Comet"),
            (Doing::Sail, "Navigue à Old Mill", "Navigue en '90 Brava Comet"),
        ] {
            assert_eq!(line(&v(doing, None, Some(&city))), place);
            // with a place the vehicle opens the second line
            let with = presence_text(&v(doing, Some("'90 Brava Comet"), Some(&city)), &fr);
            assert_eq!((with.0.as_str(), with.1.as_str()), (place, "'90 Brava Comet · NE 2nd St · 5:17 PM"));
            assert_eq!(line(&v(doing, Some("'90 Brava Comet"), None)), alone);
        }
        assert_eq!(line(&v(Doing::Foot, None, Some(&city))), "Explore Old Mill");
        assert_eq!(line(&v(Doing::Swim, None, Some(&city))), "Nage à Old Mill");
        assert_eq!(line(&v(Doing::Foot, None, None)), "Explore Leonida");
        let shop = here(&[(5, "Old Mill"), (11, "Dot Gallery")], None);
        assert_eq!(line(&v(Doing::Foot, None, Some(&shop))), "Dans Dot Gallery, Old Mill");
        assert_eq!(line(&v(Doing::Foot, None, Some(&here(&[(11, "Dot Gallery")], None)))), "Dans Dot Gallery");
        assert_eq!(line(&view(None, None)), "Chargement");
        // the second line; the clock goes by its own setting, not by the language
        let mut w = v(Doing::Drive, None, Some(&city));
        w.wanted = Some(2);
        assert_eq!(presence_text(&w, &fr).1, "NE 2nd St · 5:17 PM · Indice de recherche ★★");
        let (fr24, _) = settings::parse("language = fr\nclock = 24h\nshow_activity = off");
        assert_eq!(presence_text(&w, &fr24).1, "NE 2nd St · 17:17 · Indice de recherche ★★");
        assert_eq!(presence_text(&view(Some(C), None), &fr24).0, "Joue au mode Histoire");
    }

    #[test]
    fn vehicles_by_name() {
        // made-up names
        assert_eq!(vehicle_name("'90 Comet", Some("Brava")), "'90 Brava Comet");
        assert_eq!(vehicle_name("Comet 5", Some("Brava")), "Brava Comet 5");
        assert_eq!(vehicle_name("Brava Comet", Some("Brava")), "Brava Comet");
        assert_eq!(vehicle_name("Comet", None), "Comet");
        assert_eq!(vehicle_name("'9x Comet", Some("Brava")), "Brava '9x Comet");
        assert_eq!((article("Brava Comet"), article("Ozark Comet"), article("Übermut")), ("a", "an", "an"));
        assert_eq!((article("'90 Brava"), article("'80 Brava"), article("'07 Brava"), article("'11 Brava"), article("'18 Brava"),
                    article("'19 Brava")), ("a", "an", "an", "an", "an", "a"));
        let city = here(&[(4, "Port Mira"), (5, "Old Mill")], Some("NE 2nd St"));
        let v = |doing, vehicle: Option<&str>, here: Option<Here>| View {
            clock: Some(C), here, doing: Some(doing), vehicle: vehicle.map(String::from), ..Default::default()
        };
        let d = Settings::default();
        let lines = |v: &View, s: &Settings| { let (a, b, _, _) = presence_text(v, s); (a, b) };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        // with a place: what the player does and the area first, the vehicle opening the second line
        assert_eq!(lines(&v(Doing::Drive, Some("'90 Brava Comet"), Some(city.clone())), &d),
                   pair("Driving through Old Mill", "'90 Brava Comet · NE 2nd St · 5:17 PM"));
        assert_eq!(lines(&v(Doing::Ride, Some("Ozark Mule"), Some(city.clone())), &d), pair("Riding through Old Mill", "Ozark Mule · NE 2nd St · 5:17 PM"));
        assert_eq!(lines(&v(Doing::Fly, Some("Brava Kite"), Some(city.clone())), &d), pair("Flying over Old Mill", "Brava Kite · NE 2nd St · 5:17 PM"));
        // no place (or the place off): the vehicle in the first line, not again in the second
        assert_eq!(lines(&v(Doing::Sail, Some("Brava Skiff"), None), &d), pair("Sailing a Brava Skiff", "5:17 PM"));
        let (st, _) = settings::parse("look = streamer");
        assert_eq!(lines(&v(Doing::Drive, Some("'90 Brava Comet"), Some(city.clone())), &st), pair("Driving a '90 Brava Comet", "5:17 PM"));
        // the vehicle off: as before
        let (nv, _) = settings::parse("show_vehicle = off");
        assert_eq!(lines(&v(Doing::Drive, Some("'90 Brava Comet"), Some(city.clone())), &nv), pair("Driving through Old Mill", "NE 2nd St · 5:17 PM"));
        // no activity: no vehicle either, the area alone
        let (na, _) = settings::parse("show_activity = off");
        assert_eq!(lines(&v(Doing::Drive, Some("'90 Brava Comet"), Some(city.clone())), &na), pair("Old Mill", "NE 2nd St · 5:17 PM"));
        assert_eq!(lines(&v(Doing::Drive, Some("'90 Brava Comet"), None), &na), pair("Playing Story Mode", "5:17 PM"));
        // the radio station in the street's place, and back to the street without it
        let mut r = v(Doing::Drive, Some("'90 Brava Comet"), Some(city.clone()));
        r.station = Some("Wave 99".into());
        assert_eq!(presence_text(&r, &d).1, "'90 Brava Comet · ♪ Wave 99 · 5:17 PM");
        let (nr, _) = settings::parse("show_radio = off");
        assert_eq!(presence_text(&r, &nr).1, "'90 Brava Comet · NE 2nd St · 5:17 PM");
        // on foot a vehicle name (one just left) is not shown
        assert_eq!(lines(&v(Doing::Foot, Some("'90 Brava Comet"), Some(city)), &d), pair("Exploring Old Mill", "NE 2nd St · 5:17 PM"));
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
