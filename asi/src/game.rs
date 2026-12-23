//! The game: found by its code (the module's name differs per runtime: larp-image-<hash>.dll, <runtime>-image-<hash>.dll,
//! and some runtimes edit header bytes), then read from its data. Reads only, and every read is a copy by the kernel
//! (ReadProcessMemory on our own process): a bad address is an error, never a fault on our thread. Nothing here writes
//! game memory or runs game code.
use windows_sys::Win32::Foundation::{FreeLibrary, HANDLE, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleFileNameExW, GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The in-game clock of build 1.0.2.1: day, month, year, hour, minute, second as u32, from here on. The month counts
/// from 0 (January = 0), as in GTA V: the weekday just before the block (Sunday = 0) only fits that way, and a month
/// of 1 to 12 kept a game in January on "Loading" (#1). The function at
/// image+0x59f4b70 sets this block up (its `lea rsi, [rip+...]` points at image+0x74df888), and its bytes are part of
/// the signature: a build whose clock is elsewhere does not pass.
pub const CLOCK: usize = 0x74df88c;

/// A piece of the game's code: (offset in the image, length, FNV-1a 64 of its bytes in build 1.0.2.1). Only the hash
/// is kept here, not the game's bytes.
pub type Site = (usize, usize, u64);

/// Code of build 1.0.2.1 at function entries that no mod we know of hooks (the radio's hooks, VISE's text hook and the
/// runtimes' patches are all elsewhere): the clock block's set-up and its two neighbours, and five others.
const SITES: [Site; 8] = [
    (0x59f4b70, 32, 0x1a21b539ab841f9e),
    (0x59f3a40, 24, 0xfe3fb0ef23f3aaf9),
    (0x59f4720, 32, 0x7c86fd19f06f0393),
    (0x0350170, 24, 0x6f99a5715d7e8290),
    (0x2462c30, 24, 0xc5b72900c3a5faf3),
    (0x5103030, 24, 0x171265af782b0fb6),
    (0x1be5130, 24, 0x53472dac57eb83e0),
    (0x1977810, 24, 0xe8c9ae113d5285dc),
];

/// `buf.len()` bytes at `a`, copied by the kernel; false when any of them is not readable.
pub unsafe fn copy(a: usize, buf: &mut [u8]) -> bool {
    let mut got = 0usize;
    a > 0x10000 && ReadProcessMemory(GetCurrentProcess(), a as *const _, buf.as_mut_ptr() as *mut _, buf.len(), &mut got) != 0
        && got == buf.len()
}
pub unsafe fn u32_at(a: usize) -> Option<u32> { let mut b = [0u8; 4]; copy(a, &mut b).then(|| u32::from_le_bytes(b)) }
pub unsafe fn u64_at(a: usize) -> Option<u64> { let mut b = [0u8; 8]; copy(a, &mut b).then(|| u64::from_le_bytes(b)) }

pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

/// (sites whose bytes match, sites) in the module at `base`.
pub unsafe fn matches(base: usize, size: usize, sites: &[Site]) -> (usize, usize) {
    let hits = sites.iter().filter(|&&(rva, len, hash)| {
        let mut b = vec![0u8; len];
        rva + len <= size && copy(base + rva, &mut b) && fnv1a(&b) == hash
    }).count();
    (hits, sites.len())
}
/// The sites whose bytes differ (or cannot be read), for the log: "+0x4ffe10", and where the code there starts with a
/// jump (the usual way a mod hooks a function), the module that jump goes into. Offsets and file names only.
pub unsafe fn differing(base: usize, size: usize, sites: &[Site]) -> Vec<String> {
    sites.iter().filter_map(|&(rva, len, hash)| {
        let mut b = vec![0u8; len];
        if rva + len > size || !copy(base + rva, &mut b) { return Some(format!("+{rva:#x} unreadable")); }
        if fnv1a(&b) == hash { return None; }
        Some(match jump_dest(base + rva, &b, |a| u64_at(a)) {
            Some(t) => format!("+{rva:#x} (a jump into {})", module_of(t)),
            None => format!("+{rva:#x}"),
        })
    }).collect()
}

/// Where code at `at` (its first bytes `b`) jumps to, if it starts with one of the jumps hooks write: jmp rel32,
/// jmp [rip+disp32] (the address read through `qword`), or mov rax, imm64 + jmp rax.
fn jump_dest(at: usize, b: &[u8], qword: impl Fn(usize) -> Option<u64>) -> Option<usize> {
    let i32_at = |i: usize| b.get(i..i + 4).map(|x| i32::from_le_bytes([x[0], x[1], x[2], x[3]]) as isize);
    match b {
        [0xe9, ..] => Some(at.wrapping_add(5).wrapping_add_signed(i32_at(1)?)),
        [0xff, 0x25, ..] => qword(at.wrapping_add(6).wrapping_add_signed(i32_at(2)?)).map(|q| q as usize),
        [0x48, 0xb8, q @ .., ] if q.len() >= 10 && q[8..10] == [0xff, 0xe0] =>
            Some(u64::from_le_bytes(q[..8].try_into().ok()?) as usize),
        _ => None,
    }
}

/// The file name of the module that holds address `a` (no folder: logs get posted), or what it is otherwise.
unsafe fn module_of(a: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    // a reference of our own while its name is read: the module cannot be unloaded (and its range reused) meanwhile
    let mut m: HMODULE = std::ptr::null_mut();
    if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, a as *const u16, &mut m) == 0 || m.is_null() {
        return "memory outside any module".into();
    }
    let mut buf = [0u16; 1024];
    let n = GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) as usize;
    FreeLibrary(m);
    // none, or cut off (its last part may be a folder's name then)
    if n == 0 || n >= buf.len() { return "a module".into(); }
    let path = String::from_utf16_lossy(&buf[..n]);
    match path.rsplit(['\\', '/']).next().filter(|f| !f.is_empty()) { Some(f) => f.to_string(), None => "a module".into() }
}
unsafe fn signature(base: usize, size: usize) -> (usize, usize) { matches(base, size, &SITES) }
/// Most sites: a runtime or another mod may patch one or two of them.
fn is_game((hits, sites): (usize, usize)) -> bool { hits * 4 >= sites * 3 }

