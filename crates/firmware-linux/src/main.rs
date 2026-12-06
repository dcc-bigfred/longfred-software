//! LongFred throttle emulator: the firmware logic of `longfred-app` on
//! modelled chips, with a window or a script instead of a handset.
//!
//! The boot order follows `firmware-esp32c6/src/bin/main.rs`; the plan is
//! `docs/plans/linux/emulator.md`.

mod board;
mod cli;
mod controls;
mod gui;
mod hw;
mod net;
mod panel;
mod power;
mod reset;
mod script;
mod storage;
#[cfg(test)]
mod tests;

use std::hash::{BuildHasher, Hasher};
use std::process::ExitCode;

use clap::Parser;
use embassy_executor::{Executor, Spawner};
use longfred_app::board::platform::{self, Platform};
use longfred_app::board::raw::ButtonId;
use longfred_app::board::surfaces::markwtech::MarkwtechSurface;
use longfred_app::board::surfaces::{LONGFRED_EXPANDERS, LongFredSurface};
use longfred_app::input::buttons::{BUTTON_DEBOUNCE, ESTOP_STABLE, debounced};
use longfred_app::storage::PERSIST_LOADED;
use longfred_app::ui::panel::{I2cPanel, PanelProfile, Ssd13xx};
use longfred_app::{domain, net as app_net, spawn_or_reset, system};
use static_cell::StaticCell;

use board::Board;
use cli::{Cli, NetArgs};
use controls::Controls;
use hw::Hw;
use hw::i2c::FakeI2c;
use hw::pin::FakePin;
use storage::FileStore;

/// A random word; the std hasher is seeded by the OS.
fn entropy() -> u32 {
    let word = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    u32::try_from(word >> 32).unwrap_or(0)
}

#[embassy_executor::task]
async fn storage_task(store: FileStore) {
    longfred_app::storage::run(store, entropy).await;
}

#[embassy_executor::task]
async fn expander_task(
    i2c: FakeI2c,
    map: &'static [longfred_app::input::tca9555::PinMap],
    mut int: FakePin,
) {
    use embedded_hal_async::digital::Wait;
    longfred_app::input::tca9555::run(i2c, LONGFRED_EXPANDERS, map, async || {
        let _ = int.wait_for_low().await;
    })
    .await;
}

#[embassy_executor::task]
async fn display_task(i2c: FakeI2c, rotate_180: bool, profile: PanelProfile) {
    let panel = Ssd13xx::new(I2cPanel::new(i2c), rotate_180, profile);
    longfred_app::ui::render::run(panel).await;
}

#[embassy_executor::task]
async fn longfred_bridge_task(board: &'static Board) {
    longfred_app::board::bridge::run(LongFredSurface::new(board.descriptor)).await;
}

#[embassy_executor::task]
async fn markwtech_bridge_task() {
    longfred_app::board::bridge::run(MarkwtechSurface::new()).await;
}

/// EStop and the encoder push.
#[embassy_executor::task(pool_size = 2)]
async fn button_task(pin: FakePin, id: ButtonId, stable: embassy_time::Duration) {
    debounced(pin, id, stable).await;
}

/// What `main` hands to the boot task.
struct Boot {
    hw: &'static Hw,
    board: &'static Board,
    state: std::path::PathBuf,
    ssid: String,
    psk: String,
    watchdog: bool,
    net: NetArgs,
}

/// The tasks of the chips and buttons of `board`.
fn spawn_board(spawner: Spawner, hw: &'static Hw, board: &'static Board, rotate_180: bool) {
    spawn_or_reset!(spawner, power::sleep_task(&hw.encoder_button), "sleep");
    let i2c = FakeI2c::new(hw);
    spawn_or_reset!(
        spawner,
        power::battery_task(hw, board.has_charger_chip()),
        "battery"
    );
    spawn_or_reset!(
        spawner,
        display_task(i2c, rotate_180, board.profile),
        "display"
    );
    match board.inputs {
        board::Inputs::Expanders { map, .. } => {
            spawn_or_reset!(spawner, power::charger_task(i2c), "charger");
            spawn_or_reset!(
                spawner,
                expander_task(i2c, map, FakePin::new(&hw.expander_int)),
                "expanders"
            );
            spawn_or_reset!(spawner, longfred_bridge_task(board), "bridge");
            spawn_or_reset!(
                spawner,
                button_task(FakePin::new(&hw.estop), ButtonId::EStop, ESTOP_STABLE),
                "estop"
            );
        }
        // The keypad, the extra buttons and Stop are read by the ESP image's
        // own pin drivers; here they arrive as raw events.
        board::Inputs::Pins => {
            spawn_or_reset!(spawner, markwtech_bridge_task(), "bridge");
        }
    }
}

