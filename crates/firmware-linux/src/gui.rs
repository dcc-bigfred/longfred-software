//! The OLED picture as PNG and as an SDL2 window with the key map.
//!
//! The window shows the handset ([`crate::panel`]); `shot` and `P` save the
//! OLED alone, with `embedded-graphics-simulator`. Its own `Window` is not
//! used: it turns Esc into "quit" and reports no focus changes, and the
//! plan needs Esc as Back and every button released when focus is lost.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use embedded_graphics::pixelcolor::{BinaryColor, Rgb888};
use embedded_graphics::prelude::*;
use embedded_graphics_simulator::{
    BinaryColorTheme, OutputImage, OutputSettings, OutputSettingsBuilder, SimulatorDisplay,
};
use sdl2::event::{Event, WindowEvent};
use sdl2::keyboard::Keycode;
use sdl2::mouse::MouseButton;
use sdl2::pixels::PixelFormatEnum;
use sdl2::render::{Canvas, Texture};
use sdl2::video::Window;

use crate::board::{Board, KeyMap};
use crate::controls::{Control, Controls, Lever, Source};
use crate::hw::Hw;
use crate::hw::ssd1306::Glass;
use crate::panel::{Layout, Picture, Pointer, State, draw};

const FRAME: Duration = Duration::from_millis(16);

fn settings(scale: u32) -> OutputSettings {
    OutputSettingsBuilder::new()
        .scale(scale)
        // Square pixels: the picture is then exactly `scale` times the glass.
        .pixel_spacing(0)
        .theme(BinaryColorTheme::OledBlue)
        .build()
}

fn image(glass: &Glass, settings: &OutputSettings) -> OutputImage<Rgb888> {
    let mut display = SimulatorDisplay::<BinaryColor>::new(Size::new(
        128,
        u32::try_from(glass.height).unwrap_or(64),
    ));
    let pixels = (0..glass.height).flat_map(|y| (0..128).map(move |x| (x, y)));
    // Drawing into the simulator display cannot fail.
    let _ = display.draw_iter(pixels.filter_map(|(x, y)| {
        let p = Point::new(i32::try_from(x).ok()?, i32::try_from(y).ok()?);
        Some(Pixel(p, BinaryColor::from(glass.lit(x, y))))
    }));
    display.to_rgb_output_image(settings)
}

/// Write `glass` to `path`.
pub fn save_png(glass: &Glass, scale: u32, path: &Path) -> Result<(), String> {
    image(glass, &settings(scale))
        .save_png(path)
        .map_err(|e| e.to_string())
}

/// Keys of the window, printed at start.
const fn keys_help(keys: KeyMap) -> &'static str {
    match keys {
        KeyMap::LongFred => {
            "\
keys: arrows = joystick, Enter = joystick push, 0-8 = F0-F8, Esc = Back, Space = EStop,
      M = Menu, Left/Right Shift = Shift1/Shift2, PgUp/PgDn or mouse wheel = encoder,
      E = encoder button, Z/X/C = lever rev/mid/fwd, U = USB, P = screenshot (OLED only)
mouse: left = hold a button, right = latch / unlatch it, wheel or drag on the knob = turn,
       click on the knob = encoder button, click on the lever = its position,
       click on a Shift = down until the next click"
        }
        KeyMap::Markwtech => {
            "\
keys: 0-9 = keypad, - = *, = = #, Left/Right = Menu left/right, Esc = Back, Space = Stop,
      M = Menu, PgUp/PgDn or mouse wheel = encoder, E = encoder button, U = USB,
      P = screenshot (OLED only); * + Stop for 8 s = programming mode
mouse: left = hold a button, right = latch / unlatch it, wheel or drag on the knob = turn,
       click on the knob = encoder button"
        }
    }
}

/// The control a key presses on this board.
fn control_of(keys: KeyMap, key: Keycode) -> Option<Control> {
    let shared = match key {
        Keycode::Left => Control::Left,
        Keycode::Right => Control::Right,
        Keycode::Escape => Control::Back,
        Keycode::Space => Control::EStop,
        Keycode::M => Control::Menu,
        Keycode::E => Control::EncoderButton,
        _ => {
            return match keys {
                KeyMap::LongFred => longfred_key(key),
                KeyMap::Markwtech => markwtech_key(key),
            };
        }
    };
    Some(shared)
}