/// What the module list holds: the game image (found by its code), or a module of 16 MB or more named like a
/// runtime's game image (`*-image-*`) with other code (another game build, or not filled in yet), or neither.
pub enum Scan { Game { base: usize, size: usize, name: String, sig: (usize, usize) }, Other { name: String, sig: (usize, usize) }, Nothing }

pub unsafe fn scan_modules() -> Scan {
    let proc = GetCurrentProcess();
    let mut mods = [std::ptr::null_mut::<core::ffi::c_void>(); 1024];
    let mut needed = 0u32;
    if EnumProcessModules(proc, mods.as_mut_ptr() as *mut HMODULE, (mods.len() * 8) as u32, &mut needed) == 0 { return Scan::Nothing; }
    let n = (needed as usize / 8).min(mods.len());
    let mut other = Scan::Nothing;
    for &m in &mods[..n] {
        // a reference of our own while it is looked at: the module cannot be unloaded under the reads (gone: skipped)
        let mut held: HMODULE = std::ptr::null_mut();
        if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, m as *const u16, &mut held) == 0 || held != m as HMODULE {
            if !held.is_null() { FreeLibrary(held); }
            continue;
        }
        match look_at(proc, held) {
            // the reference is kept: the game image cannot be unloaded while we read it
            Some(g @ Scan::Game { .. }) => return g,
            Some(o) => { FreeLibrary(held); other = o; }
            None => { FreeLibrary(held); }
        }
    }
    other
}

