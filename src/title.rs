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
    /// The vtable (image offset) of the HUD widget class whose instance holds the area label: a record
    /// `{flags, vtable, count=2, 0, marker, ...}` with, at +0x38 from the vtable slot, a pointer to a
    /// `{chars, len, cap}` UTF-16 string that is the last area name the HUD showed ("Hamlet"). Found on
    /// 2026-11-29 by watching the heap for the label as it appeared (`vi-rpc watch`), then the pointers to it.
    pub label_vtable: usize,
    /// The low 48 bits of that record's marker word (+0x18 from the vtable slot).
    pub label_marker: u64,
}

/// Grand Theft Auto VI, Xbox Series build 1.0.2.1 (`game_scarlett_master.exe`). The clock block was found on
/// 2026-11-26 by narrowing a scan of the image's data with the in-game time (`vi-rpc clock --image`): at
/// `+0x74df88c` day, month, year; `+0x74df898` hour, minute, second; then ms of the day, minute of the day and
/// the hour as a float.
pub const LAYOUTS: &[Layout] = &[Layout { image_hash: "b99f876b74d4a77f", clock: 0x74df88c, camera: 0x74def10, label_vtable: 0x9e30150, label_marker: 0x0000_0000_1030_0200 }];

/// The HUD label widget's record for a process, kept across ticks (the search is a sweep of the heap).
static HUD_LABEL: std::sync::Mutex<Option<HudSearch>> = std::sync::Mutex::new(None);

struct HudSearch {
    /// (pid, image base): a new game process starts over
    key: (u32, usize),
    state: Search,
}

#[derive(Clone)]
enum Search {
    Searching(std::sync::Arc<()>),
    Found(usize),
    NotFound(Instant),
}

impl HudSearch {
    fn finish(&mut self, token: &std::sync::Arc<()>, found: Option<usize>) {
        if matches!(&self.state, Search::Searching(current) if std::sync::Arc::ptr_eq(current, token)) {
            self.state = match found { Some(at) => Search::Found(at), None => Search::NotFound(Instant::now()) };
        }
    }
}

fn invalidate_label(st: &mut Option<HudSearch>, key: (u32, usize), record: usize) {
    if st.as_ref().is_some_and(|h| h.key == key && matches!(h.state, Search::Found(at) if at == record)) {
        *st = None;
    }
}

/// Whether 32 bytes at a vtable slot are the label widget's record: the vtable, count 2 at +8, the marker's low
/// 48 bits at +0x18.
fn record_matches(rec: &[u8], vtable: u64, marker: u64) -> bool {
    rec.len() >= 0x20
        && u64::from_le_bytes(rec[..8].try_into().unwrap()) == vtable
        && u64::from_le_bytes(rec[8..16].try_into().unwrap()) == 2
        && u64::from_le_bytes(rec[0x18..0x20].try_into().unwrap()) & 0x0000_ffff_ffff_ffff == marker
}

