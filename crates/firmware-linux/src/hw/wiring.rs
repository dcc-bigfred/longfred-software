//! How the contacts of the v1a board connect the pins of the two expanders.
//!
//! Written from the schematic and the J6 datasheet, not from the firmware's
//! pin maps (`LONGFRED_*_TCA9555`): the test that runs the real expander
//! driver over this model would otherwise check a map against itself.
//!
//! Every contact joins two nets. A net reads low when it is connected to GND
//! or to a pin an expander drives low; everything else is held high by the
//! pull-ups. That is enough for the J6 common probe of rev1: with the common
//! driven low, a closed contact pulls its own pad low through the common.

use crate::controls::{Control, Lever};

/// Which copy of the PCB is modelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revision {
    /// First batch: the J6 footprint is mirrored (pin k on pad 7 - k).
    Rev1,
    /// Corrected footprint (pin k on pad k).
    Rev2,
}

/// A net of the board.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Net {
    Gnd,
    /// Expander 0 (U5) or 1 (U6), pin 0..=15 (`P00..P07` = 0..7, `P10..P17` = 8..15).
    Pin(u8, u8),
}

const NETS: usize = 1 + 2 * 16;

impl Net {
    const fn index(self) -> usize {
        match self {
            Self::Gnd => 0,
            Self::Pin(chip, bit) => 1 + chip as usize * 16 + bit as usize,
        }
    }
}

/// What closes a contact.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Switch {
    Button(Control),
    Lever(Lever),
}

#[derive(Clone, Copy)]
struct Contact {
    a: Net,
    b: Net,
    closed_by: Switch,
}

/// U5 (`0x20`): buttons to GND.
const U5_BUTTONS: [(u8, Control); 14] = [
    (0, Control::F(7)),
    (1, Control::F(8)),
    (2, Control::Shift1),
    (3, Control::Shift2),
    (4, Control::EStop),
    (5, Control::Menu),
    (6, Control::Back),
    (8, Control::F(0)),
    (9, Control::F(1)),
    (10, Control::F(2)),
    (11, Control::F(3)),
    (12, Control::F(4)),
    (13, Control::F(5)),
    (14, Control::F(6)),
];

/// U6 (`0x21`): lever contacts to GND (`/DIR_REV` P15, `/DIR_FWD` P16).
const LEVER_REVERSE: u8 = 13;
const LEVER_FORWARD: u8 = 14;

/// J6 (SHOU HAN 10x10x9-6P): datasheet pin 4 is the common; the others are
/// the direction they close towards as the handset is held.
const J6_COMMON: u8 = 4;
const J6_CONTACTS: [(u8, Control); 5] = [
    (1, Control::Left),
    (2, Control::Down),
    (3, Control::Right),
    (5, Control::Up),
    (6, Control::Push),
];

/// Net behind a J6 pad (`/JOY_*` on U6.P10..P14); pad 4 is GND.
const fn pad_net(pad: u8) -> Net {
    match pad {
        1 => Net::Pin(1, 8),
        3 => Net::Pin(1, 9),
        2 => Net::Pin(1, 10),
        5 => Net::Pin(1, 11),
        6 => Net::Pin(1, 12),
        _ => Net::Gnd,
    }
}

