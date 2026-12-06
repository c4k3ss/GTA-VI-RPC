//! The title's own state, read from the running process: fields at fixed offsets inside the title image
//! (`victory-image-<hash>.dll`, the game's executable as the layer maps it), found with `vi-rpc clock`
//! (see re/ and PLAN.md). Offsets are per game build; the image's name carries the build's hash.

use std::time::{Duration, Instant};

use crate::scan::Target;

/// Where a build keeps things. Offsets are from the image's base.
pub struct Layout {
    /// The first 16 hex digits of the executable's blake3 hash, as the layer names the image module.
    pub image_hash: &'static str,
    /// The clock block: day, month, year, hour, minute, second as u32 at these offsets.
    pub clock: usize,
    /// The camera's view-projection matrix, 16 f32 row-major; the world position is `-t * inv(R)` with
    /// `R` the top-left 3x3 and `t` the first three of the last row (checked by a walk due north: +146 on Y).
    pub camera: usize,
}

/// Grand Theft Auto VI, Xbox Series build 1.0.2.1 (`game_scarlett_master.exe`). The clock block was found on
/// 2026-11-26 by narrowing a scan of the image's data with the in-game time (`vi-rpc clock --image`): at
/// `+0x74df88c` day, month, year; `+0x74df898` hour, minute, second; then ms of the day, minute of the day and
/// the hour as a float.
pub const LAYOUTS: &[Layout] = &[Layout { image_hash: "b99f876b74d4a77f", clock: 0x74df88c, camera: 0x74def10 }];

/// The heap region holding the HUD's label objects, per game process, kept across ticks.
static HUD_LABEL: std::sync::Mutex<Option<HudSearch>> = std::sync::Mutex::new(None);
/// The region's bytes, read every tick into the same buffer.
static REGION_BUF: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
/// The area shown last, to keep showing it when several labels are live.
static LAST_AREA: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

struct HudSearch {
    /// (pid, image base): a new game process starts over
    key: (u32, usize),
    state: Search,
}

#[derive(Clone)]
enum Search {
    Searching(std::sync::Arc<()>),
    /// (base, size) of the region to read every tick, and how many ticks in a row found no label there
    Found((usize, usize), u32),
    NotFound(Instant),
}

impl HudSearch {
    fn finish(&mut self, token: &std::sync::Arc<()>, found: Option<(usize, usize)>) {
        if matches!(&self.state, Search::Searching(current) if std::sync::Arc::ptr_eq(current, token)) {
            self.state = match found { Some(r) => Search::Found(r, 0), None => Search::NotFound(Instant::now()) };
        }
    }
}

fn update_region(st: &mut Option<HudSearch>, key: (u32, usize), region: (usize, usize), read: bool, found: bool) {
    if let Some(h) = st.as_mut().filter(|h| h.key == key) {
        if let Search::Found(current, misses) = &mut h.state {
            if *current == region {
                if found {
                    *misses = 0;
                } else {
                    *misses += 1;
                    if !read || *misses >= 20 {
                        *st = None;
                    }
                }
            }
        }
    }
}

/// Sweeps the title's private heap regions (64 MiB to 512 MiB, above 4 GB, biggest first, two minutes at most)
/// for the one where [`labels_in`] finds a live label: a place label once the game's place names are known
/// (`key`), any label before that.
/// The most of a heap region read and kept at once. VIctory's HUD heap is a region of 64 to 512 MiB, read
/// whole; larp keeps the title's heap in regions of a gigabyte and more, so those are looked through in
/// windows of this size (overlapping, so a label and its owner near a boundary are seen together), and the
/// window holding the labels is what is kept and read every tick.
const WINDOW: usize = 256 << 20;
const WINDOW_OVERLAP: usize = 16 << 20;

/// The windows of a region: the whole of it when it is small enough, else overlapping pieces.
fn windows(base: usize, size: usize) -> Vec<(usize, usize)> {
    if size <= 2 * WINDOW {
        return vec![(base, size)];
    }
    let mut out = Vec::new();
    let mut off = 0;
    while off < size {
        let len = WINDOW.min(size - off);
        out.push((base + off, len));
        if off + len >= size {
            break;
        }
        off += WINDOW - WINDOW_OVERLAP;
    }
    out
}