/// Sweeps the title's heap (big private regions above 4 GB, biggest first, two minutes at most) for the label
/// widget's records; of those, the one whose string reads as a name wins, else the first.
fn find_hud_label(t: &Target, base: usize, layout: &'static Layout) -> Option<usize> {
    let vtable = (base + layout.label_vtable) as u64;
    let needle = vtable.to_le_bytes();
    let t0 = Instant::now();
    let mut buf = vec![0u8; 32 << 20];
    let mut matches: Vec<usize> = Vec::new();
    'regions: for (rbase, size) in t.regions(usize::MAX).into_iter().filter(|(b, s)| *b >= 0x1_0000_0000 && (64 << 20..=4 << 30).contains(s)) {
        let mut off = 0;
        while off < size {
            if t0.elapsed() > Duration::from_secs(120) {
                break 'regions;
            }
            let want = buf.len().min(size - off);
            let n = t.read(rbase + off, &mut buf[..want]);
            if n > 0 {
                for p in crate::scan::find_all(&buf[..n], &needle) {
                    if p % 8 != 0 {
                        continue;
                    }
                    let at = rbase + off + p;
                    // the record's fields, from the chunk when they are all in it, else read on their own
                    let ok = if p + 0x20 <= n {
                        record_matches(&buf[p..p + 0x20], vtable, layout.label_marker)
                    } else {
                        let mut rec = [0u8; 0x20];
                        t.read(at, &mut rec) == rec.len() && record_matches(&rec, vtable, layout.label_marker)
                    };
                    if ok {
                        matches.push(at);
                    }
                }
            }
            off += want;
        }
    }
    let probe = Title { target: Target::open_pid(t_pid(t))?, base, layout, pid: t_pid(t) };
    let found = matches.iter().copied().find(|&at| probe.is_label_record(at) && probe.read_label(at).is_some()).or_else(|| matches.first().copied());
    crate::log::say(match found {
        Some(at) => format!("GTA VI RPC: the HUD's area label widget is at {at:#x} ({} candidates, {:.0} s)", matches.len(), t0.elapsed().as_secs_f32()),
        None => format!("GTA VI RPC: the HUD's area label widget was not found ({:.0} s); the HUD makes it when it first shows an area; trying again in 90 s", t0.elapsed().as_secs_f32()),
    });
    found
}