/// Root of the net `i` belongs to (union-find with path halving).
fn find(parent: &mut [usize; NETS], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

const CONTACTS: usize = U5_BUTTONS.len() + 2 + J6_CONTACTS.len();

pub struct Wiring {
    contacts: [Contact; CONTACTS],
    /// Buttons held down.
    held: Vec<Control>,
    lever: Lever,
}

impl Wiring {
    pub fn new(revision: Revision) -> Self {
        let pad_of_pin = |pin: u8| match revision {
            Revision::Rev1 => 7 - pin,
            Revision::Rev2 => pin,
        };
        let placeholder = Contact {
            a: Net::Gnd,
            b: Net::Gnd,
            closed_by: Switch::Lever(Lever::Middle),
        };
        let mut contacts = [placeholder; CONTACTS];
        let mut n = 0;
        let mut add = |a, b, closed_by| {
            contacts[n] = Contact { a, b, closed_by };
            n += 1;
        };
        for (bit, control) in U5_BUTTONS {
            add(Net::Pin(0, bit), Net::Gnd, Switch::Button(control));
        }
        add(
            Net::Pin(1, LEVER_REVERSE),
            Net::Gnd,
            Switch::Lever(Lever::Reverse),
        );
        add(
            Net::Pin(1, LEVER_FORWARD),
            Net::Gnd,
            Switch::Lever(Lever::Forward),
        );
        let common = pad_net(pad_of_pin(J6_COMMON));
        for (pin, control) in J6_CONTACTS {
            add(common, pad_net(pad_of_pin(pin)), Switch::Button(control));
        }
        Self {
            contacts,
            held: Vec::new(),
            lever: Lever::Middle,
        }
    }

    pub fn set(&mut self, control: Control, pressed: bool) {
        self.held.retain(|c| *c != control);
        if pressed {
            self.held.push(control);
        }
    }

    pub fn set_lever(&mut self, lever: Lever) {
        self.lever = lever;
    }

    pub fn lever(&self) -> Lever {
        self.lever
    }

    fn closed(&self, c: Contact) -> bool {
        match c.closed_by {
            Switch::Button(b) => self.held.contains(&b),
            Switch::Lever(l) => self.lever == l,
        }
    }

    /// Voltage of every expander pin; bit set = high. `drive_low` holds the
    /// pins each expander pulls low.
    pub fn levels(&self, drive_low: [u16; 2]) -> [u16; 2] {
        // Union of nets joined by closed contacts.
        let mut parent: [usize; NETS] = core::array::from_fn(|i| i);
        for c in self.contacts.iter().copied().filter(|&c| self.closed(c)) {
            let (a, b) = (
                find(&mut parent, c.a.index()),
                find(&mut parent, c.b.index()),
            );
            parent[a] = b;
        }
        let mut low = [false; NETS];
        let gnd = find(&mut parent, Net::Gnd.index());
        low[gnd] = true;
        for (chip, pins) in (0u8..).zip(drive_low) {
            for bit in (0..16u8).filter(|b| pins & (1 << b) != 0) {
                let root = find(&mut parent, Net::Pin(chip, bit).index());
                low[root] = true;
            }
        }
        let mut out = [0u16; 2];
        for (chip, word) in (0u8..).zip(out.iter_mut()) {
            for bit in 0..16u8 {
                let root = find(&mut parent, Net::Pin(chip, bit).index());
                if !low[root] {
                    *word |= 1 << bit;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REST: [u16; 2] = [0xFFFF, 0xFFFF];
    const NONE: [u16; 2] = [0, 0];

    fn pressed(rev: Revision, control: Control, drive_low: [u16; 2]) -> [u16; 2] {
        let mut w = Wiring::new(rev);
        w.set(control, true);
        w.levels(drive_low)
    }

    /// Every pin that reads low, as `(chip, pin)` in ascending order.
    fn low_pins(levels: [u16; 2]) -> Vec<(usize, u8)> {
        (0..2)
            .flat_map(|c| (0..16u8).map(move |b| (c, b)))
            .filter(|&(c, b)| levels[c] & (1 << b) == 0)
            .collect()
    }

    #[test]
    fn everything_is_pulled_up_at_rest() {
        for rev in [Revision::Rev1, Revision::Rev2] {
            assert_eq!(Wiring::new(rev).levels(NONE), REST);
        }
    }

    #[test]
    fn driving_a_pin_with_nothing_pressed_pulls_only_that_pin() {
        for rev in [Revision::Rev1, Revision::Rev2] {
            for bit in 0..16u8 {
                let levels = Wiring::new(rev).levels([1 << bit, 0]);
                assert_eq!(low_pins(levels), [(0, bit)], "{rev:?} P{bit}");
            }
        }
    }

    #[test]
    fn u5_buttons_pull_their_pin_to_ground() {
        let cases = [
            (Control::F(7), 0),
            (Control::F(8), 1),
            (Control::Shift1, 2),
            (Control::Shift2, 3),
            (Control::EStop, 4),
            (Control::Menu, 5),
            (Control::Back, 6),
            (Control::F(0), 8),
            (Control::F(6), 14),
        ];
        for (control, bit) in cases {
            let levels = pressed(Revision::Rev2, control, NONE);
            assert_eq!(low_pins(levels), [(0, bit)], "{control:?}");
        }
    }

    #[test]
    fn lever_contacts_are_on_u6_p15_and_p16() {
        for (lever, bit) in [(Lever::Reverse, 13), (Lever::Forward, 14)] {
            let mut w = Wiring::new(Revision::Rev1);
            w.set_lever(lever);
            assert_eq!(low_pins(w.levels(NONE)), [(1, bit)]);
        }
        let mut w = Wiring::new(Revision::Rev1);
        w.set_lever(Lever::Middle);
        assert_eq!(w.levels(NONE), REST, "centre closes nothing");
    }

    /// Rev2: each J6 contact is on its own pad (pad 4 is the common, GND).
    #[test]
    fn rev2_joystick_contacts_pull_their_own_pin_low() {
        // Pad 1 -> P10 ... as in the plan: 1 -> 8, 3 -> 9, 2 -> 10, 5 -> 11, 6 -> 12.
        let cases = [
            (Control::Left, 8),
            (Control::Right, 9),
            (Control::Down, 10),
            (Control::Up, 11),
            (Control::Push, 12),
        ];
        for (control, bit) in cases {
            let levels = pressed(Revision::Rev2, control, NONE);
            assert_eq!(low_pins(levels), [(1, bit)], "{control:?}");
        }
    }

    /// Rev1: the common is on pad 3 (U6.P11) and the right contact on the GND
    /// pad. At rest and without a drive only the right contact is visible.
    #[test]
    fn rev1_joystick_reads_through_the_common() {
        let right = pressed(Revision::Rev1, Control::Right, NONE);
        assert_eq!(low_pins(right), [(1, 9)], "right: common straight to GND");
        // Without the common driven, the other contacts join two floating pins.
        for control in [Control::Left, Control::Down, Control::Up, Control::Push] {
            assert_eq!(
                pressed(Revision::Rev1, control, NONE),
                REST,
                "{control:?} is invisible until the common is driven"
            );
        }
        // Driving the common (U6.P11) low: the closed contact pulls its pad.
        let drive = [0, 1 << 9];
        let cases = [
            (Control::Push, 8),
            (Control::Up, 10),
            (Control::Down, 11),
            (Control::Left, 12),
        ];
        for (control, bit) in cases {
            let levels = pressed(Revision::Rev1, control, drive);
            let mut expected = [(1, 9), (1, bit)];
            expected.sort_unstable();
            assert_eq!(low_pins(levels), expected, "{control:?}");
        }
    }

    #[test]
    fn a_released_button_lets_go() {
        let mut w = Wiring::new(Revision::Rev2);
        w.set(Control::F(3), true);
        w.set(Control::F(3), false);
        assert_eq!(w.levels(NONE), REST);
    }
}
