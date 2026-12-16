//! vi-rpc: Discord Rich Presence for the Xbox build of GTA VI running under a VIctory-lineage layer.
//!
//! Stage 1: everything the layer gives away for free. Its window title reads
//! `Americas | VIctory 8 fps 129.9 ms/frame 7577 draws/frame`; the draw count tells menus (tens) from the
//! world (thousands) and loading (a handful). Stage 2 adds the title's own state (clock, position, later the
//! place) read from the process's memory at offsets found with the scanner in src/scan.rs (see re/).
//!
//! Config: `vi-rpc.toml` next to the exe; every key is optional (see vi-rpc.example.toml).

#![windows_subsystem = "windows"]

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use serde::Deserialize;

mod app;
mod install;
mod layer;
mod log;
mod migrate;
mod names;
mod scan;
mod state;
mod title;
mod tray;
mod update;

// The project's own Discord application (its name and art are what Discord shows); one application serves
// every user, so no setup is needed. `vi-rpc.toml` next to the exe overrides it for people with their own.
const DEFAULT_APP_ID: &str = "1575527746090565632";

#[derive(Deserialize)]
#[serde(default)]
struct Config {
    app_id: String,
    /// Seconds between presence updates (Discord allows one per 15 s).
    interval: u64,
    /// Fetch and install newer releases from GitHub. Still read (old files have it), no longer used: v0.4.0 is the
    /// last version of this app.
    #[allow(dead_code)]
    auto_update: bool,
    /// Start with the console hidden (the tray menu shows it); `--console` on the command line overrides.
    hide_console: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { app_id: DEFAULT_APP_ID.to_string(), interval: 15, auto_update: true, hide_console: true }
    }
}

