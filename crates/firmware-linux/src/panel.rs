//! The handset as a picture and as a set of targets.
//!
//! Nothing here knows SDL: the window and `panel <file.png>` both call
//! [`draw`] (in `art.rs`), and the mouse goes through [`Pointer`], which only
//! needs coordinates. The layout is data of the board ([`Layout`]), in units of
//! one OLED pixel, and is scaled when drawn.

#![allow(
    clippy::cast_precision_loss,
    reason = "pixel coordinates and angles are far below 2^23"
)]
#![allow(
    clippy::many_single_char_names,
    reason = "x, y, w, h and r are the usual names for plain geometry"
)]

mod art;

use std::time::{Duration, Instant};

use crate::controls::{Control, Controls, DETENTS_PER_TURN, Lever, Source};
use crate::hw::Hw;
use crate::hw::sgm41511::ChargeLed;
use crate::hw::ssd1306::Glass;

pub use art::{Picture, draw};

/// Degrees the knob turns per detent.
pub const DETENT_DEG: f32 = 360.0 / DETENTS_PER_TURN as f32;

/// The least time a click holds a button. The drivers debounce and poll the
/// contacts, and would miss the few milliseconds of a tap on a touchpad.
const CLICK: Duration = Duration::from_millis(120);

/// How much of the knob's side shows below its face, in radii.
const KNOB_SIDE: f32 = 0.36;

/// Bezel around the glass, in units.
const BEZEL: i32 = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Circle { cx: i32, cy: i32, r: i32 },
    Rect { x: i32, y: i32, w: i32, h: i32 },
}

impl Shape {
    pub fn contains(self, x: f32, y: f32) -> bool {
        match self {
            Self::Circle { cx, cy, r } => {
                let (dx, dy) = (x - cx as f32, y - cy as f32);
                dx * dx + dy * dy <= (r * r) as f32
            }
            Self::Rect { x: rx, y: ry, w, h } => {
                x >= rx as f32 && x < (rx + w) as f32 && y >= ry as f32 && y < (ry + h) as f32
            }
        }
    }

    /// Whether the two shapes share any area (used by the layout tests only).
    #[cfg(test)]
    pub fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (
                Self::Circle {
                    cx: ax,
                    cy: ay,
                    r: ar,
                },
                Self::Circle {
                    cx: bx,
                    cy: by,
                    r: br,
                },
            ) => (ax - bx).pow(2) + (ay - by).pow(2) < (ar + br).pow(2),
            (
                Self::Rect {
                    x: ax,
                    y: ay,
                    w: aw,
                    h: ah,
                },
                Self::Rect {
                    x: bx,
                    y: by,
                    w: bw,
                    h: bh,
                },
            ) => ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah,
            (c @ Self::Circle { .. }, r @ Self::Rect { .. })
            | (r @ Self::Rect { .. }, c @ Self::Circle { .. }) => {
                let (Self::Circle { cx, cy, r: radius }, Self::Rect { x, y, w, h }) = (c, r) else {
                    return false;
                };
                let nx = cx.clamp(x, x + w);
                let ny = cy.clamp(y, y + h);
                (cx - nx).pow(2) + (cy - ny).pow(2) < radius.pow(2)
            }
        }
    }
}

/// What a click on an item does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Control(Control),
    Lever(Lever),
    Knob,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

/// Plastic of a cap or a key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tint {
    Black,
    Red,
    Yellow,
}

/// How an item is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    Oled,
    Knob,
    /// A small round cap; its name is printed below it.
    Cap(Tint),
    /// A square key with its name on it: keypad and the extra tact switches.
    Key(Tint),
    /// The middle of the joystick, with the well the arrows are in.
    Stick,
    Arrow(Arrow),
    LeverZone(Lever),
    Led,
    Lettering,
    Screw,
}

#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub shape: Shape,
    pub look: Look,
    /// `None` for what is only drawn.
    pub hit: Option<Hit>,
    pub label: &'static str,
}

impl Item {
    /// Whether `(x, y)` is on the knurled side of the knob, which shows
    /// below its face.
    fn side_contains(&self, x: f32, y: f32) -> bool {
        match (self.look, self.shape) {
            (Look::Knob, Shape::Circle { r, .. }) => {
                self.shape.contains(x, y - r as f32 * KNOB_SIDE)
            }
            _ => false,
        }
    }
}

/// The front of a board.
#[derive(Debug)]
pub struct Layout {
    /// Size in units.
    pub width: i32,
    pub height: i32,
    pub items: &'static [Item],
}

