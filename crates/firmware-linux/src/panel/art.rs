//! The picture of the handset, in the manner of a Fred: a pale moulded case
//! with a recessed front plate, a knurled aluminium knob, a metal bat-handle
//! switch, and small round caps with their names printed on the plate.
//!
//! It is seen from the front and slightly from below, so what stands up from
//! the plate shows its side under its top. Coordinates are units of the
//! layout; [`Art`] scales them to pixels.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, PixmapPaint, Point, RadialGradient, Shader, SpreadMode, Stroke, Transform,
};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

use super::{
    Arrow, BEZEL, DETENT_DEG, Hit, Item, KNOB_SIDE, Layout, Look, Shape, State, Tint, dim,
};
use crate::controls::{Control, DETENTS_PER_TURN, Lever};
use crate::hw::sgm41511::ChargeLed;
use crate::hw::ssd1306::Glass;

/// The printing on the plate: the ASCII range of Noto Sans (`OFL.txt`).
static FONT: &[u8] = include_bytes!("../../assets/NotoSans-ascii.ttf");

/// Red, green, blue, opacity.
type Rgba = (u8, u8, u8, u8);

const DESK: [Rgba; 2] = [(216, 220, 230, 255), (192, 197, 209, 255)];
const CASE: [Rgba; 2] = [(236, 242, 239, 255), (204, 215, 211, 255)];
const CASE_EDGE: Rgba = (160, 173, 171, 255);
const PLATE: [Rgba; 2] = [(226, 234, 231, 255), (217, 226, 223, 255)];
const PLATE_LINE: Rgba = (170, 183, 184, 255);
const PRINT: Rgba = (92, 99, 108, 255);
const WHITE: Rgba = (255, 255, 255, 255);
const NONE: Rgba = (0, 0, 0, 0);
const GLASS_OFF: Rgba = (0, 18, 36, 255);
const GLASS_ON: Rgba = (0, 204, 255, 255);
/// Marks of the emulator, not of the handset: a contact that is closed, and
/// one that is latched.
const CLOSED: Rgba = (0, 140, 230, 255);
const LATCHED: Rgba = (255, 120, 0, 255);

/// Teeth of the knurling.
const TEETH: u16 = 90;

fn colour((r, g, b, a): Rgba) -> Color {
    Color::from_rgba8(r, g, b, a)
}

fn paint(shader: Shader<'_>) -> Paint<'_> {
    Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    }
}

fn solid(c: Rgba) -> Paint<'static> {
    paint(Shader::SolidColor(colour(c)))
}

fn stops(list: &[(f32, Rgba)]) -> Vec<GradientStop> {
    list.iter()
        .map(|&(at, c)| GradientStop::new(at, colour(c)))
        .collect()
}

/// A gradient along the line from `a` to `b`.
fn linear(a: (f32, f32), b: (f32, f32), list: &[(f32, Rgba)]) -> Paint<'static> {
    LinearGradient::new(
        Point::from_xy(a.0, a.1),
        Point::from_xy(b.0, b.1),
        stops(list),
        SpreadMode::Pad,
        Transform::identity(),
    )
    .map_or_else(|| solid(list.first().map_or(NONE, |s| s.1)), paint)
}

/// A gradient from `(x, y)` outwards to the radius `r`.
fn radial(x: f32, y: f32, r: f32, list: &[(f32, Rgba)]) -> Paint<'static> {
    let at = Point::from_xy(x, y);
    RadialGradient::new(
        at,
        at,
        r,
        stops(list),
        SpreadMode::Pad,
        Transform::identity(),
    )
    .map_or_else(|| solid(list.first().map_or(NONE, |s| s.1)), paint)
}

fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    // Control points of a quarter circle.
    let k = r * 0.5523;
    let (x1, y1) = (x + w, y + h);
    let mut p = PathBuilder::new();
    p.move_to(x + r, y);
    p.line_to(x1 - r, y);
    p.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    p.line_to(x1, y1 - r);
    p.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    p.line_to(x + r, y1);
    p.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    p.close();
    p.finish()
}

/// What a circle leaves when it is moved straight down by `drop`: the
/// outline of an upright cylinder.
fn cylinder(cx: f32, cy: f32, r: f32, drop: f32) -> Option<Path> {
    round_rect(cx - r, cy - r, 2.0 * r, 2.0 * r + drop, r)
}

