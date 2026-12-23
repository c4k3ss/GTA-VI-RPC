//! The radio the player hears in a vehicle: whether it is on and which station, as the game keeps them on its radio
//! object. A station's name hash is the text key of its name, so the name is the game's own text. Reads only, through
//! game::copy: no game code runs.
use crate::game;

/// qword: the radio object; its first qword is its vtable (an image offset), checked before anything else is read.
const RADIO: usize = 0xab5cdf8;
const RADIO_VTABLE: usize = 0x61da110;
/// On the radio object: the station of the player's vehicle radio (qword; 0 out of a vehicle, or as a passenger), and
/// whether the radio is on (u8, 1).
const CURRENT: usize = 0xf60;
const ON: usize = 0x1000;
/// On a station: its asset record (qword); the record's +8 is the station's name hash (u32).
const ASSET: usize = 0x360;
const NAME_HASH: usize = 8;

/// The station of GTA VI Spotify Radio (joaat("vip_radio_custom")): its name is no game text, and the wheel calls it
/// "Spotify".
pub const OURS: u32 = 0xf60cf1ea;
pub const OURS_NAME: &str = "Spotify";

/// The code that uses each offset above, as build 1.0.2.1 has it (game::Site).
pub const SITES: [game::Site; 3] = [
    // RADIO, ON
    (0x451e3c0, 14, 0x55d51c9a9dbebea8),
    // CURRENT, written from the player's vehicle radio
    (0x0ad8821, 14, 0x4ab720ea46f8ef84),
    // a vehicle radio's station (+0x1c0), ASSET, NAME_HASH
    (0x042bdf4, 27, 0xb68e2842e639cbb1),
];

/// The text key of the station the player's vehicle radio is on; None when the radio is off, the player is not in a
/// vehicle (or rides as a passenger), or it cannot be read.
pub unsafe fn station_key(image: usize) -> Option<u32> {
    let r = game::u64_at(image + RADIO)? as usize;
    if r == 0 || game::u64_at(r)? != (image + RADIO_VTABLE) as u64 { return None; }
    let mut on = [0u8; 1];
    if !game::copy(r.checked_add(ON)?, &mut on) || on[0] != 1 { return None; }
    let station = game::u64_at(r.checked_add(CURRENT)?)? as usize;
    if station == 0 { return None; }
    let asset = game::u64_at(station.checked_add(ASSET)?)? as usize;
    if asset == 0 { return None; }
    game::u32_at(asset.checked_add(NAME_HASH)?).filter(|&k| k != 0)
}