impl Layout {
    /// What is at `(x, y)` (units).
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.items
            .iter()
            .find(|i| i.hit.is_some() && (i.shape.contains(x, y) || i.side_contains(x, y)))
            .and_then(|i| i.hit)
    }

    /// The knob's centre and radius.
    pub fn knob_shape(&self) -> Option<(i32, i32, i32)> {
        self.items.iter().find_map(|i| match (i.look, i.shape) {
            (Look::Knob, Shape::Circle { cx, cy, r }) => Some((cx, cy, r)),
            _ => None,
        })
    }

    /// Size of the picture at `scale`.
    pub fn size(&self, scale: u32) -> (u32, u32) {
        let s = i32::try_from(scale).unwrap_or(1);
        (dim(self.width * s), dim(self.height * s))
    }

    /// The largest scale up to `wanted` at which the picture fits `area`
    /// (pixels), and at least 1.
    pub fn fit(&self, wanted: u32, area: (u32, u32)) -> u32 {
        (1..=wanted.max(1))
            .rev()
            .find(|&s| {
                let (w, h) = self.size(s);
                w <= area.0 && h <= area.1
            })
            .unwrap_or(1)
    }
}

const fn circle(cx: i32, cy: i32, r: i32) -> Shape {
    Shape::Circle { cx, cy, r }
}

const fn rect(x: i32, y: i32, w: i32, h: i32) -> Shape {
    Shape::Rect { x, y, w, h }
}

const fn button(shape: Shape, look: Look, control: Control, label: &'static str) -> Item {
    Item {
        shape,
        look,
        hit: Some(Hit::Control(control)),
        label,
    }
}

const fn cap(cx: i32, cy: i32, tint: Tint, control: Control, label: &'static str) -> Item {
    button(circle(cx, cy, 6), Look::Cap(tint), control, label)
}

const fn lever_zone(x: i32, position: Lever) -> Item {
    Item {
        shape: rect(x, 159, 18, 24),
        look: Look::LeverZone(position),
        hit: Some(Hit::Lever(position)),
        label: "",
    }
}

const fn arrow(cx: i32, cy: i32, which: Arrow, control: Control) -> Item {
    button(circle(cx, cy, 5), Look::Arrow(which), control, "")
}

const fn drawn(shape: Shape, look: Look, label: &'static str) -> Item {
    Item {
        shape,
        look,
        hit: None,
        label,
    }
}

const fn knob(cx: i32, cy: i32, r: i32) -> Item {
    Item {
        shape: circle(cx, cy, r),
        look: Look::Knob,
        hit: Some(Hit::Knob),
        label: "",
    }
}

/// LongFred v1a, seen from the front: the OLED at the top, then the knob,
/// EStop, Back with the lever and the joystick, the F keys, the Shifts, and
/// the LED, the name and Menu. The order follows `longfred-v1a.kicad_pcb`,
/// with the vertical gaps squeezed so the window fits a screen.
pub static V1A: Layout = Layout {
    width: 168,
    height: 318,
    items: &[
        drawn(rect(14, 14, 140, 76), Look::Oled, ""),
        knob(84, 119, 26),
        button(
            circle(30, 124, 8),
            Look::Cap(Tint::Red),
            Control::EStop,
            "EStop",
        ),
        cap(30, 165, Tint::Black, Control::Back, "Back"),
        // The middle zone draws the switch, over the marks of the others.
        lever_zone(57, Lever::Reverse),
        lever_zone(93, Lever::Forward),
        lever_zone(75, Lever::Middle),
        // The stick draws the well, so it comes before the arrows.
        button(circle(138, 168, 6), Look::Stick, Control::Push, "OK"),
        arrow(138, 157, Arrow::Up, Control::Up),
        arrow(138, 179, Arrow::Down, Control::Down),
        arrow(127, 168, Arrow::Left, Control::Left),
        arrow(149, 168, Arrow::Right, Control::Right),
        cap(36, 197, Tint::Black, Control::F(0), "F0"),
        cap(84, 197, Tint::Black, Control::F(1), "F1"),
        cap(132, 197, Tint::Black, Control::F(2), "F2"),
        cap(36, 221, Tint::Black, Control::F(3), "F3"),
        cap(84, 221, Tint::Black, Control::F(4), "F4"),
        cap(132, 221, Tint::Black, Control::F(5), "F5"),
        cap(36, 245, Tint::Black, Control::F(6), "F6"),
        cap(84, 245, Tint::Black, Control::F(7), "F7"),
        cap(132, 245, Tint::Black, Control::F(8), "F8"),
        cap(36, 269, Tint::Yellow, Control::Shift1, "Shift1"),
        cap(132, 269, Tint::Yellow, Control::Shift2, "Shift2"),
        drawn(circle(36, 292, 3), Look::Led, "Charge"),
        drawn(rect(52, 271, 64, 12), Look::Lettering, "LongFred"),
        drawn(circle(84, 298, 4), Look::Screw, ""),
        cap(132, 293, Tint::Black, Control::Menu, "Menu"),
    ],
};

