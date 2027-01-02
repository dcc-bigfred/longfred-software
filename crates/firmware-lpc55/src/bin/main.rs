//! LongFred v1b entry point (B0 skeleton): platform registration, logging over
//! RTT, reset hook, storage, domain, link manager and the LocoNet session.
//!
//! Inputs (B1): TCA9555 expanders (polling), encoder / encoder push / `EStop`
//! on PINT; OLED with SPI/I²C autodetection (B2); battery, CC and SGM41511
//! (B3); settings in U2 (B4); USB0 CDC-ACM configuration link + ROM ISP
//! (B6); expansion port policy, USB1 host and AIC8800 bring-up (W1–W3);
//! Wi-Fi station (open / WPA2-PSK) with embassy-net and the shared network
//! tasks (W4–W5). Not yet here (see `docs/plans/v1b/etapy.md`): sleep (B5),
//! Soft-AP, FT, SAE, OTA (W6–W9).

#![no_std]
#![no_main]

use core::panic::PanicInfo;
use longfred_app::brief::Brief;

use embassy_executor::Spawner;
use embassy_nxp::gpio::{Input, Level, Output, Pull};
use embassy_nxp::i2c::{self, I2c};
use embassy_nxp::{Async, bind_interrupts, peripherals};
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, NoopRawMutex};
use embassy_sync::mutex::Mutex;
use longfred_app::board::platform::{self, Platform};
use longfred_app::board::surfaces::{LONGFRED_EXPANDERS, LONGFRED_V1B_TCA9555, LongFredSurface};
use longfred_app::net::provisioning;
use longfred_app::storage::ab::{AbStore, SharedNor};
use longfred_app::storage::spi_nor::{GD25Q64_ID, SpiNor};
use longfred_app::usbcfg::blob::{BLOB_BASE, BLOB_SIZE, BlobWriter};
use longfred_app::{domain, spawn_or_reset, system};
use longfred_firmware_lpc55::board::controls;
use longfred_firmware_lpc55::board::flash::{BitBangSpi, PERSIST_BASE};
use longfred_firmware_lpc55::board::loconet::LpcLnUart;
use longfred_firmware_lpc55::board::storage::VolatileStore;
use longfred_firmware_lpc55::board::trng::Trng;
use longfred_firmware_lpc55::{board, config};
use longfred_proto::persist::{AP_PSK_LEN, PersistRecord};

// Clocks of SRAM1..4 (SYSCON AHBCLKCTRLSET0 = 0x4000_0220, SRAM_CTRL1..4 =
// bits 3..6) before cortex-m-rt initialises `.data` / `.bss`: the SDK's
// `SystemInit` sets them too ("RAM banks that may be off by default at
// reset"); `.bss`, the stack (SRAM3) and the driver overlay (SRAM4) need
// them. Then the stack guard: `MSPLIM` = end of the statics (`_stack_end`,
// rounded up to 8 bytes), see `board::fault`. Assembly without the stack:
// RAM is not usable yet.
#[allow(unsafe_code)]
mod pre_init {
    core::arch::global_asm!(
        ".section .text.__pre_init,\"ax\",%progbits",
        ".global __pre_init",
        ".type __pre_init,%function",
        ".thumb_func",
        "__pre_init:",
        "movw r0, #0x0220",
        "movt r0, #0x4000",
        "movs r1, #0x78",
        "str r1, [r0]",
        "movw r0, :lower16:_stack_end",
        "movt r0, :upper16:_stack_end",
        "adds r0, #7",
        "bic r0, r0, #7",
        "msr MSPLIM, r0",
        "bx lr",
    );
}

bind_interrupts!(struct Irqs {
    FLEXCOMM1 => i2c::InterruptHandler<peripherals::I2C1>;
    ADC0 => embassy_nxp::adc::InterruptHandler<peripherals::ADC0>;
    USB0 => board::usb0::InterruptHandler;
    USB1 => board::usb1_host::InterruptHandler;
    FLEXCOMM7 => board::loconet::InterruptHandler;
});