fn find_hud_region(t: &Target, key: (u32, usize)) -> Option<(usize, usize)> {
    let t0 = Instant::now();
    let mut found = None;
    // a window with only a faded place label (text still there, owner gone) is kept as the answer if no window
    // shows a live one: the live one shows for a few seconds at a border, the text stays a while. A live one
    // wins at once, since a label's text and its owner can straddle a window boundary and only the window
    // that holds both can read it.
    let mut faded = None;
    let mut buf = Vec::new();
    'regions: for (base, size) in t.regions(usize::MAX).into_iter().filter(|(b, s)| *b >= 0x1_0000_0000 && *s >= 64 << 20) {
        for (wbase, wsize) in windows(base, size) {
            if t0.elapsed() > Duration::from_secs(120) {
                break 'regions;
            }
            buf.resize(wsize, 0);
            if t.read(wbase, &mut buf[..wsize]) != wsize {
                continue;
            }
            let is_place = |n: &String| !crate::names::swept(key) || crate::names::known(key, n) == Some(true);
            if labels_in(&buf[..wsize], wbase).iter().any(is_place) {
                found = Some((wbase, wsize));
                break 'regions;
            }
            if faded.is_none() && label_texts_in(&buf[..wsize], wbase).iter().any(is_place) {
                faded = Some((wbase, wsize));
            }
        }
    }
    let found = found.or(faded);
    crate::log::say(match found {
        Some((b, s)) => format!("GTA VI RPC: the HUD's labels live at {b:#x} (+{} MiB; {:.0} s to find)", s >> 20, t0.elapsed().as_secs_f32()),
        None => format!("GTA VI RPC: the HUD's area label was not found ({:.0} s); the HUD makes it when it first shows an area; trying again in 90 s", t0.elapsed().as_secs_f32()),
    });
    found
}

/// The live area labels in a heap region's bytes (`base` is the region's address), in memory order: a UTF-16
/// string of 2 to 40 name characters at a 16-byte aligned place, NUL-padded, followed by the `$fon` markup
/// tag, whose address is held by a `{chars, len, cap}` string object that something else in the region points
/// at. Labels the HUD has let go of keep their text for a while but lose that owner. The cost is bounded:
/// at most `MAX_LABELS` candidates, then two linear passes over the buffer with small lookup sets.
pub fn labels_in(buf: &[u8], base: usize) -> Vec<String> {
    let cands = label_candidates(buf, base);
    owned_labels(buf, base, cands)
}

/// The texts of every label-shaped string in the region, live or faded (see [`labels_in`]).
pub fn label_texts_in(buf: &[u8], base: usize) -> Vec<String> {
    label_candidates(buf, base).into_iter().map(|(_, n)| n).collect()
}

/// The name-like UTF-16 texts before a `$fon` tag, with their addresses (at most `MAX_LABELS`).
fn label_candidates(buf: &[u8], base: usize) -> Vec<(usize, String)> {
    const MAX_LABELS: usize = 64;
    let mut cands: Vec<(usize, String)> = Vec::new();
    for tag in memchr::memmem::find_iter(buf, b"$fon") {
        // (the cap is on names found, not on tags: the markup tag is common, names before it are not)
        if cands.len() >= MAX_LABELS {
            break;
        }
        // back over the NUL padding, then over the UTF-16 characters
        let mut p = tag;
        while p >= 2 && buf[p - 2] == 0 && buf[p - 1] == 0 {
            p -= 2;
        }
        let end = p;
        while p >= 2 && (0x20..0x7f).contains(&buf[p - 2]) && buf[p - 1] == 0 {
            p -= 2;
        }
        if end - p < 4 || end - p > 80 || (base + p) % 16 != 0 {
            continue;
        }
        let name: String = buf[p..end].chunks_exact(2).map(|c| c[0] as char).collect();
        // area names are title case ("Key Lento"); all-caps labels are the HUD's buttons ("RECENTER")
        let ok = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || " '.&-".contains(c))
            && !name.ends_with(' ')
            && name.chars().any(|c| c.is_ascii_lowercase());
        if ok {
            cands.push((base + p, name));
        }
    }
    cands
}