const fn key(x: i32, y: i32, tint: Tint, control: Control, label: &'static str) -> Item {
    button(rect(x, y, 44, 16), Look::Key(tint), control, label)
}

/// A keypad key: three columns, rows from `y`.
const fn keypad(col: i32, y: i32, control: Control, label: &'static str) -> Item {
    button(
        rect(20 + 46 * col, y, 36, 21),
        Look::Key(Tint::Black),
        control,
        label,
    )
}

/// MarkWTech v1.1, seen from the front: the OLED, the KY-040 with Menu left
/// and Menu right at its sides, Stop, Menu and Back below it, and the 3x4
/// keypad (`docs/hardware/markwtech/v1.1.md`).
pub static MARKWTECH: Layout = Layout {
    width: 168,
    height: 318,
    items: &[
        drawn(rect(14, 14, 140, 76), Look::Oled, ""),
        knob(84, 116, 20),
        key(14, 110, Tint::Black, Control::Left, "Menu left"),
        key(110, 110, Tint::Black, Control::Right, "Menu right"),
        key(14, 151, Tint::Red, Control::EStop, "Stop"),
        key(62, 151, Tint::Black, Control::Menu, "Menu"),
        key(110, 151, Tint::Black, Control::Back, "Back"),
        keypad(0, 180, Control::Key(1), "1"),
        keypad(1, 180, Control::Key(2), "2"),
        keypad(2, 180, Control::Key(3), "3"),
        keypad(0, 207, Control::Key(4), "4"),
        keypad(1, 207, Control::Key(5), "5"),
        keypad(2, 207, Control::Key(6), "6"),
        keypad(0, 234, Control::Key(7), "7"),
        keypad(1, 234, Control::Key(8), "8"),
        keypad(2, 234, Control::Key(9), "9"),
        keypad(0, 261, Control::Star, "*"),
        keypad(1, 261, Control::Key(0), "0"),
        keypad(2, 261, Control::Hash, "#"),
        drawn(rect(40, 289, 88, 12), Look::Lettering, "MarkWTech"),
    ],
};

/// Everything the picture shows besides the layout.
#[derive(Clone, PartialEq)]
pub struct State {
    pub pressed: u64,
    pub latched: u64,
    pub lever: Lever,
    pub knob: i32,
    pub led: ChargeLed,
    pub usb: bool,
    pub glass: Glass,
}

impl State {
    pub fn capture(hw: &Hw, controls: &Controls) -> Self {
        let mut pressed = 0;
        let mut latched = 0;
        for control in Control::all() {
            if controls.is_pressed(control) {
                pressed |= control.bit();
            }
            if controls.is_latched(control) {
                latched |= control.bit();
            }
        }
        Self {
            pressed,
            latched,
            lever: hw.lever(),
            knob: controls.knob(),
            led: hw.charge_led(),
            usb: hw.usb(),
            glass: hw.glass(),
        }
    }
}

fn dim(v: i32) -> u32 {
    u32::try_from(v.max(0)).unwrap_or(0)
}

#[allow(clippy::cast_possible_truncation, reason = "a pixel coordinate")]
fn round(v: f32) -> i32 {
    v.round() as i32
}

/// Angle in degrees of `(x, y)` around `(cx, cy)`: 0 up, clockwise positive.
pub fn angle_deg(cx: f32, cy: f32, x: f32, y: f32) -> f32 {
    (x - cx).atan2(cy - y).to_degrees()
}

/// Whether `(x, y)` is in the hub of the knob, a quarter of its radius,
/// where the angle to the centre swings wildly with a pixel of movement.
fn in_hub((cx, cy, r): (i32, i32, i32), x: f32, y: f32) -> bool {
    let (dx, dy) = (x - cx as f32, y - cy as f32);
    let hub = r as f32 / 4.0;
    dx * dx + dy * dy < hub * hub
}

