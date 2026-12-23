//! Where the player is, as the game itself tracks it: the place slots on the player's ped (the levels the HUD picks
//! its area name from: state, county, city, neighbourhood, room, business...) and the street the street tracker last
//! found. Text keys only; text.rs turns them into names. Reads only, through game::copy: no game code runs.
use crate::{game, player};

/// u32: text key of the street within 20 m of the player; 0 indoors or away from named roads.
const STREET: usize = 0x7526bd4;
/// On the ped's location object (player::LOCATION): 12 slots of 0x20 bytes {u32 key; ...; +0x18 byte: off}, then flags (+0x15ac bit 0: slot 7 counts).
const SLOTS: usize = 0x1428;
const SLOT: usize = 0x20;
const FLAGS: usize = 0x15ac;
pub const SLOT_COUNT: usize = 12;

/// Code that uses each offset above, as build 1.0.2.1 has it (game::Site: offset, length, hash). These, player::PED_SITES
/// and text::SITES must all match or the place stays off: another build, or a mod that patched one of these, may keep
/// its data elsewhere.
pub const SITES: [game::Site; 2] = [
    // the HUD's pick over the slots: SLOTS, SLOT, the off byte at +0x18, FLAGS
    (0x038a190, 57, 0x3851a1c99aae59ed),
    // the HUD reads STREET
    (0x238c3c0, 26, 0xbb0e258e30e475e2),
];

/// The text keys the player is at: per slot (0 = empty, or one the HUD would skip), and the street (0 = none).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Place { pub slots: [u32; SLOT_COUNT], pub street: u32 }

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
    let ped = player::ped(image)?;
    let obj = player::component(image, ped, player::LOCATION)?;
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
