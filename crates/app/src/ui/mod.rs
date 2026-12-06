//! UI layer: OLED driver, fonts, strings, adapter to `longfred-ui`.

pub mod adapter;
pub mod fonts;
pub mod i18n;
pub mod panel;
pub mod render;
pub mod splash;
pub mod view;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_sync::watch::Watch;

use crate::ui::view::UiView;

/// Current OLED view (domain router → renderer).
pub static UI_VIEW: Watch<CriticalSectionRawMutex, UiView, 2> = Watch::new();

/// OLED panel power (domain / sleep → display task). `true` = panel on.
pub static DISPLAY_ON: Watch<CriticalSectionRawMutex, bool, 2> = Watch::new_with(true);

/// Signalled by the renderer while the panel is off (after `DISPLAY_ON` =
/// `false`); sleep entry waits for it ([`crate::power::state::wait_for_sleep`]).
pub static PANEL_OFF: Signal<CriticalSectionRawMutex, ()> = Signal::new();
