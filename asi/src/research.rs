//! Research build only (cargo feature "research"; releases never have it): raw game values, written to
//! vi_rpc_research.log next to the DLL when they change, to find what the presence can show next. Also, twice a
//! session, the loaded text (key, text) to vi_rpc_text_<n>.tsv, to match names against offline. Reads only, on a
//! thread of its own; nothing here is sent anywhere.
use crate::{game, player, text};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// u8: set while a mission runs (image+0x3e95de0 sets it).
const MISSION_FLAG: usize = 0x9e40e38;
/// qword: the script threads; +8 u16 count. A thread: +0x2b8 script hash, +0x344 state (< 4 runs), +0x348 id.
const THREADS: usize = 0x9df7858;
/// i32 weather now, +4 next, +8 f32 blend (image+0x3eb0580 reads now); the types (qword) are 0x38 bytes each.
const WEATHER: usize = 0xab46190;
const WEATHER_TYPES: usize = 0xab45eb8;
/// The model infos (image+0x4e929d0): a bitmap of the ones in use, the array and its stride.
const MODEL_BITMAP: usize = 0x76d5cc0;
const MODEL_ARRAY: usize = 0x76d5c98;
const MODEL_STRIDE: usize = 0x76d5ca0;
const LEADS: usize = 0xa94b7a8;

const MAX_LINES: usize = 200_000;
static LINES: AtomicUsize = AtomicUsize::new(0);

fn note(msg: &str) {
    if LINES.fetch_add(1, Ordering::Relaxed) > MAX_LINES { return; }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::our_dir().join("vi_rpc_research.log")) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = f.write_all(format!("{:>6} {}\n", t % 100000, msg).as_bytes());
    }
}

pub fn start(image: usize, size: usize) {
    let _ = std::thread::Builder::new().name("vi_rpc research".into()).spawn(move || {
        let r = std::panic::catch_unwind(|| unsafe { run(image, size) });
        if r.is_err() { note("research thread panicked"); }
    });
}

/// (model index, model info) of an entity: its archetype (+0x20) holds the index (+0x5c, low 22 bits).
unsafe fn model_info(image: usize, entity: usize) -> Option<(u32, usize)> {
    let arch = game::u64_at(entity.checked_add(0x20)?)? as usize;
    if arch == 0 { return None; }
    let idx = game::u32_at(arch.checked_add(0x5c)?)? & 0x3fffff;
    if idx == 0x3fffff { return None; }
    let bitmap = game::u64_at(image + MODEL_BITMAP)? as usize;
    let mut b = [0u8; 1];
    if !game::copy(bitmap.checked_add((idx >> 3) as usize)?, &mut b) || (b[0] >> (idx & 7)) & 1 == 0 { return None; }
    let arr = game::u64_at(image + MODEL_ARRAY)? as usize;
    let stride = game::u32_at(image + MODEL_STRIDE)?;
    if arr == 0 { return None; }
    let info = game::u64_at(arr.checked_add(idx.wrapping_mul(stride) as usize)?)? as usize;
    (info != 0).then_some((idx, info))
}

unsafe fn model(image: usize, entity: usize) -> Option<(u32, usize, u64)> {
    let (idx, info) = model_info(image, entity)?;
    Some((idx, info, game::u64_at(info.checked_add(0x60)?)?))
}

/// The leading printable ASCII of `b` (4 or more characters), if any.
fn ascii(b: &[u8]) -> Option<String> {
    let n = b.iter().take_while(|&&c| (0x20..0x7f).contains(&c)).count();
    (n >= 4).then(|| String::from_utf8_lossy(&b[..n]).into_owned())
}

