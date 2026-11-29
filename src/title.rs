//! The title's own state, read from the running process: fields at fixed offsets inside the title image
//! (`victory-image-<hash>.dll`, the game's executable as the layer maps it), found with `vi-rpc clock`
//! (see re/ and PLAN.md). Offsets are per game build; the image's name carries the build's hash.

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

/// The HUD label record found for a process, kept across ticks (the search is a sweep of the heap).
static HUD_LABEL: std::sync::Mutex<Option<(u32, usize)>> = std::sync::Mutex::new(None);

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
        Some(Title { base: img.base, target, layout, pid })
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
    /// once per game process (a sweep of the big heap regions for its vtable, a minute at most) and kept.
    pub fn area(&self) -> Option<String> {
        let record = self.hud_label_record()?;
        self.read_label(record).or_else(|| {
            // the widget went away (a reload): look again next time
            *HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
            None
        })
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
        let name: String = char::decode_utf16(units.into_iter()).map(|r| r.unwrap_or('?')).collect::<String>().trim_end_matches('\0').to_string();
        let ok = (2..=40).contains(&name.chars().count()) && name.chars().all(|c| c.is_ascii_graphic() || c == ' ' || c.is_alphabetic());
        ok.then_some(name)
    }

    fn hud_label_record(&self) -> Option<usize> {
        if let Some((pid, at)) = *HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner()) {
            if pid == self.pid {
                return Some(at);
            }
        }
        let vtable = ((self.base + self.layout.label_vtable) as u64).to_le_bytes();
        let t0 = std::time::Instant::now();
        let mut buf = vec![0u8; 32 << 20];
        let mut found = None;
        // the title's heap: big private regions above 4 GB, biggest first (regions() sorts them so)
        'regions: for (base, size) in self.target.regions(usize::MAX).into_iter().filter(|(b, s)| *b >= 0x1_0000_0000 && (64 << 20..=4 << 30).contains(s)) {
            let mut off = 0;
            while off < size {
                if t0.elapsed() > std::time::Duration::from_secs(120) {
                    break 'regions;
                }
                let want = buf.len().min(size - off);
                let n = self.target.read(base + off, &mut buf[..want]);
                if n > 0 {
                    for p in crate::scan::find_all(&buf[..n], &vtable) {
                        if p % 8 != 0 || p + 0x40 > n {
                            continue;
                        }
                        let at = base + off + p;
                        let count = u64::from_le_bytes(buf[p + 8..p + 16].try_into().unwrap());
                        let marker = u64::from_le_bytes(buf[p + 0x18..p + 0x20].try_into().unwrap()) & 0x0000_ffff_ffff_ffff;
                        if count == 2 && marker == self.layout.label_marker {
                            found = Some(at);
                            break 'regions;
                        }
                    }
                }
                off += want;
            }
        }
        crate::log::say(match found {
            Some(at) => format!("vi-rpc: the HUD's area label widget is at {at:#x} ({:.0} s to find)", t0.elapsed().as_secs_f32()),
            None => format!("vi-rpc: the HUD's area label widget was not found ({:.0} s)", t0.elapsed().as_secs_f32()),
        });
        *HUD_LABEL.lock().unwrap_or_else(|e| e.into_inner()) = found.map(|at| (self.pid, at));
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
