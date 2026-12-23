//! Self-update from the project's GitHub releases, for `vi_rpc.asi` copies only (a copy renamed to another extension
//! does not update). Once per game start, when the DLL is loaded in a game process (`launch`, on its own thread: nothing
//! waits for it): ask GitHub for the latest release (and, with release candidates on, the newest one); if it is newer
//! than this build, download its `vi_rpc.asi` (size and SHA-256 must match what GitHub reports for it, it must be an x64
//! DLL, and every function it imports must exist on this PC), rename this file to `<name>.old` (Windows allows renaming
//! a loaded DLL) and put the new one in its place. It loads at the next game start. Loaders take only `.asi` files, so
//! the old copy and the download (`<name>.new`) are never loaded.
//!
//! The new version deletes `<name>.old` once the presence has run a minute. Until then it counts its starts; it puts
//! the old DLL back (from the next game start; that start shows no presence) and never downloads that version again
//! when it: rejects the game build the old one ran on, got the game clock running twice without running a minute, was
//! loaded four times in a game process without the clock running, or cannot record those counts (without them it could
//! never roll back). `vi_rpc_update.txt` keeps that state.
//!
//! A version still on that probation is not checked over at launch (installing would replace its `.old`, the only good
//! copy): it checks once it has run its minute, and then only installs by itself (`on`), never asks mid-game. A launch
//! check that did run turns the probation checks off for the rest of that session: an update it installed leaves the
//! state of the next version, which they would take for stale and clear.
//!
//! `vi_rpc.toml` next to the DLL (see Modes): `auto_update = on | ask | off` (stable releases; default on) and
//! `auto_update_rc = off | on | ask` (release candidates; default off). `ask` shows a Yes / No box at launch; a Yes
//! downloads it, and it loads at the next game start like any update.
//!
//! Not covered: the process dying between the two renames of a swap (microseconds) leaves only `<name>.old` (and
//! `.new` / `.bad`): rename it back to `<name>` by hand.
//!
//! Ported from GTA VI Spotify Radio's update.rs (the same design, tested there since v0.2.0); this DLL never unloads,
//! so there is no stop path.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::log;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const API_HOST: &str = "api.github.com";
const API_PATH: &str = "/repos/c4k3ss/GTA-VI-RPC/releases/latest";
/// Newest first, prereleases included (drafts are not shown without a token). Ten is a few RCs and stables back.
const API_LIST_PATH: &str = "/repos/c4k3ss/GTA-VI-RPC/releases?per_page=10";
const DL_HOST: &str = "github.com";
/// Release assets are only fetched from here: `<DL_PREFIX><tag>/<asset>`.
const DL_PREFIX: &str = "/c4k3ss/GTA-VI-RPC/releases/download/";
/// The release's copy of the DLL.
const ASSET: &str = "vi_rpc.asi";
/// The DLL is under 1 MB; anything this big is a mistake, not an update.
const MAX_DLL: usize = 16 << 20;
const MAX_JSON: usize = 1 << 20;
/// A new version that got the clock running this often without running a minute is put back.
const MAX_STARTS: u32 = 2;
/// A new version loaded this often without the clock running is put back (quitting at the menu counts too, so this is
/// higher).
const MAX_BOOTS: u32 = 4;
/// How long a new version runs with the presence going before it counts as good.
const CONFIRM_AFTER: Duration = Duration::from_secs(60);
/// The box caption (shown by the helper process).
const CAPTION: &str = "GTA VI RPC";

/// The thread started once the clock runs (run: confirm, then a check if launch did not do one).
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// The launch check's thread (may sit in an `ask` box).
static LAUNCH: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// Set by launch() when it starts a check (nothing was pending): the probation checks are off for this session.
static LAUNCH_CHECKED: AtomicBool = AtomicBool::new(false);

/// A copy installed for play: `vi_rpc.asi`, wherever its loader takes it from. The only copies that update (or roll
/// back) themselves.
/// A research build (never released) is never updated, rolled back or counted: it stays as built.
fn installed() -> bool { !cfg!(feature = "research") && is_asi(&crate::our_path()) }
fn is_asi(me: &Path) -> bool { me.extension().is_some_and(|e| e.eq_ignore_ascii_case("asi")) }
/// `<me>.<what>` next to it: `vi_rpc.asi.old`, `vi_rpc.asi.new`, ...
fn aside(me: &Path, what: &str) -> PathBuf {
    let mut s = me.as_os_str().to_owned();
    s.push("."); s.push(what);
    PathBuf::from(s)
}
fn file_name(me: &Path) -> String { me.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }

/// An update setting. Ordered from strict to free: an RC goes by the stricter (`min`) of its own and the general one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mode { Off, Ask, On }

/// The update settings in `vi_rpc.toml`: `auto_update` (stable releases, default on) and `auto_update_rc` (release
/// candidates, default off; never freer than `auto_update`, so `auto_update = off` turns all updates off).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Modes { stable: Mode, rc: Mode }
impl Modes {
    /// The settings, and the `key = value` lines it did not understand (those keep the default).
    fn parse(toml: &str) -> (Modes, Vec<String>) {
        let mut bad = Vec::new();
        let mut get = |key: &str, default: Mode| match setting(toml, key) {
            None => default,
            Some(v) => mode_of(&v).unwrap_or_else(|| { bad.push(format!("{key} = {v}")); default }),
        };
        let stable = get("auto_update", Mode::On);
        let rc = get("auto_update_rc", Mode::Off).min(stable);
        (Modes { stable, rc }, bad)
    }
}
/// `on` / `ask` / `off`; `true` / `false` mean on / off.
fn mode_of(v: &str) -> Option<Mode> {
    match v { "on" | "true" => Some(Mode::On), "ask" => Some(Mode::Ask), "off" | "false" => Some(Mode::Off), _ => None }
}
/// The value of `key = value` in vi_rpc.toml: `#` comments and whitespace dropped, lowercase, one pair of quotes taken
/// off (`"ask"`); the last line with the key wins.
pub fn setting(toml: &str, key: &str) -> Option<String> {
    // a byte-order mark (Windows PowerShell 5.1 saves UTF-8 with one) is not part of the first line's key
    toml.trim_start_matches('\u{feff}').lines().rev().find_map(|l| {
        let l: String = l.split('#').next().unwrap_or("").chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        let v = l.strip_prefix(&format!("{key}="))?;
        let unquoted = v.strip_prefix('"').and_then(|v| v.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')));
        Some(unquoted.unwrap_or(v).to_string())
    })
}

/// Stable versions sort after release candidates with the same major/minor/patch.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Stage { Rc(u64), Stable }

/// The release tags we publish: `1.2.3`, `v1.2.3`, or either with `-rc.N`.
fn parse_version(s: &str) -> Option<(u64, u64, u64, Stage)> {
    let s = s.trim().trim_start_matches('v');
    let (base, stage) = match s.split_once("-rc.") {
        Some((base, rc)) if !rc.is_empty() && rc.bytes().all(|b| b.is_ascii_digit()) => (base, Stage::Rc(rc.parse().ok()?)),
        Some(_) => return None,
        None => (s, Stage::Stable),
    };
    let mut it = base.split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next()??, stage);
    if it.next().is_some() { return None; }
    Some(v)
}
fn newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(l), Some(c)) if l > c)
}