/// A drag round the knob, in degrees, turned into detents.
#[derive(Debug)]
pub struct KnobDrag {
    /// `None` while the pointer is in the hub, where an angle means nothing.
    last: Option<f32>,
    acc: f32,
    moved: bool,
}

impl KnobDrag {
    /// The pointer is in the hub: motion there is ignored, and the next
    /// angle outside starts afresh without counting the jump.
    pub const fn in_hub() -> Self {
        Self {
            last: None,
            acc: 0.0,
            moved: false,
        }
    }

    pub fn hub(&mut self) {
        self.last = None;
    }

    pub const fn new(angle: f32) -> Self {
        Self {
            last: Some(angle),
            acc: 0.0,
            moved: false,
        }
    }

    /// Whole detents (signed) the pointer's new `angle` adds. The step is
    /// taken the short way round, so 355° to 5° is +10°, not -350°.
    pub fn motion(&mut self, angle: f32) -> i32 {
        let Some(last) = self.last.replace(angle) else {
            return 0;
        };
        let mut delta = (angle - last) % 360.0;
        if delta > 180.0 {
            delta -= 360.0;
        } else if delta < -180.0 {
            delta += 360.0;
        }
        self.acc += delta;
        let whole = (self.acc / DETENT_DEG).trunc();
        self.acc -= whole * DETENT_DEG;
        let n = round(whole);
        self.moved |= n != 0;
        n
    }

    /// Whether the pointer turned the knob at all: if not, it was a click.
    pub const fn moved(&self) -> bool {
        self.moved
    }
}

/// The mouse on the picture.
#[derive(Default)]
pub struct Pointer {
    /// What the left button holds, and since when.
    held: Option<(Control, Instant)>,
    knob: Option<KnobDrag>,
    /// Clicked, and let go when the time comes.
    releases: Vec<(Control, Instant)>,
}

impl Pointer {
    /// Left button down at `(x, y)` units.
    pub fn down(&mut self, layout: &Layout, controls: &Controls, (x, y): (f32, f32), now: Instant) {
        match layout.hit(x, y) {
            // A Shift is for pressing together with another button, and
            // there is one mouse: a click holds it, the next lets it go.
            Some(Hit::Control(c @ (Control::Shift1 | Control::Shift2))) => {
                controls.toggle_latch(c);
            }
            Some(Hit::Control(c)) => {
                controls.set_from(Source::Mouse, c, true);
                self.releases.retain(|&(clicked, _)| clicked != c);
                self.held = Some((c, now));
            }
            Some(Hit::Lever(l)) => controls.lever(l),
            Some(Hit::Knob) => {
                if let Some((cx, cy, r)) = layout.knob_shape() {
                    self.knob = Some(if in_hub((cx, cy, r), x, y) {
                        KnobDrag::in_hub()
                    } else {
                        KnobDrag::new(angle_deg(cx as f32, cy as f32, x, y))
                    });
                }
            }
            None => {}
        }
    }

    /// The pointer moved to `(x, y)` units.
    pub fn motion(&mut self, layout: &Layout, controls: &Controls, x: f32, y: f32) {
        let (Some(drag), Some((cx, cy, r))) = (self.knob.as_mut(), layout.knob_shape()) else {
            return;
        };
        if in_hub((cx, cy, r), x, y) {
            drag.hub();
            return;
        }
        let n = drag.motion(angle_deg(cx as f32, cy as f32, x, y));
        for _ in 0..n.unsigned_abs() {
            controls.turn(i8::try_from(n.signum()).unwrap_or(0));
        }
    }

    /// Left button up, wherever the pointer is: what it held is released,
    /// after a short click only when [`CLICK`] is over.
    pub fn up(&mut self, controls: &Controls, now: Instant) {
        if let Some((c, since)) = self.held.take() {
            self.releases.push((c, since + CLICK));
            self.tick(controls, now);
        }
        if let Some(drag) = self.knob.take()
            && !drag.moved()
        {
            // A click without a turn is the encoder's push.
            controls.set_from(Source::Mouse, Control::EncoderButton, true);
            self.releases.push((Control::EncoderButton, now + CLICK));
        }
    }

    /// Call often: ends the clicks whose time is up.
    pub fn tick(&mut self, controls: &Controls, now: Instant) {
        self.releases.retain(|&(c, at)| {
            if now >= at {
                controls.set_from(Source::Mouse, c, false);
            }
            now < at
        });
    }

