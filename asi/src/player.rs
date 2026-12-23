//! The player as the game tracks it: the ped and its components (the game keeps per-entity data in a pool, one column
//! per kind: location, vehicle link, law, motion), which of the two leads is played, the wanted level, the vehicle the
//! player sits in and whether they swim. Reads only, through game::copy: no game code runs.
//!
//! IkBrian's VI-Presence (MIT) found the character, wanted, vehicle and swimming reads first; the offsets here were
//! checked against the game's own code that uses them (the sites below).
use crate::game;

/// qword: the player's ped (the street tracker at image+0xf431d0 reads it first thing).
pub const PLAYER: usize = 0xab56e38;
/// The component pool: an entity's handle (+0x9c) and a column give a u16 index (0xffff: none); column c's objects
/// start at POOL's +c*0x10 and are +c*0x10+8 bytes each (image+0x4da6540 and the column getters below do this).
const POOL_STRIDE: usize = 0xabbeecc; // u32
const POOL_TABLE: usize = 0xabbeed8; // qword: u16 indexes
const POOL: usize = 0xabbeee8; // qword
/// Columns: the ped's motion (+0x234 bit 0x40: swimming), location (place.rs), vehicle link (+0x10 bit 0x20: seated,
/// +0x898: the vehicle) and law data (+0x5f2c: wanted level).
pub const MOTION: u32 = 0x32;
pub const LOCATION: u32 = 0x33;
pub const VEHICLE_LINK: u32 = 0x47;
pub const LAW: u32 = 0x4a;
const SWIM_BYTE: usize = 0x234;
const SEAT_FLAGS: usize = 0x10;
const SEAT_VEHICLE: usize = 0x898;
const WANTED: usize = 0x5f2c;
/// On a vehicle: its kind (u8). Seen in the game: 0 car, 1 plane, 7 motorbike or scooter, 8 bicycle, 9 boat. The game's
/// code also groups 5 and 6 (helicopter, blimp) and 9 to 11 (boats).
const VEHICLE_KIND: usize = 0xfa;
/// The model infos, as image+0x4e929d0 reads them: a bitmap of the ones in use (qword), the array (qword) and its
/// stride (u32). An entity's archetype (+0x20) holds its model index (+0x5c, low 22 bits).
const MODEL_BITMAP: usize = 0x76d5cc0;
const MODEL_ARRAY: usize = 0x76d5c98;
const MODEL_STRIDE: usize = 0x76d5ca0;
/// On a vehicle's model info: the text keys of its name (+0x118, kept at +0x68 too) and of its maker (+0x11c).
const NAME_KEY: usize = 0x118;
const NAME_KEY_TOO: usize = 0x68;
const MAKER_KEY: usize = 0x11c;
/// qword: the leads' data; +0x138 the hash of the lead NOT played (the one the player could switch to).
const LEADS: usize = 0xa94b7a8;
const PARTNER: usize = 0x138;
const PLAYER_JASON: u32 = 0x072b3ff4; // joaat("player_jason")
const PLAYER_LUCIA: u32 = 0xd058819f; // joaat("player_lucia")

/// The ped and its pool, as build 1.0.2.1 has the code that uses them (game::Site): everything else here needs these.
pub const PED_SITES: [game::Site; 3] = [
    // the street tracker: PLAYER
    (0x0f431d0, 45, 0xfa09bbb9078bf620),
    // the handle lookup: POOL_STRIDE, POOL_TABLE, LOCATION, POOL, +0x338, +0x330
    (0x4da6540, 72, 0xe8da99882c2dae7e),
    // the HUD looks the ped's handle (+0x9c) up with it
    (0x0388291, 31, 0x8b6ee6d48ffe4a28),
];
/// Which lead is played: LEADS, PARTNER.
pub const LEAD_SITES: [game::Site; 1] = [(0x45174b0, 22, 0x3f42fee1e497eeee)];
/// The wanted level: the LAW column's getter (POOL_STRIDE, POOL_TABLE, LAW, POOL, +0x4a0, +0x4a8) and a reader of WANTED.
pub const WANTED_SITES: [game::Site; 2] = [(0x4f68b80, 72, 0xb088c2f8293bf843), (0x0ba22de, 16, 0xe9c6e95119581668)];
/// The vehicle: the VEHICLE_LINK column's getter (+0x470, +0x478) and code that reads SEAT_FLAGS bit 0x20, SEAT_VEHICLE
/// and VEHICLE_KIND through it.
pub const VEHICLE_SITES: [game::Site; 2] = [(0x4dd7540, 72, 0x120a2553775e389d), (0x0625543, 48, 0x75b667d9a084d6fa)];
/// The vehicle's name: the model-info getter (MODEL_BITMAP, MODEL_ARRAY, MODEL_STRIDE), code that goes from an entity
/// (+0x20) and its archetype (+0x5c) to it, and code that reads NAME_KEY there.
pub const NAME_SITES: [game::Site; 3] = [
    (0x4e929d0, 87, 0xdd090d0c3054bc66),
    (0x1db0b3a, 23, 0xeb1940e39e7d36fb),
    (0x0451f46, 22, 0x29c01574c28a6458),
];
/// Swimming: the MOTION column's getter (+0x320, +0x328) and the swim check (SWIM_BYTE, bit 0x40).
pub const SWIM_SITES: [game::Site; 2] = [(0x4e63d10, 72, 0x211349967a8609ab), (0x0dcf180, 34, 0xc8a268dd705a03e3)];

