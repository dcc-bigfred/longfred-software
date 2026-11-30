//! LongFred v1b entry point (B0 skeleton): platform registration, logging over
//! RTT, reset hook, storage, domain, link manager and the LocoNet session.
//!
//! Inputs (B1): TCA9555 expanders (polling), encoder / encoder push / `EStop`
//! on PINT; OLED with SPI/I²C autodetection (B2); battery, CC and SGM41511
//! (B3); settings in U2 (B4); USB0 CDC-ACM configuration link + ROM ISP
//! (B6); expansion port policy, USB1 host and AIC8800 bring-up (W1–W3).
//! Not yet here (see `docs/plans/v1b/etapy.md`): sleep (B5), Wi-Fi runtime
//! (W4–W9).

#![no_std]
#![no_main]

use core::panic::PanicInfo;

use embassy_executor::Spawner;
use embassy_nxp::gpio::{Input, Level, Output, Pull};
use embassy_nxp::i2c::{self, I2c};
use embassy_nxp::{Async, bind_interrupts, peripherals};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use longfred_app::board::platform::{self, Platform};
use longfred_app::board::surfaces::LongFredSurface;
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

bind_interrupts!(struct Irqs {
    FLEXCOMM1 => i2c::InterruptHandler<peripherals::I2C1>;
    ADC0 => embassy_nxp::adc::InterruptHandler<peripherals::ADC0>;
    USB0 => board::usb0::InterruptHandler;
    USB1 => board::usb1_host::InterruptHandler;
});

/// Shared I²C bus (FC1, 400 kHz): TCA9555 x2, SGM41511 (B3), OLED in I²C mode (B2).
use board::i2c_bus::{I2cBus, RecoveringI2c as SharedI2c};

#[embassy_executor::task]
async fn expander_task(i2c: SharedI2c, mut int: Input<'static>) {
    longfred_app::input::tca9555::run(
        i2c,
        board::inputs::EXPANDERS,
        &board::inputs::MAP,
        // `None` = no free PINT channel: falls back to 10 ms polling.
        async || {
            let _ = int.wait_for_low().await;
        },
    )
    .await;
}

#[embassy_executor::task]
async fn charger_task(i2c: SharedI2c) {
    use core::sync::atomic::Ordering;
    longfred_app::power::charger::run(i2c, config::PACK_MAH, config::CHARGE_C, || {
        board::power::INPUT_LIMIT_MA.load(Ordering::Relaxed)
    })
    .await;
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
        Err(e) => log::error!("oled: FC3 setup failed: {e:?}"),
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
    let port = board::usbcfg::CdcPort::new(class);
    embassy_futures::join::join(
        usb.run(),
        longfred_app::usbcfg::run(port, blob, env!("CARGO_PKG_VERSION")),
    )
    .await;
}

/// Expansion port + USB Wi-Fi dongle (W1–W3).
#[embassy_executor::task]
async fn dongle_task(host: board::usb1_host::Usb1Host, en: Output<'static>, u2: SharedU2) {
    board::dongle::run(host, en, u2, || {
        let wifi = !longfred_app::link::current().is_loconet();
        let battery = longfred_app::power::wifi_gate::WIFI_POWER_OK
            .try_get()
            .unwrap_or(true);
        (wifi, battery)
    })
    .await;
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
        "LongFred v1b {} (pack {} mAh, charge {} C)",
        env!("CARGO_PKG_VERSION"),
        config::PACK_MAH,
        config::CHARGE_C
    );

    // FC1 I²C: SDA PIO0_13 (pin 71), SCL PIO0_14 (pin 72).
    static I2C_BUS: static_cell::StaticCell<I2cBus> = static_cell::StaticCell::new();
    let i2c_bus = I2C_BUS.init(Mutex::new(I2c::new(
        p.I2C1,
        p.PIO0_14,
        p.PIO0_13,
        Irqs,
        i2c::Config::new(400_000),
    )));

    let ln = LpcLnUart::new(p.USART2, p.PIO1_25, p.PIO0_27, p.USART7, p.PIO0_20);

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
        other => {
            log::error!("storage: U2 not detected ({other:?}), settings stay in RAM");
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
    let host = board::usb1_host::Usb1Host::new(p.USBHSD, Irqs);
    spawn_or_reset!(
        spawner,
        dongle_task(host, usb_a_en, SharedNor::new(u2)),
        "dongle"
    );
    // `/MCP_INTA` (PIO1_28): open-drain INT of both TCA9555, 100 k pull-up on board.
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
    let enc_a = Input::new(p.PIO1_7, Pull::Up);
    let enc_b = Input::new(p.PIO0_17, Pull::Up);
    spawn_or_reset!(spawner, controls::encoder_task(enc_a, enc_b), "encoder");
    let enc_sw = Input::new(p.PIO0_28, Pull::Up);
    spawn_or_reset!(spawner, controls::encoder_button_task(enc_sw), "encoder-sw");
    let estop = Input::new(p.PIO1_4, Pull::Up);
    spawn_or_reset!(spawner, controls::estop_task(estop), "estop");
    spawn_or_reset!(spawner, link_task(), "link");
    spawn_or_reset!(spawner, loconet_task(ln), "loconet");
    spawn_or_reset!(spawner, domain::task::task(), "domain");
    spawn_or_reset!(spawner, domain::task::watchdog_task(), "domain-wdt");

    loop {
        embassy_time::Timer::after_secs(60).await;
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    log::error!("panic: {info}");
    cortex_m::peripheral::SCB::sys_reset()
}
