//! Simulated RTL8821AU register space shared by the integration tests.
#![allow(dead_code, reason = "each test file uses a part")]

use longfred_80211::files::FirmwareFiles;
use longfred_rtl8821a::efuse::PHYS_SIZE;
use longfred_rtl8821a::fw::{self, FW_FILE};
use longfred_rtl8821a::hci::RegIo;
use longfred_rtl8821a::regs;

pub struct Sim {
    pub regs: Vec<u8>,
    pub efuse: [u8; PHYS_SIZE],
    pub fw: Vec<u8>,
    /// Sizes of writes into the firmware window.
    pub fw_writes: Vec<usize>,
    pub time_us: u64,
    /// Power-on poll of 0x0006 bit 1 never succeeds.
    pub dead: bool,
    /// LLT entries written (`REG_LLT_INIT`).
    pub llt: std::collections::BTreeMap<u32, u32>,
    /// RF registers of path A (written through LSSI 0xC90).
    pub rf: [u32; 256],
    pub rf_writes: usize,
    /// Security CAM words written (`RTW_SEC_CMD_REG` index → content).
    pub cam: std::collections::BTreeMap<u32, u32>,
    /// H2C commands in order (mailbox write, extension first).
    pub h2c: Vec<[u8; 8]>,
}

impl Sim {
    pub fn new() -> Self {
        let mut s = Self {
            regs: vec![0; 0x10000],
            efuse: [0xFF; PHYS_SIZE],
            fw: Vec::new(),
            fw_writes: Vec::new(),
            time_us: 0,
            dead: false,
            llt: std::collections::BTreeMap::new(),
            rf: [0; 256],
            rf_writes: 0,
            cam: std::collections::BTreeMap::new(),
            h2c: Vec::new(),
        };
        s.regs[0x06] = 0x02; // power-ready flag the enable flow polls for
        s.regs[0xF1] = 0x10; // REG_SYS_CFG1 bits 15:12 = 1 → cut B
        s
    }

    pub fn r32(&self, a: usize) -> u32 {
        u32::from_le_bytes(self.regs[a..a + 4].try_into().unwrap())
    }
}

impl RegIo for Sim {
    type Error = ();

    async fn read(&mut self, addr: u16, buf: &mut [u8]) -> Result<(), ()> {
        let a = usize::from(addr);
        // RF read: address in REG_HSSI_READ byte 0, data in SI_READ_A (or
        // PI_READ_A in PI mode, as left by IQK).
        if (a == 0xD08 || a == 0xD04) && buf.len() == 4 {
            let v = self.rf[usize::from(self.regs[0x8B0])];
            buf.copy_from_slice(&v.to_le_bytes());
            return Ok(());
        }
        if self.dead && a == 0x06 {
            buf[0] = 0;
            return Ok(());
        }
        buf.copy_from_slice(&self.regs[a..a + buf.len()]);
        Ok(())
    }

    async fn write(&mut self, addr: u16, data: &[u8]) -> Result<(), ()> {
        let a = usize::from(addr);
        let fwdl = self.regs[usize::from(regs::REG_MCUFW_CTRL)] & 1 != 0;
        if fwdl && (0x1000..0x2000).contains(&a) {
            let page = ((self.r32(0x80) >> 16) & 7) as usize;
            let at = page * fw::PAGE + a - 0x1000;
            if self.fw.len() < at + data.len() {
                self.fw.resize(at + data.len(), 0);
            }
            self.fw[at..at + data.len()].copy_from_slice(data);
            self.fw_writes.push(data.len());
            return Ok(());
        }
        self.regs[a..a + data.len()].copy_from_slice(data);
        // eFuse read: address written with EF_FLAG clear → data + flag.
        if a == 0x30 && data.len() == 4 {
            let v = self.r32(0x30);
            if v & regs::BIT_EF_FLAG == 0 {
                let ea = ((v >> 8) & 0x3FF) as usize;
                let nv = (v & !0xFF) | u32::from(self.efuse[ea]) | regs::BIT_EF_FLAG;
                self.regs[0x30..0x34].copy_from_slice(&nv.to_le_bytes());
            }
        }
        // RF write through LSSI: addr << 20 | data (page C only: with
        // REG_CCASEL bit 31 set, 0xC90 is a calibration register).
        if a == 0xC90 && data.len() == 4 && self.r32(0x82C) & (1 << 31) == 0 {
            let v = self.r32(0xC90);
            self.rf[((v >> 20) & 0xFF) as usize] = v & 0xF_FFFF;
            self.rf_writes += 1;
        }
        // H2C: box n at 0x1D0 + 4n, its extension at 0x1F0 + 4n.
        if (0x1D0..0x1E0).contains(&a) && data.len() == 4 {
            let mut c = [0u8; 8];
            c[..4].copy_from_slice(&self.regs[a..a + 4]);
            c[4..].copy_from_slice(&self.regs[a + 0x20..a + 0x24]);
            self.h2c.push(c);
        }
        // CAM write command: record the word.
        if a == 0x670 && data.len() == 4 {
            let cmd = self.r32(0x670);
            if cmd & (1 << 16) != 0 {
                let w = self.r32(0x674);
                self.cam.insert(cmd & 0xFFFF, w);
            }
        }
        // LLT write: record and report done (bits 31:30 clear).
        if a == 0x1E0 && data.len() == 4 {
            let v = self.r32(0x1E0);
            if v & (1 << 30) != 0 {
                self.llt.insert((v >> 8) & 0xFF, v & 0xFF);
                let done = v & 0x3FFF_FFFF;
                self.regs[0x1E0..0x1E4].copy_from_slice(&done.to_le_bytes());
            }
        }
        // Power state machine: APFM on/off bits clear when done.
        if a == 0x05 {
            self.regs[0x05] &= !0x03;
        }
        // CPU started with MCUFWDL_RDY: firmware reports ready.
        if a == 0x03
            && self.regs[0x03] & regs::BIT_FEN_CPUEN != 0
            && self.r32(0x80) & regs::BIT_MCUFWDL_RDY != 0
        {
            let v = self.r32(0x80) | regs::BIT_WINTINI_RDY | regs::BIT_RAM_DL_SEL;
            self.regs[0x80..0x84].copy_from_slice(&v.to_le_bytes());
        }
        Ok(())
    }

    async fn delay_us(&mut self, us: u32) {
        self.time_us += u64::from(us);
    }
}

pub struct Files(pub Vec<u8>);

impl FirmwareFiles for Files {
    type Error = ();
    async fn size(&mut self, name: &str) -> Result<Option<u32>, ()> {
        Ok((name == FW_FILE).then_some(self.0.len() as u32))
    }
    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), ()> {
        assert_eq!(name, FW_FILE);
        let o = offset as usize;
        buf.copy_from_slice(&self.0[o..o + buf.len()]);
        Ok(())
    }
}