/// Of the candidates, those a string object owns (live labels).
fn owned_labels(buf: &[u8], base: usize, cands: Vec<(usize, String)>) -> Vec<String> {
    if cands.is_empty() {
        return Vec::new();
    }
    let in_region = |v: u64| (v as usize) >= base && (v as usize) < base + buf.len();
    let qword = |at: usize| buf.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    // pass 1: string objects {chars = a candidate's text, len, cap}
    let texts: std::collections::HashMap<u64, usize> = cands.iter().enumerate().map(|(i, (at, _))| (*at as u64, i)).collect();
    let mut objects: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    let aligned = base.wrapping_neg() & 7;
    for w in (aligned..buf.len().saturating_sub(23)).step_by(8) {
        let Some(chars) = qword(w) else { break };
        if let Some(&i) = texts.get(&chars) {
            let (len, cap) = (qword(w + 8).unwrap_or(0), qword(w + 16).unwrap_or(0));
            if (1..=64).contains(&len) && cap >= len && cap <= 512 {
                objects.insert((base + w) as u64, i);
            }
        }
    }
    if objects.is_empty() {
        return Vec::new();
    }
    // pass 2: pointers to those objects
    let mut owned = vec![false; cands.len()];
    for o in (aligned..buf.len().saturating_sub(7)).step_by(8) {
        let Some(v) = qword(o) else { break };
        if in_region(v) {
            if let Some(&i) = objects.get(&v) {
                owned[i] = true;
            }
        }
    }
    cands.into_iter().zip(owned).filter(|(_, o)| *o).map(|((_, n), _)| n).collect()
}

/// Whether a live label keeps the HUD region alive and marks it when looking for it: a place the game lists,
/// or, while the game's place names are not known yet, any label.
fn counts(key: (u32, usize), name: &str) -> bool {
    crate::names::known(key, name).unwrap_or(!crate::names::swept(key))
}

/// The one place to show out of the live place labels: with several (an old label not yet let go), the one
/// shown before stays, else the first; the choice is logged.
pub fn pick_label(all: Vec<String>, previous: Option<&str>) -> Option<String> {
    if all.len() > 1 {
        if let Some(p) = previous {
            if let Some(same) = all.iter().find(|n| n.as_str() == p) {
                return Some(same.clone());
            }
        }
        crate::log::say(format!("GTA VI RPC: several live place labels ({}); showing the first", all.join(", ")));
    }
    all.into_iter().next()
}


#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    pub day: u32,
    pub month: u32,
    pub year: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl Clock {
    /// `5:17 PM`
    pub fn text_12h(&self) -> String {
        let (h, ampm) = match self.hour {
            0 => (12, "AM"),
            1..=11 => (self.hour, "AM"),
            12 => (12, "PM"),
            h => (h - 12, "PM"),
        };
        format!("{h}:{:02} {ampm}", self.minute)
    }

    pub fn plausible(&self) -> bool {
        self.hour < 24 && self.minute < 60 && self.second < 60 && (1..=31).contains(&self.day) && (1..=12).contains(&self.month)
    }
}

pub struct Title {
    target: Target,
    base: usize,
    layout: &'static Layout,
    pid: u32,
}

impl Title {
    /// Attaches to the running layer when its title image is one with a known layout.
    pub fn attach(pid: u32) -> Option<Title> {
        let target = if pid != 0 { Target::open_pid(pid)? } else { Target::open_game()? };
        let img = target.image()?;
        let hash = crate::scan::image_hash(&img.name)?;
        let layout = LAYOUTS.iter().find(|l| l.image_hash == hash)?;
        Some(Title { base: img.base, pid: target.pid, target, layout })
    }

    /// The camera's position in the world (Rage axes: X east, Y north, Z up), in metres.
    pub fn camera(&self) -> Option<[f32; 3]> {
        let mut buf = [0u8; 64];
        if self.target.read(self.base + self.layout.camera, &mut buf) != buf.len() {
            return None;
        }
        let m: Vec<f32> = buf.chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        camera_position(&m)
    }