/// Shared I²C bus (FC1, 400 kHz): TCA9555 x2, SGM41511 (B3), OLED in I²C mode (B2).
use board::i2c_bus::{I2cBus, RecoveringI2c as SharedI2c};

#[embassy_executor::task]
async fn expander_task(i2c: SharedI2c, mut int: Input<'static>) {
    longfred_app::input::tca9555::run(
        i2c,
        LONGFRED_EXPANDERS,
        &LONGFRED_V1B_TCA9555,
        // `None` = no free PINT channel: falls back to 10 ms polling.
        async || {
            let _ = int.wait_for_low().await;
        },
    )
    .await;
}

#[embassy_executor::task]
async fn charger_task(i2c: SharedI2c) {
    longfred_app::power::charger::run(i2c, config::PACK_MAH, config::CHARGE_C).await;
}

#[embassy_executor::task]
async fn power_task(adc: embassy_nxp::adc::Adc<'static, Async>, pins: board::power::PowerPins) {
    board::power::run(adc, pins, config::BATTERY_DIVIDER).await;
}

#[embassy_executor::task]
async fn display_task(i2c: SharedI2c, pins: board::display::DisplayPins) {
    let rotate = board::display::persisted_rotation().await;
    match board::display::detect(i2c, pins, rotate).await {
        Ok(panel) => longfred_app::ui::render::run(panel).await,
        Err(e) => log::error!("oled: FC3 setup failed: {e:?}", e = Brief(&e)),
    }
}

#[embassy_executor::task]
async fn bridge_task() {
    longfred_app::board::bridge::run(LongFredSurface::new(&board::DESCRIPTOR)).await;
}

/// U2 shared by the settings store and the Wi-Fi blob writer.
type Nor = SpiNor<BitBangSpi>;
type SharedU2 = SharedNor<'static, NoopRawMutex, Nor>;

/// Settings in U2 (A/B sectors); RAM when the flash did not answer.
#[embassy_executor::task]
async fn storage_task(u2: Option<SharedU2>) {
    match u2 {
        Some(nor) => longfred_app::storage::run(AbStore::new(nor, PERSIST_BASE), Trng::new()).await,
        None => longfred_app::storage::run(VolatileStore::default(), Trng::new()).await,
    }
}

/// USB0 CDC-ACM + Web Serial configuration protocol (B6).
#[embassy_executor::task]
async fn usb_task(driver: board::usb0::Driver<'static>, u2: SharedU2) {
    use static_cell::StaticCell;
    static CONFIG_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESC: StaticCell<[u8; 64]> = StaticCell::new();
    static MSOS_DESC: StaticCell<[u8; 64]> = StaticCell::new();
    static CONTROL_BUF: StaticCell<[u8; 64]> = StaticCell::new();
    static CDC_STATE: StaticCell<embassy_usb::class::cdc_acm::device::State<'static>> =
        StaticCell::new();

    let mut config = embassy_usb::Config::new(board::usbcfg::VID, board::usbcfg::PID);
    config.manufacturer = Some("LongFred");
    config.product = Some("LongFred v1b");
    config.serial_number = Some(env!("CARGO_PKG_VERSION"));
    config.max_power = 100;
    config.max_packet_size_0 = 64;
    let mut builder = embassy_usb::Builder::new(
        driver,
        config,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 64]),
        MSOS_DESC.init([0; 64]),
        CONTROL_BUF.init([0; 64]),
    );
    let class = embassy_usb::class::cdc_acm::device::CdcAcmClass::new(
        &mut builder,
        CDC_STATE.init(embassy_usb::class::cdc_acm::device::State::new()),
        embassy_usb::class::cdc_acm::device::Config::new(),
    );
    let mut usb = builder.build();
    let blob = BlobWriter::new(u2, BLOB_BASE, BLOB_SIZE);
    let overlay = board::overlay::digest().map(|d| (u2, d));
    let port = board::usbcfg::CdcPort::new(class);
    embassy_futures::join::join(
        usb.run(),
        longfred_app::usbcfg::run(
            port,
            blob,
            overlay,
            env!("CARGO_PKG_VERSION"),
            board::image::IMAGE,
        ),
    )
    .await;
}

