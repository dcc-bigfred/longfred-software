//! WX1 whole probe against one simulated 8852B: crystal SI, power state
//! machine, DLE ready, WCPU boot ROM (H2C / FWDL path, status), eFuse
//! controller, and the `LFAB` files. Checks the order rtw89 uses and that
//! the chip ends powered off whatever happens.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::cell::RefCell;
use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::efuse::PHY_SIZE;
use longfred_rtl8852b::fwdl::H2cOut;
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::probe::{self, ProbeError};
use longfred_rtl8852b::regs::*;

#[derive(Default)]
struct Chip {
    regs: HashMap<u32, u8>,
    xtal: HashMap<u8, u8>,
    fuse: Vec<u8>,
    /// (event) log: "on", "efuse", "fwdl", "off".
    log: Vec<&'static str>,
    fw_bytes: usize,
    fw_expect: usize,
}

impl Chip {
    fn new(fuse: Vec<u8>, fw_expect: usize) -> Self {
        let mut c = Self {
            fuse,
            fw_expect,
            ..Self::default()
        };
        c.w32(R_AX_SYS_PW_CTRL, B_AX_RDY_SYSPWR);
        c.w32(R_AX_SYS_CFG1, 1 << 12); // cut B: cv 1
        c.w32(R_AX_WDE_INI_STATUS, 3);
        c.w32(R_AX_PLE_INI_STATUS, 3);
        c.w32(R_AX_SYS_WL_EFUSE_CTRL & !3, B_AX_AUTOLOAD_SUS << 16);
        c
    }

    fn r32(&self, a: u32) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| *self.regs.get(&(a + i)).unwrap_or(&0)))
    }

    fn w32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.regs.insert(a + i as u32, b);
        }
    }

    fn note(&mut self, what: &'static str) {
        if self.log.last() != Some(&what) {
            self.log.push(what);
        }
    }

    fn on_write(&mut self, addr: u32) {
        let v = self.r32(addr & !3);
        match addr & !3 {
            R_AX_SYS_PW_CTRL => {
                if v & B_AX_APFN_ONMAC != 0 {
                    self.w32(R_AX_SYS_PW_CTRL, v & !B_AX_APFN_ONMAC);
                    self.w32(R_AX_IC_PWR_STATE, MAC_AX_MAC_ON << 8);
                    self.note("on");
                }
                if v & B_AX_APFM_OFFMAC != 0 {
                    self.w32(R_AX_SYS_PW_CTRL, v & !B_AX_APFM_OFFMAC);
                    self.w32(R_AX_IC_PWR_STATE, 0);
                    self.note("off");
                }
            }
            R_AX_WLAN_XTAL_SI_CTRL if v & B_AX_WL_XTAL_SI_CMD_POLL != 0 => {
                let (off, val, mask, mode) =
                    (v as u8, (v >> 8) as u8, (v >> 16) as u8, (v >> 24) & 3);
                if mode == XTAL_SI_NORMAL_WRITE {
                    let old = *self.xtal.get(&off).unwrap_or(&0);
                    self.xtal.insert(off, (old & !mask) | (val & mask));
                    self.w32(addr, v & !B_AX_WL_XTAL_SI_CMD_POLL);
                } else {
                    let d = u32::from(*self.xtal.get(&off).unwrap_or(&0));
                    self.w32(addr, (v & !(B_AX_WL_XTAL_SI_CMD_POLL | 0xFF00)) | d << 8);
                }
            }
            R_AX_PLATFORM_ENABLE if v & B_AX_WCPU_EN != 0 => {
                let f = self.r32(R_AX_WCPU_FW_CTRL) | B_AX_H2C_PATH_RDY;
                self.w32(R_AX_WCPU_FW_CTRL, f);
            }
            R_AX_H2CREG_CTRL if v & 1 != 0 => {
                // GET_FEATURE → PHY_CAP of a 1T2R module with 2 antennas
                assert_eq!(self.r32(R_AX_H2CREG_DATA0) & 0x7F, 3, "GET_FEATURE");
                self.w32(R_AX_H2CREG_CTRL, 0);
                self.w32(R_AX_C2HREG_DATA0, 3 | 2 << 16);
                self.w32(R_AX_C2HREG_DATA1, 1);
                self.w32(R_AX_C2HREG_DATA3, 2 << 8 | 2 << 16);
                self.w32(R_AX_C2HREG_CTRL, 1);
                self.note("phycap");
            }
            R_AX_EFUSE_CTRL => {
                let iso = self.r32(R_AX_SYS_ISO_CTRL);
                assert!(
                    iso & B_AX_PWC_EV2EF_B15 != 0 && iso & B_AX_ISO_EB2CORE == 0,
                    "eFuse read without the power cut"
                );
                let a = ((v & B_AX_EF_ADDR_MASK) >> 16) as usize;
                let byte = u32::from(*self.fuse.get(a).unwrap_or(&0xFF));
                self.w32(addr, (v & !0xFF) | byte | B_AX_EF_RDY);
                self.note("efuse");
            }
            _ => {}
        }
    }
}

struct Io<'a>(&'a RefCell<Chip>);
struct Out<'a>(&'a RefCell<Chip>);

impl RegIo for Io<'_> {
    type Error = ();

    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        let c = self.0.borrow();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *c.regs.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }

    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        let mut c = self.0.borrow_mut();
        for (i, b) in data.iter().enumerate() {
            c.regs.insert(addr + i as u32, *b);
        }
        c.on_write(addr);
        Ok(())
    }

    async fn delay_us(&mut self, _us: u32) {}
}