    /// Right button down: latch or unlatch what is under the pointer.
    pub fn latch(layout: &Layout, controls: &Controls, x: f32, y: f32) {
        if let Some(Hit::Control(c)) = layout.hit(x, y) {
            controls.toggle_latch(c);
        } else if let Some(Hit::Knob) = layout.hit(x, y) {
            controls.toggle_latch(Control::EncoderButton);
        }
    }

    /// The window lost focus; `Controls::release_all` lets go of the rest.
    pub fn cancel(&mut self) {
        self.held = None;
        self.knob = None;
        self.releases.clear();
    }
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    reason = "the compared angles are exact multiples of the detent"
)]
mod tests {
    use super::*;
    use crate::tests::{board_hw, require, serial};
    use longfred_app::board::raw::{RAW_CHANNEL, RawEvent};

    fn pixels(state: &State, scale: u32) -> Vec<u8> {
        draw(&V1A, state, scale).map_or_else(Vec::new, |p| p.data().to_vec())
    }

    fn centre(shape: Shape) -> (f32, f32) {
        match shape {
            Shape::Circle { cx, cy, .. } => (cx as f32, cy as f32),
            Shape::Rect { x, y, w, h } => (x as f32 + w as f32 / 2.0, y as f32 + h as f32 / 2.0),
        }
    }

    fn setup() -> (&'static Hw, &'static Controls) {
        board_hw(require("longfred-v1a-rev1"))
    }

    #[test]
    fn every_item_is_hit_at_its_centre_and_by_nothing_else() {
        for layout in [&V1A, &MARKWTECH] {
            for item in layout.items {
                let (x, y) = centre(item.shape);
                assert_eq!(layout.hit(x, y), item.hit, "{:?}", item.label);
            }
            // The case between the buttons is nothing.
            assert_eq!(layout.hit(0.5, 0.5), None);
            assert_eq!(layout.hit(-5.0, 10.0), None);
        }
    }

    #[test]
    fn the_markwtech_layout_has_its_keypad_five_buttons_and_the_knob() {
        let has = |c: Control| {
            MARKWTECH
                .items
                .iter()
                .any(|i| i.hit == Some(Hit::Control(c)))
        };
        for n in 0..=9 {
            assert!(has(Control::Key(n)), "key {n}");
        }
        for c in [
            Control::Star,
            Control::Hash,
            Control::Left,
            Control::EStop,
            Control::Right,
            Control::Back,
            Control::Menu,
        ] {
            assert!(has(c), "{c:?}");
        }
        assert!(MARKWTECH.knob_shape().is_some());
        // No lever, no joystick, no F keys or shifts.
        for item in MARKWTECH.items {
            assert!(!matches!(item.hit, Some(Hit::Lever(_))));
            assert!(!matches!(
                item.hit,
                Some(Hit::Control(
                    Control::F(_)
                        | Control::Up
                        | Control::Down
                        | Control::Push
                        | Control::Shift1
                        | Control::Shift2
                ))
            ));
        }
        let controls = MARKWTECH
            .items
            .iter()
            .filter(|i| matches!(i.hit, Some(Hit::Control(_))))
            .count();
        assert_eq!(controls, 12 + 5);
    }

    #[test]
    fn the_layout_has_every_v1a_control_once() {
        let mut seen = Vec::new();
        for item in V1A.items {
            if let Some(Hit::Control(c)) = item.hit {
                assert!(!seen.contains(&c), "{c:?} twice");
                seen.push(c);
            }
        }
        for c in Control::all() {
            // The encoder's push is the knob; the keypad is MarkWTech's.
            if !matches!(
                c,
                Control::EncoderButton | Control::Key(_) | Control::Star | Control::Hash
            ) {
                assert!(seen.contains(&c), "{c:?} is not on the panel");
            }
        }
        for lever in [Lever::Reverse, Lever::Middle, Lever::Forward] {
            assert!(V1A.items.iter().any(|i| i.hit == Some(Hit::Lever(lever))));
        }
        assert!(V1A.items.iter().any(|i| i.hit == Some(Hit::Knob)));
    }

    #[test]
    fn no_two_items_overlap_and_all_lie_inside_the_case() {
        for layout in [&V1A, &MARKWTECH] {
            no_overlap_and_inside(layout);
        }
    }

