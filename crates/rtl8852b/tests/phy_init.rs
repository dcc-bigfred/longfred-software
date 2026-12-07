//! WX2 tables applied to a register file: the driver tables of
//! `rtw8852b_tables.bin` (always) and the firmware elements (when
//! `LONGFRED_RTW8852B_FW` names `rtw8852b_fw-2.bin`). Checks the variant
//! selection, BB writes at 0x10000 + addr, RF writes (direct / SWSI), and
//! that every RF line ≥ 0x100 written reaches the firmware pages.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::collections::HashMap;

use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::fwdl::H2cOut;
use longfred_rtl8852b::h2c::H2c;
use longfred_rtl8852b::hci::RegIo;
use longfred_rtl8852b::phy_init::{self, CR_BASE, Config};
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::{elements, tables};

const BIN: &[u8] = include_bytes!("../tables/rtw8852b_tables.bin");

struct Files(HashMap<&'static str, Vec<u8>>);

impl FirmwareFiles for Files {
    type Error = ();
    async fn size(&mut self, name: &str) -> Result<Option<u32>, ()> {
        Ok(self.0.get(name).map(|f| f.len() as u32))
    }
    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), ()> {
        let f = self.0.get(name).ok_or(())?;
        let o = offset as usize;
        buf.copy_from_slice(&f[o..o + buf.len()]);
        Ok(())
    }
}

#[derive(Default)]
struct Sim {
    regs: HashMap<u32, u8>,
    writes: Vec<(u32, u32)>,
    waited_us: u64,
}

impl RegIo for Sim {
    type Error = ();
    async fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = *self.regs.get(&(addr + i as u32)).unwrap_or(&0);
        }
        Ok(())
    }
    async fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), ()> {
        for (i, b) in data.iter().enumerate() {
            self.regs.insert(addr + i as u32, *b);
        }
        let mut v = [0u8; 4];
        v[..data.len()].copy_from_slice(data);
        self.writes.push((addr, u32::from_le_bytes(v)));
        Ok(())
    }
    async fn delay_us(&mut self, us: u32) {
        self.waited_us += u64::from(us);
    }
}

#[derive(Default)]
struct Out(Vec<Vec<u8>>);
impl H2cOut for Out {
    type Error = ();
    async fn send(&mut self, frame: &[u8]) -> Result<(), ()> {
        self.0.push(frame.to_vec());
        Ok(())
    }
}

fn run(files: &mut Files, rfe: u8, cv: u8) -> (Sim, Out, usize) {
    let mut sim = Sim::default();
    let mut out = Out::default();
    let mut h2c = H2c::new();
    let sent = block_on(async {
        let src = phy_init::source(files, 0).await.unwrap();
        phy_init::init_reg::<_, _, Out>(&mut sim, files, src.bb, rfe, cv, Config::Bb)
            .await
            .unwrap();
        let sent = phy_init::init_rf(&mut sim, files, &mut out, &mut h2c, &src, rfe, cv)
            .await
            .unwrap();
        phy_init::init_nctl::<_, _, Out>(&mut sim, files, &src, rfe, cv)
            .await
            .unwrap();
        sent
    });
    (sim, out, sent)
}

fn check(sim: &Sim, out: &Out, sent: usize) {
    // BB: first table line 0x704 = 0x601E0100 at 0x10704.
    assert!(sim.writes.contains(&(CR_BASE + 0x704, 0x601E_0100)));
    // RF lines ≥ 0x100 are the direct writes (bit 16) at 0x1E000 / 0x1F000.
    let direct = sim
        .writes
        .iter()
        .filter(|(a, _)| (CR_BASE + 0xE000..CR_BASE + 0x10000).contains(a))
        .count();
    let swsi = sim
        .writes
        .iter()
        .filter(|(a, _)| *a == CR_BASE + R_SWSI_DATA_V1)
        .count();
    eprintln!(
        "RF direct {direct} SWSI {swsi}, to firmware {sent}, H2C {}",
        out.0.len()
    );
    assert_eq!(sent, direct, "every direct RF line reaches the firmware");
    assert!(swsi > 0);
    // Pages of ≤ 500 lines: class RF_REG_A / B, function = page.
    let pages: Vec<_> = out
        .0
        .iter()
        .map(|f| {
            let h0 = u32::from_le_bytes(f[24..28].try_into().unwrap());
            ((h0 >> 2) & 0x3F, (h0 >> 8) & 0xFF, (f.len() - 32) / 4)
        })
        .collect();
    eprintln!("pages {pages:?}");
    assert!(
        pages
            .iter()
            .all(|&(c, _, n)| (c == 8 || c == 9) && n <= 500)
    );
    assert_eq!(pages.iter().map(|p| p.2).sum::<usize>(), sent);
    // NCTL ready poll passed.
    assert!(sim.writes.contains(&(CR_BASE + R_NCTL_CFG, 0x8)));
}

#[test]
fn driver_tables_rfe_1_cut_b() {
    let mut files = Files(HashMap::from([(tables::FILE, BIN.to_vec())]));
    let (sim, out, sent) = run(&mut files, 1, 1);
    check(&sim, &out, sent);
}

#[test]
fn firmware_element_tables() {
    let Ok(path) = std::env::var("LONGFRED_RTW8852B_FW") else {
        eprintln!("LONGFRED_RTW8852B_FW not set: skipped");
        return;
    };
    let file = std::fs::read(path).unwrap();
    let last = 16 + (usize::from(file[1]) - 1) * 16;
    let end = u32::from_le_bytes(file[last + 4..last + 8].try_into().unwrap())
        + u32::from_le_bytes(file[last + 8..last + 12].try_into().unwrap());
    let elm = file[end.next_multiple_of(16) as usize..].to_vec();
    let mut files = Files(HashMap::from([(elements::FILE, elm)]));
    let (sim, out, sent) = run(&mut files, 1, 1);
    check(&sim, &out, sent);
}
