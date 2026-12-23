//! Text keys to the names the game shows, read from the game's loaded text dictionaries. Reads only: the game's own
//! lookup (image+0x37580d0) keeps a cache it changes without a lock, so it must not run on our thread. Names are
//! copied out and kept in memory for the session; nothing is written to disk but the log.
use crate::game;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The text registry: +0x38 slot array, +0x40 slot stride (u32), +0x44 slot count (u32), +0x60 bitmap of used slots.
/// A used slot points at a pointer to a dictionary {i32 group count (a power of two); +8 groups}.
const REGISTRY: usize = 0xab44380;
/// A dictionary group: 16 control bytes (key & 0x7f where used, EMPTY where never used), then 16 entries of 16 bytes
/// {u32 key; 4 bytes; text object}. Probing goes group by group from (key >> 7) and ends at a group with an EMPTY byte.
const GROUP: usize = 0x110;
const EMPTY: u8 = 0x80;
/// Longest probe we follow, in groups; the game's tables end theirs within a group or two.
const MAX_PROBE: u32 = 256;
/// At most this many dictionaries are looked in (about 60 are loaded), and at most this many groups read for one key
/// in all of them together: a torn or stale read of the registry cannot make one lookup take long.
const MAX_DICTS: usize = 1024;
const MAX_GROUP_READS: u32 = 4096;
/// Longest name taken, in bytes (Discord's lines hold 128 characters).
const MAX_NAME: usize = 120;
/// A key whose name was not found is looked up again after this (its dictionary may load later).
const RETRY: Duration = Duration::from_secs(60);
const MAX_KEPT: usize = 4096;

/// The text object of `key` in a dictionary of `n` groups, group g's bytes from `group(g)`; None when it is not there
/// or a group cannot be read.
fn probe(n: u32, key: u32, mut group: impl FnMut(u32) -> Option<[u8; GROUP]>) -> Option<u64> {
    if n == 0 || n & (n - 1) != 0 { return None; }
    let tag = (key & 0x7f) as u8;
    let mut g = (key >> 7) & (n - 1);
    for _ in 0..n.min(MAX_PROBE) {
        let b = group(g)?;
        for s in (0..16).filter(|&s| b[s] == tag) {
            let e = 0x10 + s * 16;
            if u32::from_le_bytes([b[e], b[e + 1], b[e + 2], b[e + 3]]) == key {
                let obj = u64::from_le_bytes(b[e + 8..e + 16].try_into().unwrap());
                return (obj != 0).then_some(obj);
            }
        }
        if b[..16].contains(&EMPTY) { return None; }
        g = (g + 1) & (n - 1);
    }
    None
}

/// A name as shown: UTF-8, 1 to MAX_NAME bytes, no control characters.
fn valid_name(b: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(b).ok()?.trim();
    (!s.is_empty() && b.len() <= MAX_NAME && !s.chars().any(char::is_control)).then(|| s.to_string())
}

/// The text of a text object {vtable; +8 char* UTF-8, NUL-terminated}.
unsafe fn text_of(obj: usize) -> Option<String> {
    let p = game::u64_at(obj.checked_add(8)?)? as usize;
    let mut buf = [0u8; MAX_NAME + 1];
    // up to the end of its page first: a short name near the end of the last readable page still reads
    let first = (0x1000 - (p & 0xfff)).min(buf.len());
    if !game::copy(p, &mut buf[..first]) { return None; }
    let mut len = first;
    if !buf[..first].contains(&0) && first < buf.len() && game::copy(p.checked_add(first)?, &mut buf[first..]) { len = buf.len(); }
    let end = buf[..len].iter().position(|&c| c == 0)?;
    valid_name(&buf[..end])
}

