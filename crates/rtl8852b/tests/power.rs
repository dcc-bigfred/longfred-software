//! WX1 power on / off against a simulated 8852B register file: crystal SI
//! commands, status bits, CMAC clock, boot mode, a MAC left on.
#![allow(clippy::unwrap_used, clippy::panic, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::power::{self, PowerCfg, PowerError};
use longfred_rtl8852b::regs::*;

#[derive(Default)]
struct Sim {
    regs: HashMap<u32, u8>,
    xtal: HashMap<u8, u8>,
    /// SI writes: (offset, value, mask).
    si_writes: Vec<(u8, u8, u8)>,
    /// CMAC reads are 0xDEADBEEF until the clocks are on.
    cmac_off: bool,
    ck_en_writes: usize,
    time_us: u64,
}

impl Sim {
    fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.regs.get(&(a + i)).unwrap_or(&0)))
    }

    fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.regs.insert(a + i as u32, b);
        }
    }

    fn new() -> Self {
        let mut s = Self::default();
        s.w32(R_AX_SYS_PW_CTRL, B_AX_RDY_SYSPWR);
        s.w32(R_AX_SYS_CFG1, 1 << 12); // cut B
        s.xtal.insert(XTAL_SI_CV as u8, 0x23);
        s
    }
}

impl RegIo for Sim {
    type Error = ();

    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        if self.cmac_off && (0xC000..=0xFFFF).contains(&addr) {
            buf.copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes()[..buf.len()]);
            return Ok(());
        }
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *self.regs.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }

    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        for (i, b) in data.iter().enumerate() {
            self.regs.insert(addr + i as u32, *b);
        }
        let v = self.r32(addr & !3);
        match addr {
            R_AX_CK_EN if v == B_AX_CMAC_ALLCKEN => {
                self.cmac_off = false;
                self.ck_en_writes += 1;
            }
            R_AX_SYS_PW_CTRL => {
                // Power state machine finishes at once.
                if v & B_AX_APFN_ONMAC != 0 {
                    self.w32(R_AX_SYS_PW_CTRL, v & !B_AX_APFN_ONMAC);
                    self.w32(R_AX_IC_PWR_STATE, MAC_AX_MAC_ON << 8);
                }
                if v & B_AX_APFM_OFFMAC != 0 {
                    self.w32(R_AX_SYS_PW_CTRL, v & !B_AX_APFM_OFFMAC);
                    self.w32(R_AX_IC_PWR_STATE, 0);
                }
            }
            R_AX_WLAN_XTAL_SI_CTRL if v & B_AX_WL_XTAL_SI_CMD_POLL != 0 => {
                let (off, val, mask, mode) =
                    (v as u8, (v >> 8) as u8, (v >> 16) as u8, (v >> 24) & 3);
                if mode == XTAL_SI_NORMAL_WRITE {
                    let old = *self.xtal.get(&off).unwrap_or(&0);
                    self.xtal.insert(off, (old & !mask) | (val & mask));
                    self.si_writes.push((off, val, mask));
                    self.w32(addr, v & !B_AX_WL_XTAL_SI_CMD_POLL);
                } else {
                    let d = u32::from(*self.xtal.get(&off).unwrap_or(&0));
                    self.w32(addr, (v & !(B_AX_WL_XTAL_SI_CMD_POLL | 0xFF00)) | d << 8);
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn delay_us(&mut self, us: u32) {
        self.time_us += u64::from(us);
    }
}

/// `rtw8852b_pwr_on_func` SI writes, in order: (offset, value, mask).
const ON_SI: [(u8, u8, u8); 11] = [
    (0x90, 0x40, 0x40), // GND_SHDN_WL
    (0x90, 0x20, 0x20), // SHDN_WL
    (0x90, 0x04, 0x04), // OFF_WEI
    (0x90, 0x08, 0x08), // OFF_EI
    (0x90, 0x00, 0x10), // RFC2RF off
    (0x90, 0x01, 0x01), // PON_WEI
    (0x90, 0x02, 0x02), // PON_EI
    (0x90, 0x00, 0x80), // SRAM2RFC off
    (0xA1, 0x00, 0x02), // SRAM_DIS off
    (0x24, 0x00, 0x70), // LDO_LPS
    (0x26, 0x00, 0x0F), // LPS_CAP
];

#[test]
fn chip_version_reads_cut_and_analog_cut() {
    let mut sim = Sim::new();
    let v = block_on(power::chip_version(&mut sim)).unwrap();
    assert_eq!((v.cv, v.acv), (1, 3));
}

#[test]
fn power_on_sequence_and_function_enables() {
    let mut sim = Sim::new();
    sim.cmac_off = true;
    block_on(power::power_on(&mut sim, &PowerCfg::default())).unwrap();
    assert_eq!(sim.si_writes, ON_SI);
    assert_eq!(sim.r32(R_AX_SPS_ANA_ON_CTRL2) & 0xFFFF, 0x4F42);
    // MAC up: DMAC / CMAC functions, platform enable, isolation off.
    assert_eq!(sim.r32(R_AX_DMAC_FUNC_EN), 0x7FFF_8000, "bits 30..15");
    assert_eq!(sim.r32(R_AX_CMAC_FUNC_EN), 0x7000_803F);
    assert_eq!(sim.ck_en_writes, 1, "CMAC clocks enabled once (DEADBEEF)");
    assert_eq!(sim.regs[&R_AX_PLATFORM_ENABLE] & 1, 1);
    assert_eq!(
        sim.r32(R_AX_SYS_ISO_CTRL) & (B_AX_ISO_EB2CORE | B_AX_PWC_EV2EF_MASK_LOCAL),
        B_AX_ISO_EB2CORE
    );
    assert_eq!(
        sim.r32(R_AX_SPS_DIG_OFF_CTRL0) & 0xFF,
        0x31,
        "C1 = 1, C3 = 3"
    );
    assert_eq!(
        sim.r32(R_AX_EECS_EESK_FUNC_SEL) & 0xF0,
        0x10,
        "EESK = BT log"
    );
    assert_eq!(
        sim.regs[&(R_AX_SCOREBOARD + 3)],
        0x81,
        "scoreboard TP major"
    );
    // No eFuse yet: the SPS voltage step is skipped.
    assert_eq!(sim.r32(R_AX_SPS_DIG_ON_CTRL0), 0);
}

/// `B_AX_PWC_EV2EF_MASK` (bits 15:14).
const B_AX_PWC_EV2EF_MASK_LOCAL: u32 = 0xC000;

#[test]
fn efuse_known_sets_the_sps_voltage_and_rfe_5_layout() {
    let mut sim = Sim::new();
    let cfg = PowerCfg {
        efuse_valid: true,
        power_k_valid: false,
        rfe_type: 5,
        cv: 1,
    };
    block_on(power::power_on(&mut sim, &cfg)).unwrap();
    let on = sim.r32(R_AX_SPS_DIG_ON_CTRL0);
    assert_eq!((on & 0xF, (on >> 22) & 0xF), (0x9, 0xA));
    assert_eq!(
        sim.r32(R_AX_SPS_DIG_OFF_CTRL0) & 0xFF,
        0x65,
        "C1 1, C2 1, C3 2, R1 1"
    );
}

#[test]
fn boot_mode_left_and_a_mac_left_on_is_power_cycled() {
    let mut sim = Sim::new();
    sim.w32(R_AX_GPIO_MUXCFG, B_AX_BOOT_MODE);
    sim.w32(R_AX_RSV_CTRL, B_AX_R_DIS_PRST);
    // As after the adapter's mass-storage mode: MAC on.
    sim.w32(R_AX_IC_PWR_STATE, MAC_AX_MAC_ON << 8);
    block_on(power::power_on(&mut sim, &PowerCfg::default())).unwrap();
    assert_eq!(sim.r32(R_AX_GPIO_MUXCFG) & B_AX_BOOT_MODE, 0);
    assert_eq!(sim.r32(R_AX_RSV_CTRL) & B_AX_R_DIS_PRST, 0);
    // Power off ran first (its SI writes), then the whole power on.
    assert_eq!(sim.si_writes[0], (0x90, 0x10, 0x10), "off: RFC2RF");
    assert_eq!(&sim.si_writes[sim.si_writes.len() - ON_SI.len()..], &ON_SI);
    let pw = sim.r32(R_AX_SYS_PW_CTRL);
    assert_eq!(pw & B_AX_AFSM_WLSUS_EN, 0, "cleared again by power on");
}

#[test]
fn missing_status_bit_times_out() {
    let mut sim = Sim::new();
    sim.w32(R_AX_SYS_PW_CTRL, 0); // never RDY_SYSPWR
    let r = block_on(power::pwr_on_func(&mut sim, &PowerCfg::default()));
    assert_eq!(r, Err(PowerError::Timeout("RDY_SYSPWR")));
    assert!(sim.time_us >= 20_000);
}
