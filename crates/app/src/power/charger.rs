//! SGM41511 charger (U3, I²C 0x6B): register contract and status
//! (plan v1b §6.7, `v1a/charging.md` "Konfiguracja rejestrów").
//!
//! Battery safety is priority 1: after a watchdog expiry the chip falls back to
//! ICHG 2040 mA / VREG 4.208 V. The contract therefore starts with `WD_RST`,
//! disables the watchdog, is re-applied on every nINT / I²C error / 30 s check,
//! and the critical fields are read back.
//!
//! Field positions follow the TI BQ25601 map, with which the SGM41511 is
//! register compatible; the field widths and defaults match the SGM41511 notes
//! (ICHG 60 mA/LSB default 2040 mA, VREG 3.856 V + 32 mV/LSB default 4.208 V).
//! [DO WERYFIKACJI] every bit position against the full SGM41511 datasheet
//! before the first charge on hardware.
//!
//! All writes are read-modify-write: bits not named here keep their value.

use crate::brief::Brief;
use embedded_hal_async::i2c::I2c;

/// 7-bit I²C address.
pub const ADDR: u8 = 0x6B;

/// Hard cap of the charge current (D18: stays at the v1a value).
pub const ICHG_MAX_MA: u16 = 960;
/// Hard cap of the input current (L4 / FB1 rating, charging.md D7).
pub const IINDPM_MAX_MA: u16 = 1500;
/// USB default input current.
pub const IINDPM_DEFAULT_MA: u16 = 500;

/// One field write: register, mask, value (already shifted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub reg: u8,
    pub mask: u8,
    pub value: u8,
}

const fn field(reg: u8, mask: u8, value: u8) -> Field {
    Field { reg, mask, value }
}

/// `round(pack_mah × charge_c / 60)`, capped at 960 mA (code 16).
#[must_use]
pub fn ichg_code(pack_mah: u16, charge_c: f32) -> u8 {
    let ma = f32::from(pack_mah) * charge_c.clamp(0.0, 1.0);
    // Non-negative and ≤ 65535 × 1.0 / 60 + 0.5: fits u32; clamped to 16 below.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let code = (ma / 60.0 + 0.5) as u32;
    u8::try_from(code.min(u32::from(ICHG_MAX_MA / 60))).unwrap_or(u8::MAX)
}

/// Pre-charge / termination current ≈ C/10, `60 mA + code × 60 mA`, code 0..=15.
#[must_use]
pub fn iterm_code(pack_mah: u16) -> u8 {
    let ma = u32::from(pack_mah) / 10;
    let steps = (ma + 30) / 60; // round to 60 mA
    u8::try_from(steps.saturating_sub(1).min(15)).unwrap_or(15)
}

/// Input current limit code: `100 mA + code × 100 mA`, capped at 1500 mA.
#[must_use]
pub fn iindpm_code(ma: u16) -> u8 {
    let ma = ma.clamp(100, IINDPM_MAX_MA);
    u8::try_from((ma - 100) / 100).unwrap_or(u8::MAX)
}

/// What the USB-C source advertises on CC (sink with Rd 5.1 kΩ).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CcAdvert {
    /// No source / open.
    None,
    /// Default USB power (500 mA / 900 mA).
    Default,
    /// 1.5 A.
    Current1A5,
    /// 3.0 A.
    Current3A0,
}

/// Classify the higher of the two CC voltages (charging.md table).
#[must_use]
pub fn cc_advert(cc1_mv: u16, cc2_mv: u16) -> CcAdvert {
    match cc1_mv.max(cc2_mv) {
        250..=610 => CcAdvert::Default,
        700..=1160 => CcAdvert::Current1A5,
        1310..=2040 => CcAdvert::Current3A0,
        _ => CcAdvert::None,
    }
}

/// Input current limit for an advertisement (never above 1.5 A, D7).
#[must_use]
pub const fn iindpm_for(advert: CcAdvert) -> u16 {
    match advert {
        CcAdvert::None | CcAdvert::Default => IINDPM_DEFAULT_MA,
        CcAdvert::Current1A5 | CcAdvert::Current3A0 => IINDPM_MAX_MA,
    }
}

/// `WD_RST` (REG01 bit 6): first write of every contract application.
pub const WD_RST: Field = field(0x01, 0x40, 0x40);