/// Expansion port + USB Wi-Fi dongle (W1–W3); AP interface in programming
/// mode (W6), wanted then regardless of the LocoNet cable.
#[embassy_executor::task]
async fn dongle_task(
    host: board::usb1_host::Usb1Host,
    en: Output<'static>,
    u2: SharedU2,
    programming: bool,
) {
    let mode = if programming {
        board::dongle::Mode::AccessPoint
    } else {
        board::dongle::Mode::Station
    };
    board::dongle::run(host, en, u2, mode, || {
        let wifi = programming || !longfred_app::link::current().is_loconet();
        let battery = longfred_app::power::wifi_gate::PORT_BATTERY
            .try_get()
            .unwrap_or_default();
        longfred_app::usb_port::PortDemand { wifi, battery }
    })
    .await;
}

/// Wi-Fi connection state machine over the plugged-in dongle (W4, D26).
#[embassy_executor::task]
async fn wifi_task() {
    // In a static: the drivers' scan tables and WPA3 state are kept out of
    // the task future (RAM the same, no large future to move).
    static WIFI: static_cell::StaticCell<board::wifi::DongleWifi> = static_cell::StaticCell::new();
    longfred_app::net::wifi::run_connection(WIFI.init(board::wifi::DongleWifi::new())).await;
}

type NetDevice =
    longfred_aic8800::net::NetDevice<'static, { board::dongle::NET_RX }, { board::dongle::NET_TX }>;

/// embassy-net stack (DHCP, sockets).
#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, NetDevice>) -> ! {
    runner.run().await
}

/// Programming mode: Soft-AP on the plugged-in dongle (W6).
#[embassy_executor::task]
async fn soft_ap_task(ssid: heapless::String<32>, psk: heapless::String<AP_PSK_LEN>) {
    board::wifi::run_soft_ap(&ssid, &psk, Trng::new()).await;
}

/// HTTP: programming mode (settings + firmware) or station (firmware upload
/// while enabled from the menu, W9). One task for both: the modes exclude
/// each other and share the pool.
#[embassy_executor::task]
async fn http_task(
    stack: embassy_net::Stack<'static>,
    rec: &'static Mutex<CriticalSectionRawMutex, PersistRecord>,
    u2: &'static Mutex<NoopRawMutex, Nor>,
    station: bool,
) {
    let mut fw = board::ota::Lpc55Ota::new(u2);
    if station {
        provisioning::http::serve_sta(stack, rec, &mut fw).await;
    } else {
        provisioning::http::serve_ap(stack, rec, &mut fw).await;
    }
}

/// Confirm a new firmware after an update (or log a revert).
#[embassy_executor::task]
async fn boot_confirm_task(u2: &'static Mutex<NoopRawMutex, Nor>) {
    board::ota::confirm_boot(u2).await;
}

/// The record loaded by the storage task (`None` after 3 s: RAM defaults).
async fn boot_record() -> Option<PersistRecord> {
    for _ in 0..300 {
        if let Some(r) = longfred_app::storage::PERSIST_LOADED.try_get() {
            return Some(r);
        }
        embassy_time::Timer::after_millis(10).await;
    }
    None
}

#[embassy_executor::task]
async fn link_task() {
    longfred_app::link::run().await;
}