/// A block of memory for offline matching: hex, the strings its pointers lead to, its own strings, and its u32s that
/// are text keys.
unsafe fn dump(image: usize, what: &str, at: usize, len: usize, names: bool) {
    let mut b = vec![0u8; len];
    if !game::copy(at, &mut b) { note(&format!("{what} at {at:#x}: unreadable")); return; }
    note(&format!("{what} at {at:#x}, {len:#x} bytes:"));
    for (i, row) in b.chunks(32).enumerate() {
        let hex: Vec<String> = row.iter().map(|x| format!("{x:02x}")).collect();
        note(&format!("  +{:#05x} {}", i * 32, hex.join(" ")));
    }
    for o in (0..len.saturating_sub(7)).step_by(8) {
        let q = u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) as usize;
        if q > 0x10000 && q < 0x7fff_ffff_ffff {
            let mut s = [0u8; 64];
            if game::copy(q, &mut s) { if let Some(t) = ascii(&s) { note(&format!("  +{o:#05x} -> {t:?}")); } }
        }
    }
    let mut o = 0;
    while o < len {
        if let Some(t) = ascii(&b[o..]) { note(&format!("  +{o:#05x} inline {t:?}")); o += t.len(); } else { o += 1; }
    }
    if names {
        for o in (0..len.saturating_sub(3)).step_by(4) {
            let k = u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            if k > 0xffff { if let Some(t) = text::find(image, k) { note(&format!("  +{o:#05x} text key {k:#010x} = {t:?}")); } }
        }
    }
}

#[derive(PartialEq, Clone, Default, Debug)]
struct State {
    ped: usize,
    leads: Option<[u32; 4]>,
    ped_model: Option<(u32, u64)>,
    /// per column (motion, location, vehicle link, law): its object, and whether its +8 points back at the ped
    cols: [Option<(usize, bool)>; 4],
    wanted: Option<u32>,
    seat: Option<(u8, usize)>,
    vehicle_kind: Option<u8>,
    vehicle_model: Option<(u32, u64)>,
    swim_byte: Option<u8>,
    mission: Option<u8>,
    weather: Option<(i32, i32, u32, u32)>,
    /// what player.rs makes of it: lead, wanted, vehicle (and kind), swimming
    read: (Option<player::Lead>, Option<u32>, Option<Option<(usize, u8)>>, Option<bool>),
}

unsafe fn sample(image: usize) -> State {
    let mut s = State::default();
    let Some(ped) = player::ped(image) else { return s };
    s.ped = ped;
    s.read = (player::lead(image), player::wanted(image, ped), player::vehicle(image, ped), player::swimming(image, ped));
    if let Some(l) = game::u64_at(image + LEADS).filter(|&p| p != 0) {
        let mut b = [0u8; 16];
        if game::copy(l as usize + 0x130, &mut b) {
            s.leads = Some([0, 4, 8, 12].map(|i| u32::from_le_bytes(b[i..i + 4].try_into().unwrap())));
        }
    }
    s.ped_model = model(image, ped).map(|(i, _, k)| (i, k));
    for (n, c) in [player::MOTION, player::LOCATION, player::VEHICLE_LINK, player::LAW].into_iter().enumerate() {
        s.cols[n] = player::component(image, ped, c).map(|o| (o, game::u64_at(o + 8).is_some_and(|b| b & !0xf == ped as u64)));
    }
    s.wanted = s.cols[3].and_then(|(o, _)| game::u32_at(o + 0x5f2c));
    if let Some((link, _)) = s.cols[2] {
        let mut f = [0u8; 1];
        if game::copy(link + 0x10, &mut f) { s.seat = game::u64_at(link + 0x898).map(|v| (f[0], v as usize)); }
    }
    if let Some((_, v)) = s.seat.filter(|&(_, v)| v != 0) {
        let mut k = [0u8; 1];
        if game::copy(v + 0xfa, &mut k) { s.vehicle_kind = Some(k[0]); }
        s.vehicle_model = model(image, v).map(|(i, _, k)| (i, k));
    }
    if let Some((m, _)) = s.cols[0] {
        let mut b = [0u8; 1];
        if game::copy(m + 0x234, &mut b) { s.swim_byte = Some(b[0]); }
    }
    let mut b = [0u8; 1];
    if game::copy(image + MISSION_FLAG, &mut b) { s.mission = Some(b[0]); }
    let mut w = [0u8; 8];
    if game::copy(image + WEATHER, &mut w) {
        let (now, next) = (i32::from_le_bytes(w[..4].try_into().unwrap()), i32::from_le_bytes(w[4..].try_into().unwrap()));
        if let Some(t) = game::u64_at(image + WEATHER_TYPES).filter(|&t| t != 0) {
            let hash = |i: i32| if (0..256).contains(&i) { game::u32_at(t as usize + i as usize * 0x38).unwrap_or(0) } else { 0 };
            s.weather = Some((now, next, hash(now), hash(next)));
        }
    }
    s
}