/// `vi_rpc_update.txt`: `installed=<tag>` (put in place, not yet confirmed) with `starts=<n>` (clock running) and
/// `boots=<n>` (loaded) so far, `skip=<tag>` (rolled back once: never again).
#[derive(Default, Debug, PartialEq, Clone)]
struct State { installed: Option<String>, starts: u32, boots: u32, skip: Option<String> }
impl State {
    fn parse(t: &str) -> State {
        let mut s = State::default();
        for l in t.lines() {
            match l.trim().split_once('=') {
                Some(("installed", v)) if !v.trim().is_empty() => s.installed = Some(v.trim().to_string()),
                Some(("starts", v)) => s.starts = v.trim().parse().unwrap_or(0),
                Some(("boots", v)) => s.boots = v.trim().parse().unwrap_or(0),
                Some(("skip", v)) if !v.trim().is_empty() => s.skip = Some(v.trim().to_string()),
                _ => {}
            }
        }
        s
    }
    fn text(&self) -> String {
        let mut t = String::new();
        if let Some(v) = &self.installed { t += &format!("installed={v}\nstarts={}\nboots={}\n", self.starts, self.boots); }
        if let Some(v) = &self.skip { t += &format!("skip={v}\n"); }
        t
    }
    /// The state; no file is no state. A file that is there but cannot be read (a virus scanner holding it) is an
    /// error: it may hold a pending version (whose `.old` an install would delete) or a version to skip.
    fn read(dir: &Path) -> std::io::Result<State> {
        match std::fs::read_to_string(dir.join("vi_rpc_update.txt")) {
            Ok(t) => Ok(State::parse(&t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e),
        }
    }
    /// For the probation counters: an unreadable file counts as none (that start is not counted; nothing is installed
    /// on it, see read).
    fn load(dir: &Path) -> State { State::read(dir).unwrap_or_default() }
    /// Written whole to a temporary file, then renamed over the old one: never half written. Tried three times (a
    /// virus scanner can hold a fresh file for a moment), since a failed write of a pending update rolls it back.
    fn save(&self, dir: &Path) -> std::io::Result<()> {
        let mut r = self.save_once(dir);
        for _ in 0..2 {
            if r.is_ok() { break; }
            std::thread::sleep(Duration::from_millis(100));
            r = self.save_once(dir);
        }
        r
    }
    fn save_once(&self, dir: &Path) -> std::io::Result<()> {
        let p = dir.join("vi_rpc_update.txt");
        let t = self.text();
        if t.is_empty() {
            return match std::fs::remove_file(&p) { Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e), _ => Ok(()) };
        }
        let tmp = dir.join("vi_rpc_update.txt.tmp");
        std::fs::write(&tmp, t)?;
        std::fs::rename(&tmp, &p)
    }
    fn forget_pending(&mut self) { self.installed = None; self.starts = 0; self.boots = 0; }
}

/// The state if version `current` was just installed in place of `me` and is not yet confirmed; stale state is cleared.
fn pending(dir: &Path, me: &Path, current: &str) -> Option<State> {
    let mut st = State::load(dir);
    let ver = st.installed.clone()?;
    if parse_version(&ver) != parse_version(current) || !aside(me, "old").exists() {
        // the DLL was replaced by hand (or the old copy removed): nothing to watch any more
        st.forget_pending();
        let _ = st.save(dir);
        return None;
    }
    Some(st)
}

/// Put the previous DLL back in place of `me` (it loads from the next game start) and skip this version. True = done.
fn roll_back(dir: &Path, me: &Path, mut st: State, why: &str) -> bool {
    let ver = st.installed.clone().unwrap_or_default();
    let (old, bad) = (aside(me, "old"), aside(me, "bad"));
    let _ = std::fs::remove_file(&bad);
    if let Err(e) = std::fs::rename(me, &bad) {
        log(&format!("update: {ver} {why}, but it cannot be moved aside ({e}); it keeps running"));
        return false;
    }
    if let Err(e) = std::fs::rename(&old, me) {
        match std::fs::rename(&bad, me) {
            Ok(()) => log(&format!("update: {ver} {why}, but the previous version cannot be put back ({e}); {ver} keeps running")),
            Err(e2) => { let n = file_name(me); log(&format!("update: ROLLBACK FAILED ({e}; {e2}): rename {n}.old (or {n}.bad) in \
                                     {} back to {n} by hand", crate::log_path(dir))) }
        }
        return false;
    }
    st.forget_pending();
    st.skip = Some(ver.clone());
    if let Err(e) = st.save(dir) { log(&format!("update: could not record the rollback ({e}); {ver} may be downloaded again")); }
    log(&format!("update: {ver} {why}; the previous version is back from the next game start, {ver} is skipped from now \
                  on, and this start shows no presence"));
    true
}

/// Start-up, once a game image is seen (before the game-build check). False = no presence this session (rolled back).
pub fn on_boot() -> bool {
    if !installed() { return true; }
    boot_check(&crate::our_dir(), &crate::our_path(), VERSION)
}
fn boot_check(dir: &Path, me: &Path, current: &str) -> bool {
    let _ = std::fs::remove_file(aside(me, "bad")); // a rolled-back version, no longer loaded
    let _ = std::fs::remove_file(aside(me, "new")); // a download that was never put in place
    let Some(mut st) = pending(dir, me, current) else { return true };
    if st.boots >= MAX_BOOTS {
        return !roll_back(dir, me, st, &format!("was loaded {MAX_BOOTS} times without the game clock running"));
    }
    st.boots += 1;
    if let Err(e) = st.save(dir) {
        return !roll_back(dir, me, st, &format!("cannot record its boot count ({e})"));
    }
    true
}

/// The game-build check failed: a just-installed version rejecting the build the previous one ran on goes back.
pub fn on_unsupported() {
    if !installed() || LAUNCH_CHECKED.load(Ordering::SeqCst) { return; }
    let (dir, me) = (crate::our_dir(), crate::our_path());
    if let Some(st) = pending(&dir, &me, VERSION) {
        roll_back(&dir, &me, st, "does not accept this game build");
    }
}

/// Start-up, once the game clock runs and before the presence starts. False = no presence this session.
pub fn on_start() -> bool {
    if !installed() || LAUNCH_CHECKED.load(Ordering::SeqCst) { return true; }
    start_check(&crate::our_dir(), &crate::our_path(), VERSION)
}
fn start_check(dir: &Path, me: &Path, current: &str) -> bool {
    let Some(mut st) = pending(dir, me, current) else { return true };
    if st.starts >= MAX_STARTS {
        return !roll_back(dir, me, st, &format!("got the game clock running {MAX_STARTS} times without running a minute"));
    }
    st.starts += 1;
    if let Err(e) = st.save(dir) {
        return !roll_back(dir, me, st, &format!("cannot record its start count ({e})"));
    }
    true
}

/// The DLL is loaded in a game process (start-up thread, after on_boot): the launch check, unless this version is
/// still on probation (then run checks after its minute). The decision is made here, before the start-up thread goes
/// on, so on_start / on_unsupported always see LAUNCH_CHECKED as it will stay.
pub fn launch() {
    if !installed() { return; }
    let (dir, me) = (crate::our_dir(), crate::our_path());
    // unreadable: it may say this version is on probation, so no check now (the one after a minute reads it again)
    if let Err(e) = State::read(&dir) {
        log(&format!("update: vi_rpc_update.txt cannot be read ({e}); checking after a minute instead"));
        return;
    }
    if pending(&dir, &me, VERSION).is_some() {
        log(&format!("update: {VERSION} was just installed; it checks for updates once it has run a minute"));
        return;
    }
    LAUNCH_CHECKED.store(true, Ordering::SeqCst);
    spawn(&LAUNCH, "vi_rpc update check", || {
        let (dir, me) = (crate::our_dir(), crate::our_path());
        check_now(&dir, &me, true);
    });
}

/// Once the clock runs and the presence starts: the update thread (confirm a new version, then the check launch did
/// not make).
pub fn start() {
    if !installed() { return; }
    spawn(&THREAD, "vi_rpc update", run);
}

fn spawn(slot: &Mutex<Option<JoinHandle<()>>>, name: &str, f: fn()) {
    let Ok(mut t) = slot.lock() else { return };
    if t.is_some() { return; }
    match std::thread::Builder::new().name(name.into()).spawn(f) {
        Ok(h) => *t = Some(h),
        Err(e) => log(&format!("update: thread spawn failed: {e}")),
    }
}