    /// The last area name the HUD showed ("Hamlet"). The HUD keeps it as a UTF-16 text object followed by its
    /// `$fon`(t) markup, referenced through a `{chars, len, cap}` string object that a live widget points at;
    /// stale labels lose that owner. The heap region holding the HUD's objects is looked for on a thread of
    /// its own, once per game process (a sweep of the big private regions, a minute at most), kept, and read
    /// every tick ([`label_in`]); a miss is kept too and tried again after a while, since the HUD makes these
    /// objects only when it first shows an area.
    pub fn area(&self) -> Option<String> {
        let key = (self.pid, self.base);
        // the game's own list of place names, found on a thread of its own (labels count only once it is known)
        crate::names::ensure(key, self.pid);
        let region = {
            let mut st = HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner());
            match &*st {
                Some(h) if h.key == key => match h.state.clone() {
                    Search::Found(region, _) => Some(region),
                    Search::Searching(_) => return None,
                    Search::NotFound(when) if when.elapsed() < Duration::from_secs(90) => return None,
                    Search::NotFound(_) => None,
                },
                _ => None,
            }
            .or_else(|| {
                // not searched yet for this process (or due again): start the sweep and answer later
                let token = std::sync::Arc::new(());
                *st = Some(HudSearch { key, state: Search::Searching(token.clone()) });
                let pid = self.pid;
                let spawned = std::thread::Builder::new().spawn(move || {
                    // A failed sweep must leave Searching even if it unwinds.
                    let found = std::panic::catch_unwind(|| Target::open_pid(pid).and_then(|t| find_hud_region(&t, key))).ok().flatten();
                    let mut st = HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(h) = st.as_mut().filter(|h| h.key == key) {
                        h.finish(&token, found);
                    }
                });
                if spawned.is_err() {
                    *st = Some(HudSearch { key, state: Search::NotFound(Instant::now()) });
                }
                None
            })
        }?;
        let (base, size) = region;
        let mut buf = REGION_BUF.lock().unwrap_or_else(|e| e.into_inner());
        buf.resize(size, 0);
        let t0 = Instant::now();
        let read = self.target.read(base, &mut buf) == size;
        let previous = LAST_AREA.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let live = if read { labels_in(&buf, base) } else { Vec::new() };
        // the region stays while it holds labels that count (see `counts`): a region of prompts alone is let go
        let any = live.iter().any(|n| counts(key, n));
        // only the labels the game lists as place names: the HUD's prompts ("Turn Right") go through the same
        // text path; until the tables are found (the first half-minute of a process), nothing counts
        let places: Vec<String> = live.into_iter().filter(|n| crate::names::known(key, n) == Some(true)).collect();
        let found = pick_label(places, previous.as_deref());
        if t0.elapsed() > Duration::from_secs(2) {
            crate::log::say(format!("GTA VI RPC: reading the HUD's region took {:.1} s", t0.elapsed().as_secs_f32()));
        }
        let mut st = HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner());
        update_region(&mut st, key, region, read, any);
        if let Some(name) = &found {
            *LAST_AREA.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
        }
        found
    }

    pub fn clock(&self) -> Option<Clock> {
        let mut buf = [0u8; 24];
        if self.target.read(self.base + self.layout.clock, &mut buf) != buf.len() {
            return None;
        }
        let w = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
        let c = Clock { day: w(0), month: w(1), year: w(2), hour: w(3), minute: w(4), second: w(5) };
        c.plausible().then_some(c)
    }
}