/// Discord shows at most 128 characters per line; longer ones are rejected rather than cut.
fn fit(s: &str) -> String {
    if s.chars().count() <= 128 { s.to_string() } else { s.chars().take(127).collect::<String>() + "…" }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| !a.starts_with("--")) {
        // a scanner command: write into the console this was started from (a .bat window), else make one
        tray::attach_or_alloc_console();
    }
    match args.first().map(String::as_str) {
        Some("scan") => return scan::run(&args[1..]),
        Some("find") | Some("clock") | Some("text") => return scan::find(&args[1..]),
        Some("chase") => return scan::chase(&args[1..]),
        Some("peek") => return scan::peek(&args[1..]),
        Some("snap") => return scan::snap(&args[1..]),
        Some("dump") => return scan::dump(&args[1..]),
        Some("pages") => return scan::pages(&args[1..]),
        Some("watch") => return scan::watch(&args[1..]),
        Some("regions") => return scan::regions_cmd(&args[1..]),
        Some("ptrs") => return scan::ptrs_cmd(&args[1..]),
        Some("pdiff") => return scan::pdiff(&args[1..]),
        Some("cand") => return scan::cand(&args[1..]),
        Some("cdiff") => return scan::cdiff(&args[1..]),
        Some("diff") => return scan::diff(&args[1..]),
        Some("boxes") => return scan::boxes(&args[1..]),
        Some("udiff") => return scan::udiff(&args[1..]),
        Some("--uninstall") => return install::uninstall(),
        // prints the version and exits: the release workflow starts the built exe with it (a missing import fails here)
        Some("--version") => {
            use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
            // SAFETY: a plain Win32 call; without a parent console the line goes nowhere, the exit code still counts
            unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
            println!("vi-rpc {}", update::VERSION);
            return;
        }
        // the .asi notice alone, to see it: nothing is done with the answer
        Some("--asi-notice-preview") => {
            tray::attach_or_alloc_console();
            println!("{:?}", migrate::ask());
            return;
        }
        _ => {}
    }
    let exit_with_game = args.iter().any(|a| a == "--exit-with-game");
    // one instance at a time: a named mutex held for the life of the process (the updater lets go of it
    // just before it starts the new exe)
    if !app::claim_instance() {
        use windows_sys::Win32::System::Console::{AttachConsole, GetConsoleWindow, ATTACH_PARENT_PROCESS};
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
        // SAFETY: plain Win32 calls with NUL-terminated strings that outlive them.
        unsafe {
            if GetConsoleWindow().is_null() && AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                let message: Vec<u16> = "GTA VI RPC is already running (look for its icon in the tray).\0".encode_utf16().collect();
                let caption: Vec<u16> = "GTA VI RPC\0".encode_utf16().collect();
                MessageBoxW(std::ptr::null_mut(), message.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONINFORMATION);
            }
        }
        log::say("GTA VI RPC: already running");
        return;
    }
    log::open_file();
    app::make_quit_event();
    // (`--install` again in the installed copy, started with this process's arguments: nothing to do)
    if args.iter().any(|a| a == "--install") && !install::running_installed() {
        match install::install_and_start() {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => log::say(format!("GTA VI RPC: install failed ({e})")),
        }
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let cfg_path = exe.with_file_name("vi-rpc.toml");
    let cfg: Config = match std::fs::read_to_string(&cfg_path) {
        Ok(text) => match toml::from_str(&text) {
            Ok(c) => c,
            Err(e) => {
                log::say(format!("GTA VI RPC: {} is not valid; using the defaults ({e})", cfg_path.display()));
                Config::default()
            }
        },
        Err(_) => Config::default(),
    };
    log::say(format!("GTA VI RPC {}", update::VERSION));
    if let Some(p) = log::path() {
        log::say(format!("GTA VI RPC: log file {}", p.display()));
    }
    let start_hidden = cfg.hide_console && !args.iter().any(|a| a == "--console");
    // the last version of this app: the note about the .asi mod (waits while the game runs; none with --no-tray)
    migrate::spawn(args.iter().any(|a| a == "--no-tray"));
    let worker = std::thread::spawn(move || {
        presence(cfg, exit_with_game);
        app::STOP.store(true, Ordering::Relaxed);
        app::WORKER_DONE.store(true, Ordering::SeqCst);
    });
    // the tray runs here; the console starts hidden unless --console was given
    // `--no-tray` (for a layer's bundle, with `--exit-with-game`): no icon, no console; the game's end or an
    // uninstall ends it
    let quit = if args.iter().any(|a| a == "--no-tray") {
        let mut quit = false;
        while !app::STOP.load(Ordering::Relaxed) {
            if app::quit_requested() {
                quit = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        quit
    } else {
        tray::run(start_hidden)
    };
    if quit {
        app::STOP.store(true, Ordering::SeqCst);
        // give the presence thread a moment to clear Discord (it checks STOP every 250 ms)
        let t0 = Instant::now();
        while !app::WORKER_DONE.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
        }
        // never cut an exe swap in half: the updater holds this lock from the first rename to the spawn
        let _swap = app::SWAP.lock().unwrap_or_else(|e| e.into_inner());
        log::say("GTA VI RPC: quit from the tray");
        std::process::exit(0);
    }
    let _ = worker.join();
    // A notice-thread uninstall sets STOP too; let it finish before main ends the process.
    let _swap = app::SWAP.lock().unwrap_or_else(|e| e.into_inner());
}

/// The presence loop: finds the game, talks to Discord, checks for updates. Returns when the game is gone
/// (`--exit-with-game`), an update restarted the program, or Quit was chosen.
fn presence(cfg: Config, exit_with_game: bool) {
    let t_start = Instant::now();
    let mut client: Option<DiscordIpcClient> = None;
    let mut started: Option<Instant> = None;
    let mut last_shown = String::new();
    let mut seen_game = false;
    let mut cleaned_old = false;
    // on the way out, leave nothing on Discord
    let bye = |client: &mut Option<DiscordIpcClient>| {
        if let Some(c) = client.as_mut() {
            let _ = c.clear_activity();
            let _ = c.close();
        }
        *client = None;
    };
    loop {
        if app::STOP.load(Ordering::Relaxed) {
            bye(&mut client);
            return;
        }
        // v0.4.0 is the last version of this app (the presence is an .asi mod now): no update checks. A later release
        // may carry this same exe again for copies still on 0.3.x, and it must not download itself over and over.
        if !cleaned_old && t_start.elapsed() > Duration::from_secs(120) {
            // this version has run for two minutes: the previous exe is not needed as a fallback any more
            update::clean_old();
            cleaned_old = true;
        }
        let paused = app::PAUSED.load(Ordering::Relaxed);
        let frame = if paused { None } else { layer::find() };
        match frame {
            None => {
                if client.is_some() {
                    log::say(if paused { "GTA VI RPC: paused; clearing presence" } else { "GTA VI RPC: the game is gone; clearing presence" });
                    if let Some(c) = client.as_mut() {
                        let _ = c.clear_activity();
                        let _ = c.close();
                    }
                    client = None;
                    started = None;
                    last_shown.clear();
                }
                app::set_status(if paused { "Paused" } else { "Waiting for the game" });
                if exit_with_game && seen_game && !paused {
                    log::say("GTA VI RPC: exiting with the game (--exit-with-game)");
                    bye(&mut client);
                    return;
                }
            }
            Some(f) => {
                seen_game = true;
                if client.is_none() {
                    let mut c = DiscordIpcClient::new(&cfg.app_id).expect("client");
                    match c.connect() {
                        Ok(()) => {
                            log::say("GTA VI RPC: connected to Discord");
                            client = Some(c);
                            started = Some(Instant::now());
                        }
                        Err(e) => {
                            log::say(format!("GTA VI RPC: Discord not reachable ({e}); retrying"));
                            app::set_status("Game found, Discord not reachable");
                        }
                    }
                }
                if let (Some(c), Some(t0)) = (client.as_mut(), started) {
                    let told = state::read().unwrap_or_default();
                    // the layer's word on the scene beats the draw-count guess
                    let scene = match told.scene.as_deref() {
                        Some("loading") => layer::Scene::Loading,
                        Some("menu") | Some("menus") => layer::Scene::Menus,
                        Some("world") => layer::Scene::World,
                        _ => f.scene(),
                    };
                    // the title's own clock, when this build's layout is known and the world is up
                    let title = if scene == layer::Scene::World { title::Title::attach(f.pid) } else { None };
                    let clock = title.as_ref().and_then(|t| t.clock());
                    let camera = title.as_ref().and_then(|t| t.camera());
                    // the area the HUD last named; the layer's state.json wins when it says more
                    let mut told = told;
                    if told.area.is_none() {
                        told.area = title.as_ref().and_then(|t| t.area());
                    }
                    // the coordinates stay out of the presence (they are logged below for debugging) until the
                    // place name is read from the title
                    let place = told.place_line().unwrap_or_else(|| "Somewhere in Leonida".to_string());
                    let state = match clock {
                        Some(k) => format!("{place} · {}", k.text_12h()),
                        None if told.place_line().is_some() => place,
                        None => f.state_for(scene),
                    };
                    if let Some(p) = camera {
                        log::say(format!("GTA VI RPC: camera at ({:.1}, {:.1}, {:.1})", p[0], p[1], p[2]));
                    }
                    let details = match (&told.mission, scene) {
                        (Some(m), layer::Scene::World) => m.clone(),
                        _ => f.details_for(scene),
                    };
                    let (details, state) = (fit(&details), fit(&state));
                    let shown = format!("{details} | {state}");
                    let start = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64 - t0.elapsed().as_secs() as i64)
                        .unwrap_or(0);
                    let act = activity::Activity::new()
                        .details(&details)
                        .state(&state)
                        .assets(activity::Assets::new().large_image("game").large_text("Grand Theft Auto VI"))
                        .timestamps(activity::Timestamps::new().start(start));
                    // Discord answers every SET_ACTIVITY; read the answer so errors show and the pipe does not
                    // fill with unread replies
                    let sent = c.set_activity(act).and_then(|_| c.recv());
                    match sent {
                        Ok((_, reply)) if reply["evt"].as_str() == Some("ERROR") => {
                            log::say(format!("GTA VI RPC: Discord rejected the presence: {}", reply["data"]["message"].as_str().unwrap_or("?")));
                            app::set_status("Discord rejected the presence");
                        }
                        Ok(_) => {
                            if shown != last_shown {
                                log::say(format!("GTA VI RPC: {shown}"));
                                last_shown = shown;
                            }
                            app::set_status(format!("{details}\n{state}"));
                        }
                        Err(e) => {
                            log::say(format!("GTA VI RPC: update failed ({e}); reconnecting"));
                            client = None;
                            last_shown.clear();
                        }
                    }
                }
            }
        }
        for _ in 0..cfg.interval.clamp(5, 3600) * 4 {
            if app::STOP.load(Ordering::Relaxed) {
                bye(&mut client);
                return;
            }
            // Pause, Resume and Check for updates act now, not after the interval
            if app::PAUSED.load(Ordering::Relaxed) != paused || app::CHECK_NOW.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_keys_are_all_optional() {
        let c: Config = toml::from_str("auto_update = false").unwrap();
        assert!(!c.auto_update);
        assert_eq!(c.app_id, DEFAULT_APP_ID);
        assert_eq!(c.interval, 15);
        assert!(c.hide_console);
        let c: Config = toml::from_str("").unwrap();
        assert!(c.auto_update);
    }

    #[test]
    fn long_lines_are_cut() {
        assert_eq!(fit("short"), "short");
        assert_eq!(fit(&"x".repeat(200)).chars().count(), 128);
    }
}
