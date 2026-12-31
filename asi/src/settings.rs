//! What the presence shows, from vi_rpc.toml next to the DLL: a look (`look = default | minimal | streamer`), then one
//! `show_<part> = true | false` line per part over it, `clock = 12h | 24h` and `language = en | fr` (lang.rs). Read again whenever the file changes.
use crate::lang::Language;
use crate::update::setting;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look { Default, Minimal, Streamer }

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Settings {
    pub look: Look,
    /// the area, and on foot the building ("In Pinewood Motel, Stockyard")
    pub place: bool,
    /// the city or county after the area, in the text that shows on hovering the big image ("Stockyard, Vice City")
    pub city: bool,
    pub street: bool,
    /// the in-game time
    pub time: bool,
    pub clock_24h: bool,
    /// Jason or Lucia
    pub character: bool,
    pub wanted: bool,
    /// what the player does: Exploring, Driving, Riding, Cycling, Flying, Sailing, Swimming
    pub activity: bool,
    /// the vehicle's name, first on the second line ("'90 Annis Elegy · ♪ V-Rock"), or with what the player does when no
    /// place is shown ("Driving a '90 Annis Elegy")
    pub vehicle: bool,
    /// the radio station the player listens to in a vehicle, in place of the street ("♪ <station>")
    pub radio: bool,
    /// how long the game has run
    pub elapsed: bool,
    /// a "Get the mod" button that links to the project
    pub button: bool,
    /// of the presence's own words; the log stays English
    pub language: Language,
}

impl Settings {
    pub fn of(look: Look) -> Settings {
        let all = Settings {
            look, place: true, city: true, street: true, time: true, clock_24h: false, character: true, wanted: true,
            activity: true, vehicle: true, radio: true, elapsed: true, button: false,
            language: Language::En,
        };
        match look {
            Look::Default => all,
            Look::Minimal => Settings {
                city: false, street: false, time: false, character: false, wanted: false, vehicle: false, radio: false, ..all
            },
            // never where the player is
            Look::Streamer => Settings { place: false, city: false, street: false, ..all },
        }
    }

    /// For the log: "look default: place, city, ...; clock 12h".
    pub fn summary(&self) -> String {
        let look = match self.look { Look::Default => "default", Look::Minimal => "minimal", Look::Streamer => "streamer" };
        let parts: Vec<&str> = [
            (self.place, "place"), (self.city, "city"), (self.street, "street"), (self.time, "time"),
            (self.character, "character"), (self.wanted, "wanted"), (self.activity, "activity"), (self.vehicle, "vehicle"), (self.radio, "radio"),
            (self.elapsed, "elapsed"), (self.button, "button"),
        ].into_iter().filter(|p| p.0).map(|p| p.1).collect();
        let parts = if parts.is_empty() { "nothing".to_string() } else { parts.join(", ") };
        format!("look {look}: {parts}; clock {}; language {}", if self.clock_24h { "24h" } else { "12h" }, self.language.code())
    }
}

impl Default for Settings { fn default() -> Self { Settings::of(Look::Default) } }

fn yes_no(v: &str) -> Option<bool> {
    match v { "true" | "on" | "yes" => Some(true), "false" | "off" | "no" => Some(false), _ => None }
}

/// Logging is independent of the presence look. An omitted key enables it. A value it does not take keeps it on, and
/// comes back as the line to report ("logging = onn"), as parse() reports the others.
pub fn logging(toml: &str) -> (bool, Option<String>) {
    match setting(toml, "logging") {
        None => (true, None),
        Some(v) => match yes_no(&v) { Some(b) => (b, None), None => (true, Some(format!("logging = {v}"))) },
    }
}

/// The first log entry precedes the regular settings loop. A file that is there but cannot be read (locked, no access)
/// logs until the loop reads it: the log says why the settings are not used, and a `logging = off` read then still
/// turns it off.
pub fn logging_at_start(path: &std::path::Path) -> bool {
    std::fs::read(path).map_or(true, |bytes| logging(&decode(&bytes)).0)
}

