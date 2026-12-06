//! The physical controls of the handset and the one API that moves them.
//!
//! The window and the script both call [`Controls`]; it turns a press into a
//! closed contact on the board ([`crate::hw`]) or a level on an MCU pin, and
//! the real drivers of `longfred-app` read it from there.

use std::sync::Mutex;

use longfred_app::board::raw::{ButtonId, RAW_CHANNEL, RawEvent};

use crate::hw::Hw;

/// A push button or switch contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// F0..=F8.
    F(u8),
    Up,
    Down,
    Left,
    Right,
    /// Joystick push.
    Push,
    Menu,
    Back,
    /// Wired to its own MCU pin and to U5.P04.
    EStop,
    Shift1,
    Shift2,
    /// Encoder push: MCU pin GPIO0, also the deep-sleep wake line.
    EncoderButton,
    /// MarkWTech keypad digit 0..=9.
    Key(u8),
    /// MarkWTech keypad `*`.
    Star,
    /// MarkWTech keypad `#`.
    Hash,
}

/// Highest function key of the v1a keypad.
const LAST_F: u8 = 8;

impl Control {
    /// Script name.
    pub fn parse(name: &str) -> Option<Self> {
        let named = match name {
            "up" => Self::Up,
            "down" => Self::Down,
            "left" => Self::Left,
            "right" => Self::Right,
            "push" => Self::Push,
            "menu" => Self::Menu,
            "back" => Self::Back,
            // MarkWTech: its Stop is the EStop contact.
            "estop" | "stop" => Self::EStop,
            "shift1" => Self::Shift1,
            "shift2" => Self::Shift2,
            "encoder" => Self::EncoderButton,
            // Not `*` and `#`: `#` starts a comment in a script.
            "star" => Self::Star,
            "hash" => Self::Hash,
            _ => {
                if let Some(n) = name.strip_prefix('f') {
                    let n: u8 = n.parse().ok()?;
                    return (n <= LAST_F).then_some(Self::F(n));
                }
                let n: u8 = name.parse().ok()?;
                return (n <= 9).then_some(Self::Key(n));
            }
        };
        Some(named)
    }

    /// Bit in the held-set.
    pub const fn bit(self) -> u64 {
        1 << match self {
            Self::F(n) => n as u32,
            Self::Up => 9,
            Self::Down => 10,
            Self::Left => 11,
            Self::Right => 12,
            Self::Push => 13,
            Self::Menu => 14,
            Self::Back => 15,
            Self::EStop => 16,
            Self::Shift1 => 17,
            Self::Shift2 => 18,
            Self::EncoderButton => 19,
            Self::Key(n) => 20 + n as u32,
            Self::Star => 30,
            Self::Hash => 31,
        }
    }

    /// Every control, to release them all.
    pub fn all() -> impl Iterator<Item = Self> {
        (0..=LAST_F)
            .map(Self::F)
            .chain([
                Self::Up,
                Self::Down,
                Self::Left,
                Self::Right,
                Self::Push,
                Self::Menu,
                Self::Back,
                Self::EStop,
                Self::Shift1,
                Self::Shift2,
                Self::EncoderButton,
                Self::Star,
                Self::Hash,
            ])
            .chain((0..=9).map(Self::Key))
    }
}

/// Position of the three-position direction lever.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lever {
    Reverse,
    Middle,
    Forward,
}

impl Lever {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "rev" => Some(Self::Reverse),
            "mid" => Some(Self::Middle),
            "fwd" => Some(Self::Forward),
            _ => None,
        }
    }
}

/// Who holds a control. A control is down while any of them holds it, so a
/// key and the mouse on the same button let go together, and a latch (right
/// click) holds it until it is clicked again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Key,
    Mouse,
    Script,
    Latch,
}

const SOURCES: usize = 4;

#[derive(Default)]
struct State {
    /// Held controls, per [`Source`].
    held: [u64; SOURCES],
    /// Detents the knob has been turned, clockwise positive.
    knob: i32,
}

impl State {
    fn down(&self) -> u64 {
        self.held.iter().fold(0, |all, mask| all | mask)
    }
}

/// Detents in one turn of the knob (EC11).
pub const DETENTS_PER_TURN: i32 = 30;

pub struct Controls {
    hw: &'static Hw,
    /// Buttons wired straight to MCU pins (no expander): they reach the
    /// board as raw events, as the ESP image's own pin drivers send them.
    direct: bool,
    state: Mutex<State>,
}

/// The raw button a MarkWTech control is wired to.
const fn direct_button(control: Control) -> Option<ButtonId> {
    Some(match control {
        Control::Key(n) => ButtonId::KeypadDigit(n),
        Control::Star => ButtonId::Star,
        Control::Hash => ButtonId::Hash,
        Control::Left => ButtonId::JoyLeft,
        Control::Right => ButtonId::JoyRight,
        Control::EStop => ButtonId::Stop,
        Control::Back => ButtonId::Back,
        Control::Menu => ButtonId::Menu,
        _ => return None,
    })
}