/// Register contract for a pack (`charging.md`), applied after [`WD_RST`].
#[must_use]
pub fn contract(pack_mah: u16, charge_c: f32, iindpm_ma: u16) -> [Field; 13] {
    let term = iterm_code(pack_mah);
    [
        // REG00: EN_HIZ = 0, IINDPM[4:0].
        field(0x00, 0x80, 0x00),
        field(0x00, 0x1F, iindpm_code(iindpm_ma)),
        // REG01: OTG_CONFIG = 0, CHG_CONFIG = 1, SYS_MIN[3:1] = 110 (3.6 V).
        field(0x01, 0x20, 0x00),
        field(0x01, 0x10, 0x10),
        field(0x01, 0x0E, 0b110 << 1),
        // REG02: ICHG[5:0].
        field(0x02, 0x3F, ichg_code(pack_mah, charge_c)),
        // REG03: IPRECHG[7:4], ITERM[3:0].
        field(0x03, 0xFF, (term << 4) | term),
        // REG04: VREG[7:3] = 01000 (4.112 V), VRECHG = 1 (200 mV).
        field(0x04, 0xF8, 0b01000 << 3),
        field(0x04, 0x01, 0x01),
        // REG05: WATCHDOG[5:4] = 00 (off), TREG bit 1 = 0 (80 °C).
        field(0x05, 0x30, 0x00),
        field(0x05, 0x02, 0x00),
        // REG06: VINDPM[3:0] = 0110 (4.5 V).
        field(0x06, 0x0F, 0b0110),
        // REG07: BATFET_DIS bit 5 = 0, JEITA_VSET bit 4 = 0.
        field(0x07, 0x30, 0x00),
    ]
}

/// Fields read back after applying the contract (charge voltage/current, watchdog).
#[must_use]
pub fn critical(contract: &[Field; 13]) -> [Field; 4] {
    [contract[5], contract[7], contract[9], contract[3]]
}

/// VBUS source type (REG08[7:5]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VbusStat {
    None,
    UsbHost,
    Adapter,
    Otg,
    Unknown,
}

/// Charge state (REG08[4:3]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChargeStat {
    NotCharging,
    PreCharge,
    FastCharge,
    Done,
}

/// Decoded REG08 + REG09.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChargerStatus {
    pub vbus: VbusStat,
    pub charge: ChargeStat,
    pub power_good: bool,
    /// NTC outside the window (charging paused by hardware).
    pub ntc_fault: bool,
    /// The watchdog expired since the last read (contract must be re-applied).
    pub watchdog_fault: bool,
}

impl ChargerStatus {
    /// Decode REG08 (system status) and REG09 (fault, read-to-clear).
    #[must_use]
    pub const fn decode(reg08: u8, reg09: u8) -> Self {
        Self {
            vbus: match reg08 >> 5 {
                0 => VbusStat::None,
                1 => VbusStat::UsbHost,
                3 => VbusStat::Adapter,
                7 => VbusStat::Otg,
                _ => VbusStat::Unknown,
            },
            charge: match (reg08 >> 3) & 0x03 {
                0 => ChargeStat::NotCharging,
                1 => ChargeStat::PreCharge,
                2 => ChargeStat::FastCharge,
                _ => ChargeStat::Done,
            },
            power_good: reg08 & 0x04 != 0,
            ntc_fault: reg09 & 0x07 != 0,
            watchdog_fault: reg09 & 0x80 != 0,
        }
    }

    /// USB plugged (charging or not).
    #[must_use]
    pub const fn usb_present(&self) -> bool {
        self.power_good
    }

    /// Current is flowing into the cell.
    #[must_use]
    pub const fn charging(&self) -> bool {
        matches!(self.charge, ChargeStat::PreCharge | ChargeStat::FastCharge)
    }
}

/// Charger error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChargerError<E> {
    /// I²C transfer failed.
    I2c(E),
    /// A critical field did not read back as written.
    Verify { reg: u8 },
}