/// Collects the outline of a glyph, scaled and moved to its place.
struct Outline<'a> {
    path: &'a mut PathBuilder,
    x: f32,
    y: f32,
    scale: f32,
}

impl Outline<'_> {
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.y - y * self.scale)
    }
}

impl OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.line_to(x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let ((x1, y1), (x, y)) = (self.at(x1, y1), self.at(x, y));
        self.path.quad_to(x1, y1, x, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let ((x1, y1), (x2, y2), (x, y)) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
        self.path.cubic_to(x1, y1, x2, y2, x, y);
    }

    fn close(&mut self) {
        self.path.close();
    }
}

/// What an item's looks depend on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Pose {
    down: bool,
    latched: bool,
    /// Knob: detents from the top. Lever: its position. LED: its light.
    set: i32,
}

impl Pose {
    fn of(item: &Item, state: &State) -> Self {
        let control = match item.hit {
            Some(Hit::Control(c)) => Some(c),
            Some(Hit::Knob) => Some(Control::EncoderButton),
            _ => None,
        };
        let is = |mask: u64| control.is_some_and(|c| mask & c.bit() != 0);
        Self {
            down: is(state.pressed),
            latched: is(state.latched),
            set: match item.look {
                Look::Knob => state.knob.rem_euclid(DETENTS_PER_TURN),
                Look::LeverZone(Lever::Middle) => match state.lever {
                    Lever::Reverse => -1,
                    Lever::Middle => 0,
                    Lever::Forward => 1,
                },
                Look::Led => {
                    let light = match state.led {
                        ChargeLed::Off => 0,
                        ChargeLed::Charging => 1,
                        ChargeLed::Full => 2,
                    };
                    light + if state.usb { USB } else { 0 }
                }
                _ => 0,
            },
        }
    }
}

/// Added to the LED's [`Pose::set`] while USB is plugged in.
const USB: i32 = 4;

/// The handset of one window. Shading it takes far longer than a frame, so
/// the case and every item in every pose it has been in are kept, and a
/// frame only puts them together.
pub struct Picture {
    layout: &'static Layout,
    scale: u32,
    case: Pixmap,
    /// By index of the item.
    items: HashMap<(usize, Pose), Pixmap>,
    /// The last poses, and the handset in them with the glass dark.
    body: Option<(Vec<Pose>, Pixmap)>,
}

impl Picture {
    /// `None` only for a layout without an area.
    pub fn new(layout: &'static Layout, scale: u32) -> Option<Self> {
        let (w, h) = layout.size(scale);
        let mut art = Art::new(w, h, scale, (0, 0))?;
        art.case(layout.width as f32, layout.height as f32);
        Some(Self {
            layout,
            scale,
            case: art.map,
            items: HashMap::new(),
            body: None,
        })
    }

    /// The handset in `state`.
    pub fn draw(&mut self, state: &State) -> Pixmap {
        let poses: Vec<Pose> = self
            .layout
            .items
            .iter()
            .map(|item| Pose::of(item, state))
            .collect();
        let mut picture = match self.body.take() {
            Some((shown, body)) if shown == poses => {
                let picture = body.clone();
                self.body = Some((shown, body));
                picture
            }
            _ => {
                let body = self.assemble(&poses);
                let picture = body.clone();
                self.body = Some((poses, body));
                picture
            }
        };
        for item in self.layout.items {
            if let (Look::Oled, Shape::Rect { x, y, .. }) = (item.look, item.shape) {
                light(
                    &mut picture,
                    (x + BEZEL, y + BEZEL),
                    self.scale,
                    &state.glass,
                );
            }
        }
        picture
    }

