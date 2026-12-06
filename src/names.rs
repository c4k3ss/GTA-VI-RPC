//! The place names the game itself knows: its sorted text-label tables.
//!
//! The title keys its localized text by the Jenkins one-at-a-time hash (`joaat`) of the label's lowercase text,
//! and keeps, per text block, a table of `{u32 hash, u32 index}` records sorted by hash. Two of those blocks are
//! the area names (about 100 entries: "Shoeless Keys", "Hamlet", "Key Lento" are in them) and the street names
//! (about 340). The HUD's prompts ("Turn Right", "Recenter") are in no such table. So a HUD label is a place
//! name exactly when the game lists its hash in one of these tables: found by a sweep of the game's private
//! memory on a thread of its own, once per game process ([`ensure`]), kept for the life of that process, and
//! asked per label without a read ([`known`]). Nothing is kept between runs; a new process is swept again.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::scan::Target;

/// The search for one game process, keyed by (pid, image base).
static STATE: Mutex<Option<NameSearch>> = Mutex::new(None);

struct NameSearch {
    key: (u32, usize),
    /// The tables' sorted hashes, from the sweeps so far (kept while another sweep runs).
    tables: Vec<Vec<u32>>,
    /// Whether the last sweep was final (tables found, their region read whole and in time).
    complete: bool,
    /// When the last sweep ended, and how many ran.
    at: Instant,
    sweeps: u32,
    /// The worker sweeping now; only the one holding this token may finish the search.
    searching: Option<Arc<()>>,
}

/// After a sweep that is not final (no tables yet: the text may not be loaded; or the region holding them
/// was not read whole), another one runs this much later, up to [`MAX_SWEEPS`] in all per process: a sweep
/// pages the game's memory in, so they are few.
const RETRY_AFTER: Duration = Duration::from_secs(180);
const MAX_SWEEPS: u32 = 3;
/// Tables shorter than this are chance runs, longer ones are other data: the area and street blocks are
/// about 100 and 340 entries.
const MIN_ENTRIES: usize = 64;
const MAX_ENTRIES: usize = 512;
/// Read size of the sweep, and the overlap that keeps a table whole across two reads (a table is at most
/// `MAX_ENTRIES * 8` bytes).
const CHUNK: usize = 64 << 20;
const OVERLAP: usize = MAX_ENTRIES * 8;