    fn no_overlap_and_inside(layout: &Layout) {
        for (i, a) in layout.items.iter().enumerate() {
            for b in &layout.items[i + 1..] {
                assert!(
                    !a.shape.overlaps(b.shape),
                    "{:?} and {:?} overlap",
                    a.label,
                    b.label
                );
            }
            let inside = match a.shape {
                Shape::Circle { cx, cy, r } => {
                    cx - r >= 0 && cy - r >= 0 && cx + r <= layout.width && cy + r <= layout.height
                }
                Shape::Rect { x, y, w, h } => {
                    x >= 0 && y >= 0 && x + w <= layout.width && y + h <= layout.height
                }
            };
            assert!(inside, "{:?} sticks out of the case", a.label);
        }
    }

    #[test]
    fn the_picture_fits_a_1080p_screen_by_reducing_the_scale() {
        let area = (1900, 1020);
        for wanted in 1..=8 {
            let s = V1A.fit(wanted, area);
            let (w, h) = V1A.size(s);
            assert!(s <= wanted && s >= 1);
            assert!(w <= area.0 && h <= area.1 || s == 1, "scale {s}");
        }
        // The default wish of 4 is cut to what fits.
        assert_eq!(V1A.fit(4, (1900, 1020)), 3);
        assert_eq!(V1A.fit(4, (2000, 1400)), 4);
        // A tiny screen still gets a window.
        assert_eq!(V1A.fit(4, (100, 100)), 1);
    }

    #[test]
    fn the_side_of_the_knob_belongs_to_it_and_covers_no_other_control() {
        for layout in [&V1A, &MARKWTECH] {
            let (cx, cy, r) = layout.knob_shape().unwrap_or((0, 0, 1));
            let side = cy as f32 + r as f32 * (1.0 + KNOB_SIDE) - 0.5;
            assert_eq!(layout.hit(cx as f32, side), Some(Hit::Knob));
            assert_eq!(layout.hit(cx as f32, side + 1.0), None);
            let drop = round(r as f32 * KNOB_SIDE);
            let moved = Shape::Circle {
                cx,
                cy: cy + drop,
                r,
            };
            for item in layout.items.iter().filter(|i| i.look != Look::Knob) {
                assert!(!moved.overlaps(item.shape), "{:?}", item.label);
            }
        }
    }

    fn at(control: Control) -> (f32, f32) {
        let item = V1A
            .items
            .iter()
            .find(|i| i.hit == Some(Hit::Control(control)));
        centre(item.map_or(Shape::Circle { cx: 0, cy: 0, r: 1 }, |i| i.shape))
    }

    #[test]
    fn the_mouse_holds_a_button_and_letting_go_outside_releases_it() {
        let (_, controls) = setup();
        let mut pointer = Pointer::default();
        let (x, y) = at(Control::F(4));
        pointer.down(&V1A, controls, (x, y), Instant::now());
        assert!(controls.is_pressed(Control::F(4)));
        // Dragged off the button and let go in the case.
        pointer.motion(&V1A, controls, 5.0, 5.0);
        assert!(controls.is_pressed(Control::F(4)), "still held while down");
        pointer.up(controls, Instant::now() + CLICK);
        assert!(!controls.is_pressed(Control::F(4)));
    }

    #[test]
    fn a_short_tap_holds_the_button_long_enough_to_be_read() {
        let (_, controls) = setup();
        let mut pointer = Pointer::default();
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        pointer.down(&V1A, controls, at(Control::F(1)), start);
        pointer.up(controls, ms(5));
        assert!(controls.is_pressed(Control::F(1)), "let go too early");
        // The next button does not wait for it.
        pointer.down(&V1A, controls, at(Control::F(2)), ms(40));
        pointer.tick(controls, start + CLICK);
        assert!(!controls.is_pressed(Control::F(1)));
        assert!(controls.is_pressed(Control::F(2)), "still held");
        pointer.up(controls, ms(400));
        assert!(
            !controls.is_pressed(Control::F(2)),
            "a long press ends at once"
        );
    }

    #[test]
    fn a_click_holds_a_shift_for_the_next_button_and_another_lets_it_go() {
        let (_, controls) = setup();
        let mut pointer = Pointer::default();
        let mut click = |control: Control, during: &dyn Fn()| {
            let (x, y) = at(control);
            pointer.down(&V1A, controls, (x, y), Instant::now());
            during();
            pointer.up(controls, Instant::now() + CLICK);
        };
        for shift in [Control::Shift1, Control::Shift2] {
            click(shift, &|| assert!(controls.is_pressed(shift)));
            assert!(controls.is_pressed(shift), "stays down after the click");
            click(Control::F(2), &|| {
                assert!(controls.is_pressed(shift) && controls.is_pressed(Control::F(2)));
            });
            assert!(controls.is_pressed(shift) && !controls.is_pressed(Control::F(2)));
            click(shift, &|| assert!(!controls.is_pressed(shift)));
            assert!(!controls.is_pressed(shift));
        }
    }

