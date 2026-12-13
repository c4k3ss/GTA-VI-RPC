//! Where the player is, as the game itself tracks it: the place slots on the player's ped (the levels the HUD picks
//! its area name from: state, county, city, neighbourhood, room, business...) and the street the street tracker last
//! found. Text keys only; text.rs turns them into names. Reads only, through game::copy: no game code runs.
use crate::game;

/// qword: the player's ped (the street tracker at image+0xf431d0 reads it first thing).
const PLAYER: usize = 0xab56e38;
/// u32: text key of the street within 20 m of the player; 0 indoors or away from named roads.
const STREET: usize = 0x7526bd4;
/// The pool that holds the ped's location object (image+0x4da6540 looks a handle up in it).
const POOL_STRIDE: usize = 0xabbeecc; // u32
const POOL_TABLE: usize = 0xabbeed8; // qword: u16 indexes
const POOL: usize = 0xabbeee8; // qword: +0x330 first object, +0x338 object size
/// On the location object: 12 slots of 0x20 bytes {u32 key; ...; +0x18 byte: off}, then flags (+0x15ac bit 0: slot 7 counts).
const SLOTS: usize = 0x1428;
const SLOT: usize = 0x20;
const FLAGS: usize = 0x15ac;
pub const SLOT_COUNT: usize = 12;

/// Code that uses each offset above, as build 1.0.2.1 has it (game::Site: offset, length, hash). All of it must match
/// or the place stays off: another build, or a mod that patched one of these, may keep its data elsewhere.
pub const SITES: [game::Site; 10] = [
    // the handle lookup: POOL_STRIDE, POOL_TABLE, +0x33, POOL, +0x338, +0x330
    (0x4da6540, 72, 0xe8da99882c2dae7e),
    // the HUD looks the ped's handle (+0x9c) up with it
    (0x0388291, 31, 0x8b6ee6d48ffe4a28),
    // the HUD's pick over the slots: SLOTS, SLOT, the off byte at +0x18, FLAGS
    (0x038a190, 57, 0x3851a1c99aae59ed),
    // the street tracker: PLAYER
    (0x0f431d0, 45, 0xfa09bbb9078bf620),
    // the HUD reads STREET
    (0x238c3c0, 26, 0xbb0e258e30e475e2),
    // text.rs: a dictionary by its registry slot (text::REGISTRY, two loads)
    (0x04ffef0, 55, 0xf2eeb8ab902bd513),
    // text.rs: the registry's slot count (+0x44) and bitmap (+0x60)
    (0x04fff40, 46, 0x40fbe29cf00540e4),
    // text.rs: a registry slot's address (array +0x38, stride +0x40)
    (0x003b530, 63, 0xabd3ae4c2ef590ae),
    // text.rs: the dictionary lookup (group count +0, groups +8, control byte key & 0x7f, first group key >> 7, 0x110)
    (0x04ffe10, 93, 0xaf1c154d6cd05c8a),
    // text.rs: the entry (key at +0x10 + slot * 16 in its group, text object 8 bytes after it), next group g + 1
    (0x04ffe86, 78, 0xb93909778878b3fb),
];

/// The text keys the player is at: per slot (0 = empty, or one the HUD would skip), and the street (0 = none).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Place { pub slots: [u32; SLOT_COUNT], pub street: u32 }

/// Byte offset into the pool's index table for a ped handle, as image+0x4da6540 computes it (32-bit arithmetic);
/// None when the handle is not of the kind that table holds.
fn table_offset(handle: u32, stride: u32) -> Option<usize> {
    if handle & 0x3e0000 != 0x60000 { return None; }
    Some((handle & 0x1ffff).wrapping_mul(stride).wrapping_add(0x33) as usize * 2)
}

/// The slot keys the HUD would use: slots marked off and, unless the flags allow it, slot 7 are left out.
fn usable(block: &[u8; FLAGS + 1 - SLOTS]) -> [u32; SLOT_COUNT] {
    let mut keys = [0u32; SLOT_COUNT];
    for (n, k) in keys.iter_mut().enumerate() {
        let s = n * SLOT;
        let off = block[s + 0x18] != 0;
        if !off { *k = u32::from_le_bytes([block[s], block[s + 1], block[s + 2], block[s + 3]]); }
    }
    if block[FLAGS - SLOTS] & 1 == 0 { keys[7] = 0; }
    keys
}

/// Where the player is now; None while there is no player ped or its location object does not check out.
pub unsafe fn read(image: usize) -> Option<Place> {
    let ped = game::u64_at(image + PLAYER)? as usize;
    let handle = game::u32_at(ped.checked_add(0x9c)?)?;
    let off = table_offset(handle, game::u32_at(image + POOL_STRIDE)?)?;
    let table = game::u64_at(image + POOL_TABLE)? as usize;
    let mut idx = [0u8; 2];
    if !game::copy(table.checked_add(off)?, &mut idx) { return None; }
    let idx = u16::from_le_bytes(idx);
    if idx == 0xffff { return None; }
    let pool = game::u64_at(image + POOL)? as usize;
    let (first, size) = (game::u64_at(pool.checked_add(0x330)?)?, game::u64_at(pool.checked_add(0x338)?)?);
    let obj = (idx as u64).checked_mul(size)?.checked_add(first)? as usize;
    // the object points back at its ped (low bits are flags): a stale or torn read does not
    if game::u64_at(obj.checked_add(8)?)? & !0xf != ped as u64 { return None; }
    let mut block = [0u8; FLAGS + 1 - SLOTS];
    if !game::copy(obj.checked_add(SLOTS)?, &mut block) { return None; }
    Some(Place { slots: usable(&block), street: game::u32_at(image + STREET).unwrap_or(0) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handle_to_table_offset() {
        assert_eq!(table_offset(0x0006_0002, 0x40), Some((2 * 0x40 + 0x33) * 2));
        assert_eq!(table_offset(0x0004_0002, 0x40), None); // another kind of handle
        // 32-bit arithmetic, as the game does it
        assert_eq!(table_offset(0x0007_ffff, 0x10001), Some((0x1ffffu32.wrapping_mul(0x10001).wrapping_add(0x33)) as usize * 2));
    }
    #[test]
    fn slots_the_hud_would_skip() {
        let mut b = [0u8; FLAGS + 1 - SLOTS];
        let put = |b: &mut [u8; FLAGS + 1 - SLOTS], n: usize, key: u32, off: bool| {
            b[n * SLOT..n * SLOT + 4].copy_from_slice(&key.to_le_bytes());
            b[n * SLOT + 0x18] = off as u8;
        };
        put(&mut b, 0, 0x11, false);
        put(&mut b, 5, 0x55, true);
        put(&mut b, 7, 0x77, false);
        put(&mut b, 11, 0xbb, false);
        let k = usable(&b);
        assert_eq!((k[0], k[5], k[7], k[11]), (0x11, 0, 0, 0xbb));
        b[FLAGS - SLOTS] = 1;
        assert_eq!(usable(&b)[7], 0x77);
    }
}
