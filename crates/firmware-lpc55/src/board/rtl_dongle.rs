//! RTL8811AU / RTL8821AU on the expansion port (plan v1b §9.6, WR1–WR3;
//! cecha `wifi-rtl8821a`, obraz `longfred-v1b-rtl`): register access over
//! endpoint 0 (vendor requests), power-on, eFuse → MAC, the MAC bring-up of
//! `rtw88xxa_power_on` (FIFO, LLT, firmware `rtw8821a_fw.bin` from the `LFAB`
//! container in U2, queues for the dongle's bulk-OUT endpoints, EDCA, …),
//! BB/RF, channel and TX power; then the runtime
//! ([`longfred_rtl8821a::runtime::serve`]) with the station SME in the Wi-Fi
//! task ([`super::wifi`]).
//!
//! [DO WERYFIKACJI na płytce z Archer T2U Nano: całość.]

use embassy_time::{Duration, Timer, with_timeout};
use longfred_80211::stages::Stages;
use longfred_80211::usb_enum::Function;
use longfred_app::brief::Brief;
use longfred_app::storage::ab::NorFlash;
use longfred_app::usb_port::{BringUp, PortDemand};
use longfred_rtl8821a::hci::{self, RegIo};
use longfred_rtl8821a::phy::{self, Bw, PhyEfuse};
use longfred_rtl8821a::phy_table::PhyCond;
use longfred_rtl8821a::runtime::{self, BulkIn, BulkOut, Shared, Up};
use longfred_rtl8821a::txpower::{Regd, TxPower, rate};
use longfred_rtl8821a::{chip, efuse, mac_init, power};

use super::dongle::{ADDRESS, LfabFiles, NET};
use super::usb1_host::{EpType, Pipe, Usb1Host, UsbError};

/// Register I/O over the control endpoint.
pub struct UsbRegs {
    ep0: Pipe,
}

impl RegIo for UsbRegs {
    type Error = UsbError;

    async fn read(&mut self, addr: u16, buf: &mut [u8]) -> Result<(), UsbError> {
        let len = u16::try_from(buf.len()).map_err(|_| UsbError::TooLarge)?;
        let n = with_timeout(
            Duration::from_millis(500),
            self.ep0.control(hci::setup_read(addr, len), buf),
        )
        .await
        .unwrap_or(Err(UsbError::Transfer))?;
        if n == buf.len() {
            Ok(())
        } else {
            Err(UsbError::Transfer)
        }
    }

    async fn write(&mut self, addr: u16, data: &[u8]) -> Result<(), UsbError> {
        let mut b = [0u8; hci::MAX_BLOCK];
        let d = b.get_mut(..data.len()).ok_or(UsbError::TooLarge)?;
        d.copy_from_slice(data);
        let len = u16::try_from(data.len()).map_err(|_| UsbError::TooLarge)?;
        with_timeout(
            Duration::from_millis(500),
            self.ep0.control(hci::setup_write(addr, len), d),
        )
        .await
        .unwrap_or(Err(UsbError::Transfer))?;
        Ok(())
    }

    async fn delay_us(&mut self, us: u32) {
        Timer::after(Duration::from_micros(u64::from(us))).await;
    }
}

/// Radio of the station SME (Wi-Fi task) ↔ dongle task.
pub static RTL: Shared = Shared::new();

/// Bulk IN of the dongle.
pub struct PipeIn(Pipe);

impl BulkIn for PipeIn {
    type Error = UsbError;

    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, UsbError> {
        self.0.bulk_in(buf).await
    }
}

/// Bulk OUT endpoints in descriptor order.
pub struct PipesOut(heapless::Vec<Pipe, 4>);

impl BulkOut for PipesOut {
    type Error = UsbError;