impl Controls {
    pub const fn new(hw: &'static Hw, direct: bool) -> Self {
        Self {
            hw,
            direct,
            state: Mutex::new(State {
                held: [0; SOURCES],
                knob: 0,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Press or release `control` for a script.
    pub fn set(&self, control: Control, pressed: bool) {
        self.set_from(Source::Script, control, pressed);
    }

    /// Press or release `control` on behalf of `source`. The contact opens
    /// only when no source holds the control any more.
    pub fn set_from(&self, source: Source, control: Control, pressed: bool) {
        let mut state = self.state();
        let before = state.down();
        let mask = &mut state.held[source as usize];
        if pressed {
            *mask |= control.bit();
        } else {
            *mask &= !control.bit();
        }
        let after = state.down();
        self.apply(control, before, after);
    }

    /// Hold a control until it is latched off (right click).
    pub fn toggle_latch(&self, control: Control) {
        let latched = self.is_latched(control);
        self.set_from(Source::Latch, control, !latched);
    }

    fn apply(&self, control: Control, before: u64, after: u64) {
        let (was, is) = (before & control.bit() != 0, after & control.bit() != 0);
        if was == is {
            return;
        }
        match control {
            Control::EncoderButton => self.hw.encoder_button.set(!is),
            _ if self.direct => {
                if let Some(id) = direct_button(control) {
                    let _ = RAW_CHANNEL.try_send(RawEvent::Button(id, is));
                }
            }
            Control::EStop => {
                self.hw.estop.set(!is);
                self.hw.set_contact(control, is);
            }
            _ => self.hw.set_contact(control, is),
        }
    }

    /// Whether the contact of `control` is closed.
    pub fn is_pressed(&self, control: Control) -> bool {
        self.state().down() & control.bit() != 0
    }

    /// Whether `control` is held by a latch.
    pub fn is_latched(&self, control: Control) -> bool {
        self.state().held[Source::Latch as usize] & control.bit() != 0
    }

    /// Let go of what the keys, the mouse and the script hold (the window
    /// lost focus). Latches stay.
    pub fn release_all(&self) {
        for source in [Source::Key, Source::Mouse, Source::Script] {
            for control in Control::all() {
                self.set_from(source, control, false);
            }
        }
    }

    pub fn lever(&self, position: Lever) {
        self.hw.set_lever(position);
    }

    pub fn usb(&self, plugged: bool) {
        self.hw.set_usb(plugged);
    }

    /// Turn the encoder one detent: positive = clockwise. The driver emits
    /// one event per detent; a full channel drops events exactly as it does
    /// on the handset.
    pub fn turn(&self, direction: i8) {
        let step = i32::from(direction.signum());
        let mut state = self.state();
        state.knob = (state.knob + step).rem_euclid(DETENTS_PER_TURN);
        drop(state);
        let _ = RAW_CHANNEL.try_send(RawEvent::Encoder(direction.signum()));
    }

    /// Detents from the knob's rest position, `0..DETENTS_PER_TURN`.
    pub fn knob(&self) -> i32 {
        self.state().knob
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_buttons() {
        assert_eq!(Control::parse("f0"), Some(Control::F(0)));
        assert_eq!(Control::parse("f8"), Some(Control::F(8)));
        assert_eq!(Control::parse("f9"), None);
        assert_eq!(Control::parse("push"), Some(Control::Push));
        assert_eq!(Control::parse("encoder"), Some(Control::EncoderButton));
        assert_eq!(Control::parse("fire"), None);
        assert_eq!(Control::parse("7"), Some(Control::Key(7)));
        assert_eq!(Control::parse("10"), None);
        assert_eq!(Control::parse("star"), Some(Control::Star));
        assert_eq!(Control::parse("hash"), Some(Control::Hash));
        assert_eq!(Control::parse("stop"), Some(Control::EStop));
    }

    #[test]
    fn every_control_has_its_own_bit() {
        let mut seen = 0u64;
        for c in Control::all() {
            assert_eq!(seen & c.bit(), 0, "{c:?} shares a bit");
            seen |= c.bit();
        }
    }

    fn controls() -> &'static Controls {
        let hw: &'static Hw = Box::leak(Box::new(Hw::new(
            crate::hw::wiring::Revision::Rev1,
            false,
            80,
        )));
        Box::leak(Box::new(Controls::new(hw, false)))
    }

    #[test]
    fn a_control_held_by_two_sources_opens_when_both_let_go() {
        let c = controls();
        c.set_from(Source::Key, Control::F(1), true);
        c.set_from(Source::Mouse, Control::F(1), true);
        c.set_from(Source::Key, Control::F(1), false);
        assert!(c.is_pressed(Control::F(1)), "the mouse still holds it");
        c.set_from(Source::Mouse, Control::F(1), false);
        assert!(!c.is_pressed(Control::F(1)));
    }

    #[test]
    fn a_latch_holds_until_toggled_and_survives_losing_focus() {
        let c = controls();
        c.toggle_latch(Control::Shift1);
        c.set_from(Source::Key, Control::Up, true);
        assert!(c.is_pressed(Control::Shift1) && c.is_latched(Control::Shift1));
        c.release_all();
        assert!(c.is_pressed(Control::Shift1), "latched survives focus loss");
        assert!(!c.is_pressed(Control::Up));
        c.toggle_latch(Control::Shift1);
        assert!(!c.is_pressed(Control::Shift1) && !c.is_latched(Control::Shift1));
    }

    #[test]
    fn the_knob_counts_detents_around_the_turn() {
        let _turn = crate::tests::serial();
        let c = controls();
        c.turn(-1);
        assert_eq!(c.knob(), DETENTS_PER_TURN - 1);
        c.turn(1);
        assert_eq!(c.knob(), 0);
        for _ in 0..DETENTS_PER_TURN + 3 {
            c.turn(1);
        }
        assert_eq!(c.knob(), 3);
        while RAW_CHANNEL.try_receive().is_ok() {}
    }
}