    fn assemble(&mut self, poses: &[Pose]) -> Pixmap {
        let mut body = self.case.clone();
        for (i, (item, &pose)) in self.layout.items.iter().zip(poses).enumerate() {
            let (x, y, w, h) = extent(item);
            let s = i32::try_from(self.scale).unwrap_or(1);
            let drawn = match self.items.entry((i, pose)) {
                Entry::Occupied(drawn) => drawn.into_mut(),
                Entry::Vacant(place) => {
                    let Some(mut art) = Art::new(dim(w * s), dim(h * s), self.scale, (x, y)) else {
                        continue;
                    };
                    art.item(item, pose);
                    place.insert(art.map)
                }
            };
            body.draw_pixmap(
                x * s,
                y * s,
                drawn.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
        body
    }
}

/// The area an item may draw on, shadow and lettering included: left, top,
/// width, height.
const fn extent(item: &Item) -> (i32, i32, i32, i32) {
    let (x, y, w, h) = match item.shape {
        Shape::Circle { cx, cy, r } => (cx - r, cy - r, 2 * r, 2 * r),
        Shape::Rect { x, y, w, h } => (x, y, w, h),
    };
    // Left, above, right, below.
    let (l, a, r, b) = match item.look {
        Look::Knob => (10, 5, 18, 26),
        Look::Cap(_) => (9, 5, 9, 12),
        Look::Stick => (14, 14, 16, 16),
        Look::Led => (12, 8, 18, 12),
        Look::LeverZone(Lever::Middle) => (16, 6, 20, 6),
        Look::LeverZone(_) => (0, 8, 0, 0),
        Look::Lettering => (6, 4, 6, 6),
        Look::Oled | Look::Key(_) | Look::Arrow(_) | Look::Screw => (4, 4, 4, 4),
    };
    (x - l, y - a, w + l + r, h + a + b)
}

/// Put the pixels of the OLED at `(x, y)` units: whole blocks, so they stay
/// as sharp as on the glass.
fn light(picture: &mut Pixmap, (x, y): (i32, i32), scale: u32, glass: &Glass) {
    let ink = |(r, g, b, a): Rgba| Color::from_rgba8(r, g, b, a).premultiply().to_color_u8();
    let (on, off) = (ink(GLASS_ON), ink(GLASS_OFF));
    let s = scale as usize;
    let (x, y) = (dim(x) as usize * s, dim(y) as usize * s);
    let across = picture.width() as usize;
    let rows = picture.pixels_mut().chunks_exact_mut(across).skip(y);
    for (n, line) in rows.take(glass.height * s).enumerate() {
        for (m, pixel) in line.iter_mut().skip(x).take(128 * s).enumerate() {
            *pixel = if glass.lit(m / s, n / s) { on } else { off };
        }
    }
}

/// Draw the whole handset once at `scale` pixels per unit.
pub fn draw(layout: &'static Layout, state: &State, scale: u32) -> Option<Pixmap> {
    Some(Picture::new(layout, scale)?.draw(state))
}

/// A part of the picture being drawn.
struct Art {
    map: Pixmap,
    /// Units to pixels of `map`.
    to_pixels: Transform,
    font: Option<Face<'static>>,
}

impl Art {
    /// A clear area of `w` by `h` pixels whose corner is at `(x, y)` units.
    fn new(w: u32, h: u32, scale: u32, (x, y): (i32, i32)) -> Option<Self> {
        let s = scale as f32;
        Some(Self {
            map: Pixmap::new(w, h)?,
            to_pixels: Transform::from_row(s, 0.0, 0.0, s, -(x as f32) * s, -(y as f32) * s),
            font: Face::parse(FONT, 0).ok(),
        })
    }

    fn fill(&mut self, path: Option<Path>, paint: &Paint<'_>) {
        if let Some(path) = path {
            self.map
                .fill_path(&path, paint, FillRule::Winding, self.to_pixels, None);
        }
    }

    fn stroke(&mut self, path: Option<Path>, paint: &Paint<'_>, width: f32) {
        if let Some(path) = path {
            let pen = Stroke {
                width,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            self.map
                .stroke_path(&path, paint, &pen, self.to_pixels, None);
        }
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, paint: &Paint<'_>) {
        self.fill(PathBuilder::from_circle(cx, cy, r), paint);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, c: Rgba) {
        self.stroke(PathBuilder::from_circle(cx, cy, r), &solid(c), width);
    }

    fn line(&mut self, points: &[(f32, f32)], width: f32, c: Rgba) {
        let mut path = PathBuilder::new();
        for (i, &(x, y)) in points.iter().enumerate() {
            if i == 0 {
                path.move_to(x, y);
            } else {
                path.line_to(x, y);
            }
        }
        self.stroke(path.finish(), &solid(c), width);
    }

    /// A soft shadow: dark at `(cx, cy)`, nothing at the radius `r`.
    fn shadow(&mut self, cx: f32, cy: f32, r: f32, dark: u8) {
        let ink = (30, 45, 55, dark);
        let gone = (30, 45, 55, 0);
        self.disc(
            cx,
            cy,
            r,
            &radial(cx, cy, r, &[(0.0, ink), (0.5, ink), (1.0, gone)]),
        );
    }

    /// `label` centred on `(cx, cy)`; `size` is the height of the em.
    fn text(&mut self, label: &str, cx: f32, cy: f32, size: f32, c: Rgba) {
        let Some(font) = &self.font else {
            return;
        };
        let scale = size / f32::from(font.units_per_em());
        let glyphs: Vec<GlyphId> = label.chars().filter_map(|c| font.glyph_index(c)).collect();
        let advance = |g: GlyphId| f32::from(font.glyph_hor_advance(g).unwrap_or(0)) * scale;
        let width: f32 = glyphs.iter().map(|&g| advance(g)).sum();
        let capitals = f32::from(font.capital_height().unwrap_or(714)) * scale;
        let mut path = PathBuilder::new();
        let mut x = cx - width / 2.0;
        for g in glyphs {
            font.outline_glyph(
                g,
                &mut Outline {
                    path: &mut path,
                    x,
                    y: cy + capitals / 2.0,
                    scale,
                },
            );
            x += advance(g);
        }
        self.fill(path.finish(), &solid(c));
    }

    /// The case on a desk, and its recessed front plate.
    fn case(&mut self, w: f32, h: f32) {
        self.fill(
            round_rect(0.0, 0.0, w, h, 0.0),
            &linear((0.0, 0.0), (w, h), &[(0.0, DESK[0]), (1.0, DESK[1])]),
        );
        // Contact shadow on the desk.
        self.fill(
            round_rect(1.4, 2.4, w - 2.2, h - 2.6, 15.0),
            &solid((60, 75, 85, 110)),
        );
        self.fill(
            round_rect(0.8, 0.6, w - 2.0, h - 2.2, 15.0),
            &linear(
                (0.0, 0.0),
                (w * 0.45, h),
                &[(0.0, CASE[0]), (0.75, CASE[1]), (1.0, CASE_EDGE)],
            ),
        );
        // The rounded edge catches the light.
        self.stroke(
            round_rect(2.6, 2.4, w - 5.6, h - 6.0, 13.4),
            &linear(
                (0.0, 0.0),
                (w, h),
                &[
                    (0.0, WHITE),
                    (0.35, (255, 255, 255, 150)),
                    (1.0, (255, 255, 255, 40)),
                ],
            ),
            1.5,
        );
        let plate = |d: f32| round_rect(6.6 + d, 6.4 + d, w - 13.6, h - 14.0, 9.0);
        self.fill(
            plate(0.0),
            &linear((0.0, 0.0), (0.0, h), &[(0.0, PLATE[0]), (1.0, PLATE[1])]),
        );
        self.stroke(plate(0.5), &solid((255, 255, 255, 200)), 0.6);
        self.stroke(plate(0.0), &solid(PLATE_LINE), 0.5);
    }

    /// The marks around a round control.
    fn marks(&mut self, cx: f32, cy: f32, r: f32, down: bool, latched: bool) {
        if latched {
            self.ring(cx, cy, r + 2.2, 1.5, LATCHED);
        } else if down {
            self.ring(cx, cy, r + 2.0, 0.9, CLOSED);
        }
    }

    fn item(&mut self, item: &Item, pose: Pose) {
        let Pose { down, latched, set } = pose;
        match item.shape {
            Shape::Circle { cx, cy, r } => {
                let (cx, cy, r) = (cx as f32, cy as f32, r as f32);
                match item.look {
                    Look::Knob => {
                        self.knob(cx, cy, r, set, down);
                        self.marks(cx, cy, r, down, latched);
                    }
                    Look::Cap(tint) => {
                        self.cap(cx, cy, r, tint, down);
                        self.marks(cx, cy + r * 0.12, r * 0.88, down, latched);
                        self.text(item.label, cx, cy + r + 5.2, 7.2, PRINT);
                    }
                    Look::Stick => {
                        self.stick(cx, cy, r, down);
                        self.text(item.label, cx, cy - 0.6, 5.0, (225, 230, 235, 255));
                        self.marks(cx, cy, r - 1.6, down, latched);
                    }
                    Look::Arrow(which) => {
                        self.arrow(cx, cy, which, down);
                        self.marks(cx, cy, r - 2.0, down, latched);
                    }
                    Look::Led => self.led(item.label, cx, cy, r, set),
                    Look::Screw => self.screw(cx, cy, r),
                    _ => {}
                }
            }
            Shape::Rect { x, y, w, h } => {
                let (x, y, w, h) = (x as f32, y as f32, w as f32, h as f32);
                let (cx, cy) = (x + w / 2.0, y + h / 2.0);
                match item.look {
                    Look::Oled => self.oled(x, y, w, h),
                    Look::Key(tint) => self.key(item.label, (x, y, w, h), tint, down, latched),
                    Look::LeverZone(Lever::Middle) => self.lever(cx, cy, set as f32),
                    Look::LeverZone(Lever::Reverse) => self.chevrons(cx, y - 3.0, -1.0),
                    Look::LeverZone(Lever::Forward) => self.chevrons(cx, y - 3.0, 1.0),
                    Look::Lettering => self.text(item.label, cx, cy, h, PRINT),
                    _ => {}
                }
            }
        }
    }

    /// The window of the module; [`light`] puts the glass in it.
    fn oled(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.fill(
            round_rect(x - 0.7, y - 0.7, w + 1.4, h + 1.4, 4.2),
            &solid((150, 162, 163, 255)),
        );
        self.fill(
            round_rect(x, y, w, h, 3.6),
            &linear(
                (x, y),
                (x + w, y + h),
                &[
                    (0.0, (44, 46, 52, 255)),
                    (0.5, (20, 21, 25, 255)),
                    (1.0, (30, 31, 36, 255)),
                ],
            ),
        );
    }

    /// A turned aluminium knob: knurled side, bright chamfer, darker face
    /// with a black line.
    fn knob(&mut self, cx: f32, cy: f32, r: f32, detents: i32, down: bool) {
        let depth = r * if down { KNOB_SIDE * 0.55 } else { KNOB_SIDE };
        let turned = (detents as f32 * DETENT_DEG).to_radians();
        self.shadow(cx + r * 0.16, cy + depth + r * 0.12, r * 1.3, 95);

        // The side, lit from the upper left.
        self.fill(
            cylinder(cx, cy, r, depth),
            &linear(
                (cx - r, cy),
                (cx + r, cy),
                &[
                    (0.0, (120, 128, 133, 255)),
                    (0.16, (196, 203, 206, 255)),
                    (0.38, (236, 240, 241, 255)),
                    (0.6, (190, 197, 201, 255)),
                    (0.85, (142, 150, 156, 255)),
                    (1.0, (92, 100, 107, 255)),
                ],
            ),
        );
        // The knurling turns with the knob.
        let tooth = std::f32::consts::TAU / f32::from(TEETH);
        for k in 0..TEETH {
            let (sin, cos) = (f32::from(k) * tooth + turned).sin_cos();
            if cos < -0.03 {
                // On the far side: a notch in the rim.
                let edge = |q: f32| (cx + sin * r * q, cy + cos * r * q);
                self.line(&[edge(0.95), edge(1.0)], 0.4, (84, 92, 99, 190));
                continue;
            }
            let (x, y) = (cx + sin * r, cy + cos * r);
            self.line(&[(x, y), (x, y + depth)], 0.5, (72, 80, 87, 150));
            let lit = 0.45 * cos.max(0.2);
            self.line(
                &[(x - lit, y), (x - lit, y + depth)],
                0.3,
                (255, 255, 255, 120),
            );
        }

        // The chamfer and the face.
        self.disc(
            cx,
            cy,
            r * 0.965,
            &linear(
                (cx - r * 0.7, cy - r),
                (cx + r * 0.4, cy + r),
                &[
                    (0.0, (150, 158, 164, 255)),
                    (0.55, (190, 197, 201, 255)),
                    (1.0, (250, 252, 252, 255)),
                ],
            ),
        );
        let face = r * 0.89;
        let (a, b) = if down {
            ((112, 119, 127, 255), (84, 91, 99, 255))
        } else {
            ((156, 164, 171, 255), (108, 116, 124, 255))
        };
        self.disc(
            cx,
            cy,
            face,
            &linear(
                (cx - face * 0.8, cy - face),
                (cx + face * 0.6, cy + face),
                &[(0.0, a), (0.45, b), (1.0, a)],
            ),
        );
        // Turning marks.
        for k in 1..9u8 {
            let shade = if k % 2 == 0 {
                (255, 255, 255, 16)
            } else {
                (0, 0, 0, 14)
            };
            self.ring(cx, cy, face * f32::from(k) / 9.0, 0.5, shade);
        }
        let (sin, cos) = turned.sin_cos();
        self.line(
            &[(cx, cy), (cx + sin * face * 0.95, cy - cos * face * 0.95)],
            1.5,
            (22, 24, 28, 255),
        );
    }

    /// A round cap on a tact switch, in its hole in the plate: a short
    /// cylinder with a flat top.
    fn cap(&mut self, cx: f32, cy: f32, r: f32, tint: Tint, down: bool) {
        let (dark, side, top, light) = tint_of(tint);
        let r = r * 0.88;
        // How far the top is above the plate, as it shows.
        let lift = if down { 0.6 } else { r * 0.62 };
        // Top and bottom are evenly placed around the spot the mouse hits.
        let cy = cy + r * 0.25;
        self.shadow(cx + 1.8, cy + 1.6, r * 1.5, 100);
        self.disc(cx, cy, r + 0.9, &solid((134, 147, 148, 255)));
        self.disc(cx, cy, r + 0.3, &solid((58, 64, 68, 255)));
        self.fill(
            cylinder(cx, cy - lift, r, lift),
            &linear(
                (cx - r, cy),
                (cx + r, cy),
                &[(0.0, dark), (0.28, side), (0.5, side), (1.0, dark)],
            ),
        );
        // The edge of the top catches the light, the top itself is flat.
        let y = cy - lift;
        self.disc(
            cx,
            y,
            r,
            &linear(
                (cx - r, y - r),
                (cx + r * 0.6, y + r),
                &[(0.0, light), (0.5, top), (1.0, light)],
            ),
        );
        self.disc(
            cx,
            y,
            r * 0.87,
            &linear(
                (cx - r, y - r),
                (cx + r, y + r),
                &[(0.0, light), (0.35, top), (1.0, top)],
            ),
        );
    }

    /// The joystick: a round well with the stick in the middle.
    fn stick(&mut self, cx: f32, cy: f32, r: f32, down: bool) {
        let well = r * 2.75;
        self.shadow(cx + 1.0, cy + 1.4, well * 1.16, 60);
        self.disc(cx, cy, well, &solid((120, 132, 134, 255)));
        self.disc(
            cx,
            cy,
            well - 0.7,
            &linear(
                (cx, cy - well),
                (cx, cy + well),
                &[(0.0, (28, 29, 33, 255)), (1.0, (64, 66, 73, 255))],
            ),
        );
        self.disc(cx + 0.5, cy + 1.2, r, &solid((8, 8, 10, 170)));
        let (light, dark) = if down {
            ((62, 64, 71, 255), (30, 31, 35, 255))
        } else {
            ((104, 107, 116, 255), (38, 39, 44, 255))
        };
        self.disc(
            cx,
            cy - 0.6,
            r * 0.95,
            &radial(
                cx - r * 0.3,
                cy - r * 0.6,
                r * 1.6,
                &[(0.0, light), (1.0, dark)],
            ),
        );
    }

    fn arrow(&mut self, cx: f32, cy: f32, which: Arrow, down: bool) {
        let (dx, dy) = match which {
            Arrow::Up => (0.0, -1.0),
            Arrow::Down => (0.0, 1.0),
            Arrow::Left => (-1.0, 0.0),
            Arrow::Right => (1.0, 0.0),
        };
        // A triangle pointing along (dx, dy).
        let mut path = PathBuilder::new();
        path.move_to(cx + 1.7 * dx, cy + 1.7 * dy);
        path.line_to(cx - 1.1 * dx - 2.3 * dy, cy - 1.1 * dy + 2.3 * dx);
        path.line_to(cx - 1.1 * dx + 2.3 * dy, cy - 1.1 * dy - 2.3 * dx);
        path.close();
        let ink = if down { WHITE } else { (196, 202, 208, 255) };
        self.fill(path.finish(), &solid(ink));
    }

    /// `<<` or `>>`, printed beside the switch.
    fn chevrons(&mut self, cx: f32, cy: f32, towards: f32) {
        for at in [-1.9, 1.9] {
            let x = cx + at;
            self.line(
                &[
                    (x - 1.4 * towards, cy - 2.6),
                    (x + 1.4 * towards, cy),
                    (x - 1.4 * towards, cy + 2.6),
                ],
                0.8,
                PRINT,
            );
        }
    }

    /// A toggle switch: nut, threaded bushing, and the bat handle leaning
    /// to the side it is set to: `lean` is -1 left, 0 middle, 1 right.
    fn lever(&mut self, cx: f32, cy: f32, lean: f32) {
        let (bright, mid, dim) = (
            (246, 249, 250, 255),
            (168, 176, 181, 255),
            (84, 92, 98, 255),
        );
        self.shadow(cx + 1.4, cy + 2.0, 13.5, 100);
        self.disc(
            cx,
            cy,
            9.0,
            &linear(
                (cx - 8.0, cy - 8.0),
                (cx + 8.0, cy + 8.0),
                &[(0.0, bright), (0.5, mid), (1.0, dim)],
            ),
        );
        self.ring(cx, cy, 9.0, 0.4, (92, 100, 106, 255));
        for (r, c) in [(7.4, dim), (6.8, bright), (6.1, dim), (5.5, mid)] {
            self.ring(cx, cy, r, 0.5, c);
        }
        self.disc(cx, cy, 5.1, &solid((32, 34, 38, 255)));

        let tip = (cx + 16.5 * lean, cy - 11.0 + 4.5 * lean.abs());
        // Its shadow falls on the plate.
        self.line(
            &[(cx + 1.5, cy + 2.0), (tip.0 + 3.0, tip.1 + 5.5)],
            4.4,
            (30, 45, 55, 50),
        );
        let (dx, dy) = (tip.0 - cx, tip.1 - cy);
        let reach = dx.hypot(dy).max(0.1);
        // Across the handle.
        let (nx, ny) = (-dy / reach, dx / reach);
        let (thin, thick) = (1.7, 3.1);
        let mut path = PathBuilder::new();
        path.move_to(cx + nx * thin, cy + ny * thin);
        path.line_to(tip.0 + nx * thick, tip.1 + ny * thick);
        path.line_to(tip.0 - nx * thick, tip.1 - ny * thick);
        path.line_to(cx - nx * thin, cy - ny * thin);
        path.close();
        let metal = linear(
            (cx - nx * thick, cy - ny * thick),
            (cx + nx * thick, cy + ny * thick),
            &[
                (0.0, dim),
                (0.3, mid),
                (0.55, bright),
                (0.8, mid),
                (1.0, dim),
            ],
        );
        self.disc(cx, cy, thin, &metal);
        self.fill(path.finish(), &metal);
        self.disc(
            tip.0,
            tip.1,
            thick,
            &radial(
                tip.0 - 0.9,
                tip.1 - 1.1,
                4.4,
                &[(0.0, WHITE), (0.35, (206, 212, 215, 255)), (1.0, dim)],
            ),
        );
    }

    /// The charge LED: clear when off, red or green when lit.
    fn led(&mut self, label: &str, cx: f32, cy: f32, r: f32, set: i32) {
        let (core, rim, glow) = match set % USB {
            0 => ((206, 210, 208, 255), (126, 134, 134, 255), None),
            1 => (
                (255, 150, 140, 255),
                (214, 20, 24, 255),
                Some((255, 40, 40)),
            ),
            _ => (
                (190, 255, 200, 255),
                (14, 168, 70, 255),
                Some((40, 230, 100)),
            ),
        };
        if let Some((red, green, blue)) = glow {
            let halo = radial(
                cx,
                cy,
                r * 3.2,
                &[(0.0, (red, green, blue, 190)), (1.0, (red, green, blue, 0))],
            );
            self.disc(cx, cy, r * 3.2, &halo);
        }
        self.disc(cx, cy, r + 0.5, &solid((120, 131, 131, 255)));
        self.disc(
            cx,
            cy,
            r,
            &radial(
                cx - r * 0.3,
                cy - r * 0.3,
                r * 1.3,
                &[(0.0, core), (1.0, rim)],
            ),
        );
        self.disc(
            cx - r * 0.35,
            cy - r * 0.4,
            r * 0.24,
            &solid((255, 255, 255, 220)),
        );
        self.text(label, cx, cy + r + 4.8, 5.8, PRINT);
        if set >= USB {
            self.text("USB", cx + r + 9.0, cy, 5.8, CLOSED);
        }
    }

    fn screw(&mut self, cx: f32, cy: f32, r: f32) {
        self.disc(cx, cy, r + 0.7, &solid((140, 152, 152, 255)));
        self.disc(
            cx,
            cy,
            r,
            &linear(
                (cx - r, cy - r),
                (cx + r, cy + r),
                &[
                    (0.0, (226, 224, 216, 255)),
                    (0.5, (160, 156, 148, 255)),
                    (1.0, (96, 94, 90, 255)),
                ],
            ),
        );
        let d = r * 0.42;
        self.line(
            &[(cx - d, cy - d), (cx + d, cy + d)],
            0.9,
            (52, 48, 44, 255),
        );
        self.line(
            &[(cx - d, cy + d), (cx + d, cy - d)],
            0.9,
            (52, 48, 44, 255),
        );
    }

    /// A square key with its name on it.
    fn key(
        &mut self,
        label: &str,
        (x, y, w, h): (f32, f32, f32, f32),
        tint: Tint,
        down: bool,
        latched: bool,
    ) {
        let (dark, side, top, light) = tint_of(tint);
        let lift = if down { 0.4 } else { 1.8 };
        self.fill(
            round_rect(x + 0.6, y + 1.0, w + 0.8, h + 0.8, 3.6),
            &solid((30, 45, 55, 70)),
        );
        self.fill(round_rect(x, y, w, h, 3.2), &solid(dark));
        let y0 = y - lift + 0.4;
        self.fill(
            round_rect(x + 0.4, y0, w - 0.8, h - 1.0, 3.0),
            &linear(
                (x, y0),
                (x + w * 0.25, y0 + h),
                &[(0.0, light), (0.3, top), (1.0, side)],
            ),
        );
        if latched {
            let edge = round_rect(x - 1.6, y - 2.0, w + 3.2, h + 3.6, 4.6);
            self.stroke(edge, &solid(LATCHED), 1.5);
        } else if down {
            let edge = round_rect(x - 1.2, y - 1.2, w + 2.4, h + 2.4, 4.2);
            self.stroke(edge, &solid(CLOSED), 0.9);
        }
        let em = if label.len() == 1 { 10.0 } else { 7.2 };
        self.text(label, x + w / 2.0, y0 + h / 2.0 - 0.5, em, WHITE);
    }
}

/// Shadow side, side, top and highlight of a plastic part.
const fn tint_of(tint: Tint) -> (Rgba, Rgba, Rgba, Rgba) {
    match tint {
        Tint::Black => (
            (10, 11, 13, 255),
            (24, 26, 29, 255),
            (50, 53, 59, 255),
            (96, 101, 109, 255),
        ),
        Tint::Red => (
            (138, 22, 36, 255),
            (196, 38, 54, 255),
            (226, 62, 78, 255),
            (250, 142, 150, 255),
        ),
        Tint::Yellow => (
            (166, 122, 0, 255),
            (218, 170, 6, 255),
            (246, 206, 34, 255),
            (255, 238, 140, 255),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MARKWTECH, V1A};
    use super::*;

    /// An item that reached the edge of its area would be cut off there.
    #[test]
    fn no_item_is_cut_off_at_the_edge_of_its_area() {
        for item in V1A.items.iter().chain(MARKWTECH.items) {
            let (x, y, w, h) = extent(item);
            let sets = match item.look {
                Look::Knob => 0..=3,
                Look::LeverZone(_) => -1..=1,
                Look::Led => 0..=USB + 2,
                _ => 0..=0,
            };
            for set in sets {
                for (down, latched) in [(false, false), (true, false), (true, true)] {
                    let art = Art::new(dim(w * 3), dim(h * 3), 3, (x, y));
                    assert!(art.is_some(), "{:?} has no area", item.look);
                    let Some(mut art) = art else { continue };
                    let pose = Pose { down, latched, set };
                    art.item(item, pose);
                    let (across, rows) = (art.map.width(), art.map.height());
                    let clear = |x, y| art.map.pixel(x, y).is_none_or(|pixel| pixel.alpha() <= 2);
                    assert!(
                        (0..across).all(|x| clear(x, 0) && clear(x, rows - 1))
                            && (0..rows).all(|y| clear(0, y) && clear(across - 1, y)),
                        "{:?} {:?} {pose:?}",
                        item.look,
                        item.label
                    );
                }
            }
        }
    }

    #[test]
    fn a_kept_picture_is_the_same_as_a_fresh_one() {
        let board = crate::tests::require("longfred-v1a-rev1");
        let (hw, controls) = crate::tests::board_hw(board);
        let mut state = State::capture(hw, controls);
        let mut kept = Picture::new(&V1A, 2);
        for knob in [0, 1, 0, DETENTS_PER_TURN - 1] {
            state.knob = knob;
            state.pressed ^= Control::F(3).bit();
            let again = kept.as_mut().map(|p| p.draw(&state));
            assert!(again.is_some() && again == draw(&V1A, &state, 2), "{knob}");
        }
    }
}