async fn update<I: I2c>(i2c: &mut I, f: Field) -> Result<(), ChargerError<I::Error>> {
    let mut v = [0u8; 1];
    i2c.write_read(ADDR, &[f.reg], &mut v)
        .await
        .map_err(ChargerError::I2c)?;
    let new = (v[0] & !f.mask) | (f.value & f.mask);
    i2c.write(ADDR, &[f.reg, new])
        .await
        .map_err(ChargerError::I2c)
}

/// `WD_RST`, the whole contract, then read-back of the critical fields.
///
/// # Errors
/// I²C failure or a field that does not hold its value.
pub async fn apply<I: I2c>(
    i2c: &mut I,
    pack_mah: u16,
    charge_c: f32,
    iindpm_ma: u16,
) -> Result<(), ChargerError<I::Error>> {
    update(i2c, WD_RST).await?;
    let c = contract(pack_mah, charge_c, iindpm_ma);
    for f in c {
        update(i2c, f).await?;
    }
    verify(i2c, &c).await
}

/// Read back the critical fields of `c`.
///
/// # Errors
/// I²C failure or mismatch.
pub async fn verify<I: I2c>(i2c: &mut I, c: &[Field; 13]) -> Result<(), ChargerError<I::Error>> {
    for f in critical(c) {
        let mut v = [0u8; 1];
        i2c.write_read(ADDR, &[f.reg], &mut v)
            .await
            .map_err(ChargerError::I2c)?;
        if v[0] & f.mask != f.value & f.mask {
            return Err(ChargerError::Verify { reg: f.reg });
        }
    }
    Ok(())
}

/// Read and decode the status registers (REG09 clears on read).
///
/// # Errors
/// I²C failure.
pub async fn status<I: I2c>(i2c: &mut I) -> Result<ChargerStatus, ChargerError<I::Error>> {
    status_raw(i2c).await.map(|(s, _)| s)
}

/// [`status`] plus the raw REG08, REG09 and REG0A bytes (for the log).
///
/// # Errors
/// I²C failure.
pub async fn status_raw<I: I2c>(
    i2c: &mut I,
) -> Result<(ChargerStatus, [u8; 3]), ChargerError<I::Error>> {
    let mut v = [0u8; 3];
    i2c.write_read(ADDR, &[0x08], &mut v)
        .await
        .map_err(ChargerError::I2c)?;
    Ok((ChargerStatus::decode(v[0], v[1]), v))
}