/// The loaded dictionaries: (registry slot, groups address, group count).
unsafe fn dictionaries(image: usize) -> Vec<(usize, usize, u32)> {
    let r = image + REGISTRY;
    let (Some(arr), Some(stride), Some(count), Some(bitmap)) =
        (game::u64_at(r + 0x38), game::u32_at(r + 0x40), game::u32_at(r + 0x44), game::u64_at(r + 0x60)) else { return vec![] };
    let (arr, stride, count, bitmap) = (arr as usize, stride as usize, count as usize, bitmap as usize);
    if count == 0 || count > 1 << 16 || stride == 0 || stride > 1 << 16 { return vec![]; }
    let mut bits = vec![0u8; count.div_ceil(8)];
    if !game::copy(bitmap, &mut bits) { return vec![]; }
    let mut out = Vec::new();
    for i in (0..count).filter(|i| bits[i >> 3] >> (i & 7) & 1 != 0) {
        let Some(p) = arr.checked_add(i * stride).and_then(|a| game::u64_at(a)) else { continue };
        let Some(d) = game::u64_at(p as usize) else { continue };
        let (Some(n), Some(groups)) = (game::u32_at(d as usize), game::u64_at((d as usize).wrapping_add(8))) else { continue };
        if n != 0 && n & (n - 1) == 0 && n <= 1 << 20 && groups > 0x10000 { out.push((i, groups as usize, n)); }
        if out.len() >= MAX_DICTS { break; }
    }
    out
}

/// `key`'s name and the registry slot of the dictionary it is in; the `hint` slot is tried first.
unsafe fn lookup(image: usize, key: u32, hint: Option<usize>) -> Option<(usize, String)> {
    let mut dicts = dictionaries(image);
    if let Some(h) = hint { dicts.sort_by_key(|d| d.0 != h); }
    let mut budget = MAX_GROUP_READS;
    for (i, groups, n) in dicts {
        let group = |g: u32| {
            budget = budget.checked_sub(1)?;
            let mut b = [0u8; GROUP];
            game::copy(groups.checked_add(g as usize * GROUP)?, &mut b).then_some(b)
        };
        if let Some(name) = probe(n, key, group).and_then(|obj| text_of(obj as usize)) { return Some((i, name)); }
        if budget == 0 { break; }
    }
    None
}

/// The code that reads the registry and its dictionaries, as build 1.0.2.1 has it (game::Site): names are looked up
/// only where all of it matches.
pub const SITES: [game::Site; 5] = [
    // a dictionary by its registry slot (REGISTRY, two loads)
    (0x04ffef0, 55, 0xf2eeb8ab902bd513),
    // the registry's slot count (+0x44) and bitmap (+0x60)
    (0x04fff40, 46, 0x40fbe29cf00540e4),
    // a registry slot's address (array +0x38, stride +0x40)
    (0x003b530, 63, 0xabd3ae4c2ef590ae),
    // the dictionary lookup (group count +0, groups +8, control byte key & 0x7f, first group key >> 7, GROUP)
    (0x04ffe10, 93, 0xaf1c154d6cd05c8a),
    // the entry (key at +0x10 + slot * 16 in its group, text object 8 bytes after it), next group g + 1
    (0x04ffe86, 78, 0xb93909778878b3fb),
];

/// Names found so far (for the session), and keys not found (looked up again after RETRY).
#[derive(Default)]
pub struct Names { found: HashMap<u32, String>, missed: HashMap<u32, Instant>, hint: Option<usize> }

impl Names {
    pub unsafe fn get(&mut self, image: usize, key: u32) -> Option<String> {
        if key == 0 { return None; }
        if let Some(s) = self.found.get(&key) { return Some(s.clone()); }
        if self.missed.get(&key).is_some_and(|t| t.elapsed() < RETRY) { return None; }
        match lookup(image, key, self.hint) {
            Some((i, name)) => {
                self.hint = Some(i);
                if self.found.len() >= MAX_KEPT { self.found.clear(); }
                self.found.insert(key, name.clone());
                self.missed.remove(&key);
                Some(name)
            }
            None => {
                if self.missed.len() >= MAX_KEPT { self.missed.clear(); }
                if self.missed.insert(key, Instant::now()).is_none() { crate::log(&format!("no text found for key {key:#010x}")); }
                None
            }
        }
    }
}

/// Research build only: `key`'s name, without the log line a miss writes.
#[cfg(feature = "research")]
pub unsafe fn find(image: usize, key: u32) -> Option<String> { lookup(image, key, None).map(|x| x.1) }