fn run() {
    std::thread::sleep(CONFIRM_AFTER);
    // checked at launch: nothing was pending then, and an update it installed must keep its state
    if LAUNCH_CHECKED.load(Ordering::SeqCst) { return; }
    // a bug that ended the presence thread is not a version that runs fine
    if !crate::presence_alive() {
        log(&format!("update: the presence stopped within its first minute; {VERSION} is not confirmed"));
        return;
    }
    let (dir, me) = (crate::our_dir(), crate::our_path());
    confirm(&dir, &me, VERSION);
    check_now(&dir, &me, false); // mid-game: `ask` waits for the next launch
}

/// Read the settings and check. `interactive` (launch): an update in `ask` mode is asked about.
fn check_now(dir: &Path, me: &Path, interactive: bool) {
    let (m, bad) = Modes::parse(&std::fs::read_to_string(dir.join("vi_rpc.toml")).unwrap_or_default());
    for b in bad { log(&format!("update: `{b}` in vi_rpc.toml is not on, ask or off; the default is used")); }
    if m.stable == Mode::Off {
        log("update: auto_update = off in vi_rpc.toml; not checking");
        return;
    }
    let st = match State::read(dir) {
        Ok(st) => st,
        Err(e) => { log(&format!("update: vi_rpc_update.txt cannot be read ({e}); not checking")); return; }
    };
    match check(dir, me, VERSION, st.skip.as_deref(), m, interactive) {
        Ok(msg) => log(&format!("update: {msg}")),
        Err(e) => log(&format!("update: check failed ({e}); this version keeps running")),
    }
}

/// This version has run a minute with the presence going: it is good, the old copy goes.
fn confirm(dir: &Path, me: &Path, current: &str) {
    let Some(mut st) = pending(dir, me, current) else { return };
    st.forget_pending();
    if let Err(e) = st.save(dir) { log(&format!("update: could not record that {current} runs fine ({e})")); return; }
    let _ = std::fs::remove_file(aside(me, "old"));
    log(&format!("update: {current} ran a minute; the previous version's copy is removed"));
}

/// `rc`: a release candidate (GitHub's prerelease flag, or an `-rc.N` tag even if the flag were missing).
#[derive(Debug, Clone, PartialEq)]
struct Release { tag: String, path: String, size: u64, sha256: String, rc: bool }

/// The latest release's tag and its `asset`, from the API's JSON; None = no such asset. Stable only (this is the
/// default channel), even when this installed build is a manually selected RC.
fn parse_release(json: &[u8], asset: &str) -> Result<Option<Release>, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| format!("bad JSON: {e}"))?;
    Ok(release_of(&v, asset)?.filter(|r| !r.rc))
}

/// The release list (`auto_update_rc` not off): the newest stable release and the newest RC that have `asset`. check
/// takes only the RC from it: ten entries could all be RCs, so the stable release comes from /latest. Entries that are
/// drafts, have no version tag, lack the asset or fail its URL / digest checks are passed over.
fn parse_releases(json: &[u8], asset: &str) -> Result<(Option<Release>, Option<Release>), String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| format!("bad JSON: {e}"))?;
    let list = v.as_array().ok_or("not a list of releases")?;
    let (mut stable, mut rc): (Option<Release>, Option<Release>) = (None, None);
    for r in list.iter().filter_map(|x| release_of(x, asset).ok().flatten()) {
        let slot = if r.rc { &mut rc } else { &mut stable };
        if slot.as_ref().is_none_or(|s| newer(&r.tag, &s.tag)) { *slot = Some(r); }
    }
    Ok((stable, rc))
}

/// One release object: its tag and its `asset`. None = a draft, or no such asset.
fn release_of(v: &serde_json::Value, asset: &str) -> Result<Option<Release>, String> {
    let tag = v["tag_name"].as_str().ok_or("no tag_name")?.to_string();
    let version = parse_version(&tag).ok_or_else(|| format!("tag {tag:?} is not a version"))?;
    if v["draft"].as_bool() == Some(true) { return Ok(None); }
    let rc = v["prerelease"].as_bool() == Some(true) || matches!(version.3, Stage::Rc(_));
    let Some(a) = v["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"].as_str() == Some(asset))) else { return Ok(None) };
    let url = a["browser_download_url"].as_str().ok_or("asset without a URL")?;
    // only this repository's own release download for this very tag
    let want = format!("https://{DL_HOST}{DL_PREFIX}{tag}/{asset}");
    if url != want { return Err(format!("unexpected asset URL {url}")); }
    let size = a["size"].as_u64().ok_or("asset without a size")?;
    let sha256 = a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).ok_or("asset without a SHA-256 digest")?;
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) { return Err("bad SHA-256 digest".into()); }
    Ok(Some(Release { path: want[8 + DL_HOST.len()..].to_string(), tag, size, sha256: sha256.to_ascii_lowercase(), rc }))
}

/// The download must match GitHub's size and SHA-256 and be an x64 DLL.
fn verify(rel: &Release, data: &[u8]) -> Result<(), String> {
    if data.len() as u64 != rel.size { return Err(format!("size {} differs from the release's {}", data.len(), rel.size)); }
    let got = format!("{:x}", Sha256::digest(data));
    if got != rel.sha256 { return Err("SHA-256 differs from the release's".into()); }
    let rd16 = |o: usize| data.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let pe = data.get(0x3c..0x40).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let ok = data.starts_with(b"MZ")
        && pe.is_some_and(|p| data.get(p..p + 4) == Some(b"PE\0\0".as_slice())
            && rd16(p + 4) == Some(0x8664)                      // x64
            && rd16(p + 22).is_some_and(|c| c & 0x2000 != 0)    // IMAGE_FILE_DLL
            && rd16(p + 24) == Some(0x20b));                    // PE32+ optional header
    if !ok { return Err("the download is not an x64 DLL".into()); }
    Ok(())
}

/// Every function the DLL imports exists here (a DLL whose imports do not resolve would not load, and a DLL that does
/// not load cannot roll itself back). Each imported DLL is the one already loaded in the game, else the one in
/// System32.
fn imports_resolve(data: &[u8]) -> Result<(), String> {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    let bad = || "malformed import table".to_string();
    let u16_at = |o: usize| data.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u64_at = |o: usize| data.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let pe = u32_at(0x3c).ok_or_else(bad)? as usize;
    let nsec = u16_at(pe + 6).ok_or_else(bad)? as usize;
    let opt = pe + 24;
    let opt_size = u16_at(pe + 20).ok_or_else(bad)? as usize;
    if opt_size < 128 || u32_at(opt + 108).ok_or_else(bad)? < 2 || nsec == 0 { return Err(bad()); }
    let sec = opt + opt_size;
    if data.get(sec..sec + 40 * nsec).is_none() { return Err(bad()); }
    let rva_off = |rva: u32| -> Option<usize> {
        (0..nsec).find_map(|i| {
            let s = sec + 40 * i;
            let (va, vsize, raw, rsize) = (u32_at(s + 12)?, u32_at(s + 8)?, u32_at(s + 20)?, u32_at(s + 16)?);
            if rva < va || rva - va >= vsize.max(rsize) || rva - va >= rsize { return None; }
            raw.checked_add(rva - va).map(|o| o as usize)
        })
    };
    let cstr = |off: usize| -> Option<&str> {
        let s = data.get(off..)?;
        let n = s.iter().take(512).position(|&b| b == 0)?;
        std::str::from_utf8(&s[..n]).ok().filter(|t| !t.is_empty() && t.is_ascii())
    };
    let imp = u32_at(opt + 120).ok_or_else(bad)?; // data directory 1 (imports) of a PE32+ optional header
    if imp == 0 { return Ok(()); }
    let imp = rva_off(imp).ok_or_else(bad)?;
    for k in 0..1024 {
        let d = imp + 20 * k;
        let (oft, name, ft) = (u32_at(d).ok_or_else(bad)?, u32_at(d + 12).ok_or_else(bad)?, u32_at(d + 16).ok_or_else(bad)?);
        if oft == 0 && name == 0 && ft == 0 { return Ok(()); }
        if ft == 0 { return Err(bad()); }
        let dll = rva_off(name).and_then(cstr).ok_or_else(bad)?;
        // Search flags constrain a bare module name, not an absolute/UNC path supplied by the download.
        if dll.bytes().any(|b| matches!(b, b'/' | b'\\' | b':')) || dll == "." || dll == ".." { return Err(bad()); }
        let w: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
        let here = unsafe { GetModuleHandleW(w.as_ptr()) };
        let h = if here.is_null() { unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) } } else { here };
        if h.is_null() { return Err(format!("it needs {dll}, which this PC does not have")); }
        let mut res = Err(bad()); // success requires a terminating zero thunk, even at the iteration limit
        let thunks = rva_off(if oft != 0 { oft } else { ft }).ok_or_else(bad);
        match thunks {
            Err(e) => res = Err(e),
            Ok(t) => for j in 0..65536 {
                let Some(v) = u64_at(t + 8 * j) else { res = Err(bad()); break };
                if v == 0 { res = Ok(()); break; }
                let (p, what) = if v & (1 << 63) != 0 {
                    if v & 0x7fff_ffff_ffff_0000 != 0 { res = Err(bad()); break; }
                    (unsafe { GetProcAddress(h, (v & 0xffff) as usize as *const u8) }, format!("#{}", v & 0xffff))
                } else {
                    if v > 0x7fff_ffff { res = Err(bad()); break; }
                    let Some(n) = rva_off(v as u32 + 2).and_then(cstr) else { res = Err(bad()); break };
                    let c: Vec<u8> = n.bytes().chain(Some(0)).collect();
                    (unsafe { GetProcAddress(h, c.as_ptr()) }, n.to_string())
                };
                if p.is_none() { res = Err(format!("it needs {dll}!{what}, which this PC's Windows does not have")); break; }
            },
        }
        if here.is_null() { unsafe { FreeLibrary(h) }; }
        res?;
    }
    Err(bad())
}

