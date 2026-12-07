//! MarkWTech / WiTcontroller-style ControlSurface.
//!
//! Hardware: 3×4 keypad matrix, extra tact cluster, KY-040 encoder, OLED 128×64
//! (SSD1309), no MCP expanders. Programming chord: Star (`*`) + Stop held for 8 s.
//!
//! The GPIO numbers and the drivers stay in the ESP crate; this module is the
//! part that does not depend on the chip, so the Linux emulator can use it.

use embassy_time::Instant;

use crate::board::ControlSurface;
use crate::board::chord::{ChordDetector, PROGRAMMING_CHORD_MS};
use crate::board::descriptor::{LAYOUT_128X64, VariantDescriptor};
use crate::board::raw::{AnalogId, ButtonId, RawEvent, SwitchId};
use crate::input::{InputEvent, NavDir};

/// Layout (row, col) → digit / star / hash:
/// ```text
///     C0   C1   C2
/// R0   1    2    3
/// R1   4    5    6
/// R2   7    8    9
/// R3   *    0    #
/// ```
pub const KEYPAD_MAP: [[ButtonId; 3]; 4] = [
    [
        ButtonId::KeypadDigit(1),
        ButtonId::KeypadDigit(2),
        ButtonId::KeypadDigit(3),
    ],
    [
        ButtonId::KeypadDigit(4),
        ButtonId::KeypadDigit(5),
        ButtonId::KeypadDigit(6),
    ],
    [
        ButtonId::KeypadDigit(7),
        ButtonId::KeypadDigit(8),
        ButtonId::KeypadDigit(9),
    ],
    [ButtonId::Star, ButtonId::KeypadDigit(0), ButtonId::Hash],
];

pub const EXTRA_BUTTON_MAP: [ButtonId; 5] = [
    ButtonId::JoyLeft,
    ButtonId::Stop,
    ButtonId::JoyRight,
    ButtonId::Back,
    ButtonId::Menu,
];
/// Silkscreen names matching `docs/hardware/markwtech/` (same order as [`EXTRA_BUTTON_PINS`]).
pub const EXTRA_BUTTON_NAMES: [&str; 5] = ["Menu left", "Stop", "Menu right", "Back", "Menu"];

const VARIANT_ID: &str = "markwtech-v1.1";
const VARIANT_NAME: &str = "MarkWTech v1.1 (TinyC6)";

pub const DESCRIPTOR: VariantDescriptor = VariantDescriptor {
    id: VARIANT_ID,
    name: VARIANT_NAME,
    mcu: "esp32c6",
    display: Some(LAYOUT_128X64),
    has_expanders: false,
    has_encoder: true,
    has_keypad: true,
    has_pot: false,
    auto_pair_when_unconfigured: false,
    encoder_detent_steps: crate::input::quadrature::DETENT_STEPS,
};

/// Maps MarkWTech raw events to domain `InputEvent`s.
pub struct MarkwtechSurface {
    star: bool,
    stop: bool,
    chord: ChordDetector,
}

impl MarkwtechSurface {
    pub const fn new() -> Self {
        Self {
            star: false,
            stop: false,
            chord: ChordDetector::new(),
        }
    }