fn longfred_key(key: Keycode) -> Option<Control> {
    Some(match key {
        Keycode::Up => Control::Up,
        Keycode::Down => Control::Down,
        Keycode::Return | Keycode::KpEnter => Control::Push,
        Keycode::Num0 => Control::F(0),
        Keycode::Num1 => Control::F(1),
        Keycode::Num2 => Control::F(2),
        Keycode::Num3 => Control::F(3),
        Keycode::Num4 => Control::F(4),
        Keycode::Num5 => Control::F(5),
        Keycode::Num6 => Control::F(6),
        Keycode::Num7 => Control::F(7),
        Keycode::Num8 => Control::F(8),
        Keycode::LShift => Control::Shift1,
        Keycode::RShift => Control::Shift2,
        _ => return None,
    })
}

fn markwtech_key(key: Keycode) -> Option<Control> {
    Some(match key {
        Keycode::Num0 => Control::Key(0),
        Keycode::Num1 => Control::Key(1),
        Keycode::Num2 => Control::Key(2),
        Keycode::Num3 => Control::Key(3),
        Keycode::Num4 => Control::Key(4),
        Keycode::Num5 => Control::Key(5),
        Keycode::Num6 => Control::Key(6),
        Keycode::Num7 => Control::Key(7),
        Keycode::Num8 => Control::Key(8),
        Keycode::Num9 => Control::Key(9),
        Keycode::Minus => Control::Star,
        Keycode::Equals => Control::Hash,
        _ => return None,
    })
}

fn present(canvas: &mut Canvas<Window>, texture: &Texture<'_>) -> Result<(), String> {
    canvas.copy(texture, None, None)?;
    canvas.present();
    Ok(())
}

/// What the window handler needs to act on an event.
pub struct Ctx<'a> {
    pub hw: &'a Hw,
    pub controls: &'a Controls,
    pub layout: &'a Layout,
    pub keys: KeyMap,
    /// Pixels per unit of the layout as the window shows it.
    pub scale: u32,
    /// Where `P` writes its screenshots.
    pub shot_dir: &'a Path,
}

#[allow(
    clippy::cast_precision_loss,
    reason = "window coordinates are far below 2^23"
)]
impl Ctx<'_> {
    /// A window position in layout units.
    fn unit(&self, x: i32, y: i32) -> (f32, f32) {
        let s = self.scale.max(1) as f32;
        (x as f32 / s, y as f32 / s)
    }
}

/// Whether the window stays open.
#[derive(Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Quit,
}

/// Act on one window event.
pub fn handle(event: &Event, ctx: &Ctx<'_>, pointer: &mut Pointer) -> Flow {
    match *event {
        Event::Quit { .. } => return Flow::Quit,
        // Keys held while the focus goes elsewhere would stay down.
        Event::Window {
            win_event: WindowEvent::FocusLost,
            ..
        } => {
            pointer.cancel();
            ctx.controls.release_all();
        }
        Event::MouseWheel { y, .. } => {
            for _ in 0..y.unsigned_abs() {
                ctx.controls.turn(i8::try_from(y.signum()).unwrap_or(0));
            }
        }
        Event::MouseButtonDown {
            mouse_btn, x, y, ..
        } => {
            let (ux, uy) = ctx.unit(x, y);
            match mouse_btn {
                MouseButton::Left => {
                    pointer.down(ctx.layout, ctx.controls, (ux, uy), Instant::now());
                }
                MouseButton::Right => Pointer::latch(ctx.layout, ctx.controls, ux, uy),
                _ => {}
            }
        }
        Event::MouseMotion { x, y, .. } => {
            let (ux, uy) = ctx.unit(x, y);
            pointer.motion(ctx.layout, ctx.controls, ux, uy);
        }
        Event::MouseButtonUp {
            mouse_btn: MouseButton::Left,
            ..
        } => pointer.up(ctx.controls, Instant::now()),
        // The system's key repeat is not a new press.
        Event::KeyDown {
            keycode: Some(key),
            repeat: false,
            ..
        } => key_down(key, ctx),
        Event::KeyUp {
            keycode: Some(key), ..
        } => {
            if let Some(c) = control_of(ctx.keys, key) {
                ctx.controls.set_from(Source::Key, c, false);
            }
        }
        _ => {}
    }
    Flow::Continue
}