/// The updates to take, newest first: the stable release and the RC whose setting is not off, newer than `current` and
/// not rolled back once (`skip`), each with its setting. The first one taken (installed, or a Yes) ends the check; a No
/// to an RC still leaves the stable release.
fn choose(stable: Option<Release>, rc: Option<Release>, current: &str, skip: Option<&str>, m: Modes) -> Vec<(Release, Mode)> {
    // an RC not newer than the stable release is a test of what is already out: never offered
    let rc = rc.filter(|r| stable.as_ref().is_none_or(|s| newer(&r.tag, &s.tag)));
    let mut v: Vec<(Release, Mode)> = [(stable, m.stable), (rc, m.rc)].into_iter()
        .filter_map(|(r, mode)| r.map(|r| (r, mode)))
        .filter(|(r, mode)| *mode != Mode::Off && newer(&r.tag, current)
                && !skip.is_some_and(|s| parse_version(s) == parse_version(&r.tag)))
        .collect();
    v.sort_by(|a, b| parse_version(&b.0.tag).cmp(&parse_version(&a.0.tag)));
    v
}

/// One check: the release to take (see choose) is downloaded, verified and put in place of `me` (the old one kept as
/// `<name>.old`); in `ask` mode only after a Yes, and only when `interactive`. Returns what happened.
fn check(dir: &Path, me: &Path, current: &str, skip: Option<&str>, m: Modes, interactive: bool) -> Result<String, String> {
    // the stable release always from /latest (the list may hold only RCs); the list only for the newest RC
    let json = unsafe { http_get(API_HOST, API_PATH, "application/vnd.github+json", MAX_JSON)? };
    let stable = parse_release(&json, ASSET)?;
    let rc = if m.rc == Mode::Off { None } else {
        // optional: a failed RC lookup still leaves the stable release
        match unsafe { http_get(API_HOST, API_LIST_PATH, "application/vnd.github+json", MAX_JSON) }
            .and_then(|json| parse_releases(&json, ASSET)) {
            Ok((_, rc)) => rc,
            Err(e) => { log(&format!("update: release candidates not checked ({e})")); None }
        }
    };
    let seen = format!("latest release {}{}", stable.as_ref().map_or_else(|| format!("(none with {ASSET})"), |r| r.tag.clone()),
                       rc.as_ref().map_or(String::new(), |r| format!(", newest release candidate {}", r.tag)));
    if let Some(s) = skip {
        if [&stable, &rc].iter().any(|r| r.as_ref().is_some_and(|r| parse_version(&r.tag) == parse_version(s) && newer(&r.tag, current))) {
            log(&format!("update: {s} is out but was rolled back once; it is not taken again"));
        }
    }
    let todo = choose(stable, rc, current, skip, m);
    if todo.is_empty() { return Ok(format!("up to date ({current}; {seen})")); }
    for (rel, mode) in todo {
        let what = if rel.rc { "release candidate" } else { "release" };
        if mode == Mode::Ask {
            if !interactive { log(&format!("update: {what} {} is out; you are asked at the next game start", rel.tag)); continue; }
            if !ask_user(me, &rel, current) { log(&format!("update: {what} {} is out; not now (asked again at the next game start)", rel.tag)); continue; }
        }
        let r = apply(dir, me, current, &rel);
        if mode == Mode::Ask {
            // this build's file: moved aside by a successful install (or by one that could not put it back)
            let old = aside(me, "old");
            let dll = if r.is_ok() || !me.exists() { old.as_path() } else { me };
            match &r {
                Ok(_) => tell_user(dll, &format!("{} is installed. Restart the game to use it.", shown(&rel.tag)), false),
                Err(e) => tell_user(dll, &format!("The update to {} did not work ({e}).\n\n{} keeps running.", shown(&rel.tag), shown(current)), true),
            }
        }
        return r;
    }
    Ok(format!("nothing installed ({current}; {seen})"))
}

/// `v1.2.3` whether or not the tag / version has the `v`.
fn shown(v: &str) -> String { format!("v{}", v.trim_start_matches('v')) }

/// The `ask` box: Yes = update. `dll`: this build's file (message_box).
fn ask_user(dll: &Path, rel: &Release, current: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO};
    let rc = if rel.rc { "\n\nIt is a release candidate: a test version before the next release." } else { "" };
    let text = format!("GTA VI RPC {} is out (you have {}).{rc}\n\nUpdate now? It is downloaded now and takes effect the \
                        next time you start the game.", shown(&rel.tag), shown(current));
    message_box(dll, &text, MB_YESNO | MB_ICONQUESTION) == IDYES
}
fn tell_user(dll: &Path, text: &str, warn: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_ICONWARNING, MB_OK};
    message_box(dll, text, MB_OK | if warn { MB_ICONWARNING } else { MB_ICONINFORMATION });
}
/// A box shown by a helper process (rundll32 running vi_box of `dll`), not in the game's process: a box of the game's
/// process, closed, brought larp's hidden window up over the game (seen with the radio, 2026-12-12). `dll` must be this
/// build's file: after an install that is `<me>.old`, `<me>` being the new one. Waits for the button pressed (its id);
/// 0 when the box could not be shown.
fn message_box(dll: &Path, text: &str, style: u32) -> i32 {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    // rundll32 would show an error box of its own for a missing file
    if !dll.is_file() { log(&format!("update: the box could not be shown ({} is missing)", crate::log_path(&dll))); return 0; }
    let rundll = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join("System32").join("rundll32.exe");
    let args = format!("\"{}\",vi_box {} {style} {}", dll.display(), std::process::id(), hex(text));
    let mut child = match Command::new(&rundll).raw_arg(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(c) => c,
        Err(e) => { log(&format!("update: the box could not be shown ({e})")); return 0; }
    };
    // the game has the focus: let the box take it
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(child.id()); }
    match child.wait() {
        Ok(st) => st.code().unwrap_or(0),
        Err(_) => 0,
    }
}
fn hex(s: &str) -> String { s.bytes().map(|b| format!("{b:02x}")).collect() }
fn unhex(s: &str) -> Option<String> {
    if s.len() % 2 != 0 { return None; }
    let bytes = (0..s.len()).step_by(2).map(|i| s.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

/// rundll32 entry (the box's helper process, see message_box; lib.rs keeps the mod idle there): `<game pid> <style>
/// <text as hex UTF-8>`. Exits with the button pressed, or 0 when the game ends first.
#[no_mangle]
pub unsafe extern "system" fn vi_box(_hwnd: usize, _hinst: usize, cmd: *const u8, _show: i32) {
    use windows_sys::Win32::System::Threading::{ExitProcess, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_SETFOREGROUND, MB_TOPMOST};
    if cmd.is_null() { return; }
    let line = std::ffi::CStr::from_ptr(cmd as *const std::ffi::c_char).to_string_lossy().into_owned();
    let mut it = line.split_whitespace();
    let pid = it.next().and_then(|s| s.parse::<u32>().ok());
    let style = it.next().and_then(|s| s.parse::<u32>().ok());
    let (Some(pid), Some(style), Some(text)) = (pid, style, it.next().and_then(unhex)) else { return };
    let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
    if h.is_null() { ExitProcess(0); } // the game is gone already
    let h = h as usize;
    if std::thread::Builder::new().spawn(move || unsafe { WaitForSingleObject(h as _, INFINITE); ExitProcess(0); }).is_err() {
        ExitProcess(0); // without a watcher the box could outlive the game; do not panic across this FFI entry
    }
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (text, caption) = (w(&text), w(CAPTION));
    let r = MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), style | MB_TOPMOST | MB_SETFOREGROUND);
    ExitProcess(r as u32);
}

