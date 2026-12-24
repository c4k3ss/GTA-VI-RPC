//! The presence's own words, per language (`language` in vi_rpc.toml, settings.rs). Whole lines with slots, not words
//! to string together: each language orders them and picks its prepositions as it needs. Names of places, streets,
//! vehicles and stations are the game's own text and come as they are.
use crate::Doing;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Language { En, Fr }

impl Language {
    pub const ALL: [Language; 2] = [Language::En, Language::Fr];
    /// What `language =` takes.
    pub fn code(self) -> &'static str { match self { Language::En => "en", Language::Fr => "fr" } }
    pub fn from_code(code: &str) -> Option<Language> { Language::ALL.into_iter().find(|l| l.code() == code) }
    pub fn lines(self) -> &'static Lines { match self { Language::En => &EN, Language::Fr => &FR } }
    /// A vehicle's name as the {vehicle} slot takes it: English puts "a" or "an" before it. The French lines say "en
    /// <vehicle>", which takes no article: un or une would need the gender, which differs within a kind (une voiture,
    /// un camion).
    pub fn vehicle(self, name: &str) -> String {
        match self { Language::En => format!("{} {name}", crate::article(name)), Language::Fr => name.to_string() }
    }
}

/// The first line for one thing the player does.
pub struct Activity {
    /// {place}
    pub place: &'static str,
    /// In a named vehicle: {vehicle} and {place}, and {vehicle} alone where the place is not shown. None on foot and
    /// swimming.
    pub vehicle: Option<(&'static str, &'static str)>,
}

pub struct Lines {
    pub loading: &'static str,
    /// No activity and no place.
    pub story: &'static str,
    /// {building}
    pub building: &'static str,
    /// {building}, {area}
    pub building_area: &'static str,
    pub foot: Activity,
    pub drive: Activity,
    pub ride: Activity,
    pub cycle: Activity,
    pub fly: Activity,
    pub sail: Activity,
    pub swim: Activity,
    /// {stars}
    pub wanted: &'static str,
    /// The button's label: at most 32 characters.
    pub button: &'static str,
}

impl Lines {
    pub fn doing(&self, d: Doing) -> &Activity {
        match d {
            Doing::Foot => &self.foot, Doing::Drive => &self.drive, Doing::Ride => &self.ride, Doing::Cycle => &self.cycle,
            Doing::Fly => &self.fly, Doing::Sail => &self.sail, Doing::Swim => &self.swim,
        }
    }
}

static EN: Lines = Lines {
    loading: "Loading",
    story: "Playing Story Mode",
    building: "In {building}",
    building_area: "In {building}, {area}",
    foot: Activity { place: "Exploring {place}", vehicle: None },
    drive: Activity { place: "Driving through {place}", vehicle: Some(("Driving {vehicle} through {place}", "Driving {vehicle}")) },
    ride: Activity { place: "Riding through {place}", vehicle: Some(("Riding {vehicle} through {place}", "Riding {vehicle}")) },
    cycle: Activity { place: "Cycling through {place}", vehicle: Some(("Cycling {vehicle} through {place}", "Cycling {vehicle}")) },
    fly: Activity { place: "Flying over {place}", vehicle: Some(("Flying {vehicle} over {place}", "Flying {vehicle}")) },
    sail: Activity { place: "Sailing in {place}", vehicle: Some(("Sailing {vehicle} in {place}", "Sailing {vehicle}")) },
    swim: Activity { place: "Swimming in {place}", vehicle: None },
    wanted: "Wanted {stars}",
    button: "Get the mod",
};

static FR: Lines = Lines {
    loading: "Chargement",
    story: "Joue au mode Histoire",
    building: "Dans {building}",
    building_area: "Dans {building}, {area}",
    foot: Activity { place: "Explore {place}", vehicle: None },
    drive: Activity { place: "Traverse {place} en voiture", vehicle: Some(("Traverse {place} en {vehicle}", "Roule en {vehicle}")) },
    ride: Activity { place: "Traverse {place} à moto", vehicle: Some(("Traverse {place} en {vehicle}", "Roule en {vehicle}")) },
    cycle: Activity { place: "Traverse {place} à vélo", vehicle: Some(("Traverse {place} en {vehicle}", "Roule en {vehicle}")) },
    fly: Activity { place: "Survole {place}", vehicle: Some(("Survole {place} en {vehicle}", "Vole en {vehicle}")) },
    sail: Activity { place: "Navigue à {place}", vehicle: Some(("Navigue à {place} en {vehicle}", "Navigue en {vehicle}")) },
    swim: Activity { place: "Nage à {place}", vehicle: None },
    // not "Recherché": Lucia would need "Recherchée"
    wanted: "Indice de recherche {stars}",
    button: "Obtenir le mod",
};

/// `pattern` with each {slot} replaced by its value; what a value holds is never taken for a slot.
pub fn fill(pattern: &str, slots: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let Some((slot, after)) = after.split_once('}') else { rest = after; break };
        if let Some((_, v)) = slots.iter().find(|(s, _)| *s == slot) { out.push_str(v); }
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slots_are_filled_once() {
        assert_eq!(fill("{b} by {a}", &[("a", "{b}"), ("b", "x")]), "x by {b}");
        assert_eq!(fill("plain", &[]), "plain");
    }
    #[test]
    fn every_language_has_its_slots() {
        // every slot of a pattern, in alphabetical order
        let slots = |p: &str| {
            let mut v: Vec<String> = p.split('{').skip(1).map(|s| s.split('}').next().unwrap().to_string()).collect();
            v.sort();
            v.join(" ")
        };
        for l in Language::ALL {
            assert_eq!(Language::from_code(l.code()), Some(l));
            let t = l.lines();
            assert_eq!((slots(t.building), slots(t.building_area), slots(t.wanted)),
                       ("building".into(), "area building".into(), "stars".into()));
            for d in [Doing::Foot, Doing::Drive, Doing::Ride, Doing::Cycle, Doing::Fly, Doing::Sail, Doing::Swim] {
                let a = t.doing(d);
                assert_eq!(slots(a.place), "place");
                assert_eq!(a.vehicle.is_none(), matches!(d, Doing::Foot | Doing::Swim));
                if let Some((both, alone)) = a.vehicle { assert_eq!((slots(both), slots(alone)), ("place vehicle".into(), "vehicle".into())); }
            }
            assert!(t.button.chars().count() <= 32, "Discord's limit for a button");
        }
    }
}