/// Research build only: every loaded (registry slot, key, text) as tab-separated lines; the number written.
#[cfg(feature = "research")]
pub unsafe fn dump(image: usize, out: &mut impl std::io::Write) -> usize {
    let mut n = 0;
    for (slot, groups, count) in dictionaries(image) {
        for g in 0..count as usize {
            let mut b = [0u8; GROUP];
            if !game::copy(groups + g * GROUP, &mut b) { continue; }
            for s in (0..16).filter(|&s| b[s] < EMPTY) {
                let e = 0x10 + s * 16;
                let key = u32::from_le_bytes([b[e], b[e + 1], b[e + 2], b[e + 3]]);
                let obj = u64::from_le_bytes(b[e + 8..e + 16].try_into().unwrap()) as usize;
                if let Some(t) = (obj != 0).then(|| text_of(obj)).flatten() {
                    let _ = writeln!(out, "{slot}\t{key:#010x}\t{t}");
                    n += 1;
                    if n >= 3_000_000 { return n; }
                }
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    fn group(entries: &[(u8, u32, u64)], empty: bool) -> [u8; GROUP] {
        let mut b = [0xfeu8; GROUP]; // deleted: probing goes on
        if empty { b[15] = EMPTY; }
        for (s, &(ctrl, key, obj)) in entries.iter().enumerate() {
            b[s] = ctrl;
            b[0x10 + s * 16..0x14 + s * 16].copy_from_slice(&key.to_le_bytes());
            b[0x18 + s * 16..0x20 + s * 16].copy_from_slice(&obj.to_le_bytes());
        }
        b
    }
    #[test]
    fn probe_finds_and_stops() {
        let key = 0x1234_5683u32; // tag 0x03, first group (key >> 7) & 3 = 1 of 4
        let tag = (key & 0x7f) as u8;
        let groups = |g1: [u8; GROUP], g2: [u8; GROUP]| move |g: u32| Some(match g { 1 => g1, 2 => g2, _ => group(&[], true) });
        // in its first group
        assert_eq!(probe(4, key, groups(group(&[(tag, key, 0xabc)], true), group(&[], true))), Some(0xabc));
        // the same tag with another key does not count
        assert_eq!(probe(4, key, groups(group(&[(tag, key ^ 0x100, 0xabc)], true), group(&[], true))), None);
        // first group full (no EMPTY byte): goes on to the next one
        assert_eq!(probe(4, key, groups(group(&[], false), group(&[(tag, key, 0xdef)], true))), Some(0xdef));
        // an EMPTY byte ends the probe
        assert_eq!(probe(4, key, groups(group(&[], true), group(&[(tag, key, 0xdef)], true))), None);
        // wraps around from the last group
        let k3 = 0x1234_5783u32; // first group 3
        let wrap = |g: u32| Some(if g == 0 { group(&[((k3 & 0x7f) as u8, k3, 0x77)], true) } else { group(&[], false) });
        assert_eq!(probe(4, k3, wrap), Some(0x77));
        // bounded: a table with no EMPTY byte anywhere ends after n groups
        let mut reads = 0;
        assert_eq!(probe(4, key, |_| { reads += 1; Some(group(&[], false)) }), None);
        assert_eq!(reads, 4);
        // not a power of two, or unreadable
        assert_eq!(probe(3, key, |_| Some(group(&[], true))), None);
        assert_eq!(probe(4, key, |_| None), None);
    }
    #[test]
    fn names_as_shown() {
        assert_eq!(valid_name(b"North Side"), Some("North Side".into()));
        assert_eq!(valid_name("Caf\u{e9} Row".as_bytes()), Some("Caf\u{e9} Row".into()));
        assert_eq!(valid_name(b""), None);
        assert_eq!(valid_name(b"   "), None);
        assert_eq!(valid_name(b"a\nb"), None);
        assert_eq!(valid_name(&[0xff, 0xfe]), None);
        assert_eq!(valid_name(&[b'x'; MAX_NAME + 1]), None);
    }
}