/// The pixels of the window the picture may take: what the desktop leaves,
/// less room for the title bar; 1080p when the desktop does not say.
fn usable_area(video: &sdl2::VideoSubsystem) -> (u32, u32) {
    video.display_usable_bounds(0).map_or((1920, 1000), |r| {
        (r.width().saturating_sub(20), r.height().saturating_sub(60))
    })
}

/// Show the handset and feed keys and the mouse to `controls` until the
/// window is closed. `scale` is the most pixels per unit wanted; it is
/// reduced until the picture fits the screen.
pub fn run_window(
    hw: &'static Hw,
    controls: &'static Controls,
    board: &'static Board,
    scale: u32,
) -> Result<(), String> {
    let (layout, title) = (board.layout, board.descriptor.name);
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    let scale = layout.fit(scale, usable_area(&video));
    let (w, h) = layout.size(scale);
    let window = video
        .window(title, w, h)
        .position_centered()
        .build()
        .map_err(|e| e.to_string())?;
    let mut canvas = window.into_canvas().build().map_err(|e| e.to_string())?;
    let creator = canvas.texture_creator();
    let mut texture = creator
        .create_texture_streaming(PixelFormatEnum::RGBA32, w, h)
        .map_err(|e| e.to_string())?;
    let mut events = sdl.event_pump()?;
    log::info!("{}", keys_help(board.keys));

    let ctx = Ctx {
        hw,
        controls,
        layout,
        keys: board.keys,
        scale,
        shot_dir: Path::new("."),
    };
    let mut pointer = Pointer::default();
    let mut picture = Picture::new(layout, scale).ok_or("the panel has no area")?;
    let mut shown: Option<State> = None;
    let mut titled = false;
    loop {
        // The address of the settings page is known a little after the start.
        if !titled && let Some(url) = crate::net::PROG_URL.get() {
            let _ = canvas.window_mut().set_title(&format!("{title} - {url}"));
            titled = true;
        }
        // The window shows what it was given until it changes or the desktop
        // asks for it again (uncovered, resized).
        let mut expose = false;
        for event in events.poll_iter() {
            expose |= matches!(event, Event::Window { .. });
            if handle(&event, &ctx, &mut pointer) == Flow::Quit {
                return Ok(());
            }
        }
        pointer.tick(controls, Instant::now());
        let state = State::capture(hw, controls);
        if shown.as_ref() != Some(&state) {
            texture
                .update(None, picture.draw(&state).data(), w as usize * 4)
                .map_err(|e| e.to_string())?;
            shown = Some(state);
            expose = true;
        }
        if expose {
            present(&mut canvas, &texture)?;
        }
        std::thread::sleep(FRAME);
    }
}

/// The whole handset to `path`.
pub fn save_panel(
    hw: &Hw,
    controls: &Controls,
    layout: &'static Layout,
    scale: u32,
    path: &Path,
) -> Result<(), String> {
    draw(layout, &State::capture(hw, controls), scale)
        .ok_or("the panel has no area")?
        .save_png(path)
        .map_err(|e| e.to_string())
}