#[embassy_executor::task]
async fn loconet_task(uart: LpcLnUart) {
    longfred_app::loconet::run(uart).await;
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    rtt_target::rtt_init_log!();
    system::set_reset_hook(cortex_m::peripheral::SCB::sys_reset);
    let p = embassy_nxp::init(embassy_nxp::config::Config::default());
    platform::register(Platform {
        variant: &board::DESCRIPTOR,
        battery_factor: board::power::battery_factor(config::BATTERY_DIVIDER),
    });
    log::info!(
        "LongFred v1b {} {} (Wi-Fi: {}; pack {} mAh, charge {} C)",
        board::image::IMAGE.name,
        env!("CARGO_PKG_VERSION"),
        board::image::IMAGE.drivers,
        config::PACK_MAH,
        longfred_proto::fmt::Fixed::new(config::CHARGE_C, 2)
    );
    if let Some(cause) = board::fault::take() {
        log::warn!(
            "boot: previous run ended with {cause:?}",
            cause = Brief(&cause)
        );
    }

    // FC1 I²C: SDA PIO0_13 (pin 71), SCL PIO0_14 (pin 72).
    static I2C_BUS: static_cell::StaticCell<I2cBus> = static_cell::StaticCell::new();
    let i2c_bus = I2C_BUS.init(Mutex::new(I2c::new(
        p.I2C1,
        p.PIO0_14,
        p.PIO0_13,
        Irqs,
        i2c::Config::new(400_000),
    )));

    let ln = LpcLnUart::new(p.USART2, p.PIO1_25, p.PIO0_27, p.USART7, p.PIO0_20, Irqs);

    // U2 on the HS_SPI pins, bit-banged until a Flexcomm 8 driver exists (B4).
    let flash_spi = BitBangSpi::new(
        Output::new(p.PIO1_2, Level::Low),
        Output::new(p.PIO0_26, Level::Low),
        Input::new(p.PIO1_3, Pull::Up),
        Output::new(p.PIO1_1, Level::High),
    );
    let mut nor = SpiNor::new(flash_spi);
    let u2_ok = match nor.init().await {
        Ok(id) if id == GD25Q64_ID => {
            log::info!("storage: U2 GD25Q64 ok");
            true
        }
        Ok(id) => {
            log::error!("storage: U2 JEDEC ID {id:02x?}, settings stay in RAM");
            false
        }
        Err(e) => {
            log::error!(
                "storage: U2 not detected ({e:?}), settings stay in RAM",
                e = Brief(&e)
            );
            false
        }
    };
    static U2: static_cell::StaticCell<Mutex<NoopRawMutex, Nor>> = static_cell::StaticCell::new();
    let u2: &'static Mutex<NoopRawMutex, Nor> = U2.init(Mutex::new(nor));
    spawn_or_reset!(
        spawner,
        storage_task(u2_ok.then(|| SharedNor::new(u2))),
        "storage"
    );
    system::set_isp_hook(board::usbcfg::enter_isp);
    let usb = board::usb0::Driver::new(p.USB0, p.PIO0_22, Irqs);
    spawn_or_reset!(spawner, usb_task(usb, SharedNor::new(u2)), "usb");
    // Expansion port: `USB_A_EN` (PIO1_29, 100 k pull-down) off until the port
    // policy wants it; `USB_A_OC` (PIO1_30) as USB1_OVERCURRENTN (function 4).
    let usb_a_en = Output::new(p.PIO1_29, Level::Low);
    embassy_nxp::pac::IOCON.pio1(30).modify(|w| {
        w.set_func(embassy_nxp::pac::iocon::vals::PioFunc::Alt4);
        w.set_digimode(embassy_nxp::pac::iocon::vals::PioDigimode::Digital);
    });
    let record = boot_record().await;
    let programming = record.as_ref().is_some_and(|r| r.programming_mode);
    let host = board::usb1_host::Usb1Host::new(p.USBHSD, Irqs);
    spawn_or_reset!(
        spawner,
        dongle_task(host, usb_a_en, SharedNor::new(u2), programming),
        "dongle"
    );
    // `/MCP_INTA` (PIO1_28): open-drain INT of both TCA9555, R22 10 k pull-up on board.
    let mcp_int = Input::new(p.PIO1_28, Pull::Up);
    spawn_or_reset!(
        spawner,
        expander_task(SharedI2c::new(i2c_bus), mcp_int),
        "expanders"
    );
    spawn_or_reset!(spawner, charger_task(SharedI2c::new(i2c_bus)), "charger");
    let adc = embassy_nxp::adc::Adc::new(p.ADC0, Irqs, board::power::adc_config());
    let power_pins = board::power::PowerPins {
        vbat: p.PIO0_31,
        cc1: p.PIO0_15,
        cc2: p.PIO1_8,
    };
    spawn_or_reset!(spawner, power_task(adc, power_pins), "power");
    let display_pins = board::display::DisplayPins {
        spi: p.SPI3,
        cs: p.PIO0_4,
        dc: p.PIO1_27,
        rst: p.PIO1_31,
        sck: p.PIO0_6,
        mosi: p.PIO0_3,
        busy: p.PIO0_19,
        scratch_sck: p.PIO0_0,
    };
    spawn_or_reset!(
        spawner,
        display_task(SharedI2c::new(i2c_bus), display_pins),
        "display"
    );
    spawn_or_reset!(spawner, bridge_task(), "bridge");
    // `ENC_PU` (PIO0_1) feeds the 2.2 k pull-ups of the encoder contacts.
    let enc_pu = Output::new(p.PIO0_1, Level::High);
    let enc_a = Input::new(p.PIO1_7, Pull::Up);
    let enc_b = Input::new(p.PIO0_17, Pull::Up);
    spawn_or_reset!(
        spawner,
        controls::encoder_task(enc_pu, enc_a, enc_b),
        "encoder"
    );
    let enc_sw = Input::new(p.PIO0_28, Pull::Up);
    spawn_or_reset!(spawner, controls::encoder_button_task(enc_sw), "encoder-sw");
    let estop = Input::new(p.PIO1_4, Pull::Up);
    spawn_or_reset!(spawner, controls::estop_task(estop), "estop");
    let mut seed_rng = Trng::new();
    let seed = (u64::from(seed_rng.next_u32()) << 32) | u64::from(seed_rng.next_u32());
    if u2_ok {
        spawn_or_reset!(spawner, boot_confirm_task(u2), "ota-confirm");
    }
    match record {
        Some(rec) if programming => spawn_programming(spawner, rec, seed, u2),
        record => {
            spawn_station(spawner, seed, record.unwrap_or_default(), u2);
            spawn_or_reset!(spawner, link_task(), "link");
            spawn_or_reset!(spawner, loconet_task(ln), "loconet");
            spawn_or_reset!(spawner, domain::task::task(), "domain");
            spawn_or_reset!(spawner, domain::task::watchdog_task(), "domain-wdt");
        }
    }

    loop {
        embassy_time::Timer::after_secs(60).await;
    }
}