    #[test]
    fn a_key_and_the_mouse_on_one_button_release_only_together() {
        let (_, controls) = setup();
        let mut pointer = Pointer::default();
        let (x, y) = at(Control::Menu);
        controls.set_from(Source::Key, Control::Menu, true);
        pointer.down(&V1A, controls, (x, y), Instant::now());
        controls.set_from(Source::Key, Control::Menu, false);
        assert!(controls.is_pressed(Control::Menu));
        pointer.up(controls, Instant::now() + CLICK);
        assert!(!controls.is_pressed(Control::Menu));
    }

    #[test]
    fn right_click_latches_and_unlatches_and_a_latch_shows_on_the_panel() {
        let (hw, controls) = setup();
        let (x, y) = at(Control::Shift1);
        Pointer::latch(&V1A, controls, x, y);
        assert!(controls.is_pressed(Control::Shift1));
        let latched = State::capture(hw, controls);
        assert_ne!(latched.latched & Control::Shift1.bit(), 0);
        controls.release_all();
        assert!(controls.is_pressed(Control::Shift1), "survives focus loss");
        // The latched picture differs from the plain one.
        let plain = State {
            latched: 0,
            pressed: 0,
            ..latched.clone()
        };
        assert_ne!(pixels(&latched, 2), pixels(&plain, 2));
        Pointer::latch(&V1A, controls, x, y);
        assert!(!controls.is_pressed(Control::Shift1));
    }

    #[test]
    fn the_lever_is_set_by_clicking_its_zone() {
        let (hw, controls) = setup();
        let mut pointer = Pointer::default();
        for (lever, x) in [
            (Lever::Reverse, 64.0),
            (Lever::Forward, 104.0),
            (Lever::Middle, 84.0),
        ] {
            pointer.down(&V1A, controls, (x, 169.0), Instant::now());
            pointer.up(controls, Instant::now());
            assert_eq!(hw.lever(), lever);
        }
    }

    #[test]
    fn a_drag_across_zero_degrees_turns_the_short_way_in_detents_of_12() {
        let mut drag = KnobDrag::new(355.0);
        // 355 -> 5 is 10 degrees clockwise: no detent yet.
        assert_eq!(drag.motion(5.0), 0);
        // Another 14 degrees: 24 in all, two detents.
        assert_eq!(drag.motion(19.0), 2);
        assert!(drag.moved());
        // Back across zero counter-clockwise: 19 -> 350 is -29: two detents back.
        assert_eq!(drag.motion(350.0), -2);
        assert_eq!(DETENTS_PER_TURN as f32 * DETENT_DEG, 360.0);
    }