    async fn send(&mut self, ep: usize, data: &[u8]) -> Result<(), UsbError> {
        let p = self.0.get_mut(ep).ok_or(UsbError::TooLarge)?;
        // `URB_ZERO_PACKET` as rtw88.
        with_timeout(Duration::from_millis(500), p.bulk_out(data, true))
            .await
            .unwrap_or(Err(UsbError::Transfer))
    }
}

/// A dongle that is up.
pub struct RtlUp {
    io: UsbRegs,
    rx: PipeIn,
    out: PipesOut,
    up: Up,
}

/// Runtime until the dongle goes away or Wi-Fi is no longer wanted (or the
/// battery is too low).
pub async fn run_session(host: &Usb1Host, s: RtlUp, wanted: &mut impl FnMut() -> PortDemand) {
    let RtlUp {
        mut io,
        mut rx,
        mut out,
        up,
    } = s;
    let watch = async {
        while host.connected() && wanted().keep() {
            Timer::after(Duration::from_millis(200)).await;
        }
        log::info!("rtl: runtime stops (detached, not wanted or battery low)");
    };
    if let embassy_futures::select::Either::Second(e) = embassy_futures::select::select(
        watch,
        runtime::serve(&RTL, &mut io, &mut rx, &mut out, &NET, up),
    )
    .await
    {
        log::warn!("rtl: runtime ended ({e:?})", e = Brief(&e));
    }
}