    fn on_button(&mut self, id: ButtonId, pressed: bool, out: &mut dyn FnMut(InputEvent)) {
        match id {
            ButtonId::Stop | ButtonId::EStop => {
                self.stop = pressed;
                if pressed {
                    out(InputEvent::EStop);
                }
            }
            ButtonId::Star => {
                self.star = pressed;
                if pressed {
                    // Surface emits Digit('*'); NavProfile / shell maps throttle * → MenuEnter.
                    out(InputEvent::Digit('*'));
                }
            }
            ButtonId::Hash if pressed => out(InputEvent::Digit('#')),
            ButtonId::KeypadDigit(d) if pressed && d <= 9 => {
                out(InputEvent::Digit((b'0' + d) as char));
            }
            ButtonId::JoyLeft if pressed => out(InputEvent::Nav(NavDir::Left)),
            ButtonId::JoyRight if pressed => out(InputEvent::Nav(NavDir::Right)),
            ButtonId::Back if pressed => out(InputEvent::Back),
            ButtonId::Extra(n) => {
                if pressed {
                    out(InputEvent::FnPress(n));
                } else {
                    out(InputEvent::FnRelease(n));
                }
            }
            ButtonId::EncoderButton if pressed => out(InputEvent::EncoderButton),
            ButtonId::Menu if pressed => out(InputEvent::Menu),
            ButtonId::F0
            | ButtonId::F1
            | ButtonId::F2
            | ButtonId::F3
            | ButtonId::F4
            | ButtonId::F5
            | ButtonId::F6
            | ButtonId::F7
            | ButtonId::F8 => {
                let key = match id {
                    ButtonId::F0 => 0,
                    ButtonId::F1 => 1,
                    ButtonId::F2 => 2,
                    ButtonId::F3 => 3,
                    ButtonId::F4 => 4,
                    ButtonId::F5 => 5,
                    ButtonId::F6 => 6,
                    ButtonId::F7 => 7,
                    ButtonId::F8 => 8,
                    _ => return,
                };
                if pressed {
                    out(InputEvent::FnPress(key));
                } else {
                    out(InputEvent::FnRelease(key));
                }
            }
            _ => {}
        }
    }

    fn maybe_chord(&mut self, now: Instant, out: &mut dyn FnMut(InputEvent)) {
        let now_ms = now.as_millis();
        if self
            .chord
            .update(self.star, self.stop, now_ms, PROGRAMMING_CHORD_MS)
        {
            out(InputEvent::EnterProgrammingMode);
        }
    }
}