/// Download `rel`, check it (size, SHA-256, x64 DLL, imports) and put it in place of `me`.
fn apply(dir: &Path, me: &Path, current: &str, rel: &Release) -> Result<String, String> {
    if rel.size as usize > MAX_DLL { return Err(format!("{} is {} bytes, too big", rel.tag, rel.size)); }
    let data = unsafe { http_get(DL_HOST, &rel.path, "application/octet-stream", MAX_DLL)? };
    verify(rel, &data)?;
    imports_resolve(&data).map_err(|e| format!("{} would not load here: {e}", rel.tag))?;
    install(dir, me, &rel.tag, &data)?;
    Ok(format!("{} downloaded (SHA-256 checked); it loads at the next game start ({current} kept as {}.old \
                until it has run a minute)", rel.tag, file_name(me)))
}

/// Put `data` (version `tag`) in place of `me`. The pending state is written first: an update it cannot record (and so
/// could not roll back) is not applied.
fn install(dir: &Path, me: &Path, tag: &str, data: &[u8]) -> Result<(), String> {
    let fresh = aside(me, "new");
    let old = aside(me, "old");
    // read first: an unreadable state may be a pending version, whose .old (the last good copy) this would delete
    let before = State::read(dir).map_err(|e| format!("cannot read vi_rpc_update.txt ({e}); not applied"))?;
    if before.installed.is_some() {
        return Err("an update is still pending confirmation; not applied".into());
    }
    std::fs::write(&fresh, data).map_err(|e| format!("cannot write {}: {e}", crate::log_path(&fresh)))?;
    let mut st = before.clone();
    st.installed = Some(tag.to_string());
    st.starts = 0;
    st.boots = 0;
    if let Err(e) = st.save(dir) {
        let _ = std::fs::remove_file(&fresh);
        return Err(format!("cannot record the update ({e}); not applied"));
    }
    let undo = |why: String| {
        let _ = before.save(dir);
        let _ = std::fs::remove_file(&fresh);
        Err(why)
    };
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(me, &old) { return undo(format!("cannot move this DLL aside: {e}")); }
    if let Err(e) = std::fs::rename(&fresh, me) {
        if let Err(e2) = std::fs::rename(&old, me) {
            let n = file_name(me);
            return undo(format!("cannot put the new DLL in place ({e}) nor this one back ({e2}): rename {n}.old \
                                 in {} back to {n} by hand", crate::log_path(dir)));
        }
        return undo(format!("cannot put the new DLL in place: {e}"));
    }
    Ok(())
}