/// Sockets of the one embassy-net stack: station or programming mode, never
/// both (one boot = one mode), so they share the resources and the record
/// below (`mem-optimizations.md` R3, step 1: −5 KiB).
const SOCKETS: usize =
    if longfred_app::config::sizes::NET_SOCKETS > longfred_app::config::sizes::PROG_NET_SOCKETS {
        longfred_app::config::sizes::NET_SOCKETS
    } else {
        longfred_app::config::sizes::PROG_NET_SOCKETS
    };
static NET_RESOURCES: static_cell::StaticCell<embassy_net::StackResources<SOCKETS>> =
    static_cell::StaticCell::new();
/// Record served by the HTTP task (settings page / OTA) of either mode.
static HTTP_REC: static_cell::StaticCell<Mutex<CriticalSectionRawMutex, PersistRecord>> =
    static_cell::StaticCell::new();

/// Station: embassy-net (DHCP) over the dongle bridge + the shared network
/// tasks, as on the ESP32-C6 boards (W4).
fn spawn_station(
    spawner: Spawner,
    seed: u64,
    rec: PersistRecord,
    u2: &'static Mutex<NoopRawMutex, Nor>,
) {
    let mut net_config = embassy_net::Config::default();
    net_config.ipv4 = longfred_app::net::wifi::dhcp_config_with_hostname();
    let (stack, runner) = embassy_net::new(
        board::dongle::NET.device(),
        net_config,
        NET_RESOURCES.init(embassy_net::StackResources::new()),
        seed,
    );
    spawn_or_reset!(spawner, wifi_task(), "wifi");
    spawn_or_reset!(spawner, net_task(runner), "net");
    spawn_or_reset!(
        spawner,
        longfred_app::net::wifi::status_task(stack),
        "net-status"
    );
    spawn_or_reset!(
        spawner,
        longfred_app::net::wifi::config_task(stack),
        "net-config"
    );
    spawn_or_reset!(spawner, longfred_app::net::session::task(stack), "session");
    spawn_or_reset!(
        spawner,
        longfred_app::net::handset_http::task(stack),
        "pairing-http"
    );
    spawn_or_reset!(spawner, longfred_app::net::mdns::task(stack, ""), "mdns");
    spawn_or_reset!(spawner, longfred_app::net::ping::task(stack), "ping");
    let rec = HTTP_REC.init(Mutex::new(rec));
    spawn_or_reset!(spawner, http_task(stack, rec, u2, true), "http-ota");
}