impl Default for MarkwtechSurface {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlSurface for MarkwtechSurface {
    fn descriptor(&self) -> &'static VariantDescriptor {
        &DESCRIPTOR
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
                let speed = ((u32::from(value) * 126) / 4095).min(126) as u8;
                out(InputEvent::SpeedAbsolute(speed));
            }
            RawEvent::Analog(AnalogId::Battery, _) => {}
            RawEvent::Switch(SwitchId::Direction, v) => {
                let dir = if v != 0 {
                    longfred_proto::model::Direction::Forward
                } else {
                    longfred_proto::model::Direction::Reverse
                };
                out(InputEvent::DirectionSet(dir));
            }
            RawEvent::Switch(SwitchId::Loco(slot), v) => {
                // Throttle slots are 1-indexed; ignore stray slot 0 events.
                if slot >= 1 {
                    out(InputEvent::LocoSlot(slot, v != 0));
                }
            }
        }
        self.maybe_chord(now, out);
    }

    fn tick(&mut self, now: Instant, out: &mut dyn FnMut(InputEvent)) {
        self.maybe_chord(now, out);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use super::*;

    fn press(surface: &mut MarkwtechSurface, id: ButtonId, now_ms: u64) -> Vec<InputEvent> {
        let mut out = Vec::new();
        surface.on_raw(
            RawEvent::Button(id, true),
            Instant::from_millis(now_ms),
            &mut |e| out.push(e),
        );
        out
    }

    fn release(surface: &mut MarkwtechSurface, id: ButtonId, now_ms: u64) -> Vec<InputEvent> {
        let mut out = Vec::new();
        surface.on_raw(
            RawEvent::Button(id, false),
            Instant::from_millis(now_ms),
            &mut |e| out.push(e),
        );
        out
    }

    /// What each button of the board emits on press. Pinned before the
    /// surface moved out of the ESP crate and used by the Linux emulator.
    #[test]
    fn every_button_emits_what_the_board_documents() {
        let mut s = MarkwtechSurface::new();
        for d in 0..=9u8 {
            let want = InputEvent::Digit((b'0' + d) as char);
            assert_eq!(press(&mut s, ButtonId::KeypadDigit(d), 0), [want]);
            assert!(release(&mut s, ButtonId::KeypadDigit(d), 0).is_empty());
        }
        assert_eq!(press(&mut s, ButtonId::Star, 0), [InputEvent::Digit('*')]);
        assert!(release(&mut s, ButtonId::Star, 0).is_empty());
        assert_eq!(press(&mut s, ButtonId::Hash, 0), [InputEvent::Digit('#')]);
        assert_eq!(
            press(&mut s, ButtonId::JoyLeft, 0),
            [InputEvent::Nav(NavDir::Left)]
        );
        assert_eq!(
            press(&mut s, ButtonId::JoyRight, 0),
            [InputEvent::Nav(NavDir::Right)]
        );
        assert_eq!(press(&mut s, ButtonId::Stop, 0), [InputEvent::EStop]);
        assert!(release(&mut s, ButtonId::Stop, 0).is_empty());
        assert_eq!(press(&mut s, ButtonId::Back, 0), [InputEvent::Back]);
        assert_eq!(press(&mut s, ButtonId::Menu, 0), [InputEvent::Menu]);
        assert_eq!(
            press(&mut s, ButtonId::EncoderButton, 0),
            [InputEvent::EncoderButton]
        );
        // Releases of the plain buttons say nothing.
        for id in [
            ButtonId::Hash,
            ButtonId::JoyLeft,
            ButtonId::JoyRight,
            ButtonId::Back,
            ButtonId::Menu,
            ButtonId::EncoderButton,
        ] {
            assert!(release(&mut s, id, 0).is_empty(), "{id:?}");
        }
    }

    #[test]
    fn the_encoder_turns_both_ways_and_the_keypad_map_is_the_silkscreen() {
        let mut s = MarkwtechSurface::new();
        let mut out = Vec::new();
        s.on_raw(RawEvent::Encoder(1), Instant::from_millis(0), &mut |e| {
            out.push(e);
        });
        s.on_raw(RawEvent::Encoder(-1), Instant::from_millis(0), &mut |e| {
            out.push(e);
        });
        assert_eq!(
            out,
            [
                InputEvent::EncoderClockwise,
                InputEvent::EncoderCounterClockwise
            ]
        );
        assert_eq!(KEYPAD_MAP[3][0], ButtonId::Star);
        assert_eq!(KEYPAD_MAP[3][1], ButtonId::KeypadDigit(0));
        assert_eq!(KEYPAD_MAP[3][2], ButtonId::Hash);
        assert_eq!(KEYPAD_MAP[0][0], ButtonId::KeypadDigit(1));
        assert_eq!(KEYPAD_MAP[2][2], ButtonId::KeypadDigit(9));
        assert_eq!(
            EXTRA_BUTTON_NAMES,
            ["Menu left", "Stop", "Menu right", "Back", "Menu"]
        );
    }

    #[test]
    fn star_and_stop_held_for_eight_seconds_enter_programming_mode() {
        let mut s = MarkwtechSurface::new();
        let _ = press(&mut s, ButtonId::Star, 0);
        let _ = press(&mut s, ButtonId::Stop, 100);
        let mut out = Vec::new();
        s.tick(Instant::from_millis(7_000), &mut |e| out.push(e));
        assert!(out.is_empty(), "not yet");
        s.tick(Instant::from_millis(8_200), &mut |e| out.push(e));
        assert_eq!(out, [InputEvent::EnterProgrammingMode]);
    }

    #[test]
    fn a_short_chord_does_nothing() {
        let mut s = MarkwtechSurface::new();
        let _ = press(&mut s, ButtonId::Star, 0);
        let _ = press(&mut s, ButtonId::Stop, 0);
        let _ = release(&mut s, ButtonId::Star, 3_000);
        let mut out = Vec::new();
        s.tick(Instant::from_millis(9_000), &mut |e| out.push(e));
        assert!(out.is_empty());
    }

    #[test]
    fn the_descriptor_says_no_expanders_no_lever_and_a_keypad() {
        let s = MarkwtechSurface::new();
        let d = s.descriptor();
        assert!(!d.has_expanders && d.has_encoder && d.has_keypad && !d.has_pot);
        assert_eq!(d.display.map(|g| (g.width, g.height)), Some((128, 64)));
    }
}