/// vi_rpc.toml's bytes as text: UTF-16 when it starts with a UTF-16 byte-order mark (Notepad's "Unicode"), else UTF-8
/// with anything that isn't (an ANSI accent in a comment) replaced, so such a file still gives its settings.
pub fn decode(bytes: &[u8]) -> String {
    let utf16 = |be: bool| {
        let units: Vec<u16> = bytes[2..].chunks_exact(2)
            .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
        let mut text = String::from_utf16_lossy(&units);
        // an odd byte left over (a cut-off file) is damage too, so that damaged() sees it
        if bytes.len() % 2 == 1 { text.push('\u{fffd}'); }
        text
    };
    match bytes {
        [0xff, 0xfe, ..] => utf16(false),
        [0xfe, 0xff, ..] => utf16(true),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Whether a setting line (the part before any `#`) has a character `decode` could not read: it may have hidden a
/// key or changed a value, so such a file never shows where the player is.
pub fn damaged(toml: &str) -> bool {
    toml.lines().any(|l| l.split('#').next().unwrap_or("").contains('\u{fffd}'))
}

/// The settings in `toml`, and the lines with a value they do not take ("show_street = maybe"): those keep the look's.
pub fn parse(toml: &str) -> (Settings, Vec<String>) {
    let mut bad = Vec::new();
    let look = match setting(toml, "look") {
        None => Look::Default,
        Some(v) => match v.as_str() {
            "default" => Look::Default,
            "minimal" => Look::Minimal,
            "streamer" => Look::Streamer,
            _ => { bad.push(format!("look = {v}")); Look::Default }
        },
    };
    let mut s = Settings::of(look);
    for (key, part) in [
        ("show_place", &mut s.place), ("show_city", &mut s.city), ("show_street", &mut s.street), ("show_time", &mut s.time),
        ("show_character", &mut s.character), ("show_wanted", &mut s.wanted), ("show_activity", &mut s.activity),
        ("show_vehicle", &mut s.vehicle), ("show_radio", &mut s.radio),
        ("show_elapsed", &mut s.elapsed), ("show_button", &mut s.button),
    ] {
        if let Some(v) = setting(toml, key) {
            match yes_no(&v) { Some(b) => *part = b, None => bad.push(format!("{key} = {v}")) }
        }
    }
    if let Some(v) = setting(toml, "clock") {
        match v.as_str() { "12h" | "12" => s.clock_24h = false, "24h" | "24" => s.clock_24h = true, _ => bad.push(format!("clock = {v}")) }
    }
    if let Some(v) = setting(toml, "language") {
        match Language::from_code(&v) { Some(l) => s.language = l, None => bad.push(format!("language = {v}")) }
    }
    if damaged(toml) { s.place = false; s.city = false; s.street = false; }
    (s, bad)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn logging_is_independent_of_presence() {
        assert_eq!(logging(""), (true, None));
        assert_eq!(logging("look = streamer\n# logging = off"), (true, None));
        assert_eq!(logging("logging = off\nLOGGING = \"On\" # last line wins"), (true, None));
        assert_eq!(logging("\u{feff}LOGGING = off\r\n"), (false, None));
        assert_eq!(logging("logging = maybe"), (true, Some("logging = maybe".to_string())));
        for (on, off) in [("on", "off"), ("true", "false"), ("yes", "no")] {
            assert_eq!(logging(&format!("logging = {on}")), (true, None));
            assert_eq!(logging(&format!("logging = {off}")), (false, None));
        }
        assert_eq!(parse("look = minimal\nlogging = off"), parse("look = minimal\nlogging = on"));
    }

    #[test]
    fn startup_logging_reads_the_same_windows_settings() {
        let dir = std::env::temp_dir().join(format!("vi_rpc_log_test_{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("vi_rpc.toml");
        assert!(logging_at_start(&path));
        assert!(logging_at_start(&dir)); // an existing path that cannot be read as a file: logged until it can be
        let utf16: Vec<u8> = "\u{feff}logging = off\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(&path, utf16).unwrap();
        assert!(!logging_at_start(&path));
        std::fs::write(&path, "logging = true").unwrap();
        assert!(logging_at_start(&path));
        std::fs::write(&path, "logging = onn").unwrap();
        assert!(logging_at_start(&path));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn looks_and_switches() {
        assert_eq!(parse(""), (Settings::default(), vec![]));
        assert!(!Settings::default().button);
        let (s, _) = parse("look = streamer\n");
        assert!(!s.place && !s.street && !s.city && s.activity && s.character);
        let (s, _) = parse("look = \"minimal\"\nshow_character = yes\n");
        assert_eq!(s.look, Look::Minimal);
        assert!(s.place && !s.street && !s.time && s.character);
        // a switch counts over the look, wherever it is in the file; the last line of a key wins
        let (s, _) = parse("show_street = false\nlook = default\nshow_button = on\nclock = 24h\nshow_button = true\n");
        assert!(!s.street && s.button && s.clock_24h && s.place);
        let (s, _) = parse("SHOW_TIME = Off   # no clock\n");
        assert!(!s.time);
    }
    #[test]
    fn languages() {
        assert_eq!(Settings::default().language, Language::En);
        let (s, bad) = parse("language = \"FR\"\nlook = streamer\n");
        assert_eq!((s.language, s.look, bad.len()), (Language::Fr, Look::Streamer, 0));
        // the clock is a setting of its own
        assert!(!s.clock_24h);
        let (s, bad) = parse("language = xx");
        assert_eq!((s.language, bad), (Language::En, vec!["language = xx".to_string()]));
    }
    #[test]
    fn values_it_does_not_take() {
        let (s, bad) = parse("look = loud\nshow_street = maybe\nclock = 25h\nauto_update = off\n");
        assert_eq!(s, Settings::default());
        assert_eq!(bad, vec!["look = loud", "show_street = maybe", "clock = 25h"]);
    }
    #[test]
    fn summary_for_the_log() {
        assert_eq!(Settings::default().summary(), "look default: place, city, street, time, character, wanted, activity, vehicle, radio, elapsed; clock 12h; language en");
        let (s, _) = parse("look = streamer\nshow_time = off\nshow_character = off\nshow_wanted = off\nshow_activity = off\nshow_vehicle = off\nshow_radio = off\nshow_elapsed = off\n");
        // a byte-order mark before the first line does not hide it
        assert_eq!(parse("\u{feff}look = streamer\n").0, Settings::of(Look::Streamer));
        assert_eq!(s.summary(), "look streamer: nothing; clock 12h; language en");
    }
    #[test]
    fn files_that_are_not_utf8() {
        let text = "look = streamer\nlanguage = fr\n";
        let le: Vec<u8> = [0xff, 0xfe].into_iter().chain(text.encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        let be: Vec<u8> = [0xfe, 0xff].into_iter().chain(text.encode_utf16().flat_map(|u| u.to_be_bytes())).collect();
        for bytes in [le, be] {
            let (s, bad) = parse(&decode(&bytes));
            assert_eq!((s.look, s.language, bad.len()), (Look::Streamer, Language::Fr, 0));
        }
        // an ANSI "é" (0xe9) in a comment changes nothing
        let (s, bad) = parse(&decode(b"# caf\xe9\nlook = minimal # caf\xe9\n"));
        assert_eq!((s.look, s.place, bad.len()), (Look::Minimal, true, 0));
        // but on a setting line (an ANSI no-break space after "streamer", a damaged key) the place is never shown
        let cut: Vec<u8> = [0xff, 0xfe].into_iter().chain("look = streamer".encode_utf16().flat_map(|u| u.to_le_bytes())).take(31).collect();
        for bytes in [&b"look = streamer\xa0\n"[..], b"look = default\nsh\xe9w_place = off\n", b"show_place = off\xa0\n", &cut] {
            let s = parse(&decode(bytes)).0;
            assert_eq!((s.place, s.city, s.street), (false, false, false), "{bytes:?}");
        }
    }
}