#[embassy_executor::task]
async fn boot(spawner: Spawner, boot: Boot) {
    let Boot {
        hw,
        board,
        state,
        ssid,
        psk,
        watchdog,
        net: net_args,
    } = boot;
    platform::register(Platform {
        variant: board.descriptor,
        battery_factor: power::BATTERY_FACTOR,
    });
    log::info!("LongFred emulator: {}", board.descriptor.name);

    spawn_or_reset!(spawner, storage_task(FileStore::new(state)), "storage");
    let Some(mut loaded) = PERSIST_LOADED.receiver() else {
        log::error!("boot: no receiver for the settings");
        system::reset(system::ResetReason::BootFailure);
    };
    let record = loaded.get().await;

    app_net::WIFI_HOSTNAME
        .sender()
        .send(record.wifi_hostname.clone());
    log::info!("LongFred boot: {}", record.device.name.as_str());

    let seed = (u64::from(entropy()) << 32) | u64::from(entropy());
    let programming = record.programming_mode;
    if programming {
        // The settings page of the handset, through a loopback port of the
        // host. There is no Soft-AP, and no domain, as on the ESP image.
        log::info!("boot: programming mode (Soft-AP is not emulated)");
        let uplink = if net_args.no_net {
            log::warn!("programming mode: --no-net, the settings page is not available");
            net::Uplink::default()
        } else {
            match net::start_programming(net_args.passt.as_deref(), net_args.prog_port) {
                Ok(Some((uplink, _port))) => uplink,
                Ok(None) => net::Uplink::default(),
                Err(e) => {
                    log::error!("programming mode: {e}");
                    std::process::exit(2);
                }
            }
        };
        net::spawn_programming(spawner, seed, record.clone(), uplink);
    } else {
        let uplink = if net_args.no_net {
            net::Uplink::default()
        } else {
            net::Uplink::start_or_none(net_args.passt.as_deref(), net::UplinkMode::Station)
        };
        net::spawn_station(
            spawner,
            seed,
            net::wifi::FakeWifi::new(ssid, psk),
            uplink,
            net_args.server,
        );
    }

    spawn_board(spawner, hw, board, record.display.rotate_180);
    spawn_or_reset!(
        spawner,
        button_task(
            FakePin::new(&hw.encoder_button),
            ButtonId::EncoderButton,
            BUTTON_DEBOUNCE
        ),
        "encoder-sw"
    );
    if programming {
        return;
    }
    spawn_or_reset!(spawner, domain::task::task(), "domain");
    if watchdog {
        spawn_or_reset!(spawner, domain::task::watchdog_task(), "domain-wdt");
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    // A panic in a task would otherwise end only the executor thread.
    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
        std::process::exit(101);
    }));
    system::set_reset_hook(reset::now);

    let Some(board) = board::by_id(&cli.board) else {
        log::error!("unknown board {}", cli.board);
        return ExitCode::FAILURE;
    };
    let script = match load_script(&cli, board) {
        Ok(script) => script,
        Err(e) => {
            log::error!("{e}");
            return ExitCode::FAILURE;
        }
    };

    let hw: &'static Hw = Box::leak(Box::new(board.hw(cli.usb, cli.battery)));
    let controls: &'static Controls = Box::leak(Box::new(board.controls(hw)));
    let boot_args = Boot {
        hw,
        board,
        state: cli.state_path(),
        ssid: cli.ssid.clone(),
        psk: cli.psk.clone(),
        watchdog: !cli.no_watchdog,
        net: cli.net,
    };
    std::thread::spawn(move || {
        static EXECUTOR: StaticCell<Executor> = StaticCell::new();
        EXECUTOR.init(Executor::new()).run(|spawner| {
            if let Ok(token) = boot(spawner, boot_args) {
                spawner.spawn(token);
            } else {
                log::error!("boot task pool exhausted");
                std::process::exit(1);
            }
        });
    });

    let scale = cli.scale;
    let headless = cli.headless;
    let script_thread = script.map(|(text, first_line, parsed)| {
        std::thread::spawn(move || {
            let shot = |path: &std::path::Path| gui::save_png(&hw.glass(), scale, path);
            let panel =
                |path: &std::path::Path| gui::save_panel(hw, controls, board.layout, scale, path);
            let env = script::Env {
                controls,
                shot: &shot,
                panel: &panel,
            };
            let quit = match script::run(&text, first_line, &parsed, &env) {
                Ok(quit) => quit,
                Err(e) => {
                    log::error!("{e}");
                    std::process::exit(1);
                }
            };
            if quit || headless {
                std::process::exit(0);
            }
            log::info!("script finished");
        })
    });

    if headless {
        // The script thread ends the process; without a script run until killed.
        match script_thread {
            Some(t) => {
                let _ = t.join();
            }
            None => loop {
                std::thread::park();
            },
        }
        return ExitCode::SUCCESS;
    }
    match gui::run_window(hw, controls, board, scale) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("window: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The script to run, if any: its text, the number of its first line, and
/// the parsed commands. After a restart ([`reset::now`]) this is what the
/// previous process had left.
fn load_script(
    cli: &Cli,
    board: &Board,
) -> Result<Option<(String, usize, script::Script)>, String> {
    let (text, first_line) = if let Some(rest) = script::resumed() {
        (rest.1, rest.0)
    } else if let Some(path) = &cli.script {
        let text = if path == "-" {
            std::io::read_to_string(std::io::stdin())
        } else {
            std::fs::read_to_string(path)
        };
        (text.map_err(|e| format!("script {path}: {e}"))?, 1)
    } else {
        return Ok(None);
    };
    let parsed = script::Script::parse(&text, first_line, board).map_err(|e| e.to_string())?;
    Ok(Some((text, first_line, parsed)))
}