/// One module, held by the caller: the game, a runtime image module with other code, or None.
unsafe fn look_at(proc: HANDLE, m: HMODULE) -> Option<Scan> {
    let mut info = MODULEINFO { lpBaseOfDll: std::ptr::null_mut(), SizeOfImage: 0, EntryPoint: std::ptr::null_mut() };
    if GetModuleInformation(proc, m, &mut info, std::mem::size_of::<MODULEINFO>() as u32) == 0 { return None; }
    let (base, size) = (info.lpBaseOfDll as usize, info.SizeOfImage as usize);
    if size < 0x100_0000 { return None; } // the game is ~185 MB; a runtime's small Xbox system DLLs are under 1 MB
    let mut buf = [0u16; 512];
    let len = GetModuleFileNameExW(proc, m, buf.as_mut_ptr(), buf.len() as u32) as usize;
    let path = String::from_utf16_lossy(&buf[..len]);
    let name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
    let sig = signature(base, size);
    if is_game(sig) { return Some(Scan::Game { base, size, name, sig }); }
    if name.to_lowercase().contains("-image-") { Some(Scan::Other { name, sig }) } else { None }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Clock { pub day: u32, pub month: u32, pub year: u32, pub hour: u32, pub minute: u32, pub second: u32 }

impl Clock {
    /// "5:17 PM", as the game's phone shows it.
    pub fn text_12h(&self) -> String {
        let (h, ampm) = match self.hour { 0 => (12, "AM"), 1..=11 => (self.hour, "AM"), 12 => (12, "PM"), h => (h - 12, "PM") };
        format!("{h}:{:02} {ampm}", self.minute)
    }
    /// "17:05".
    pub fn text_24h(&self) -> String { format!("{:02}:{:02}", self.hour, self.minute) }
    fn plausible(&self) -> bool {
        self.hour < 24 && self.minute < 60 && self.second < 60 && (1..=31).contains(&self.day) && self.month < 12
    }
}

/// The in-game clock; None while it holds no date (before the world has loaded) or cannot be read.
pub unsafe fn clock(image: usize) -> Option<Clock> {
    let mut b = [0u8; 24];
    if !copy(image + CLOCK, &mut b) { return None; }
    let w = |i: usize| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
    let c = Clock { day: w(0), month: w(1), year: w(2), hour: w(3), minute: w(4), second: w(5) };
    c.plausible().then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn twelve_hour_text() {
        let c = |hour, minute| Clock { day: 21, month: 6, year: 2019, hour, minute, second: 0 };
        assert_eq!(c(0, 5).text_12h(), "12:05 AM");
        assert_eq!(c(9, 30).text_12h(), "9:30 AM");
        assert_eq!(c(12, 0).text_12h(), "12:00 PM");
        assert_eq!(c(17, 17).text_12h(), "5:17 PM");
        assert_eq!(c(23, 59).text_12h(), "11:59 PM");
    }
    #[test]
    fn no_date_is_not_a_clock() {
        assert!(!Clock { day: 0, month: 0, year: 0, hour: 0, minute: 0, second: 0 }.plausible());
        assert!(Clock { day: 21, month: 6, year: 2019, hour: 6, minute: 0, second: 0 }.plausible());
    }
    #[test]
    fn january_is_month_0() {
        assert!(Clock { day: 1, month: 0, year: 2019, hour: 2, minute: 40, second: 0 }.plausible());
        assert!(Clock { day: 31, month: 11, year: 2019, hour: 23, minute: 59, second: 59 }.plausible());
        assert!(!Clock { day: 1, month: 12, year: 2019, hour: 0, minute: 0, second: 0 }.plausible());
    }
    #[test]
    fn fnv1a_vectors() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(b"foobar"), 0x8594_4171_f739_67e8);
    }
    #[test]
    fn hook_jumps_are_followed() {
        let none = |_| None;
        // jmp rel32, forward and back
        assert_eq!(jump_dest(0x1000, &[0xe9, 0x10, 0, 0, 0, 0x90], none), Some(0x1015));
        assert_eq!(jump_dest(0x1000, &[0xe9, 0xfb, 0xff, 0xff, 0xff], none), Some(0x1000));
        // jmp [rip+0]: the address right after the instruction
        let q = |a| (a == 0x1006).then_some(0x7ff8_1234_5678u64);
        assert_eq!(jump_dest(0x1000, &[0xff, 0x25, 0, 0, 0, 0, 1, 2], q), Some(0x7ff8_1234_5678));
        assert_eq!(jump_dest(0x1000, &[0xff, 0x25, 0, 0, 0, 0], none), None, "unreadable");
        // mov rax, imm64; jmp rax
        let mut b = vec![0x48, 0xb8];
        b.extend_from_slice(&0x7ff8_0000_1000u64.to_le_bytes());
        b.extend_from_slice(&[0xff, 0xe0, 0xcc]);
        assert_eq!(jump_dest(0x1000, &b, none), Some(0x7ff8_0000_1000));
        b[10] = 0x90;
        assert_eq!(jump_dest(0x1000, &b, none), None, "mov rax without the jmp");
        // other code, and too short
        assert_eq!(jump_dest(0x1000, &[0x48, 0x89, 0x5c, 0x24, 0x08], none), None);
        assert_eq!(jump_dest(0x1000, &[0xe9, 0x10], none), None);
    }
    #[test]
    fn differing_sites_name_the_module_they_jump_into() {
        // a stand-in for game code: jmp [rip+0] into this test program (the address right after it), then filler
        let target = differing_sites_name_the_module_they_jump_into as *const () as usize;
        let mut code = vec![0x90u8; 64];
        code[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
        code[6..14].copy_from_slice(&(target as u64).to_le_bytes());
        let base = code.as_ptr() as usize;
        let same = fnv1a(&code[16..40]);
        let out = unsafe { differing(base, code.len(), &[(0, 16, 0), (16, 24, same), (40, 8, 0), (60, 8, 0)]) };
        let exe = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(out, [format!("+0x0 (a jump into {exe})"), "+0x28".to_string(), "+0x3c unreadable".to_string()]);
        let heap = Box::new(0u64);
        assert_eq!(unsafe { module_of(&*heap as *const u64 as usize) }, "memory outside any module");
    }
    #[test]
    fn signature_threshold() {
        assert!(is_game((8, 8)) && is_game((6, 8)));
        assert!(!is_game((5, 8)) && !is_game((0, 8)));
    }
}

/// Signature check on image files (mapped read-only as image resources, nothing runs):
/// VI_IMAGES="<file>;<file>" cargo test --release --lib live_signature -- --ignored --nocapture
#[cfg(test)]
mod live_signature {
    #[test]
    #[ignore]
    fn image_files() {
        use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE};
        for p in std::env::var("VI_IMAGES").unwrap_or_default().split(';').filter(|p| !p.is_empty()) {
            let w: Vec<u16> = p.encode_utf16().chain(Some(0)).collect();
            let h = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_IMAGE_RESOURCE | LOAD_LIBRARY_AS_DATAFILE) };
            if h.is_null() { println!("{p}: not mapped"); continue; }
            let base = h as usize & !3;
            let size = unsafe { let e = core::ptr::read_unaligned((base + 0x3c) as *const u32) as usize; core::ptr::read_unaligned((base + e + 0x50) as *const u32) as usize };
            let sig = unsafe { super::signature(base, size) };
            let place = unsafe { super::matches(base, size, &crate::place::SITES) };
            println!("{p}: size {size:#x} signature {}/{} game={} place sites {}/{}", sig.0, sig.1, super::is_game(sig), place.0, place.1);
            unsafe { super::FreeLibrary(h) };
        }
    }
}