fn t_pid(t: &Target) -> u32 {
    t.pid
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
        let target = if pid != 0 { Target::open_pid(pid)? } else { Target::open("victory.exe")? };
        let img = target.image()?;
        let hash = img.name.strip_prefix("victory-image-")?.strip_suffix(".dll")?;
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

    /// The last area name the HUD showed ("Hamlet"), from the label widget's string. The widget is looked for
    /// on a thread of its own, once per game process (a sweep of the big heap regions, a minute at most), and
    /// kept; a miss is kept too and tried again after a while. Every read checks the record is still that
    /// widget (vtable, count, marker) before trusting the string.
    pub fn area(&self) -> Option<String> {
        let key = (self.pid, self.base);
        let record = {
            let mut st = HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner());
            match &*st {
                Some(h) if h.key == key => match h.state.clone() {
                    Search::Found(at) => Some(at),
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
                let (pid, base, layout) = (self.pid, self.base, self.layout);
                let spawned = std::thread::Builder::new().spawn(move || {
                    // A failed sweep must leave Searching even if it unwinds.
                    let found = std::panic::catch_unwind(|| Target::open_pid(pid).and_then(|t| find_hud_label(&t, base, layout))).ok().flatten();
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
        if !self.is_label_record(record) {
            // the widget went away (a reload) and its memory is something else now: look again
            invalidate_label(&mut HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner()), key, record);
            return None;
        }
        self.read_label(record)
    }

    /// Whether the record at `at` is the label widget: the vtable, the count and the marker as found.
    fn is_label_record(&self, at: usize) -> bool {
        let mut rec = [0u8; 0x20];
        if self.target.read(at, &mut rec) != rec.len() {
            return false;
        }
        record_matches(&rec, (self.base + self.layout.label_vtable) as u64, self.layout.label_marker)
    }

    fn read_label(&self, record: usize) -> Option<String> {
        let mut q = [0u8; 8];
        if self.target.read(record + 0x38, &mut q) != 8 {
            return None;
        }
        let s = u64::from_le_bytes(q) as usize;
        if s < 0x1_0000_0000 {
            return None;
        }
        let mut w = [0u8; 24];
        if self.target.read(s, &mut w) != 24 {
            return None;
        }
        let p = u64::from_le_bytes(w[..8].try_into().unwrap()) as usize;
        let len = u64::from_le_bytes(w[8..16].try_into().unwrap()) as usize;
        let cap = u64::from_le_bytes(w[16..].try_into().unwrap()) as usize;
        if p < 0x1_0000_0000 || !(1..64).contains(&len) || cap < len || cap > 512 {
            return None;
        }
        let mut text = vec![0u8; len * 2];
        if self.target.read(p, &mut text) != text.len() {
            return None;
        }
        let units: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let name: String = char::decode_utf16(units.into_iter()).collect::<Result<String, _>>().ok()?.trim_end_matches('\0').trim().to_string();
        let ok = (2..=40).contains(&name.chars().count())
            && name.chars().all(|c| c.is_alphanumeric() || " '.-&".contains(c))
            && name.chars().any(|c| c.is_alphabetic());
        ok.then_some(name)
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
        h.finish(&old, Some(0x2000));
        assert!(matches!(&h.state, Search::Searching(token) if std::sync::Arc::ptr_eq(token, &current)));
        h.finish(&current, None);
        assert!(matches!(h.state, Search::NotFound(when) if when.elapsed() < Duration::from_secs(90)));
        h.finish(&old, Some(0x2000));
        assert!(matches!(h.state, Search::NotFound(_)));
        h.state = Search::Searching(current.clone());
        h.finish(&current, Some(0x3000));
        assert!(matches!(h.state, Search::Found(0x3000)));
    }

    #[test]
    fn invalidation_preserves_a_replacement_cache_or_search() {
        let key = (7, 0x1000);
        let mut st = Some(HudSearch { key, state: Search::Found(0x2000) });
        invalidate_label(&mut st, (8, 0x1000), 0x2000);
        assert!(st.is_some());
        invalidate_label(&mut st, key, 0x3000);
        assert!(st.is_some());
        invalidate_label(&mut st, key, 0x2000);
        assert!(st.is_none());
        st = Some(HudSearch { key, state: Search::Searching(std::sync::Arc::new(())) });
        invalidate_label(&mut st, key, 0x2000);
        assert!(matches!(st.unwrap().state, Search::Searching(_)));
    }

    #[test]
    fn record_requires_all_fields_but_ignores_marker_high_bits() {
        let mut rec = [0u8; 0x20];
        let vtable = 0x1234_5678u64;
        let marker = LAYOUTS[0].label_marker;
        rec[..8].copy_from_slice(&vtable.to_le_bytes());
        rec[8..16].copy_from_slice(&2u64.to_le_bytes());
        rec[0x18..].copy_from_slice(&(marker | 0xabcd_0000_0000_0000).to_le_bytes());
        assert!(record_matches(&rec, vtable, marker));
        assert!(!record_matches(&rec[..31], vtable, marker));
        assert!(!record_matches(&rec, vtable + 1, marker));
        assert!(!record_matches(&rec, vtable, marker + 1));
        rec[8] = 3;
        assert!(!record_matches(&rec, vtable, marker));
    }

    #[test]
    fn label_reads_validate_utf16_and_names_from_process_memory() {
        let pid = std::process::id();
        let title = Title { target: Target::open_pid(pid).unwrap(), base: 0, layout: &LAYOUTS[0], pid };
        let read = |units: &[u16]| {
            let header = [units.as_ptr() as u64, units.len() as u64, units.len() as u64];
            let mut record = [0u64; 8];
            record[0] = title.layout.label_vtable as u64;
            record[1] = 2;
            record[3] = title.layout.label_marker;
            record[7] = header.as_ptr() as u64;
            let at = record.as_ptr() as usize;
            assert!(title.is_label_record(at));
            title.read_label(at)
        };
        for name in ["Hamlet", "St. John's - A&B", "São Paulo", "A1", &"A".repeat(40)] {
            assert_eq!(read(&name.encode_utf16().collect::<Vec<_>>()).as_deref(), Some(name));
        }
        assert_eq!(read(&"  Hamlet \0".encode_utf16().collect::<Vec<_>>()).as_deref(), Some("Hamlet"));
        for name in ["A", "123", "---", "A/B", "A\0B", "A\nB", &"A".repeat(41)] {
            assert!(read(&name.encode_utf16().collect::<Vec<_>>()).is_none(), "{name:?}");
        }
        // Previously a malformed surrogate became '?' and could pass the name filter.
        assert!(read(&[b'A' as u16, 0xd800, b'B' as u16]).is_none());
        assert!(read(&[b'A' as u16, 0xdc00, b'B' as u16]).is_none());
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
