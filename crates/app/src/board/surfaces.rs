//! Control surface shared by the LongFred boards (v1a, v1b): joystick +
//! function keys with two shift layers + encoder + direction lever, and the
//! TCA9555 pin maps (v1a and v1b are wired differently).

pub mod markwtech;

use embassy_time::Instant;
use longfred_proto::input_map::FN_KEYS;
use longfred_proto::model::Direction;

use crate::board::ControlSurface;
use crate::board::chord::{ChordDetector, PROGRAMMING_CHORD_MS};
use crate::board::descriptor::VariantDescriptor;
use crate::board::raw::{AnalogId, ButtonId, DIRECTION_NEUTRAL, RawEvent, SwitchId};
use crate::board::shift_layers::map_fn;
use crate::input::tca9555::{PinFn, PinMap};
use crate::input::{InputEvent, NavDir};

/// I²C addresses of U5 (buttons) and U6 (joystick, lever).
pub const LONGFRED_EXPANDERS: [u8; 2] = [0x20, 0x21];

const fn button(chip: u8, bit: u8, id: ButtonId) -> PinMap {
    PinMap {
        chip,
        bit,
        function: PinFn::Button(id),
    }
}

/// TCA9555 pin map of LongFred v1a (`b2-tca9555.md`), the base of
/// [`LONGFRED_V1A_REV1_TCA9555`] and [`LONGFRED_V1A_REV2_TCA9555`]; bit =
/// `P0x` → x, `P1x` → 8 + x. Back maps to [`ButtonId::Stop`] (screens treat it
/// as Cancel / Back).
pub static LONGFRED_TCA9555: [PinMap; 21] = [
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

/// Number of the F9 key of LongFred v1b. It is no part of the shift layers
/// ([`FN_KEYS`]): alone or with a Shift it is always F9.
const KEY_F9: ButtonId = ButtonId::Extra(9);

/// TCA9555 pin map of LongFred v1b, from the netlist of 2026-12-29 (plan v1b
/// 010 §6.6). The keys sit on other bits than on v1a, there is an F9 key, and
/// the two lever contacts are exchanged. J6 has the corrected footprint, so
/// its common is on GND and each contact on its own bit.
pub static LONGFRED_V1B_TCA9555: [PinMap; 22] = [
    // U5 port 0
    button(0, 0, ButtonId::EStop),
    button(0, 1, ButtonId::F1),
    button(0, 2, ButtonId::F4),
    button(0, 3, ButtonId::F7),
    button(0, 4, ButtonId::F6),
    button(0, 5, ButtonId::F3),
    button(0, 6, ButtonId::F0),
    button(0, 7, KEY_F9),
    // U5 port 1
    button(0, 8, ButtonId::F8),
    button(0, 9, ButtonId::F5),
    button(0, 10, ButtonId::F2),
    button(0, 11, ButtonId::Menu),
    button(0, 12, ButtonId::Shift2),
    button(0, 13, ButtonId::Shift1),
    button(0, 14, ButtonId::Stop),
    // U6 port 1: joystick (J6 pads 5, 1, 2, 3, 6) and lever
    button(1, 8, ButtonId::JoyUp),
    button(1, 9, ButtonId::JoyLeft),
    button(1, 10, ButtonId::JoyDown),
    button(1, 11, ButtonId::JoyRight),
    button(1, 12, ButtonId::JoyMenu),
    PinMap {
        chip: 1,
        bit: 13,
        function: PinFn::DirForward,
    },
    PinMap {
        chip: 1,
        bit: 14,
        function: PinFn::DirReverse,
    },
];

/// J6 joystick (SHOU HAN 10x10x9-6P, datasheet pins 1–6; pin 4 is the
/// common): the button each contact is as the handset is held (J6 on B.Cu,
/// rotated 180°). Verified on LongFred v1a rev1, 2026-12-05.
const J6_CONTACTS: [(u8, ButtonId); 5] = [
    (1, ButtonId::JoyLeft),  // F3
    (2, ButtonId::JoyDown),  // F2
    (3, ButtonId::JoyRight), // F4
    (5, ButtonId::JoyUp),    // F5
    (6, ButtonId::JoyMenu),  // F1, push
];
/// Datasheet pin of the J6 common.
const J6_COMMON: u8 = 4;

/// U6 bit behind a J6 pad (schematic nets `/JOY_U` … `/JOY_OK` on P10–P14);
/// `None` for pad 4, which is GND.
const fn j6_pad_bit(pad: u8) -> Option<u8> {
    match pad {
        1 => Some(8),
        3 => Some(9),
        2 => Some(10),
        5 => Some(11),
        6 => Some(12),
        _ => None,
    }
}

/// [`LONGFRED_TCA9555`] with the joystick entries derived from
/// [`J6_CONTACTS`]. `mirrored`: the part sits on its pads with pin k on pad
/// 7 − k (v1a rev1 footprint). A contact that lands on the GND pad is read
/// through the pad of the common ([`PinFn::Common`]).
const fn longfred_with_j6(mirrored: bool) -> [PinMap; 21] {
    const fn pad_of(pin: u8, mirrored: bool) -> u8 {
        if mirrored { 7 - pin } else { pin }
    }
    let mut m = LONGFRED_TCA9555;
    let mut i = 0;
    while i < J6_CONTACTS.len() {
        let (pin, id) = J6_CONTACTS[i];
        m[14 + i] = match j6_pad_bit(pad_of(pin, mirrored)) {
            Some(bit) => button(1, bit, id),
            None => match j6_pad_bit(pad_of(J6_COMMON, mirrored)) {
                Some(bit) => PinMap {
                    chip: 1,
                    bit,
                    function: PinFn::Common(id),
                },
                None => panic!("J6 common and a contact both on GND"),
            },
        };
        i += 1;
    }
    m
}

/// LongFred v1a rev1 (first JLC batch, Nov 2026): the J6 footprint was
/// mirrored (pin k on pad 7 − k), so the common is on pad 3 (`/JOY_D`,
/// U6.P11) and contact F4 on pad 4 (GND). P11 is read as a switch common:
/// plain read = F4, driven low = the other contacts.
pub static LONGFRED_V1A_REV1_TCA9555: [PinMap; 21] = longfred_with_j6(true);

/// LongFred v1a rev2: corrected J6 footprint (common on GND). The schematic
/// net names `/JOY_U/D/L/R` do not follow the held orientation; the map goes
/// by [`J6_CONTACTS`].
pub static LONGFRED_V1A_REV2_TCA9555: [PinMap; 21] = longfred_with_j6(false);

/// Maps raw LongFred hardware events to domain `InputEvent`s.
pub struct LongFredSurface {
    descriptor: &'static VariantDescriptor,
    shift1: bool,
    shift2: bool,
    stop: bool,
    chord: ChordDetector,
    /// Logical number each held F key was pressed with (the release reports
    /// the same, whatever the shifts do meanwhile).
    fn_down: [Option<u8>; FN_KEYS as usize],
    /// Extra keys held, bit = number (below 32).
    extra_down: u32,
}

impl LongFredSurface {
    /// Surface for a LongFred board described by `descriptor`.
    #[must_use]
    pub const fn new(descriptor: &'static VariantDescriptor) -> Self {
        Self {
            descriptor,
            shift1: false,
            shift2: false,
            stop: false,
            chord: ChordDetector::new(),
            fn_down: [None; FN_KEYS as usize],
            extra_down: 0,
        }
    }

    /// F key `key` (`0..FN_KEYS`): the press takes the shift layer of that
    /// moment; the release repeats its number (none if the press was not seen).
    /// A key still held after an I²C outage is reported again: not a new press.
    fn emit_fn(&mut self, key: u8, pressed: bool, out: &mut dyn FnMut(InputEvent)) {
        let Some(down) = self.fn_down.get_mut(usize::from(key)) else {
            return;
        };
        if pressed {
            if down.is_none() {
                let mapped = map_fn(key, self.shift1, self.shift2);
                *down = Some(mapped);
                out(InputEvent::FnPress(mapped));
            }
        } else if let Some(mapped) = down.take() {
            out(InputEvent::FnRelease(mapped));
        }
    }

    /// Key outside of the shift layers: function `n`. As in [`Self::emit_fn`],
    /// a key reported again while held is not a new press.
    fn emit_extra(&mut self, n: u8, pressed: bool, out: &mut dyn FnMut(InputEvent)) {
        let bit = 1u32.checked_shl(u32::from(n)).unwrap_or(0);
        if bit != 0 && (self.extra_down & bit != 0) == pressed {
            return;
        }
        if pressed {
            self.extra_down |= bit;
            out(InputEvent::FnPress(n));
        } else {
            self.extra_down &= !bit;
            out(InputEvent::FnRelease(n));
        }
    }

    fn on_button(&mut self, id: ButtonId, pressed: bool, out: &mut dyn FnMut(InputEvent)) {
        match id {
            ButtonId::Shift1 => {
                let rising = pressed && !self.shift1;
                self.shift1 = pressed;
                if rising {
                    out(InputEvent::CaseToggle);
                }
            }
            ButtonId::Shift2 => self.shift2 = pressed,
            ButtonId::Stop => {
                self.stop = pressed;
                if pressed {
                    out(InputEvent::Stop);
                }
            }
            ButtonId::EStop => {
                if pressed {
                    out(InputEvent::EStop);
                }
            }
            ButtonId::JoyUp if pressed => out(InputEvent::Nav(NavDir::Up)),
            ButtonId::JoyDown if pressed => out(InputEvent::Nav(NavDir::Down)),
            ButtonId::JoyLeft if pressed => out(InputEvent::Nav(NavDir::Left)),
            ButtonId::JoyRight if pressed => out(InputEvent::Nav(NavDir::Right)),
            // Joystick push = OK; the nav profile opens the menu on the drive HUD.
            ButtonId::JoyMenu if pressed => out(InputEvent::Ok),
            ButtonId::Menu if pressed => out(InputEvent::Menu),
            ButtonId::Direction if pressed => out(InputEvent::DirectionToggle),
            ButtonId::F0 => self.emit_fn(0, pressed, out),
            ButtonId::F1 => self.emit_fn(1, pressed, out),
            ButtonId::F2 => self.emit_fn(2, pressed, out),
            ButtonId::F3 => self.emit_fn(3, pressed, out),
            ButtonId::F4 => self.emit_fn(4, pressed, out),
            ButtonId::F5 => self.emit_fn(5, pressed, out),
            ButtonId::F6 => self.emit_fn(6, pressed, out),
            ButtonId::F7 => self.emit_fn(7, pressed, out),
            ButtonId::F8 => self.emit_fn(8, pressed, out),
            // F9 of v1b and other extras bypass the shift layers.
            ButtonId::Extra(n) => self.emit_extra(n, pressed, out),
            ButtonId::EncoderButton if pressed => out(InputEvent::EncoderButton),
            ButtonId::KeypadDigit(d) if pressed && d <= 9 => {
                out(InputEvent::Digit((b'0' + d) as char));
            }
            ButtonId::Hash if pressed => out(InputEvent::Digit('#')),
            ButtonId::Star if pressed => out(InputEvent::Digit('*')),
            ButtonId::JoyUp
            | ButtonId::JoyDown
            | ButtonId::JoyLeft
            | ButtonId::JoyRight
            | ButtonId::JoyMenu
            | ButtonId::Menu
            | ButtonId::Back
            | ButtonId::Direction
            | ButtonId::EncoderButton
            | ButtonId::KeypadDigit(_)
            | ButtonId::Hash
            | ButtonId::Star => {}
        }
    }
}

impl ControlSurface for LongFredSurface {
    fn descriptor(&self) -> &'static VariantDescriptor {
        self.descriptor
    }

    fn on_raw(&mut self, ev: RawEvent, now: Instant, out: &mut dyn FnMut(InputEvent)) {
        match ev {
            RawEvent::Button(id, pressed) => self.on_button(id, pressed, out),
            RawEvent::Encoder(delta) => {
                if delta > 0 {
                    out(InputEvent::EncoderClockwise);
                } else if delta < 0 {
                    out(InputEvent::EncoderCounterClockwise);
                }
            }
            RawEvent::Analog(AnalogId::SpeedPot, value) => {
                // 12-bit-ish → 0..=126 speed step.
                let speed = ((u32::from(value) * 126) / 4095).min(126) as u8;
                out(InputEvent::SpeedAbsolute(speed));
            }
            RawEvent::Analog(AnalogId::Battery, _) => {}
            // 0 = reverse, 1 = forward; 2 = centre of the three-position lever (v1a, v1b).
            RawEvent::Switch(SwitchId::Direction, v) => match v {
                0 => out(InputEvent::DirectionSet(Direction::Reverse)),
                DIRECTION_NEUTRAL => out(InputEvent::DirectionNeutral),
                _ => out(InputEvent::DirectionSet(Direction::Forward)),
            },
            RawEvent::Switch(SwitchId::Loco(slot), v) => {
                // Throttle slots are 1-indexed; ignore stray slot 0 events.
                if slot >= 1 {
                    out(InputEvent::LocoSlot(slot, v != 0));
                }
            }
        }

        let now_ms = now.as_millis();
        if self
            .chord
            .update(self.shift1, self.stop, now_ms, PROGRAMMING_CHORD_MS)
        {
            out(InputEvent::EnterProgrammingMode);
        }
    }

    fn tick(&mut self, now: Instant, out: &mut dyn FnMut(InputEvent)) {
        let now_ms = now.as_millis();
        if self
            .chord
            .update(self.shift1, self.stop, now_ms, PROGRAMMING_CHORD_MS)
        {
            out(InputEvent::EnterProgrammingMode);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    #[test]
    fn tca9555_map_matches_schematic() {
        let map = &LONGFRED_TCA9555;
        for (i, a) in map.iter().enumerate() {
            assert!(a.chip < 2 && a.bit < 16);
            assert!(a.bit != 7 && a.bit != 15, "P07 / P17 are not connected");
            for b in &map[i + 1..] {
                assert!((a.chip, a.bit) != (b.chip, b.bit), "pin used twice");
                assert!(a.function != b.function, "function mapped twice");
            }
        }
        let at = |chip, bit| map.iter().find(|m| (m.chip, m.bit) == (chip, bit));
        assert_eq!(
            at(0, 4).map(|m| m.function),
            Some(PinFn::Button(ButtonId::EStop))
        );
        assert_eq!(
            at(0, 6).map(|m| m.function),
            Some(PinFn::Button(ButtonId::Stop))
        );
        assert_eq!(
            at(0, 8).map(|m| m.function),
            Some(PinFn::Button(ButtonId::F0))
        );
        assert_eq!(at(1, 14).map(|m| m.function), Some(PinFn::DirForward));
        assert_eq!(at(1, 13).map(|m| m.function), Some(PinFn::DirReverse));
        assert!(
            map.iter().all(|m| m.chip == 0 || m.bit >= 8),
            "U6 port 0 unused"
        );
    }

    /// Every bit against the netlist of the v1b schematic (2026-12-29).
    #[test]
    fn v1b_map_matches_the_netlist() {
        use ButtonId as B;
        let map = &LONGFRED_V1B_TCA9555;
        assert_unique(map);
        let at = |chip, bit| {
            map.iter()
                .find(|m| (m.chip, m.bit) == (chip, bit))
                .map(|m| m.function)
        };
        // Net of each U5 pin P00..P17 (`/mcp-buttons/SW_…_IO`).
        let u5 = [
            Some(B::EStop),
            Some(B::F1),
            Some(B::F4),
            Some(B::F7),
            Some(B::F6),
            Some(B::F3),
            Some(B::F0),
            Some(B::Extra(9)),
            Some(B::F8),
            Some(B::F5),
            Some(B::F2),
            Some(B::Menu),
            Some(B::Shift2),
            Some(B::Shift1),
            Some(B::Stop),
            None,
        ];
        for (bit, id) in (0u8..).zip(u5) {
            assert_eq!(at(0, bit), id.map(PinFn::Button), "U5 bit {bit}");
        }
        // Joystick: U6 bit behind each J6 pad, contacts as the handset is held.
        for (pad, bit) in [(5, 8), (1, 9), (2, 10), (3, 11), (6, 12)] {
            let contact = J6_CONTACTS.iter().find(|c| c.0 == pad).map(|c| c.1);
            assert_eq!(at(1, bit), contact.map(PinFn::Button), "J6 pad {pad}");
        }
        assert_eq!(at(1, 13), Some(PinFn::DirForward));
        assert_eq!(at(1, 14), Some(PinFn::DirReverse));
        assert!((0..8).all(|bit| at(1, bit).is_none()), "U6 port 0 unused");
        assert_eq!(crate::input::tca9555::common_pin(map, 1), None);
    }

    #[test]
    fn f9_ignores_the_shifts_and_repeats() {
        let mut surface = LongFredSurface::new(&TEST_BOARD);
        let mut events = std::vec::Vec::new();
        for (id, pressed) in [
            (ButtonId::Extra(9), true),
            // Reported again after an I²C outage.
            (ButtonId::Extra(9), true),
            (ButtonId::Extra(9), false),
            (ButtonId::Extra(9), false),
            (ButtonId::Shift2, true),
            (ButtonId::Extra(9), true),
        ] {
            surface.on_button(id, pressed, &mut |ev| events.push(ev));
        }
        assert_eq!(
            events,
            [
                InputEvent::FnPress(9),
                InputEvent::FnRelease(9),
                InputEvent::FnPress(9),
            ]
        );
    }

    #[test]
    fn joystick_push_is_ok_and_the_menu_button_is_menu() {
        static BOARD: VariantDescriptor = VariantDescriptor {
            id: "test",
            name: "test",
            mcu: "test",
            display: None,
            has_expanders: true,
            has_encoder: true,
            has_keypad: false,
            has_pot: false,
            auto_pair_when_unconfigured: false,
            encoder_detent_steps: crate::input::quadrature::DETENT_STEPS,
        };
        let mut surface = LongFredSurface::new(&BOARD);
        let mut events = std::vec::Vec::new();
        for id in [ButtonId::JoyMenu, ButtonId::Menu] {
            for pressed in [true, false] {
                surface.on_button(id, pressed, &mut |ev| events.push(ev));
            }
        }
        assert_eq!(events, [InputEvent::Ok, InputEvent::Menu]);
    }

    static TEST_BOARD: VariantDescriptor = VariantDescriptor {
        id: "test",
        name: "test",
        mcu: "test",
        display: None,
        has_expanders: true,
        has_encoder: true,
        has_keypad: false,
        has_pot: false,
        auto_pair_when_unconfigured: false,
        encoder_detent_steps: crate::input::quadrature::DETENT_STEPS,
    };

    const FN_BUTTONS: [ButtonId; 9] = [
        ButtonId::F0,
        ButtonId::F1,
        ButtonId::F2,
        ButtonId::F3,
        ButtonId::F4,
        ButtonId::F5,
        ButtonId::F6,
        ButtonId::F7,
        ButtonId::F8,
    ];

    /// Feed raw button edges as `(button, pressed)`; the resulting events.
    fn raw(surface: &mut LongFredSurface, edges: &[(ButtonId, bool)]) -> std::vec::Vec<InputEvent> {
        let mut events = std::vec::Vec::new();
        for &(id, pressed) in edges {
            surface.on_raw(
                RawEvent::Button(id, pressed),
                Instant::from_millis(0),
                &mut |ev| events.push(ev),
            );
        }
        events
    }

    /// The table of the shift-functions plan: DCC function per key and layer.
    const FN_TABLE: [[u8; 3]; 9] = [
        [0, 9, 18],
        [1, 10, 19],
        [2, 11, 20],
        [3, 12, 21],
        [4, 13, 22],
        [5, 14, 23],
        [6, 15, 24],
        [7, 16, 25],
        [8, 17, 26],
    ];

    #[test]
    fn every_key_and_layer_gives_its_function() {
        for (key, id) in FN_BUTTONS.into_iter().enumerate() {
            let layers: [&[ButtonId]; 3] = [&[], &[ButtonId::Shift1], &[ButtonId::Shift2]];
            for (layer, shifts) in layers.into_iter().enumerate() {
                let n = FN_TABLE[key][layer];
                let mut surface = LongFredSurface::new(&TEST_BOARD);
                let mut edges: std::vec::Vec<_> = shifts.iter().map(|&s| (s, true)).collect();
                edges.extend([(id, true), (id, false)]);
                edges.extend(shifts.iter().map(|&s| (s, false)));
                let events = raw(&mut surface, &edges);
                let fn_events: std::vec::Vec<_> = events
                    .into_iter()
                    .filter(|e| matches!(e, InputEvent::FnPress(_) | InputEvent::FnRelease(_)))
                    .collect();
                assert_eq!(
                    fn_events,
                    [InputEvent::FnPress(n), InputEvent::FnRelease(n)],
                    "F{key} layer {layer}"
                );
            }
        }
    }

    #[test]
    fn shift2_wins_when_both_shifts_are_down() {
        let mut surface = LongFredSurface::new(&TEST_BOARD);
        let events = raw(
            &mut surface,
            &[
                (ButtonId::Shift1, true),
                (ButtonId::Shift2, true),
                (ButtonId::F3, true),
                (ButtonId::F3, false),
            ],
        );
        assert_eq!(
            events,
            [
                InputEvent::CaseToggle,
                InputEvent::FnPress(21),
                InputEvent::FnRelease(21)
            ]
        );
    }

    /// Shift let go before the key: the release still carries the number of
    /// the press, in each layer.
    #[test]
    fn release_repeats_the_press_when_the_shift_goes_first() {
        for (shift, n) in [(ButtonId::Shift1, 11), (ButtonId::Shift2, 20)] {
            let mut surface = LongFredSurface::new(&TEST_BOARD);
            let events = raw(
                &mut surface,
                &[
                    (shift, true),
                    (ButtonId::F2, true),
                    (shift, false),
                    (ButtonId::F2, false),
                ],
            );
            let fns: std::vec::Vec<_> = events
                .into_iter()
                .filter(|e| !matches!(e, InputEvent::CaseToggle))
                .collect();
            assert_eq!(fns, [InputEvent::FnPress(n), InputEvent::FnRelease(n)]);
        }
    }

    /// A shift pressed while the key is held changes nothing for that key.
    #[test]
    fn shift_pressed_while_the_key_is_held_changes_nothing() {
        for shift in [ButtonId::Shift1, ButtonId::Shift2] {
            let mut surface = LongFredSurface::new(&TEST_BOARD);
            let events = raw(
                &mut surface,
                &[
                    (ButtonId::F2, true),
                    (shift, true),
                    (ButtonId::F2, false),
                    (shift, false),
                ],
            );
            let fns: std::vec::Vec<_> = events
                .into_iter()
                .filter(|e| !matches!(e, InputEvent::CaseToggle))
                .collect();
            assert_eq!(fns, [InputEvent::FnPress(2), InputEvent::FnRelease(2)]);
            // The next press takes the layer of its own moment.
            let events = raw(
                &mut surface,
                &[
                    (shift, true),
                    (ButtonId::F2, true),
                    (ButtonId::F2, false),
                    (shift, false),
                ],
            );
            let fns: std::vec::Vec<_> = events
                .into_iter()
                .filter(|e| !matches!(e, InputEvent::CaseToggle))
                .collect();
            let n = if shift == ButtonId::Shift1 { 11 } else { 20 };
            assert_eq!(fns, [InputEvent::FnPress(n), InputEvent::FnRelease(n)]);
        }
    }

    /// What the expander driver reports when the shift is let go during an
    /// I²C outage and the key is still held.
    #[test]
    fn a_held_key_reported_again_does_not_press_twice() {
        let mut surface = LongFredSurface::new(&TEST_BOARD);
        let events = raw(
            &mut surface,
            &[
                (ButtonId::Shift2, true),
                (ButtonId::F0, true),
                (ButtonId::Shift2, false),
                (ButtonId::F0, true),
                (ButtonId::F0, false),
                (ButtonId::F0, true),
            ],
        );
        assert_eq!(
            events,
            [
                InputEvent::FnPress(18),
                InputEvent::FnRelease(18),
                InputEvent::FnPress(0)
            ]
        );
    }

    #[test]
    fn release_without_a_press_is_ignored() {
        let mut surface = LongFredSurface::new(&TEST_BOARD);
        assert!(raw(&mut surface, &[(ButtonId::F4, false)]).is_empty());
    }

    fn joystick(map: &[PinMap]) -> std::vec::Vec<(u8, PinFn)> {
        let mut v: std::vec::Vec<_> = map
            .iter()
            .filter(|m| m.chip == 1 && (8..=12).contains(&m.bit))
            .map(|m| (m.bit, m.function))
            .collect();
        v.sort_by_key(|e| e.0);
        v
    }

    fn assert_unique(map: &[PinMap]) {
        for (i, a) in map.iter().enumerate() {
            for b in &map[i + 1..] {
                assert!((a.chip, a.bit) != (b.chip, b.bit), "pin used twice");
                assert!(a.function != b.function, "function mapped twice");
            }
        }
    }

    /// The table verified on the rev1 hardware (all five contacts).
    #[test]
    fn v1a_rev1_joystick_common() {
        let map = &LONGFRED_V1A_REV1_TCA9555;
        assert_unique(map);
        assert_eq!(crate::input::tca9555::common_pin(map, 1), Some(9));
        assert_eq!(crate::input::tca9555::common_pin(map, 0), None);
        assert_eq!(
            joystick(map),
            [
                (8, PinFn::Button(ButtonId::JoyMenu)),
                (9, PinFn::Common(ButtonId::JoyRight)),
                (10, PinFn::Button(ButtonId::JoyUp)),
                (11, PinFn::Button(ButtonId::JoyDown)),
                (12, PinFn::Button(ButtonId::JoyLeft)),
            ]
        );
        assert_eq!(map[..14], LONGFRED_TCA9555[..14], "U5 unchanged");
        assert_eq!(map[19..], LONGFRED_TCA9555[19..], "lever unchanged");
    }

    /// Corrected footprint: no common pin, each contact on its own net.
    #[test]
    fn v1a_rev2_joystick_direct() {
        let map = &LONGFRED_V1A_REV2_TCA9555;
        assert_unique(map);
        assert_eq!(crate::input::tca9555::common_pin(map, 1), None);
        assert_eq!(
            joystick(map),
            [
                (8, PinFn::Button(ButtonId::JoyLeft)),
                (9, PinFn::Button(ButtonId::JoyRight)),
                (10, PinFn::Button(ButtonId::JoyDown)),
                (11, PinFn::Button(ButtonId::JoyUp)),
                (12, PinFn::Button(ButtonId::JoyMenu)),
            ]
        );
        assert_eq!(map[..14], LONGFRED_TCA9555[..14], "U5 unchanged");
        assert_eq!(map[19..], LONGFRED_TCA9555[19..], "lever unchanged");
    }
}