/// `-t * inv(R)` for a row-major 4x4 whose top-left 3x3 is `R` and whose last row starts with `t`.
pub fn camera_position(m: &[f32]) -> Option<[f32; 3]> {
    if m.len() < 16 {
        return None;
    }
    {
        let r = |i: usize, j: usize| m[i * 4 + j] as f64;
        let t = [m[12] as f64, m[13] as f64, m[14] as f64];
        let det = r(0, 0) * (r(1, 1) * r(2, 2) - r(1, 2) * r(2, 1)) - r(0, 1) * (r(1, 0) * r(2, 2) - r(1, 2) * r(2, 0))
            + r(0, 2) * (r(1, 0) * r(2, 1) - r(1, 1) * r(2, 0));
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv = [
            [(r(1, 1) * r(2, 2) - r(1, 2) * r(2, 1)) / det, (r(0, 2) * r(2, 1) - r(0, 1) * r(2, 2)) / det, (r(0, 1) * r(1, 2) - r(0, 2) * r(1, 1)) / det],
            [(r(1, 2) * r(2, 0) - r(1, 0) * r(2, 2)) / det, (r(0, 0) * r(2, 2) - r(0, 2) * r(2, 0)) / det, (r(0, 2) * r(1, 0) - r(0, 0) * r(1, 2)) / det],
            [(r(1, 0) * r(2, 1) - r(1, 1) * r(2, 0)) / det, (r(0, 1) * r(2, 0) - r(0, 0) * r(2, 1)) / det, (r(0, 0) * r(1, 1) - r(0, 1) * r(1, 0)) / det],
        ];
        let p: Vec<f32> = (0..3).map(|i| -(t[0] * inv[0][i] + t[1] * inv[1][i] + t[2] * inv[2][i]) as f32).collect();
        let pos = [p[0], p[1], p[2]];
        pos.iter().all(|v| v.is_finite() && v.abs() < 20_000.0).then_some(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_current_worker_can_finish_a_search() {
        let old = std::sync::Arc::new(());
        let current = std::sync::Arc::new(());
        let mut h = HudSearch { key: (7, 0x1000), state: Search::Searching(current.clone()) };
        h.finish(&old, Some((0x2000, 16)));
        assert!(matches!(&h.state, Search::Searching(token) if std::sync::Arc::ptr_eq(token, &current)));
        h.finish(&current, None);
        assert!(matches!(h.state, Search::NotFound(when) if when.elapsed() < Duration::from_secs(90)));
        h.state = Search::Searching(current.clone());
        h.finish(&current, Some((0x3000, 16)));
        assert!(matches!(h.state, Search::Found((0x3000, 16), 0)));
    }

    #[test]
    fn region_expires_after_twenty_consecutive_misses_or_a_failed_read() {
        let key = (7, 0x1000);
        let region = (0x2000, 64);
        let mut st = Some(HudSearch { key, state: Search::Found(region, 0) });
        for _ in 0..19 {
            update_region(&mut st, key, region, true, false);
        }
        assert!(matches!(st.as_ref().unwrap().state, Search::Found(_, 19)));
        update_region(&mut st, key, region, true, true);
        assert!(matches!(st.as_ref().unwrap().state, Search::Found(_, 0)));
        for _ in 0..19 {
            update_region(&mut st, key, region, true, false);
        }
        assert!(st.is_some());
        update_region(&mut st, key, region, true, false);
        assert!(st.is_none());

        st = Some(HudSearch { key, state: Search::Found(region, 0) });
        update_region(&mut st, (8, key.1), region, false, false);
        update_region(&mut st, key, (0x3000, 64), false, false);
        assert!(matches!(st.as_ref().unwrap().state, Search::Found(_, 0)));
        update_region(&mut st, key, region, false, false);
        assert!(st.is_none());
    }

    #[test]
    fn ownership_at_the_buffer_end_and_absolute_alignment() {
        let base = 0x9_a000_0000usize;
        for (object, owner) in [(0xe8, 0x80), (0x80, 0xf8)] {
            let mut buf = vec![0u8; 0x100];
            for (i, c) in "Hamlet".encode_utf16().enumerate() {
                buf[0x20 + 2 * i..0x22 + 2 * i].copy_from_slice(&c.to_le_bytes());
            }
            buf[0x34..0x38].copy_from_slice(b"$fon");
            buf[object..object + 8].copy_from_slice(&((base + 0x20) as u64).to_le_bytes());
            buf[object + 8..object + 16].copy_from_slice(&7u64.to_le_bytes());
            buf[object + 16..object + 24].copy_from_slice(&7u64.to_le_bytes());
            buf[owner..owner + 8].copy_from_slice(&((base + object) as u64).to_le_bytes());
            assert_eq!(labels_in(&buf, base), vec!["Hamlet"]);
            // Slicing changes relative offsets, but the absolute addresses stay aligned.
            for offset in 1..8 {
                assert_eq!(labels_in(&buf[offset..], base + offset), vec!["Hamlet"]);
            }
        }
    }

    /// A region with two labels: a stale one (no owner) and the live one (string object + a pointer to it).
    #[test]
    fn the_owned_label_wins() {
        let base = 0x9_a000_0000usize;
        let mut buf = vec![0u8; 0x400];
        let put_label = |buf: &mut Vec<u8>, at: usize, name: &str| {
            for (i, c) in name.encode_utf16().enumerate() {
                buf[at + 2 * i..at + 2 * i + 2].copy_from_slice(&c.to_le_bytes());
            }
            let after = at + 2 * name.len() + 8;
            buf[after..after + 4].copy_from_slice(b"$fon");
        };
        put_label(&mut buf, 0x40, "Shoeless Keys");   // stale: nothing points at it
        put_label(&mut buf, 0x100, "Hamlet");
        // the string object for Hamlet at 0x200, and a pointer to that object at 0x300
        buf[0x200..0x208].copy_from_slice(&((base + 0x100) as u64).to_le_bytes());
        buf[0x208..0x210].copy_from_slice(&7u64.to_le_bytes());
        buf[0x210..0x218].copy_from_slice(&7u64.to_le_bytes());
        buf[0x300..0x308].copy_from_slice(&((base + 0x200) as u64).to_le_bytes());
        assert_eq!(labels_in(&buf, base), vec!["Hamlet".to_string()]);
        assert_eq!(pick_label(labels_in(&buf, base), None).as_deref(), Some("Hamlet"));
        // a second live label: the one shown before stays
        put_label(&mut buf, 0x180, "Vice City");
        buf[0x220..0x228].copy_from_slice(&((base + 0x180) as u64).to_le_bytes());
        buf[0x228..0x230].copy_from_slice(&10u64.to_le_bytes());
        buf[0x230..0x238].copy_from_slice(&10u64.to_le_bytes());
        buf[0x308..0x310].copy_from_slice(&((base + 0x220) as u64).to_le_bytes());
        assert_eq!(labels_in(&buf, base), vec!["Hamlet".to_string(), "Vice City".to_string()]);
        assert_eq!(pick_label(labels_in(&buf, base), Some("Vice City")).as_deref(), Some("Vice City"));
        assert_eq!(pick_label(labels_in(&buf, base), Some("Nowhere")).as_deref(), Some("Hamlet"));
        assert_eq!(pick_label(Vec::new(), Some("Hamlet")), None);
        // the owners go: no live label
        buf[0x300..0x310].fill(0);
        assert!(labels_in(&buf, base).is_empty());
        // garbage before the tag is not a name
        put_label(&mut buf, 0x380, "x1");
        assert!(labels_in(&buf, base).is_empty());
        // an all-caps label is a button, not an area, even when owned
        put_label(&mut buf, 0x100, "RECENT");
        buf[0x300..0x308].copy_from_slice(&((base + 0x200) as u64).to_le_bytes());
        assert!(labels_in(&buf, base).is_empty());
    }

    #[test]
    fn big_regions_are_cut_into_overlapping_windows() {
        assert_eq!(windows(0x1000, 300 << 20), vec![(0x1000, 300 << 20)]);
        let w = windows(0x1000, 1172 << 20);
        assert_eq!(w[0], (0x1000, WINDOW));
        assert_eq!(w[1].0, 0x1000 + WINDOW - WINDOW_OVERLAP);
        assert!(w.windows(2).all(|p| p[0].0 + p[0].1 > p[1].0));
        let last = w.last().unwrap();
        assert_eq!(last.0 + last.1, 0x1000 + (1172 << 20));
        assert!(w.iter().all(|&(_, s)| s <= WINDOW));
    }

    #[test]
    fn twelve_hour_text() {
        let c = |hour, minute| Clock { day: 21, month: 6, year: 2019, hour, minute, second: 0 };
        assert_eq!(c(17, 17).text_12h(), "5:17 PM");
        assert_eq!(c(0, 5).text_12h(), "12:05 AM");
        assert_eq!(c(12, 0).text_12h(), "12:00 PM");
        assert_eq!(c(9, 7).text_12h(), "9:07 AM");
        assert!(c(17, 17).plausible());
        assert!(!c(24, 0).plausible());
    }

    #[test]
    fn camera_position_from_the_two_measured_matrices() {
        // image+0x74def10 before and after a walk due north on 2026-11-26 (matrix.py): the move must be ~+146 on Y
        let north1 = [0.761, -0.785, -0.006, -0.010, 0.643, 0.613, 0.287, 0.542, -0.089, -0.089, -0.958, 0.840, 5773.881, 1628.352, 1697.745, 3192.504];
        let north2 = [0.806, -0.738, 0.017, 0.028, 0.587, 0.670, 0.306, 0.525, -0.077, -0.077, -0.952, 0.851, 5477.815, 1988.184, 1819.411, 3112.965];
        let (a, b) = (camera_position(&north1).unwrap(), camera_position(&north2).unwrap());
        assert!((a[0] + 2566.8).abs() < 2.0 && (a[1] + 5943.3).abs() < 2.0 && a[2].abs() < 10.0, "{a:?}");
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        assert!(dx.abs() < 15.0 && (140.0..155.0).contains(&dy), "move {dx} {dy}");
    }
}