/// HTTPS GET through WinHTTP (the system's TLS and proxy settings; redirects followed). 200 only, at most `max` bytes.
unsafe fn http_get(host: &str, path: &str, accept: &str, max: usize) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::*;
    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) { if !self.0.is_null() { unsafe { WinHttpCloseHandle(self.0); } } }
    }
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let err = |what: &str| format!("{what} failed (error {})", unsafe { GetLastError() });
    let agent = w(&format!("vi_rpc/{VERSION}"));
    let s = H(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
    if s.0.is_null() { return Err(err("WinHttpOpen")); }
    WinHttpSetTimeouts(s.0, 15_000, 15_000, 15_000, 30_000);
    let host_w = w(host);
    let c = H(WinHttpConnect(s.0, host_w.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
    if c.0.is_null() { return Err(err("WinHttpConnect")); }
    let (verb, path_w) = (w("GET"), w(path));
    let r = H(WinHttpOpenRequest(c.0, verb.as_ptr(), path_w.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(),
                                 WINHTTP_FLAG_SECURE));
    if r.0.is_null() { return Err(err("WinHttpOpenRequest")); }
    let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
    if WinHttpSendRequest(r.0, headers.as_ptr(), headers.len() as u32, std::ptr::null(), 0, 0, 0) == 0 {
        return Err(err(&format!("request to {host}")));
    }
    if WinHttpReceiveResponse(r.0, std::ptr::null_mut()) == 0 { return Err(err(&format!("response from {host}"))); }
    let mut status: u32 = 0;
    let mut len = 4u32;
    if WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(),
                           &mut status as *mut u32 as *mut core::ffi::c_void, &mut len, std::ptr::null_mut()) == 0 {
        return Err(err(&format!("status from {host}")));
    }
    if status != 200 { return Err(format!("{host} answered HTTP {status}")); }
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let mut n = 0u32;
        if WinHttpReadData(r.0, buf.as_mut_ptr() as *mut core::ffi::c_void, buf.len() as u32, &mut n) == 0 {
            return Err(err(&format!("reading from {host}")));
        }
        if n == 0 { break; }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > max { return Err(format!("{host} sent more than {max} bytes")); }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert!(newer("v0.4.1", "0.4.0"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(!newer("v0.4.0", "0.4.0"));
        assert!(!newer("v0.3.4", "0.4.0"));
        assert!(!newer("latest", "0.4.0"));
        assert!(!newer("v0.4.1.1", "0.4.0"));
        assert!(!newer("v0.4.0", "0.4.1-rc.1"));
        assert!(newer("v0.4.1", "0.4.1-rc.1"));
        assert!(newer("v0.4.1-rc.2", "0.4.1-rc.1"));
        assert!(newer("v0.4.1-rc.10", "0.4.1-rc.2"));
        assert!(!newer("v0.4.1-rc.1", "0.4.1"));
        assert!(!newer("v0.4.1-rc.no", "0.4.0"));
        assert!(!newer("v0.4.1-rc.1.2", "0.4.0"));
        assert!(parse_version(VERSION).is_some());
    }

    fn modes(toml: &str) -> Modes { Modes::parse(toml).0 }
    const fn m(stable: Mode, rc: Mode) -> Modes { Modes { stable, rc } }

    #[test]
    fn box_text_survives_the_command_line() {
        let t = "GTA VI RPC v0.4.1-rc.2 is out (you have v0.4.1-rc.1).\n\nÃœpdate \"now\"? 100% âœ“";
        let h = hex(t);
        assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(unhex(&h).as_deref(), Some(t));
        assert_eq!(unhex("4"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("c3"), None); // cut in a UTF-8 sequence
    }
    #[test]
    fn settings() {
        use Mode::*;
        assert_eq!(modes("auto_update = false\n"), m(Off, Off));
        assert_eq!(modes("# settings\n  auto_update=false   # no updates\n"), m(Off, Off));
        assert_eq!(modes("AUTO_UPDATE = FALSE"), m(Off, Off));
        assert_eq!(modes("auto_update = true\n"), m(On, Off));
        assert_eq!(modes("# auto_update = false\n"), m(On, Off));
        // defaults: stable releases on, release candidates off
        assert_eq!(modes(""), m(On, Off));
        assert_eq!(modes("auto_update = ask"), m(Ask, Off));
        assert_eq!(modes("auto_update = \"ask\""), m(Ask, Off));
        assert_eq!(modes("auto_update = 'off'"), m(Off, Off));
        assert_eq!(modes("auto_update_rc = on"), m(On, On));
        assert_eq!(modes("auto_update_rc = ask\nauto_update = on"), m(On, Ask));
        // an RC goes by the stricter of the two: off turns everything off
        assert_eq!(modes("auto_update = ask\nauto_update_rc = on"), m(Ask, Ask));
        assert_eq!(modes("auto_update = off\nauto_update_rc = on"), m(Off, Off));
        // the last line wins; a value it does not know keeps the default and is reported
        assert_eq!(modes("auto_update = off\nauto_update = on"), m(On, Off));
        let (got, bad) = Modes::parse("auto_update = maybe\nauto_update_rc = yes");
        assert_eq!(got, m(On, Off));
        assert_eq!(bad, vec!["auto_update = maybe".to_string(), "auto_update_rc = yes".to_string()]);
        // another key that starts the same is another setting
        assert_eq!(modes("auto_update_rc = on\nauto_updates = off"), m(On, On));
    }

    fn rel(tag: &str, rc: bool) -> Release {
        Release { tag: tag.into(), path: String::new(), size: 1, sha256: String::new(), rc }
    }

    #[test]
    fn choosing_an_update() {
        use Mode::*;
        let s = || Some(rel("v0.4.1", false));
        let r = || Some(rel("v0.4.2-rc.1", true));
        let tags = |x: Vec<(Release, Mode)>| x.into_iter().map(|(r, mode)| (r.tag, mode)).collect::<Vec<_>>();
        let t = |s: &str, mode: Mode| (s.to_string(), mode);
        // the ones whose setting allows them, newest first, each with its setting
        assert_eq!(tags(choose(s(), r(), "0.4.0", None, m(On, Off))), vec![t("v0.4.1", On)]);
        assert_eq!(tags(choose(s(), r(), "0.4.0", None, m(On, Ask))), vec![t("v0.4.2-rc.1", Ask), t("v0.4.1", On)]);
        assert_eq!(tags(choose(s(), r(), "0.4.0", None, m(Ask, Ask))), vec![t("v0.4.2-rc.1", Ask), t("v0.4.1", Ask)]);
        assert_eq!(tags(choose(s(), r(), "0.4.0", None, m(Off, Off))), vec![]);
        // nothing newer than what runs; an RC user gets the stable release of that version
        assert_eq!(tags(choose(s(), r(), "0.4.2-rc.1", None, m(On, On))), vec![]);
        assert_eq!(tags(choose(Some(rel("v0.4.2", false)), r(), "0.4.2-rc.1", None, m(On, Off))), vec![t("v0.4.2", On)]);
        // a version rolled back once is never taken again; the other one still can be
        assert_eq!(tags(choose(s(), r(), "0.4.0", Some("v0.4.2-rc.1"), m(On, On))), vec![t("v0.4.1", On)]);
        assert_eq!(tags(choose(s(), None, "0.4.0", Some("0.4.1"), m(On, On))), vec![]);
        // an RC older than the stable release is never offered, not even after a No to the stable one
        assert_eq!(tags(choose(Some(rel("v0.4.2", false)), Some(rel("v0.4.2-rc.2", true)), "0.4.0", None, m(Ask, Ask))),
                   vec![t("v0.4.2", Ask)]);
        assert_eq!(tags(choose(None, r(), "0.4.0", None, m(On, Ask))), vec![t("v0.4.2-rc.1", Ask)]);
    }

    fn list_entry(tag: &str, prerelease: bool, draft: bool, asset: &str) -> String {
        let d = format!("sha256:{}", "ab".repeat(32));
        format!(r#"{{"tag_name":"{tag}","prerelease":{prerelease},"draft":{draft},"assets":[{{"name":"vi_rpc.asi",
            "browser_download_url":"https://github.com/c4k3ss/GTA-VI-RPC/releases/download/{tag}/{asset}","size":1,"digest":"{d}"}}]}}"#)
    }

    #[test]
    fn release_list_parsing() {
        let list = format!("[{}]", [
            list_entry("v0.5.0-rc.1", false, true, "vi_rpc.asi"),  // a draft: never
            list_entry("v0.4.2-rc.2", true, false, "vi-rpc.exe"),  // URL of another asset: passed over
            list_entry("nightly", true, false, "vi_rpc.asi"),      // not a version: passed over
            list_entry("v0.4.2-rc.1", true, false, "vi_rpc.asi"),
            list_entry("v0.4.1", false, false, "vi_rpc.asi"),
            list_entry("v0.4.1-rc.9", false, false, "vi_rpc.asi"), // an RC tag without the flag is still an RC
            list_entry("v0.4.0", false, false, "vi_rpc.asi"),
        ].join(","));
        let (stable, rc) = parse_releases(list.as_bytes(), ASSET).unwrap();
        assert_eq!((stable.as_ref().map(|r| (r.tag.as_str(), r.rc)), rc.as_ref().map(|r| (r.tag.as_str(), r.rc))),
                   (Some(("v0.4.1", false)), Some(("v0.4.2-rc.1", true))));
        assert_eq!(stable.unwrap().path, "/c4k3ss/GTA-VI-RPC/releases/download/v0.4.1/vi_rpc.asi");
        // the frozen exe is not this DLL's update
        assert_eq!(parse_releases(list.as_bytes(), "vi-rpc.exe").unwrap(), (None, None));
        assert!(parse_releases(br#"{"message":"rate limited"}"#, ASSET).is_err());
        assert_eq!(parse_releases(b"[]", ASSET).unwrap(), (None, None));
    }

    #[test]
    fn state_round_trip() {
        let s = State { installed: Some("v0.4.1".into()), starts: 2, boots: 3, skip: Some("v0.4.0".into()) };
        assert_eq!(State::parse(&s.text()), s);
        assert_eq!(State::parse("installed=v0.4.1\r\nstarts=x\r\n"), State { installed: Some("v0.4.1".into()), ..State::default() });
        assert_eq!(State::default().text(), "");
    }

    fn release_json(tag: &str, url: &str, digest: &str) -> Vec<u8> {
        let name = url.rsplit('/').next().unwrap_or("");
        format!(r#"{{"tag_name":"{tag}","assets":[{{"name":"vi_rpc.zip","browser_download_url":"x","size":1}},
            {{"name":"{name}","browser_download_url":"{url}","size":448512,"digest":"{digest}"}}]}}"#).into_bytes()
    }
    fn parse_asi(json: &[u8]) -> Result<Option<Release>, String> { parse_release(json, ASSET) }
    const URL: &str = "https://github.com/c4k3ss/GTA-VI-RPC/releases/download/";

    #[test]
    fn auto_update_rejects_prereleases_and_drafts() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let stable = release_json("v0.4.1", &format!("{URL}v0.4.1/vi_rpc.asi"), &digest);
        assert!(parse_asi(&stable).unwrap().is_some());
        for field in ["prerelease", "draft"] {
            let mut json: serde_json::Value = serde_json::from_slice(&stable).unwrap();
            json[field] = true.into();
            assert!(parse_asi(&serde_json::to_vec(&json).unwrap()).unwrap().is_none());
        }
        let rc = release_json("v0.4.1-rc.1", &format!("{URL}v0.4.1-rc.1/vi_rpc.asi"), &digest);
        assert!(parse_asi(&rc).unwrap().is_none()); // reject RC tags even if GitHub's flag were missing
    }

    #[test]
    fn release_parsing() {
        let d = format!("sha256:{}", "ab".repeat(32));
        let ok = parse_asi(&release_json("v0.4.1", &format!("{URL}v0.4.1/vi_rpc.asi"), &d)).unwrap().unwrap();
        assert_eq!(ok.path, "/c4k3ss/GTA-VI-RPC/releases/download/v0.4.1/vi_rpc.asi");
        assert_eq!((ok.size, ok.sha256.len()), (448512, 64));
        // another repository, another tag, another file under the asset's name, no digest, a broken digest: refused
        assert!(parse_asi(&release_json("v0.4.1", "https://github.com/someone/else/releases/download/v0.4.1/vi_rpc.asi", &d)).is_err());
        assert!(parse_asi(&release_json("v0.4.1", &format!("{URL}v0.4.0/vi_rpc.asi"), &d)).is_err());
        let wrong = format!(r#"{{"tag_name":"v0.4.1","assets":[{{"name":"vi_rpc.asi","browser_download_url":"{URL}v0.4.1/vi-rpc.exe","size":1,"digest":"{d}"}}]}}"#);
        assert!(parse_asi(wrong.as_bytes()).is_err());
        assert!(parse_asi(&release_json("v0.4.1", &format!("{URL}v0.4.1/vi_rpc.asi"), "")).is_err());
        assert!(parse_asi(&release_json("v0.4.1", &format!("{URL}v0.4.1/vi_rpc.asi"), "sha256:zz")).is_err());
        assert!(parse_asi(br#"{"tag_name":"v0.4.1","assets":[]}"#).unwrap().is_none());
        assert_eq!(aside(Path::new(r"C:\g\mods\vi_rpc.asi"), "old"), Path::new(r"C:\g\mods\vi_rpc.asi.old"));
        assert!(is_asi(Path::new("x/VI_RPC.ASI")) && !is_asi(Path::new("x/vi_rpc.dll")));
    }

    fn fake_dll(n: usize) -> Vec<u8> {
        let mut d = vec![0u8; n];
        d[..2].copy_from_slice(b"MZ");
        d[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        d[0x80..0x84].copy_from_slice(b"PE\0\0");
        d[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        d[0x96..0x98].copy_from_slice(&0x2022u16.to_le_bytes());
        d[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        d
    }

    #[test]
    fn verify_checks_everything() {
        let d = fake_dll(4096);
        let rel = |size: u64, sha: String| Release { tag: "v9.9.9".into(), path: String::new(), size, sha256: sha, rc: false };
        let sha = format!("{:x}", Sha256::digest(&d));
        assert!(verify(&rel(4096, sha.clone()), &d).is_ok());
        assert!(verify(&rel(4095, sha.clone()), &d).is_err());
        assert!(verify(&rel(4096, "00".repeat(32)), &d).is_err());
        let mut x86 = d.clone();
        x86[0x84..0x86].copy_from_slice(&0x14cu16.to_le_bytes());
        assert!(verify(&rel(4096, format!("{:x}", Sha256::digest(&x86))), &x86).is_err());
        let mut exe = d.clone();
        exe[0x96..0x98].copy_from_slice(&0x0022u16.to_le_bytes());
        assert!(verify(&rel(4096, format!("{:x}", Sha256::digest(&exe))), &exe).is_err());
    }

    fn temp_mods(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("vi_rpc_{tag}_{}", std::process::id())).join("mods");
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rollback_after_failed_starts() {
        let dir = temp_mods("rollback");
        let me = dir.join("vi_rpc.asi");
        std::fs::write(&me, b"new").unwrap();
        std::fs::write(dir.join("vi_rpc.asi.old"), b"old").unwrap();
        State { installed: Some("v0.4.1".into()), ..State::default() }.save(&dir).unwrap();
        for _ in 0..2 { assert!(boot_check(&dir, &me, "0.4.1") && start_check(&dir, &me, "0.4.1")); }
        assert_eq!((State::load(&dir).starts, State::load(&dir).boots), (2, 2));
        assert!(boot_check(&dir, &me, "0.4.1"));
        assert!(!start_check(&dir, &me, "0.4.1")); // 3rd start with the clock running: rolled back, no presence
        assert_eq!(std::fs::read(&me).unwrap(), b"old");
        assert_eq!(std::fs::read(dir.join("vi_rpc.asi.bad")).unwrap(), b"new");
        assert!(!dir.join("vi_rpc.asi.old").exists());
        assert_eq!(State::load(&dir), State { skip: Some("v0.4.1".into()), ..State::default() });
        // the old version's next start: .bad cleaned, nothing pending
        assert!(boot_check(&dir, &me, "0.4.0") && start_check(&dir, &me, "0.4.0"));
        assert!(!dir.join("vi_rpc.asi.bad").exists());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn rollback_when_never_ready() {
        let dir = temp_mods("boots");
        let me = dir.join("vi_rpc.asi");
        std::fs::write(&me, b"new").unwrap();
        std::fs::write(dir.join("vi_rpc.asi.old"), b"old").unwrap();
        State { installed: Some("v0.4.1".into()), ..State::default() }.save(&dir).unwrap();
        for _ in 0..MAX_BOOTS { assert!(boot_check(&dir, &me, "0.4.1")); }
        assert!(!boot_check(&dir, &me, "0.4.1"));
        assert_eq!(std::fs::read(&me).unwrap(), b"old");
        assert_eq!(State::load(&dir).skip.as_deref(), Some("v0.4.1"));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn confirm_and_stale_state() {
        let dir = temp_mods("confirm");
        let me = dir.join("vi_rpc.asi");
        std::fs::write(&me, b"new").unwrap();
        std::fs::write(dir.join("vi_rpc.asi.old"), b"old").unwrap();
        State { installed: Some("v0.4.1".into()), skip: Some("v0.4.0".into()), ..State::default() }.save(&dir).unwrap();
        assert!(boot_check(&dir, &me, "0.4.1") && start_check(&dir, &me, "0.4.1"));
        confirm(&dir, &me, "0.4.1");
        assert!(!dir.join("vi_rpc.asi.old").exists());
        assert_eq!(State::load(&dir), State { skip: Some("v0.4.0".into()), ..State::default() });
        // pending for another version (DLL replaced by hand): forgotten, nothing moved
        std::fs::write(dir.join("vi_rpc.asi.old"), b"old").unwrap();
        State { installed: Some("v0.5.0".into()), starts: 5, ..State::default() }.save(&dir).unwrap();
        assert!(boot_check(&dir, &me, "0.4.1") && start_check(&dir, &me, "0.4.1"));
        assert_eq!(State::load(&dir), State::default());
        assert_eq!(std::fs::read(&me).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn install_records_first_or_not_at_all() {
        let dir = temp_mods("install");
        let me = dir.join("vi_rpc.asi");
        std::fs::write(&me, b"cur").unwrap();
        install(&dir, &me, "v0.4.1", b"next").unwrap();
        assert_eq!(std::fs::read(&me).unwrap(), b"next");
        assert_eq!(std::fs::read(dir.join("vi_rpc.asi.old")).unwrap(), b"cur");
        assert_eq!(State::load(&dir), State { installed: Some("v0.4.1".into()), ..State::default() });
        // the state cannot be written (a folder in the way): nothing is swapped
        std::fs::remove_file(dir.join("vi_rpc_update.txt")).unwrap();
        std::fs::create_dir(dir.join("vi_rpc_update.txt.tmp")).unwrap();
        assert!(install(&dir, &me, "v0.5.0", b"later").is_err());
        assert_eq!(std::fs::read(&me).unwrap(), b"next");
        assert!(!dir.join("vi_rpc.asi.new").exists());
        // the state cannot be read (a folder in its place): nothing is swapped, the old copy stays
        std::fs::remove_dir(dir.join("vi_rpc_update.txt.tmp")).unwrap();
        std::fs::write(dir.join("vi_rpc.asi.old"), b"cur").unwrap();
        std::fs::create_dir(dir.join("vi_rpc_update.txt")).unwrap();
        assert!(State::read(&dir).is_err());
        assert!(install(&dir, &me, "v0.5.0", b"later").unwrap_err().contains("cannot read"));
        assert_eq!((std::fs::read(&me).unwrap(), std::fs::read(dir.join("vi_rpc.asi.old")).unwrap()), (b"next".to_vec(), b"cur".to_vec()));
        assert!(!dir.join("vi_rpc.asi.new").exists());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn failed_confirmation_keeps_backup_on_next_install() {
        let dir = temp_mods("confirm_install");
        let me = dir.join("vi_rpc.asi");
        std::fs::write(&me, b"new").unwrap();
        std::fs::write(aside(&me, "old"), b"old").unwrap();
        // Keep a skip entry so confirmation must write a temporary file rather than remove the state.
        let pending = State { installed: Some("v0.4.1".into()), skip: Some("v0.4.0".into()), ..State::default() };
        pending.save(&dir).unwrap();
        std::fs::create_dir(dir.join("vi_rpc_update.txt.tmp")).unwrap();
        confirm(&dir, &me, "0.4.1");
        assert_eq!(State::read(&dir).unwrap(), pending);
        std::fs::remove_dir(dir.join("vi_rpc_update.txt.tmp")).unwrap();
        // The I/O error has cleared before the follow-up check tries another update.
        assert!(install(&dir, &me, "v0.4.2", b"next").unwrap_err().contains("pending confirmation"));
        assert_eq!(std::fs::read(&me).unwrap(), b"new");
        assert_eq!(std::fs::read(aside(&me, "old")).unwrap(), b"old");
        assert!(!aside(&me, "new").exists());
        assert_eq!(State::read(&dir).unwrap(), pending);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn failed_counter_write_rolls_back() {
        for ready in [false, true] {
            let dir = temp_mods(if ready { "start_save" } else { "boot_save" });
            let me = dir.join("vi_rpc.asi");
            std::fs::write(&me, b"new").unwrap();
            std::fs::write(dir.join("vi_rpc.asi.old"), b"old").unwrap();
            State { installed: Some("v0.4.1".into()), ..State::default() }.save(&dir).unwrap();
            std::fs::create_dir(dir.join("vi_rpc_update.txt.tmp")).unwrap();
            assert!(!if ready { start_check(&dir, &me, "0.4.1") } else { boot_check(&dir, &me, "0.4.1") });
            assert_eq!(std::fs::read(&me).unwrap(), b"old");
            let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        }
    }

    #[test]
    fn malformed_imports_are_rejected() {
        let mut d = fake_dll(0x4000);
        d[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // one section
        d[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        d[0x104..0x108].copy_from_slice(&16u32.to_le_bytes()); // directory count
        d[0x110..0x114].copy_from_slice(&0x1000u32.to_le_bytes()); // imports
        let sec = 0x188;
        for (off, v) in [(8, 0x3000u32), (12, 0x1000), (16, 0x3000), (20, 0x200)] {
            d[sec + off..sec + off + 4].copy_from_slice(&v.to_le_bytes());
        }
        for (off, v) in [(0x200, 0x1080u32), (0x20c, 0x1040), (0x210, 0x1080)] {
            d[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }
        d[0x240..0x24d].copy_from_slice(b"kernel32.dll\0");
        d[0x280..0x288].copy_from_slice(&0x1100u64.to_le_bytes());
        d[0x302..0x316].copy_from_slice(b"GetCurrentProcessId\0");
        imports_resolve(&d).unwrap();
        for thunk in [0x1_0000_1100u64, 0x8000_0000_0001_0001, 0xffff_ffff] {
            let mut x = d.clone();
            x[0x280..0x288].copy_from_slice(&thunk.to_le_bytes());
            assert!(imports_resolve(&x).is_err());
        }
        for name in [b"C:\\bad.dll\0".as_slice(), b"\\\\host\\x.dll\0".as_slice()] {
            let mut x = d.clone();
            x[0x240..0x240 + name.len()].copy_from_slice(name);
            assert_eq!(imports_resolve(&x).unwrap_err(), "malformed import table");
        }
        let mut x = d.clone();
        x[sec + 20..sec + 24].copy_from_slice(&0xffff_f200u32.to_le_bytes());
        x[0x110..0x114].copy_from_slice(&0x2000u32.to_le_bytes());
        assert!(imports_resolve(&x).is_err()); // raw offset must not wrap back into the file
        let mut x = d.clone();
        x[0x86..0x88].fill(0); // header-only image is not a loadable update
        assert!(imports_resolve(&x).is_err());
        let t = 0x4000;
        let mut x = d.clone();
        x.resize(t + 8 * 65536 + 8, 0);
        let size = (x.len() - 0x200) as u32;
        x[sec + 8..sec + 12].copy_from_slice(&size.to_le_bytes());
        x[sec + 16..sec + 20].copy_from_slice(&size.to_le_bytes());
        x[0x200..0x204].copy_from_slice(&((t - 0x200 + 0x1000) as u32).to_le_bytes());
        for thunk in x[t..t + 8 * 65536].chunks_exact_mut(8) { thunk.copy_from_slice(&0x1100u64.to_le_bytes()); }
        assert!(imports_resolve(&x).is_err()); // limit reached without a zero terminator
    }

    /// Our own release DLL's imports resolve; a renamed import does not.
    #[test]
    fn imports_of_our_dll() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release/vi_rpc.dll");
        let Ok(d) = std::fs::read(&p) else { println!("no {} (build it first)", p.display()); return };
        imports_resolve(&d).unwrap();
        let name = b"WinHttpQueryHeaders\0";
        let at = d.windows(name.len()).position(|w| w == name).expect("WinHttpQueryHeaders import");
        let mut e = d.clone();
        e[at + 7] = b'X';
        let err = imports_resolve(&e).unwrap_err();
        assert!(err.contains("WinHttpXueryHeaders"), "{err}");
        let _ = imports_resolve(&fake_dll(4096)); // a header-only fake: no panic
    }

    /// Network: the real API answers and parses. `cargo test --release -- --ignored live`
    #[test]
    #[ignore]
    fn live_github() {
        let json = unsafe { http_get(API_HOST, API_PATH, "application/vnd.github+json", MAX_JSON) }.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
        println!("latest release {}", v["tag_name"].as_str().unwrap());
        println!("its {ASSET}: {:?}", parse_release(&json, ASSET));
        let list = unsafe { http_get(API_HOST, API_LIST_PATH, "application/vnd.github+json", MAX_JSON) }.unwrap();
        let (stable, rc) = parse_releases(&list, ASSET).unwrap();
        println!("{} bytes; newest stable {:?}, newest RC {:?}", list.len(), stable.map(|r| r.tag), rc.map(|r| r.tag));
    }

    /// Network: a real asset download (redirects included), checked against GitHub's digest (the radio's release,
    /// until this repository has a release with vi_rpc.asi). `cargo test --release -- --ignored live`
    #[test]
    #[ignore]
    fn live_download() {
        let json = unsafe { http_get(API_HOST, "/repos/c4k3ss/GTA-VI-Spotify-Radio/releases/latest", "application/vnd.github+json", MAX_JSON) }.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
        let tag = v["tag_name"].as_str().unwrap();
        let a = v["assets"].as_array().unwrap().iter().find(|a| a["name"].as_str() == Some("vi_radio.asi")).unwrap();
        let path = format!("/c4k3ss/GTA-VI-Spotify-Radio/releases/download/{tag}/vi_radio.asi");
        let data = unsafe { http_get(DL_HOST, &path, "application/octet-stream", MAX_DLL) }.unwrap();
        assert_eq!(data.len() as u64, a["size"].as_u64().unwrap());
        assert_eq!(format!("sha256:{:x}", Sha256::digest(&data)), a["digest"].as_str().unwrap());
        imports_resolve(&data).unwrap();
        println!("downloaded {} bytes, digest matches, imports resolve", data.len());
    }
}