impl H2cOut for Out<'_> {
    type Error = ();

    async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
        let mut c = self.0.borrow_mut();
        assert_eq!(
            c.r32(R_AX_DMAC_FUNC_EN) & B_AX_DLE_PLE_EN,
            B_AX_DLE_PLE_EN,
            "DLE up before H2C"
        );
        let w0 = u32::from_le_bytes(frame[..4].try_into().unwrap());
        let size = u16::from_le_bytes([frame[8], frame[9]]) as usize;
        if w0 & (1 << 20) == 0 {
            let v = c.r32(R_AX_WCPU_FW_CTRL) | B_AX_FWDL_PATH_RDY;
            c.w32(R_AX_WCPU_FW_CTRL, v);
        } else {
            c.fw_bytes += size;
            if c.fw_bytes >= c.fw_expect {
                let v = c.r32(R_AX_WCPU_FW_CTRL) & !0xE0 | 7 << 5;
                c.w32(R_AX_WCPU_FW_CTRL, v);
            }
        }
        c.note("fwdl");
        Ok(())
    }
}

#[derive(Default)]
struct Files(HashMap<String, Vec<u8>>);

impl FirmwareFiles for Files {
    type Error = ();

    async fn size(&mut self, name: &str) -> Result<Option<u32>, ()> {
        Ok(self.0.get(name).map(|f| f.len() as u32))
    }

    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), ()> {
        let f = self.0.get(name).ok_or(())?;
        buf.copy_from_slice(&f[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
}

/// CE image v0.29.29.19 with two sections (3000 + 100 bytes).
fn image() -> Vec<u8> {
    let mut h = Vec::new();
    for w in [0u32, 0x131D_1D00, 0, 0, 0, 0, 2 << 8, 0] {
        h.extend(w.to_le_bytes());
    }
    for (a, b) in [(0x1896_0000u32, 3000u32), (0x0010_0000, 100)] {
        for w in [a, b, 0, 0] {
            h.extend(w.to_le_bytes());
        }
    }
    h.extend((0..3100).map(|i| i as u8));
    h
}

fn fuse() -> Vec<u8> {
    let mut f = vec![0xFF; 0x600];
    // Logical 0x488 (block 0x91): MAC.
    f[4..12].copy_from_slice(&[0x39, 0x18, 0x35, 0xBC, 0, 1, 8, 0x42]);
    // Logical 0x2C8 (block 0x59), word 1: RFE 1.
    f[12..16].copy_from_slice(&[0x35, 0x9D, 1, 0xFF]);
    f[0x5E9] = 0xAA;
    f
}

fn files() -> Files {
    let mut f = Files::default();
    f.0.insert("rtw8852b_fw_ce_cv1.bin".into(), image());
    f
}

#[test]
fn probe_powers_on_downloads_reads_efuse_and_powers_off() {
    let chip = RefCell::new(Chip::new(fuse(), 3100));
    chip.borrow_mut().xtal.insert(XTAL_SI_CV as u8, 0x23);
    let mut phy = [0u8; PHY_SIZE];
    let info = block_on(probe::probe(
        &mut Io(&chip),
        &mut Out(&chip),
        &mut files(),
        &mut phy,
    ))
    .unwrap();
    assert_eq!((info.version.cv, info.version.acv), (1, 3));
    assert_eq!(info.fw_version, [0, 0x1D, 0x1D, 0x13], "0.29.29.19");
    assert_eq!(info.efuse.mac, [0x35, 0xBC, 0, 1, 8, 0x42]);
    assert_eq!(info.efuse.rfe_type, 1);
    assert!(info.efuse.valid && info.efuse.power_k_valid);
    let c = chip.borrow();
    // Phycap / secure bytes after power on, before the download; the map
    // after it (rtw89_chip_efuse_info_setup); then off.
    assert_eq!(c.log, ["on", "efuse", "fwdl", "efuse", "phycap", "off"]);
    // 1 TX stream on 2 antennas: path B, TX path diversity
    let p = info.phycap;
    assert_eq!(
        (p.tx_nss, p.rx_nss, p.antenna_tx, p.antenna_rx),
        (1, 2, 2, 0)
    );
    assert!(p.tx_path_diversity);
    assert_eq!(p.ntx_path(), 2);
    assert_eq!(c.fw_bytes, 3100);
}

#[test]
fn missing_firmware_file_and_secure_dongle_end_powered_off() {
    let chip = RefCell::new(Chip::new(fuse(), 3100));
    let mut phy = [0u8; PHY_SIZE];
    let r = block_on(probe::probe(
        &mut Io(&chip),
        &mut Out(&chip),
        &mut Files::default(),
        &mut phy,
    ));
    assert_eq!(r, Err(ProbeError::NoFirmware));
    assert_eq!(chip.borrow().log.last(), Some(&"off"));

    let mut f = fuse();
    f[0x5EC] = 0xFF;
    f[0x5ED] = 0x6E;
    let chip = RefCell::new(Chip::new(f, 3100));
    let r = block_on(probe::probe(
        &mut Io(&chip),
        &mut Out(&chip),
        &mut files(),
        &mut phy,
    ));
    assert_eq!(r, Err(ProbeError::SecureBoot));
    assert_eq!(chip.borrow().log, ["on", "efuse", "off"]);
}
