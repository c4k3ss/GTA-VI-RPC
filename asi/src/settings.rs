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
    /// the city or county after the area ("Stockyard, Vice City")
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
    /// the vehicle's name, with what the player does ("Driving a '90 Annis Elegy through Stockyard")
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
    (s, bad)
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