/// Jenkins one-at-a-time, as the Rage engine hashes its names. The caller lowercases.
pub fn joaat(s: &str) -> u32 {
    let mut h: u32 = 0;
    for b in s.bytes() {
        h = h.wrapping_add(u32::from(b));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// The sorted `{hash, index}` tables in a buffer at `base`: `MIN_ENTRIES..=MAX_ENTRIES` consecutive 8-byte
/// records, 8-byte aligned in the process, with strictly ascending hashes above 0x1000, whose indices are a
/// permutation of `0..n` (a table indexes its own text block; a chance run of ascending words has no such
/// indices). A table may sit inside a longer ascending run (a record before or after it that happens to
/// continue the order): every window of a run is tried, longest first. Returns (address, hashes) per table,
/// in memory order.
pub fn tables_in(buf: &[u8], base: usize) -> Vec<(usize, Vec<u32>)> {
    let mut out = Vec::new();
    let first = base.wrapping_neg() & 7;
    let rec = |at: usize| -> Option<(u32, u32)> {
        let b = buf.get(at..at + 8)?;
        Some((u32::from_le_bytes(b[..4].try_into().unwrap()), u32::from_le_bytes(b[4..].try_into().unwrap())))
    };
    let mut run: Vec<(u32, u32)> = Vec::new();
    let mut start = first;
    let mut at = first;
    loop {
        let r = rec(at);
        let continues = matches!((r, run.last()), (Some((h, i)), Some((last, _))) if h > *last && h > 0x1000 && i < MAX_ENTRIES as u32);
        if !continues {
            if run.len() >= MIN_ENTRIES {
                for (offset, hashes) in tables_in_run(&run) {
                    out.push((base + start + 8 * offset, hashes));
                }
            }
            run.clear();
            start = at;
            if let Some((h, i)) = r.filter(|(h, i)| *h > 0x1000 && *i < MAX_ENTRIES as u32) {
                run.push((h, i));
            }
        } else if let Some(r) = r {
            run.push(r);
        }
        if r.is_none() {
            break;
        }
        at += 8;
    }
    out
}

/// The tables inside one ascending run: from each start, the longest window whose indices are a permutation
/// of `0..n` with `n` in range. Windows may overlap: a record before a table whose index happens to complete
/// a shifted permutation makes a false window one record early, and the true one is kept as well (an extra
/// hash in the false window does no harm; a lost last entry would). Returns (record offset, hashes).
fn tables_in_run(run: &[(u32, u32)]) -> Vec<(usize, Vec<u32>)> {
    let mut out = Vec::new();
    let mut a = 0;
    while a + MIN_ENTRIES <= run.len() {
        let mut seen = [false; MAX_ENTRIES];
        let mut max = 0usize;
        let mut best = None;
        for (n, &(_, i)) in run[a..].iter().enumerate().map(|(k, r)| (k + 1, r)) {
            let i = i as usize;
            if i >= MAX_ENTRIES || seen[i] {
                break;
            }
            seen[i] = true;
            max = max.max(i);
            // distinct and all below n: exactly the set 0..n
            if n >= MIN_ENTRIES && max < n {
                best = Some(n);
            }
            if n == MAX_ENTRIES {
                break;
            }
        }
        if let Some(n) = best {
            out.push((a, run[a..a + n].iter().map(|(h, _)| *h).collect()));
        }
        a += 1;
    }
    out
}

/// Whether any sweep for `key` has finished (its tables, final or not, answer [`known`]).
pub fn swept(key: (u32, usize)) -> bool {
    matches!(&*STATE.lock().unwrap_or_else(|e| e.into_inner()), Some(s) if s.key == key && s.sweeps > 0)
}

/// Whether `name` is a place the game lists, under the tables found for `key`: `None` while no sweep for
/// that process has finished (nothing is a place yet), else whether some table holds `joaat(lowercase name)`.
pub fn known(key: (u32, usize), name: &str) -> Option<bool> {
    let hash = joaat(&name.to_ascii_lowercase());
    let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    match &*st {
        Some(s) if s.key == key && s.sweeps > 0 => Some(s.tables.iter().any(|t| t.binary_search(&hash).is_ok())),
        _ => None,
    }
}

/// Starts the sweep for `key` (the game's `pid`) on a thread of its own when none ran yet for that process,
/// or when the last one was not final, long enough ago, and fewer than [`MAX_SWEEPS`] ran. Returns at once.
/// The tables found so far stay in use while the sweep runs; a partial sweep adds to them, a final one replaces them.
pub fn ensure(key: (u32, usize), pid: u32) {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let due = match &*st {
        Some(s) if s.key == key => s.searching.is_none() && (s.sweeps == 0 || (!s.complete && s.sweeps < MAX_SWEEPS && s.at.elapsed() >= RETRY_AFTER)),
        _ => true,
    };
    if !due {
        return;
    }
    let token = Arc::new(());
    match st.as_mut().filter(|s| s.key == key) {
        Some(s) => s.searching = Some(token.clone()),
        None => *st = Some(NameSearch { key, tables: Vec::new(), complete: false, at: Instant::now(), sweeps: 0, searching: Some(token.clone()) }),
    }
    let spawned = std::thread::Builder::new().spawn(move || {
        // A failed sweep must leave the search even if it unwinds.
        let found = std::panic::catch_unwind(|| Target::open_pid(pid).map(|t| sweep(&t))).ok().flatten();
        let (tables, complete) = found.unwrap_or((Vec::new(), false));
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = st.as_mut().filter(|s| s.key == key && matches!(&s.searching, Some(current) if Arc::ptr_eq(current, &token))) {
            // a final sweep replaces; a partial one adds what it saw (a chunk it missed may hold a table found before)
            if complete {
                s.tables = tables;
            } else {
                for t in tables {
                    if !s.tables.contains(&t) {
                        s.tables.push(t);
                    }
                }
            }
            s.complete = complete;
            s.at = Instant::now();
            s.sweeps += 1;
            s.searching = None;
        }
    });
    if spawned.is_err() {
        if let Some(s) = st.as_mut().filter(|s| s.key == key) {
            s.searching = None;
            s.at = Instant::now();
            s.sweeps += 1;
        }
    }
}

/// Sweeps the title's private memory (above 4 GB, regions of 1 MiB and more) for the tables: the biggest
/// regions first, since the text blocks live in the game's large data arenas, and the sweep ends with the
/// first region that holds tables (a block's tables lie together) or after four minutes. Reading pages the
/// game's memory in, so the less read the better. Returns the tables' hashes and whether the result is
/// final: tables were found and the region holding them was read whole, in time (else what was found is
/// used, and another sweep follows). Logs what was found.
fn sweep(target: &Target) -> (Vec<Vec<u32>>, bool) {
    let t0 = Instant::now();
    let mut tables: Vec<(usize, Vec<u32>)> = Vec::new();
    let mut buf = vec![0u8; CHUNK + OVERLAP];
    let mut regions = target.private_regions();
    regions.sort_by_key(|&(_, s)| std::cmp::Reverse(s));
    let mut budget_hit = false;
    let mut read = 0usize;
    let mut whole = false;
    'regions: for (base, size) in regions {
        let before = tables.len();
        let mut all_read = true;
        let mut off = 0;
        while off < size {
            if t0.elapsed() > Duration::from_secs(240) {
                budget_hit = true;
                break 'regions;
            }
            let want = (CHUNK + OVERLAP).min(size - off);
            if target.read(base + off, &mut buf[..want]) == want {
                tables.extend(tables_in(&buf[..want], base + off));
                read += want;
            } else {
                all_read = false;
            }
            off += CHUNK;
        }
        if tables.len() > before {
            whole = all_read;
            break;
        }
    }
    // the overlap finds a table twice, and a cut one once short: keep the longest per address
    tables.sort_unstable_by(|a, b| (a.0, std::cmp::Reverse(a.1.len())).cmp(&(b.0, std::cmp::Reverse(b.1.len()))));
    tables.dedup_by(|b, a| a.0 == b.0);
    let complete = !tables.is_empty() && whole;
    crate::log::say(format!(
        "GTA VI RPC: {} name tables found in the game's memory ({} MiB read, {:.0} s{}); only labels they list count as areas",
        tables.len(),
        read >> 20,
        t0.elapsed().as_secs_f32(),
        if complete { "" } else if budget_hit { "; out of time, another sweep in 3 min" } else { "; not all of that region read, another sweep in 3 min" }
    ));
    (tables.into_iter().map(|(_, h)| h).collect(), complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_the_games_keys() {
        assert_eq!(joaat("keylento"), 0x9d5d3256);
        assert_eq!(joaat("shoeless keys"), 0x3449d325);
        assert_eq!(joaat("key lento"), 0xee519d70);
        assert_eq!(joaat("hamlet"), 0x46fd1bd8);
        assert_eq!(joaat(&"Shoeless Keys".to_ascii_lowercase()), 0x3449d325);
    }

    /// Indices as the game's: a shuffle of 0..n.
    fn put_table(buf: &mut [u8], at: usize, hashes: &[u32]) {
        let n = hashes.len() as u32;
        for (i, h) in hashes.iter().enumerate() {
            buf[at + 8 * i..at + 8 * i + 4].copy_from_slice(&h.to_le_bytes());
            buf[at + 8 * i + 4..at + 8 * i + 8].copy_from_slice(&((i as u32 * 7 + 3) % n).to_le_bytes());
        }
    }

    fn put_record(buf: &mut [u8], at: usize, hash: u32, index: u32) {
        buf[at..at + 4].copy_from_slice(&hash.to_le_bytes());
        buf[at + 4..at + 8].copy_from_slice(&index.to_le_bytes());
    }

    #[test]
    fn sorted_runs_of_the_right_length_are_tables() {
        let base = 0xd_0000_0000usize;
        let mut buf = vec![0u8; 0x4000];
        let good: Vec<u32> = (0..100).map(|i| 0x1000_0000 + i * 0x0100_0000).collect();
        let short: Vec<u32> = (0..40).map(|i| 0x2000 + i * 7).collect();
        let long: Vec<u32> = (0..600).map(|i| 0x3000 + i * 5).collect();
        put_table(&mut buf, 0x100, &good);
        put_table(&mut buf, 0x800, &short);
        put_table(&mut buf, 0x1000, &long);
        let found = tables_in(&buf, base);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].0, &found[0].1), (base + 0x100, &good));
        // the same run with indices that are not a table's (a repeat, or one past the length) is no table
        let mut dup = buf.clone();
        let second = dup[0x100 + 12..0x100 + 16].to_vec();
        dup[0x100 + 4..0x100 + 8].copy_from_slice(&second);
        assert!(tables_in(&dup, base).is_empty());
        let mut past = buf.clone();
        past[0x100 + 4..0x100 + 8].copy_from_slice(&100u32.to_le_bytes());
        assert!(tables_in(&past, base).is_empty());
        // a descending step ends a run: two halves of 50 are below the minimum
        let mut broken = good.clone();
        broken[50] = broken[49] - 1;
        put_table(&mut buf, 0x100, &broken);
        assert!(tables_in(&buf, base).is_empty());
        // the buffer's end closes a run
        let mut tail = vec![0u8; 100 * 8];
        put_table(&mut tail, 0, &good);
        assert_eq!(tables_in(&tail, base + 8).len(), 1);
    }

    /// A record before or after the table that happens to continue the ascending order must not hide it.
    #[test]
    fn a_table_inside_a_longer_ascending_run_is_found() {
        let base = 0xd_0000_0000usize;
        let mut buf = vec![0u8; 0x1000];
        let good: Vec<u32> = (0..100).map(|i| 0x1000_0000 + i * 0x0100_0000).collect();
        put_record(&mut buf, 0x100 - 8, 0x0fff_0000, 0); // before: a duplicate index 0 in the run
        put_table(&mut buf, 0x100, &good);
        put_record(&mut buf, 0x100 + 800, 0xffff_fff0, 3); // after: another duplicate
        // (the trailing record's index 3 also completes a window one record late: kept too, harmless)
        let found = tables_in(&buf, base);
        assert!(found.iter().any(|(at, h)| *at == base + 0x100 && h == &good));
        assert!(found.iter().all(|(_, h)| h.len() == 100));
        // a record before whose index completes a shifted permutation (96 is the last entry's index here):
        // the false window one record early is found, and the true table with its last hash as well
        put_record(&mut buf, 0x100 - 8, 0x0fff_0000, 96);
        let found = tables_in(&buf, base);
        assert!(found.iter().any(|(at, h)| *at == base + 0x100 && h == &good));
        assert!(found.iter().all(|(_, h)| h.contains(good.last().unwrap()) || h.len() == 100));
    }

    #[test]
    fn only_the_current_worker_finishes_and_empty_sweeps_retry() {
        let key = (7, 0x1000);
        let token = Arc::new(());
        let fresh = |searching: Option<Arc<()>>, tables: Vec<Vec<u32>>, sweeps: u32| NameSearch { key, tables, complete: false, at: Instant::now(), sweeps, searching };
        *STATE.lock().unwrap() = Some(fresh(Some(token.clone()), Vec::new(), 0));
        assert_eq!(known(key, "Hamlet"), None);
        assert!(!swept(key));
        // an empty result is kept but not final
        *STATE.lock().unwrap() = Some(fresh(None, Vec::new(), 1));
        assert_eq!(known(key, "Hamlet"), Some(false));
        assert!(swept(key));
        // tables answer by hash, also while another sweep runs
        let mut t = vec![joaat("hamlet"), joaat("key lento"), joaat("shoeless keys")];
        t.sort_unstable();
        *STATE.lock().unwrap() = Some(fresh(Some(token.clone()), vec![t], 1));
        assert_eq!(known(key, "Key Lento"), Some(true));
        assert_eq!(known(key, "Turn Right"), Some(false));
        assert_eq!(known((8, 0x1000), "Key Lento"), None);
        *STATE.lock().unwrap() = None;
    }
}