    #[test]
    fn a_click_on_the_hub_with_a_shaky_hand_is_one_click_and_no_turn() {
        let _turn = serial();
        let (_, controls) = setup();
        let (cx, cy, _) = V1A.knob_shape().unwrap_or((0, 0, 1));
        let (cx, cy) = (cx as f32, cy as f32);
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            while RAW_CHANNEL.try_receive().is_ok() {}
            let mut pointer = Pointer::default();
            let before = Instant::now();
            pointer.down(&V1A, controls, (cx, cy), Instant::now());
            pointer.motion(&V1A, controls, cx + dx, cy + dy);
            pointer.motion(&V1A, controls, cx, cy);
            pointer.up(controls, before);
            assert!(RAW_CHANNEL.try_receive().is_err(), "turned at {dx},{dy}");
            assert!(controls.is_pressed(Control::EncoderButton), "one click");
            pointer.tick(controls, before + CLICK);
            assert!(!controls.is_pressed(Control::EncoderButton));
        }
    }

    #[test]
    fn a_drag_through_the_hub_counts_no_jump() {
        let _turn = serial();
        let (_, controls) = setup();
        let (cx, cy, r) = V1A.knob_shape().unwrap_or((0, 0, 20));
        let (cx, cy, r) = (cx as f32, cy as f32, r as f32);
        while RAW_CHANNEL.try_receive().is_ok() {}
        let mut pointer = Pointer::default();
        // From the top, straight across the hub to the bottom.
        pointer.down(&V1A, controls, (cx, cy - r * 0.8), Instant::now());
        for k in -8..=8 {
            pointer.motion(&V1A, controls, cx, cy + r * 0.1 * k as f32);
        }
        pointer.up(controls, Instant::now());
        assert!(RAW_CHANNEL.try_receive().is_err(), "the jump was counted");
        // No turn at all, so it ends as a click: the release is the tick's.
        pointer.tick(controls, Instant::now() + CLICK);
    }

    #[test]
    fn the_knob_shows_its_push_and_its_latch() {
        let (hw, controls) = setup();
        let _turn = serial();
        let plain = State::capture(hw, controls);
        let mut down = plain.clone();
        down.pressed |= Control::EncoderButton.bit();
        let mut latched = plain.clone();
        latched.pressed |= Control::EncoderButton.bit();
        latched.latched |= Control::EncoderButton.bit();
        let (a, b, c) = (pixels(&plain, 3), pixels(&down, 3), pixels(&latched, 3));
        assert!(a != b && b != c && a != c);
    }

    #[test]
    fn the_angle_is_zero_up_and_grows_clockwise() {
        assert!((angle_deg(0.0, 0.0, 0.0, -1.0)).abs() < 1e-4);
        assert!((angle_deg(0.0, 0.0, 1.0, 0.0) - 90.0).abs() < 1e-4);
        assert!((angle_deg(0.0, 0.0, 0.0, 1.0).abs() - 180.0).abs() < 1e-4);
        assert!((angle_deg(0.0, 0.0, -1.0, 0.0) + 90.0).abs() < 1e-4);
    }

    #[test]
    fn dragging_round_the_knob_turns_it_and_a_click_is_the_encoder_button() {
        let _turn = serial();
        let (_, controls) = setup();
        let (cx, cy) = V1A
            .knob_shape()
            .map_or((0.0, 0.0), |(x, y, _)| (x as f32, y as f32));
        while RAW_CHANNEL.try_receive().is_ok() {}
        let mut pointer = Pointer::default();
        // Start at 12 o'clock, drag 30 degrees clockwise on a circle of 15.
        pointer.down(&V1A, controls, (cx, cy - 15.0), Instant::now());
        for deg in (3..=30).step_by(3) {
            let a = (deg as f32).to_radians();
            pointer.motion(&V1A, controls, cx + 15.0 * a.sin(), cy - 15.0 * a.cos());
        }
        pointer.up(controls, Instant::now());
        let mut turns = Vec::new();
        while let Ok(RawEvent::Encoder(d)) = RAW_CHANNEL.try_receive() {
            turns.push(d);
        }
        assert_eq!(turns, [1, 1], "30 degrees = two detents");
        assert!(
            !controls.is_pressed(Control::EncoderButton),
            "a drag is not a click"
        );

        // A click: down and up in place.
        let before = Instant::now();
        pointer.down(&V1A, controls, (cx, cy - 15.0), Instant::now());
        pointer.up(controls, before);
        assert!(controls.is_pressed(Control::EncoderButton));
        pointer.tick(controls, before + Duration::from_millis(50));
        assert!(
            controls.is_pressed(Control::EncoderButton),
            "held for a while"
        );
        pointer.tick(controls, before + CLICK);
        assert!(!controls.is_pressed(Control::EncoderButton));
        while RAW_CHANNEL.try_receive().is_ok() {}
    }

    #[test]
    fn the_pointer_line_follows_the_detents() {
        let (hw, controls) = setup();
        let _turn = serial();
        let mut state = State::capture(hw, controls);
        let mut pointer_pixels = |knob: i32| {
            state.knob = knob;
            pixels(&state, 3)
        };
        let rest = pointer_pixels(0);
        assert_ne!(rest, pointer_pixels(1));
        assert_ne!(pointer_pixels(1), pointer_pixels(2));
        // A whole turn is the same picture.
        assert_eq!(rest, pointer_pixels(DETENTS_PER_TURN));
    }

    #[test]
    fn the_led_shows_what_the_charger_reports() {
        let board = require("longfred-v1a-rev1");
        let unplugged = board.hw(false, 50);
        assert_eq!(unplugged.charge_led(), ChargeLed::Off);
        // The model starts charging as soon as USB is there.
        let plugged = board.hw(true, 50);
        assert_eq!(plugged.charge_led(), ChargeLed::Charging);
    }
}