/// Log the status registers when they change: charge state, thermal
/// regulation (REG08 bit 1), faults and NTC zone (REG09), VINDPM / IINDPM
/// limiting (REG0A bits 6 / 5). Lets a slow charge be told apart on the bench.
fn log_status(raw: [u8; 3]) {
    let [r08, r09, r0a] = raw;
    log::info!(
        "charger: REG08={r08:#04x} REG09={r09:#04x} REG0A={r0a:#04x} chrg={} pg={} therm={} ntc={} chrg_fault={} vindpm={} iindpm={}",
        (r08 >> 3) & 0x03,
        (r08 >> 2) & 1,
        (r08 >> 1) & 1,
        r09 & 0x07,
        (r09 >> 4) & 0x03,
        (r0a >> 6) & 1,
        (r0a >> 5) & 1,
    );
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    #[test]
    fn charge_current_codes() {
        assert_eq!(ichg_code(1200, 0.5), 10, "600 mA");
        assert_eq!(ichg_code(1100, 0.5), 9, "550 mA rounds to 540");
        assert_eq!(ichg_code(1200, 0.9), 16, "1080 mA capped at 960");
        assert_eq!(ichg_code(1100, 0.9), 16, "990 mA capped at 960");
        assert_eq!(ichg_code(500, 0.9), 8, "450 mA → 480");
        assert_eq!(ichg_code(100, 0.5), 1, "50 mA → 60");
    }

    #[test]
    fn term_and_input_codes() {
        assert_eq!(iterm_code(1200), 1, "120 mA (charging.md)");
        assert_eq!(iterm_code(500), 0, "50 mA → 60 mA minimum");
        assert_eq!(iterm_code(5000), 7, "500 mA → 480 mA");
        assert_eq!(iindpm_code(500), 4);
        assert_eq!(iindpm_code(1500), 14);
        assert_eq!(iindpm_code(3000), 14, "never above 1.5 A");
    }

    #[test]
    fn cc_classification() {
        assert_eq!(cc_advert(0, 0), CcAdvert::None);
        assert_eq!(cc_advert(400, 0), CcAdvert::Default);
        assert_eq!(cc_advert(0, 900), CcAdvert::Current1A5);
        assert_eq!(cc_advert(1600, 100), CcAdvert::Current3A0);
        assert_eq!(iindpm_for(CcAdvert::Current3A0), 1500);
        assert_eq!(iindpm_for(CcAdvert::None), 500);
    }

    #[test]
    fn contract_values() {
        let c = contract(1200, 0.5, 500);
        let reg = |r: u8| -> (u8, u8) {
            c.iter()
                .filter(|f| f.reg == r)
                .fold((0, 0), |(m, v), f| (m | f.mask, v | (f.value & f.mask)))
        };
        assert_eq!(reg(0x02), (0x3F, 10));
        assert_eq!(reg(0x04), (0xF9, 0x41), "VREG 01000 + VRECHG");
        assert_eq!(reg(0x05), (0x32, 0x00), "watchdog off, TREG 80 °C");
        assert_eq!(reg(0x01).1 & 0x30, 0x10, "OTG off, charging on");
        assert_eq!(reg(0x01).1 & 0x0E, 0x0C, "SYS_MIN 3.6 V");
        assert_eq!(
            WD_RST,
            Field {
                reg: 1,
                mask: 0x40,
                value: 0x40
            }
        );
    }

    #[test]
    fn status_decoding() {
        // USB host, fast charge, power good; NTC hot + watchdog fault.
        let s = ChargerStatus::decode(0b001_10_1_00, 0b1000_0101);
        assert_eq!(s.vbus, VbusStat::UsbHost);
        assert_eq!(s.charge, ChargeStat::FastCharge);
        assert!(s.power_good && s.charging() && s.ntc_fault && s.watchdog_fault);
        let idle = ChargerStatus::decode(0, 0);
        assert!(!idle.usb_present() && !idle.charging() && !idle.ntc_fault);
    }

    /// Fake chip: 16 registers, all writes logged.
    struct Chip {
        regs: [u8; 16],
        writes: std::vec::Vec<(u8, u8)>,
    }

    impl embedded_hal_async::i2c::ErrorType for Chip {
        type Error = core::convert::Infallible;
    }

    impl I2c for Chip {
        async fn transaction(
            &mut self,
            _addr: u8,
            ops: &mut [embedded_hal_async::i2c::Operation<'_>],
        ) -> Result<(), Self::Error> {
            let mut ptr = 0usize;
            for op in ops {
                match op {
                    embedded_hal_async::i2c::Operation::Write(w) => {
                        ptr = usize::from(w[0]);
                        if w.len() > 1 {
                            self.regs[ptr] = w[1];
                            self.writes.push((w[0], w[1]));
                        }
                    }
                    embedded_hal_async::i2c::Operation::Read(r) => {
                        for (i, b) in r.iter_mut().enumerate() {
                            *b = self.regs[ptr + i];
                        }
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn apply_starts_with_wd_rst_and_keeps_other_bits() {
        let mut chip = Chip {
            // Power-on defaults incl. bits we do not own (e.g. REG05 EN_TERM bit 7).
            regs: [
                0x17, 0x1A, 0xA2, 0x22, 0x58, 0x9F, 0x66, 0x4C, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
            writes: std::vec::Vec::new(),
        };
        let r = embassy_futures::block_on(apply(&mut chip, 1200, 0.5, 500));
        assert_eq!(r, Ok(()));
        assert_eq!(chip.writes[0].0, 0x01, "first write is REG01");
        assert_eq!(chip.writes[0].1 & 0x40, 0x40, "with WD_RST");
        assert_eq!(chip.regs[0x02] & 0x3F, 10);
        assert_eq!(chip.regs[0x02] & 0xC0, 0x80, "BOOST_LIM bit kept");
        assert_eq!(chip.regs[0x05] & 0x30, 0, "watchdog off");
        assert_eq!(chip.regs[0x05] & 0x80, 0x80, "EN_TERM kept");
        assert_eq!(chip.regs[0x04] >> 3, 0b01000);
    }
}

/// Latest charger status (battery icon, Diagnostics, low-battery logic).
pub static CHARGER: embassy_sync::watch::Watch<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    Option<ChargerStatus>,
    2,
> = embassy_sync::watch::Watch::new_with(None);

/// Status poll period (nINT on PINT comes with hardware bring-up).
const STATUS_POLL: embassy_time::Duration = embassy_time::Duration::from_secs(1);
/// Read-back period of the critical fields.
const VERIFY_EVERY: u32 = 30;

/// Input current limit chosen from the USB-C CC lines ([`on_cc_sample`]),
/// applied by [`run`].
pub static INPUT_LIMIT_MA: core::sync::atomic::AtomicU16 =
    core::sync::atomic::AtomicU16::new(IINDPM_DEFAULT_MA);

/// Feed one CC1 / CC2 measurement (mV at the pin, Rd 5.1 kΩ): updates
/// [`INPUT_LIMIT_MA`]; the charger follows within its 1 s poll.
pub fn on_cc_sample(cc1_mv: u16, cc2_mv: u16) {
    CC_ATTACHED.store(
        cc1_mv.max(cc2_mv) >= CC_ATTACH_MV,
        core::sync::atomic::Ordering::Relaxed,
    );
    let limit = iindpm_for(cc_advert(cc1_mv, cc2_mv));
    if INPUT_LIMIT_MA.swap(limit, core::sync::atomic::Ordering::Relaxed) != limit {
        log::info!("power: CC {cc1_mv}/{cc2_mv} mV → input limit {limit} mA");
    }
}

/// Lowest CC voltage (mV, Rd 5.1 kΩ) that means a source is attached: the
/// default-USB band starts at 250 mV, an open line reads ~0.
pub const CC_ATTACH_MV: u16 = 200;

/// A USB-C source pulls CC up (last [`on_cc_sample`]).
static CC_ATTACHED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// USB power present according to the charger (`VBUS_STAT`) or the CC lines.
/// The CC lines answer before the first charger status and when the charger
/// does not report power good (no cell, I²C error).
#[must_use]
pub fn usb_present() -> bool {
    CC_ATTACHED.load(core::sync::atomic::Ordering::Relaxed)
        || CHARGER.try_get().flatten().is_some_and(|s| s.usb_present())
}

/// Charger task body. [`INPUT_LIMIT_MA`] is read every second; a change
/// re-applies the contract.
pub async fn run<I: I2c>(mut i2c: I, pack_mah: u16, charge_c: f32) -> ! {
    let mut applied: Option<u16> = None;
    let mut last_raw: Option<[u8; 3]> = None;
    let mut ticks: u32 = 0;
    loop {
        let limit = INPUT_LIMIT_MA
            .load(core::sync::atomic::Ordering::Relaxed)
            .min(IINDPM_MAX_MA);
        if applied != Some(limit) {
            match apply(&mut i2c, pack_mah, charge_c, limit).await {
                Ok(()) => {
                    log::info!(
                        "charger: contract applied (ICHG {} mA, IINDPM {limit} mA)",
                        u16::from(ichg_code(pack_mah, charge_c)) * 60
                    );
                    applied = Some(limit);
                }
                Err(e) => {
                    crate::domain::disturbance::report();
                    log::error!("charger: contract failed: {e:?}", e = Brief(&e));
                    applied = None;
                }
            }
        }
        match status_raw(&mut i2c).await {
            Ok((s, raw)) => {
                if last_raw != Some(raw) {
                    log_status(raw);
                    last_raw = Some(raw);
                }
                if s.watchdog_fault {
                    log::warn!("charger: watchdog fault, re-applying contract");
                    applied = None;
                }
                CHARGER.sender().send(Some(s));
            }
            Err(e) => {
                crate::domain::disturbance::report();
                log::warn!("charger: status read failed: {e:?}", e = Brief(&e));
                applied = None;
            }
        }
        ticks = ticks.wrapping_add(1);
        if ticks.is_multiple_of(VERIFY_EVERY) && applied.is_some() {
            let c = contract(pack_mah, charge_c, limit);
            if let Err(e) = verify(&mut i2c, &c).await {
                log::warn!(
                    "charger: read-back mismatch {e:?}, re-applying",
                    e = Brief(&e)
                );
                applied = None;
            }
        }
        embassy_time::Timer::after(STATUS_POLL).await;
    }
}
