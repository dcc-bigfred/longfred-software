//! LongFred v1b inputs on the TCA9555 expanders (plan v1b §4, §6.2).
//!
//! U5 (0x20): function keys, shifts, `EStop` (redundant branch), Menu, Back.
//! U6 (0x21): joystick and the three-position direction lever.

use longfred_app::board::raw::ButtonId;
use longfred_app::input::tca9555::{PinFn, PinMap};

/// I²C addresses of U5 and U6.
pub const EXPANDERS: [u8; 2] = [0x20, 0x21];

const fn button(chip: u8, bit: u8, id: ButtonId) -> PinMap {
    PinMap {
        chip,
        bit,
        function: PinFn::Button(id),
    }
}

/// Pin map from the schematic (`b2-tca9555.md`); bit = `P0x` → x, `P1x` → 8 + x.
/// Back maps to [`ButtonId::Stop`] exactly as on LongFred v1 (screens treat it
/// as Cancel / Back).
pub static MAP: [PinMap; 21] = [
    // U5 port 0
    button(0, 0, ButtonId::F7),
    button(0, 1, ButtonId::F8),
    button(0, 2, ButtonId::Shift1),
    button(0, 3, ButtonId::Shift2),
    button(0, 4, ButtonId::EStop),
    button(0, 5, ButtonId::Menu),
    button(0, 6, ButtonId::Stop),
    // U5 port 1: F0..F6
    button(0, 8, ButtonId::F0),
    button(0, 9, ButtonId::F1),
    button(0, 10, ButtonId::F2),
    button(0, 11, ButtonId::F3),
    button(0, 12, ButtonId::F4),
    button(0, 13, ButtonId::F5),
    button(0, 14, ButtonId::F6),
    // U6 port 1: joystick and lever
    button(1, 8, ButtonId::JoyUp),
    button(1, 9, ButtonId::JoyDown),
    button(1, 10, ButtonId::JoyLeft),
    button(1, 11, ButtonId::JoyRight),
    button(1, 12, ButtonId::JoyMenu),
    PinMap {
        chip: 1,
        bit: 13,
        function: PinFn::DirReverse,
    },
    PinMap {
        chip: 1,
        bit: 14,
        function: PinFn::DirForward,
    },
];