fn key_down(key: Keycode, ctx: &Ctx<'_>) {
    if let Some(c) = control_of(ctx.keys, key) {
        ctx.controls.set_from(Source::Key, c, true);
        return;
    }
    match key {
        Keycode::PageUp => ctx.controls.turn(1),
        Keycode::PageDown => ctx.controls.turn(-1),
        // Only the LongFred has a direction lever.
        Keycode::Z if ctx.keys == KeyMap::LongFred => ctx.controls.lever(Lever::Reverse),
        Keycode::X if ctx.keys == KeyMap::LongFred => ctx.controls.lever(Lever::Middle),
        Keycode::C if ctx.keys == KeyMap::LongFred => ctx.controls.lever(Lever::Forward),
        Keycode::U => ctx.controls.usb(!ctx.hw.usb()),
        Keycode::P => {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let path = ctx.shot_dir.join(format!("longfred-emu-{secs}.png"));
            match save_png(&ctx.hw.glass(), ctx.scale, &path) {
                Ok(()) => log::info!("screenshot: {}", path.display()),
                Err(e) => log::error!("screenshot: {e}"),
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use longfred_app::board::raw::{RAW_CHANNEL, RawEvent};
    use sdl2::keyboard::{Mod, Scancode};

    use super::*;
    use crate::controls::Control;
    use crate::tests::{board_hw, require, serial};

    fn key_event(down: bool, keycode: Keycode, repeat: bool) -> Event {
        let (timestamp, window_id, keymod) = (0, 0, Mod::empty());
        let scancode: Option<Scancode> = None;
        if down {
            Event::KeyDown {
                timestamp,
                window_id,
                keycode: Some(keycode),
                scancode,
                keymod,
                repeat,
            }
        } else {
            Event::KeyUp {
                timestamp,
                window_id,
                keycode: Some(keycode),
                scancode,
                keymod,
                repeat,
            }
        }
    }

    fn wheel(y: i32) -> Event {
        Event::MouseWheel {
            timestamp: 0,
            window_id: 0,
            which: 0,
            x: 0,
            y,
            direction: sdl2::mouse::MouseWheelDirection::Normal,
            precise_x: 0.0,
            precise_y: f32::from(i16::try_from(y).unwrap_or(0)),
            mouse_x: 0,
            mouse_y: 0,
        }
    }

    fn handle_ev(event: &Event, ctx: &Ctx<'_>) -> Flow {
        handle(event, ctx, &mut Pointer::default())
    }

    fn context<'a>(hw: &'a Hw, controls: &'a Controls, dir: &'a Path) -> Ctx<'a> {
        Ctx {
            hw,
            controls,
            layout: &crate::panel::V1A,
            keys: KeyMap::LongFred,
            scale: 2,
            shot_dir: dir,
        }
    }

    #[test]
    fn keys_press_and_release_controls_and_repeat_is_ignored() {
        let board = require("longfred-v1a-rev1");
        let (hw, controls) = board_hw(board);
        let ctx = context(hw, controls, Path::new("."));
        assert_eq!(
            handle_ev(&key_event(true, Keycode::Num3, false), &ctx),
            Flow::Continue
        );
        assert!(controls.is_pressed(Control::F(3)));
        assert_eq!(
            handle_ev(&key_event(false, Keycode::Num3, false), &ctx),
            Flow::Continue
        );
        assert!(!controls.is_pressed(Control::F(3)));
        // A repeat of a key that is not down must not press it.
        handle_ev(&key_event(true, Keycode::Num4, true), &ctx);
        assert!(!controls.is_pressed(Control::F(4)));
    }

    /// Every key of the plan's table that is a button on v1a.
    #[test]
    fn every_button_key_of_the_table_presses_and_releases_its_control() {
        let mut keys = vec![
            (Keycode::Up, Control::Up),
            (Keycode::Down, Control::Down),
            (Keycode::Left, Control::Left),
            (Keycode::Right, Control::Right),
            (Keycode::Return, Control::Push),
            (Keycode::KpEnter, Control::Push),
            (Keycode::Escape, Control::Back),
            (Keycode::Space, Control::EStop),
            (Keycode::M, Control::Menu),
            (Keycode::LShift, Control::Shift1),
            (Keycode::RShift, Control::Shift2),
            (Keycode::E, Control::EncoderButton),
        ];
        let digits = [
            Keycode::Num0,
            Keycode::Num1,
            Keycode::Num2,
            Keycode::Num3,
            Keycode::Num4,
            Keycode::Num5,
            Keycode::Num6,
            Keycode::Num7,
            Keycode::Num8,
        ];
        for (n, key) in digits.into_iter().enumerate() {
            keys.push((key, Control::F(u8::try_from(n).unwrap_or(0))));
        }
        let board = require("longfred-v1a-rev1");
        let (hw, controls) = board_hw(board);
        let ctx = context(hw, controls, Path::new("."));
        for (key, control) in keys {
            handle_ev(&key_event(true, key, false), &ctx);
            assert!(controls.is_pressed(control), "{key:?} should press");
            handle_ev(&key_event(false, key, false), &ctx);
            assert!(!controls.is_pressed(control), "{key:?} should release");
        }
        // Keys that do nothing on v1a: 9 (F0 to F8 are nine buttons) and
        // the MarkWTech keypad keys.
        for key in [Keycode::Num9, Keycode::Minus, Keycode::Equals] {
            assert_eq!(control_of(KeyMap::LongFred, key), None, "{key:?}");
        }
    }

    #[test]
    fn focus_loss_releases_everything_and_quit_closes() {
        let board = require("longfred-v1a-rev1");
        let (hw, controls) = board_hw(board);
        let ctx = context(hw, controls, Path::new("."));
        handle_ev(&key_event(true, Keycode::Up, false), &ctx);
        handle_ev(&key_event(true, Keycode::LShift, false), &ctx);
        let lost = Event::Window {
            timestamp: 0,
            window_id: 0,
            win_event: WindowEvent::FocusLost,
        };
        assert_eq!(handle_ev(&lost, &ctx), Flow::Continue);
        assert!(!controls.is_pressed(Control::Up));
        assert!(!controls.is_pressed(Control::Shift1));
        assert_eq!(handle_ev(&Event::Quit { timestamp: 0 }, &ctx), Flow::Quit);
    }

    #[test]
    fn lever_and_usb_keys_drive_the_board() {
        let board = require("longfred-v1a-rev1");
        let (hw, controls) = board_hw(board);
        let ctx = context(hw, controls, Path::new("."));
        handle_ev(&key_event(true, Keycode::C, false), &ctx);
        assert_eq!(hw.lever(), Lever::Forward);
        handle_ev(&key_event(true, Keycode::Z, false), &ctx);
        assert_eq!(hw.lever(), Lever::Reverse);
        handle_ev(&key_event(true, Keycode::X, false), &ctx);
        assert_eq!(hw.lever(), Lever::Middle);
        assert!(!hw.usb());
        handle_ev(&key_event(true, Keycode::U, false), &ctx);
        assert!(hw.usb());
        handle_ev(&key_event(true, Keycode::U, false), &ctx);
        assert!(!hw.usb());
    }

    #[test]
    fn wheel_and_page_keys_turn_the_encoder() {
        let _turn = serial();
        let board = require("longfred-v1a-rev1");
        let (hw, controls) = board_hw(board);
        let ctx = context(hw, controls, Path::new("."));
        while RAW_CHANNEL.try_receive().is_ok() {}
        handle_ev(&wheel(2), &ctx);
        handle_ev(&wheel(-1), &ctx);
        handle_ev(&key_event(true, Keycode::PageUp, false), &ctx);
        handle_ev(&key_event(true, Keycode::PageDown, false), &ctx);
        let mut got = Vec::new();
        while let Ok(RawEvent::Encoder(d)) = RAW_CHANNEL.try_receive() {
            got.push(d);
        }
        assert_eq!(got, [1, 1, -1, 1, -1]);
    }

    #[test]
    fn p_writes_a_screenshot_into_the_given_directory() {
        let board = require("longfred-v1a-rev1");
        let (hw, controls) = board_hw(board);
        let dir = std::env::temp_dir().join(format!("lf-emu-gui-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let ctx = context(hw, controls, &dir);
        handle_ev(&key_event(true, Keycode::P, false), &ctx);
        let shots = std::fs::read_dir(&dir).map_or(0, Iterator::count);
        assert_eq!(shots, 1);
        assert!(std::fs::remove_dir_all(&dir).is_ok());
    }
}