/// Programming mode (D23): Soft-AP `longfred_prog_XXXXXX` with the stored
/// WPA2 passphrase, static 192.168.4.1, DHCP, settings page, OLED wizard.
/// No domain, no LocoNet (as on ESP).
fn spawn_programming(
    spawner: Spawner,
    rec: PersistRecord,
    seed: u64,
    u2: &'static Mutex<NoopRawMutex, Nor>,
) {
    longfred_app::ui::i18n::set_language(rec.language);
    let ssid = provisioning::ap_ssid_from_uuid(&rec.device.uuid);
    let psk = rec.ap_psk.clone();
    log::info!("boot: programming mode, Soft-AP {}", ssid.as_str());
    let (stack, runner) = embassy_net::new(
        board::dongle::NET.device(),
        embassy_net::Config::ipv4_static(provisioning::static_ap_config()),
        NET_RESOURCES.init(embassy_net::StackResources::new()),
        seed,
    );
    let rec = HTTP_REC.init(Mutex::new(rec));
    spawn_or_reset!(spawner, soft_ap_task(ssid.clone(), psk.clone()), "soft-ap");
    spawn_or_reset!(spawner, net_task(runner), "prog-net");
    spawn_or_reset!(spawner, http_task(stack, rec, u2, false), "prog-http");
    spawn_or_reset!(spawner, provisioning::dhcp_task(stack), "prog-dhcp");
    spawn_or_reset!(spawner, provisioning::pairing_ui_task(ssid, psk), "prog-ui");
    spawn_or_reset!(
        spawner,
        provisioning::sync_persist_task(rec),
        "prog-persist"
    );
}

/// Panic: log, remember the cause for the next boot, reset (plan v1b §5.1).
/// The message (with file and line) only with the feature `panic-info`:
/// formatting `PanicInfo` keeps every panic location and source path in the
/// image (~67 KiB in `longfred-v1b-ax`, `mem-optimizations.md` A1).
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    #[cfg(feature = "panic-info")]
    log::error!("panic: {info}");
    #[cfg(not(feature = "panic-info"))]
    {
        let _ = info;
        log::error!("panic");
    }
    board::fault::record(board::fault::ResetCause::Panic);
    cortex_m::peripheral::SCB::sys_reset()
}