unsafe fn scripts(image: usize) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    let (Some(arr), Some(n)) = (game::u64_at(image + THREADS), game::u32_at(image + THREADS + 8)) else { return out };
    for i in 0..(n & 0xffff).min(2048) as usize {
        let Some(t) = game::u64_at(arr as usize + i * 8).filter(|&t| t != 0).map(|t| t as usize) else { continue };
        let mut st = [0u8; 1];
        let (Some(h), Some(id)) = (game::u32_at(t + 0x2b8), game::u32_at(t + 0x348)) else { continue };
        if id != 0 && game::copy(t + 0x344, &mut st) && st[0] < 4 { out.insert(h); }
    }
    out
}

unsafe fn run(image: usize, size: usize) {
    note(&format!("research {}: image at {image:#x}", env!("CARGO_PKG_VERSION")));
    for (name, sites) in [("ped", &player::PED_SITES[..]), ("lead", &player::LEAD_SITES), ("wanted", &player::WANTED_SITES),
                          ("vehicle", &player::VEHICLE_SITES), ("swim", &player::SWIM_SITES), ("text", &text::SITES)] {
        let off = game::differing(image, size, sites);
        note(&format!("sites {name}: {}/{} match {off:?}", sites.len() - off.len(), sites.len()));
    }
    let t0 = Instant::now();
    let mut dumps = 0;
    let mut last = State::default();
    let mut last_scripts = BTreeSet::new();
    let (mut seen_vehicles, mut seen_models, mut seen_weather) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    loop {
        let s = sample(image);
        if s != last {
            note(&format!("{s:x?}"));
            if let Some(v) = s.seat.map(|x| x.1).filter(|&v| v != 0 && seen_vehicles.insert(v)) {
                dump(image, "vehicle", v, 0x400, false);
            }
            for e in [s.seat.map(|x| x.1).filter(|&v| v != 0), Some(s.ped)].into_iter().flatten() {
                if let Some((idx, info, key)) = model(image, e) {
                    if seen_models.insert(idx) { dump(image, &format!("model {idx:#x} key {key:#018x} info"), info, 0x800, true); }
                }
            }
            if let (Some((now @ 0..=255, _, h, _)), Some(t)) = (s.weather, game::u64_at(image + WEATHER_TYPES)) {
                if seen_weather.insert(h) { dump(image, &format!("weather {now} hash {h:#010x}"), t as usize + now as usize * 0x38, 0x38, true); }
            }
            last = s;
        }
        let sc = scripts(image);
        if sc != last_scripts {
            let add: Vec<String> = sc.difference(&last_scripts).map(|h| format!("{h:#010x}")).collect();
            let del: Vec<String> = last_scripts.difference(&sc).map(|h| format!("{h:#010x}")).collect();
            note(&format!("scripts ({}) +{add:?} -{del:?}", sc.len()));
            last_scripts = sc;
        }
        let due = [Duration::from_secs(60), Duration::from_secs(15 * 60)];
        if dumps < due.len() && t0.elapsed() >= due[dumps] {
            dumps += 1;
            let p = crate::our_dir().join(format!("vi_rpc_text_{dumps}.tsv"));
            let t = Instant::now();
            let n = std::fs::File::create(&p).map(|f| text::dump(image, &mut std::io::BufWriter::new(f))).unwrap_or(0);
            note(&format!("text dump {dumps}: {n} entries in {} ms", t.elapsed().as_millis()));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