/// Power-on, eFuse, firmware, BB/RF, TX power (WR1–WR2) and the pipes.
///
/// # Errors
/// The [`BringUp`] outcome for the port policy.
#[allow(
    clippy::too_many_lines,
    reason = "one power-on sequence of the chip, stage by stage as rtw88 does it"
)]
pub async fn bring_up<F: NorFlash>(
    host: &mut Usb1Host,
    f: &Function,
    flash: &mut F,
) -> Result<RtlUp, BringUp> {
    let Function::Wlan {
        data_in, bulk_outs, ..
    } = *f
    else {
        return Err(BringUp::Failed);
    };
    let ep0 = host
        .pipe(ADDRESS, 0, EpType::Control, 64, hci::MAX_BLOCK)
        .ok_or(BringUp::Failed)?;
    let mut io = UsbRegs { ep0 };
    // Stage times of the bring-up (review S5): nothing here was measured on
    // hardware, and the suspects are the eFuse (512 bytes, one control
    // transfer each) and the firmware read from U2 over the bit-banged SPI.
    let mut st = Stages::new();
    let mut files = LfabFiles::open(&mut *flash, longfred_app::usbcfg::blob::BLOB_BASE).await;
    if !files.present() {
        return Err(BringUp::NoFirmware);
    }
    let open_ms = st.lap();
    let v = chip::read_version(&mut io)
        .await
        .map_err(|e| fail("version", &Brief(&e)))?;
    log::info!("rtl: SYS_CFG1 {:#010x}, cut {}", v.raw, v.cut);
    power::init_power_on(&mut io, v.cut)
        .await
        .map_err(|e| fail("power on", &Brief(&e)))?;
    let power_ms = st.lap();
    let mut phy = [0u8; efuse::PHYS_SIZE];
    efuse::read_physical(&mut io, &mut phy)
        .await
        .map_err(|e| fail("efuse", &Brief(&e)))?;
    let mut log_map = [0u8; efuse::LOG_SIZE];
    efuse::logical_map::<UsbError>(&phy, &mut log_map)
        .map_err(|e| fail("efuse map", &Brief(&e)))?;
    let mac = efuse::mac(&log_map).ok_or_else(|| fail_on("efuse", "no MAC"))?;
    let efuse_ms = st.lap();
    let bulkout = f.bulk_out_count();
    let up = match mac_init::power_on(&mut io, &mut files, bulkout).await {
        Ok(up) => {
            log::info!(
                "rtl: MAC up — firmware v{}.{} ({} B), {} bulk OUT, BT {}, MAC {:02x?}",
                up.firmware.version,
                up.firmware.subversion,
                up.firmware.size,
                bulkout,
                up.btcoex,
                mac
            );
            up
        }
        Err(mac_init::InitError::Firmware(longfred_rtl8821a::fw::FwError::Missing)) => {
            return Err(BringUp::NoFirmware);
        }
        Err(e) => return Err(fail("MAC power-on", &Brief(&e))),
    };
    let firmware_ms = st.lap();
    // BB/RF from the tables, 2.4 GHz, rest of the power-on, channel 1.
    // The 8821A on RTL8811AU: RFE 0, no external PA/LNA (rtw88).
    let pe = PhyEfuse::from_map(&log_map);
    let cond = PhyCond::usb(v.cut, 0);
    let btcoex = up.btcoex;
    phy::bb_rf_config(&mut io, cond, &pe)
        .await
        .map_err(|e| fail("BB/RF config", &Brief(&e)))?;
    phy::switch_band(&mut io, phy::Band::G2, btcoex, &pe)
        .await
        .map_err(|e| fail("band", &Brief(&e)))?;
    phy::power_on_tail(&mut io)
        .await
        .map_err(|e| fail("power-on tail", &Brief(&e)))?;
    phy::set_channel(&mut io, 1, Bw::B20, phy::sc::DONT_CARE, btcoex, &pe)
        .await
        .map_err(|e| fail("channel", &Brief(&e)))?;
    let tables_ms = st.lap();
    // Regulatory domain ETSI until a country setting exists (O10).
    let pwr = TxPower::new(&log_map, Regd::Etsi);
    let tbl = pwr
        .apply(&mut io, phy::Band::G2, Bw::B20, [1, 0, 0], false)
        .await
        .map_err(|e| fail("TX power", &Brief(&e)))?;
    log::info!(
        "rtl: PHY up on channel 1 (crystal {:#04x}, TX index CCK {} OFDM {} MCS7 {})",
        pe.crystal_cap,
        tbl[usize::from(rate::R11M)],
        tbl[usize::from(rate::R54M)],
        tbl[usize::from(rate::MCS7)]
    );
    let txpower_ms = st.lap();
    let (u2_bytes, u2_ms) = files.io();
    log::info!(
        "rtl: bring-up {} ms (container {} ms, version+power {} ms, efuse {} ms, \
         firmware {} ms, BB/RF+channel {} ms, TX power {} ms; U2 {} B in {} ms)",
        st.total(),
        open_ms,
        power_ms,
        efuse_ms,
        firmware_ms,
        tables_ms,
        txpower_ms,
        u2_bytes,
        u2_ms
    );
    // Bulk pipes: IN (one MPDU per transfer), OUT per endpoint.
    let open = |host: &mut Usb1Host, ep: longfred_80211::usb_enum::BulkEp, len: usize| {
        host.pipe(ADDRESS, ep.address & 0x0F, EpType::Bulk, ep.max_packet, len)
    };
    let rx = open(host, data_in, runtime::RX_TRANSFER).ok_or_else(|| fail_on("pipes", "IN"))?;
    let mut outs = heapless::Vec::new();
    for ep in bulk_outs.into_iter().flatten() {
        let p = open(host, ep, 1664).ok_or_else(|| fail_on("pipes", "OUT"))?;
        let _ = outs.push(p);
    }
    Ok(RtlUp {
        io,
        rx: PipeIn(rx),
        out: PipesOut(outs),
        up: Up {
            mac,
            btcoex,
            phy: pe,
            txpwr: pwr,
            bulkout,
            channel: 1,
        },
    })
}

fn fail(step: &str, e: &dyn core::fmt::Debug) -> BringUp {
    log::error!("rtl: {step} failed: {e:?}");
    BringUp::Failed
}

/// As [`fail`] with a plain reason (no `Debug` of `str` in the image).
fn fail_on(step: &str, why: &str) -> BringUp {
    log::error!("rtl: {step} failed: {why}");
    BringUp::Failed
}