/// Byte offset into the pool's index table for an entity handle and a column, as the game computes it (32-bit
/// arithmetic); None when the handle is not of the kind that table holds.
fn table_offset(handle: u32, stride: u32, column: u32) -> Option<usize> {
    if handle & 0x3e0000 != 0x60000 { return None; }
    Some((handle & 0x1ffff).wrapping_mul(stride).wrapping_add(column) as usize * 2)
}

/// The player's ped; None before there is one.
pub unsafe fn ped(image: usize) -> Option<usize> {
    game::u64_at(image + PLAYER).filter(|&p| p != 0).map(|p| p as usize)
}

/// An entity's object in a column of the pool; None when it has none there or a read fails.
pub unsafe fn component(image: usize, entity: usize, column: u32) -> Option<usize> {
    let handle = game::u32_at(entity.checked_add(0x9c)?)?;
    let off = table_offset(handle, game::u32_at(image + POOL_STRIDE)?, column)?;
    let table = game::u64_at(image + POOL_TABLE)? as usize;
    let mut idx = [0u8; 2];
    if !game::copy(table.checked_add(off)?, &mut idx) { return None; }
    let idx = u16::from_le_bytes(idx);
    if idx == 0xffff { return None; }
    let pool = game::u64_at(image + POOL)? as usize;
    let at = pool.checked_add(column as usize * 0x10)?;
    let (first, size) = (game::u64_at(at)?, game::u64_at(at.checked_add(8)?)?);
    if first == 0 { return None; }
    Some((idx as u64).checked_mul(size)?.checked_add(first)? as usize)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lead { Jason, Lucia }

impl Lead {
    pub fn name(self) -> &'static str { match self { Lead::Jason => "Jason", Lead::Lucia => "Lucia" } }
}

/// The lead from the hash of the one not played.
fn lead_from_partner(partner: u32) -> Option<Lead> {
    match partner { PLAYER_JASON => Some(Lead::Lucia), PLAYER_LUCIA => Some(Lead::Jason), _ => None }
}

/// The lead played; None when it cannot be told (no leads' data yet, or another value).
pub unsafe fn lead(image: usize) -> Option<Lead> {
    let leads = game::u64_at(image + LEADS).filter(|&p| p != 0)? as usize;
    lead_from_partner(game::u32_at(leads.checked_add(PARTNER)?)?)
}

/// The wanted level (0 = not wanted); None when it cannot be read or is out of range.
pub unsafe fn wanted(image: usize, ped: usize) -> Option<u32> {
    let law = component(image, ped, LAW)?;
    game::u32_at(law.checked_add(WANTED)?).filter(|&w| w <= 6)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Travel { Land, Bike, Bicycle, Air, Water }

/// What a vehicle's kind byte says about how it travels.
pub fn travel(kind: u8) -> Travel {
    match kind { 1 | 5 | 6 => Travel::Air, 7 => Travel::Bike, 8 => Travel::Bicycle, 9..=11 => Travel::Water, _ => Travel::Land }
}

/// The vehicle the player sits in and its kind byte: Some(None) on foot, None when it cannot be read.
pub unsafe fn vehicle(image: usize, ped: usize) -> Option<Option<(usize, u8)>> {
    let link = component(image, ped, VEHICLE_LINK)?;
    let mut flags = [0u8; 1];
    if !game::copy(link.checked_add(SEAT_FLAGS)?, &mut flags) { return None; }
    let v = game::u64_at(link.checked_add(SEAT_VEHICLE)?)? as usize;
    if flags[0] & 0x20 == 0 || v == 0 { return Some(None); }
    let mut kind = [0u8; 1];
    if !game::copy(v.checked_add(VEHICLE_KIND)?, &mut kind) { return None; }
    Some(Some((v, kind[0])))
}

/// An entity's model info; None when it has none in use or a read fails.
pub unsafe fn model_info(image: usize, entity: usize) -> Option<usize> {
    let arch = game::u64_at(entity.checked_add(0x20)?)? as usize;
    if arch == 0 { return None; }
    let idx = game::u32_at(arch.checked_add(0x5c)?)? & 0x3fffff;
    if idx == 0x3fffff { return None; }
    let bitmap = game::u64_at(image + MODEL_BITMAP)? as usize;
    let mut b = [0u8; 1];
    if !game::copy(bitmap.checked_add((idx >> 3) as usize)?, &mut b) || (b[0] >> (idx & 7)) & 1 == 0 { return None; }
    let arr = game::u64_at(image + MODEL_ARRAY)? as usize;
    if arr == 0 { return None; }
    // 32-bit arithmetic, as the game does it
    let info = game::u64_at(arr.checked_add(idx.wrapping_mul(game::u32_at(image + MODEL_STRIDE)?) as usize)?)? as usize;
    (info != 0).then_some(info)
}

/// The text keys of a vehicle's name and maker (maker 0: none); None when its model info cannot be read or does not
/// check out.
pub unsafe fn vehicle_keys(image: usize, vehicle: usize) -> Option<(u32, u32)> {
    let info = model_info(image, vehicle)?;
    let name = game::u32_at(info.checked_add(NAME_KEY)?)?;
    // the name is kept twice: a stale or torn read, or another kind of model, does not match
    if name == 0 || game::u32_at(info.checked_add(NAME_KEY_TOO)?)? != name { return None; }
    Some((name, game::u32_at(info.checked_add(MAKER_KEY)?)?))
}

/// Whether the player swims; None when it cannot be read.
pub unsafe fn swimming(image: usize, ped: usize) -> Option<bool> {
    let motion = component(image, ped, MOTION)?;
    let mut b = [0u8; 1];
    game::copy(motion.checked_add(SWIM_BYTE)?, &mut b).then_some(b[0] & 0x40 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handle_to_table_offset() {
        assert_eq!(table_offset(0x0006_0002, 0x40, 0x33), Some((2 * 0x40 + 0x33) * 2));
        assert_eq!(table_offset(0x0006_0002, 0x40, 0x47), Some((2 * 0x40 + 0x47) * 2));
        assert_eq!(table_offset(0x0004_0002, 0x40, 0x33), None); // another kind of handle
        // 32-bit arithmetic, as the game does it
        assert_eq!(table_offset(0x0007_ffff, 0x10001, 0x33),
                   Some((0x1ffffu32.wrapping_mul(0x10001).wrapping_add(0x33)) as usize * 2));
    }
    #[test]
    fn the_lead_is_the_other_one() {
        let joaat = |s: &str| {
            let mut h = 0u32;
            for c in s.bytes() { h = h.wrapping_add(c.to_ascii_lowercase() as u32); h = h.wrapping_add(h << 10); h ^= h >> 6; }
            h = h.wrapping_add(h << 3); h ^= h >> 11; h.wrapping_add(h << 15)
        };
        assert_eq!(joaat("player_jason"), PLAYER_JASON);
        assert_eq!(joaat("player_lucia"), PLAYER_LUCIA);
        assert_eq!(lead_from_partner(PLAYER_JASON), Some(Lead::Lucia));
        assert_eq!(lead_from_partner(PLAYER_LUCIA), Some(Lead::Jason));
        assert_eq!(lead_from_partner(0), None);
    }
    #[test]
    fn travel_by_kind() {
        assert_eq!(travel(0), Travel::Land);
        assert_eq!((travel(7), travel(8)), (Travel::Bike, Travel::Bicycle));
        assert_eq!((travel(1), travel(5), travel(6)), (Travel::Air, Travel::Air, Travel::Air));
        assert_eq!((travel(9), travel(10), travel(11)), (Travel::Water, Travel::Water, Travel::Water));
        assert_eq!(travel(12), Travel::Land);
    }
}
