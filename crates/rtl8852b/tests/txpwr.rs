//! WX2 TX power: the driver tables (values checked against
//! `rtw8852b_table.c`), a synthetic element file (entry checks, the
//! worldwide fallback, RFE choice), the register pages on the common
//! simulator, and the real `rtw8852b_fw-2.bin` when `LONGFRED_RTW8852B_FW`
//! names it.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

mod common;

use common::Sim;
use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::channel::{Bw, Chan};
use longfred_rtl8852b::elements::{self, id};
use longfred_rtl8852b::regs::*;
use longfred_rtl8852b::tables;
use longfred_rtl8852b::txpwr::{self, REGD_ETSI, TxPower};

const BIN: &[u8] = include_bytes!("../tables/rtw8852b_tables.bin");

/// The driver tables and, optionally, an element file.
struct Files(Option<Vec<u8>>);

impl FirmwareFiles for Files {
    type Error = ();
    async fn size(&mut self, name: &str) -> Result<Option<u32>, ()> {
        Ok(match name {
            tables::FILE => Some(BIN.len() as u32),
            elements::FILE => self.0.as_ref().map(|e| e.len() as u32),
            _ => None,
        })
    }
    async fn read(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<(), ()> {
        let src: &[u8] = if name == elements::FILE {
            self.0.as_ref().ok_or(())?
        } else {
            BIN
        };
        let o = offset as usize;
        buf.copy_from_slice(&src[o..o + buf.len()]);
        Ok(())
    }
}

fn elem(out: &mut Vec<u8>, eid: u32, rfe: u8, ent_sz: u8, ents: &[&[u8]]) {
    let content: Vec<u8> = ents.iter().flat_map(|e| e.iter().copied()).collect();
    out.extend(eid.to_le_bytes());
    out.extend((content.len() as u32).to_le_bytes());
    out.extend([0u8; 16]);
    out.extend([0, 0, rfe, ent_sz]);
    out.extend((ents.len() as u32).to_le_bytes());
    out.extend(&content);
    out.resize(out.len().next_multiple_of(16), 0);
}

fn bytes(w: u32) -> [i8; 4] {
    w.to_le_bytes().map(|b| b as i8)
}

#[test]
fn driver_tables_etsi() {
    let p = block_on(txpwr::load(&mut Files(None), 0, 1, REGD_ETSI)).unwrap();
    // byrate: CCK 0x50 (20 dB in ¼ dB) → 0x28 in ½ dB
    let w = p.byrate_words();
    assert_eq!(w[0], 0x2828_2828, "CCK");
    assert_eq!(w[2], 0x2426_2828, "OFDM 4–7: 0x484c5050 halved");
    assert_eq!(w[5], 0x1A1C_1E20, "MCS 8–11 NSS 1");
    assert_eq!(w[6], 0x2828_2828, "HE DCM NSS 1");
    assert_eq!(w[9], 0x1A1C_1E20, "MCS 8–11 NSS 2");
    assert_eq!(p.offset_field(), 0);
    assert_eq!(p.shape, [0, 0], "ETSI 2 GHz: flat CCK, OFDM 0");
    // channel 6, 20 MHz: [0][0][CCK][0][ETSI][5] = 58, OFDM 58, 2TX MCS 46
    let c = Chan::ht20(6);
    let l1 = p.limit_page(&c, 0);
    assert_eq!((l1[0], l1[1], l1[4]), (29, 0, 29));
    let l2 = p.limit_page(&c, 1);
    assert_eq!(l2[6], 23);
    // channel 14: ETSI 127 (no limit) → MAC maximum
    assert_eq!(p.limit_page(&Chan::ht20(14), 0)[0], 63);
    // 40 MHz, central 9: [1][1][MCS][0][ETSI][8] = 46 at mcs_40m[0]
    let c40 = Chan {
        primary: 11,
        central: 9,
        bw: Bw::B40,
    };
    assert_eq!(p.limit_page(&c40, 1)[22], 23);
    // RU26 [0][0][ETSI][5] = 32
    assert_eq!(p.limit_ru_page(&c, 0)[0], 16);
}

#[test]
fn elements_win_with_worldwide_fallback() {
    let mut f = Vec::new();
    // byrate (11-byte entries): CCK 0..4 of 2G bw 0; a 5G and a bw 1 entry
    // are not ours; an MCS entry past 16 rates is rejected.
    elem(
        &mut f,
        id::TXPWR_BYRATE,
        0,
        11,
        &[
            &[0, 0, 0, 0, 4, 0x40, 0x3C, 0x38, 0x34, 0, 0],
            &[1, 0, 0, 0, 4, 1, 1, 1, 1, 0, 0],
            &[0, 0, 0, 0, 4, 2, 2, 2, 2, 1, 0],
            &[0, 0, 2, 14, 4, 9, 9, 9, 9, 0, 0],
            &[0, 0, 4, 0, 2, 0xFE, 0x06, 0, 0, 0, 0],
        ],
    );
    // limits (8-byte entries, 1 more than the struct): ETSI CCK ch 6 = 40,
    // WW CCK ch 6 = 30 (ignored: ETSI set), WW OFDM ch 6 = 34 (ETSI 0:
    // used), and an entry with a non-zero extra byte (rejected).
    elem(
        &mut f,
        id::TXPWR_LMT_2GHZ,
        0,
        8,
        &[
            &[0, 0, 0, 0, 1, 5, 40, 0],
            &[0, 0, 0, 0, 0, 5, 30, 0],
            &[0, 0, 1, 0, 0, 5, 34, 0],
            &[0, 0, 2, 0, 1, 5, 50, 7],
        ],
    );
    // the same element for RFE 3: chosen for RFE 3 only
    elem(&mut f, id::TXPWR_LMT_2GHZ, 3, 7, &[&[0, 0, 0, 0, 1, 5, 20]]);
    elem(
        &mut f,
        id::TXPWR_LMT_RU_2GHZ,
        0,
        5,
        &[&[1, 0, 0, 5, 24], &[5, 0, 1, 5, 99]],
    );
    // TX shape: ETSI 2G CCK sharp (1), OFDM 2; a 6 GHz power class ignored
    elem(
        &mut f,
        id::TX_SHAPE_LMT,
        0,
        5,
        &[&[0, 0, 1, 1, 0], &[0, 1, 1, 2, 0], &[0, 1, 1, 3, 1]],
    );
    f.extend([0u8; 48]);
    let mut files = Files(Some(f));
    let p = block_on(txpwr::load(&mut files, 0, 1, REGD_ETSI)).unwrap();
    assert_eq!(p.cck, [0x40, 0x3C, 0x38, 0x34]);
    assert_eq!(p.mcs[0], [0; 12], "rejected and not from the driver");
    assert_eq!(p.offset[..2], [-2, 6]);
    assert_eq!(p.offset_field() & 0xFF, 0x3F, "−1 and 3 as nibbles");
    let c = Chan::ht20(6);
    let l = p.limit_page(&c, 0);
    assert_eq!((l[0], l[4], l[6]), (20, 17, 0));
    assert_eq!(p.limit_ru_page(&c, 0)[8], 12, "RU52 WW");
    assert_eq!(p.shape, [1, 2]);
    let p3 = block_on(txpwr::load(&mut files, 0, 3, REGD_ETSI)).unwrap();
    assert_eq!(p3.limit_page(&c, 0)[0], 10, "RFE 3 element");
    assert_eq!(p3.limit_page(&c, 0)[4], 0, "no WW entry in it");
}

#[test]
fn registers_of_channel_6_and_14() {
    let mut p = TxPower::default();
    p.cck = [0x40, 0x3C, 0x38, 0x34];
    p.offset = [-2, 6, 0, 0, 2];
    p.lmt[0][5] = 40; // bw 20, 1TX, CCK, non-BF, channel 6
    p.lmt_ru[0][5] = 24; // RU26 1TX
    p.shape = [1, 2];
    let mut sim = Sim::default();
    block_on(txpwr::set_txpwr(&mut sim, &Chan::ht20(6), &p)).unwrap();
    assert_eq!(bytes(sim.r32(R_AX_PWR_BY_RATE)), [0x20, 0x1E, 0x1C, 0x1A]);
    assert_eq!(sim.r32(R_AX_PWR_RATE_OFST_CTRL) & 0xF_FFFF, 0x1_003F);
    assert_eq!(sim.bb(R_TXFIR0), 0x023D_83FF, "sharp");
    assert_eq!(sim.bb(R_TXFIR0 + 28), 0x0000_3FF5);
    assert_eq!(Sim::f(sim.bb(R_DCFO_OPT), B_TXSHAPE_TRIANGULAR_CFG), 2);
    assert_eq!(sim.r32(R_AX_PWR_LMT), 20);
    assert_eq!(sim.r32(R_AX_PWR_LMT + 40), 0, "2TX page");
    assert_eq!(sim.r32(R_AX_PWR_RU_LMT), 12);
    assert_eq!(sim.r32(R_AX_PWR_RU_LMT + 24), 0);
    block_on(txpwr::set_txpwr(&mut sim, &Chan::ht20(14), &p)).unwrap();
    assert_eq!(sim.bb(R_TXFIR0), 0x023B_13FF, "channel 14");
    assert_eq!(sim.r32(R_AX_PWR_LMT), 0);
}

#[test]
fn tx_power_of_the_linux_firmware_file() {
    let Ok(path) = std::env::var("LONGFRED_RTW8852B_FW") else {
        eprintln!("LONGFRED_RTW8852B_FW not set: skipped");
        return;
    };
    let file = std::fs::read(path).unwrap();
    let n = usize::from(file[1]);
    let last = 16 + (n - 1) * 16;
    let end = u32::from_le_bytes(file[last + 4..last + 8].try_into().unwrap())
        + u32::from_le_bytes(file[last + 8..last + 12].try_into().unwrap());
    let tail = file[end.next_multiple_of(16) as usize..].to_vec();
    let mut files = Files(Some(tail));
    for rfe in [1u8, 0x0B] {
        let p = block_on(txpwr::load(&mut files, 0, rfe, REGD_ETSI)).unwrap();
        let c = Chan::ht20(6);
        eprintln!(
            "RFE {rfe}: byrate {:08x?}, offsets {:05x}, shape {:?}, limit 1TX {:?}, RU {:?}",
            p.byrate_words(),
            p.offset_field(),
            p.shape,
            &p.limit_page(&c, 0)[..8],
            &p.limit_ru_page(&c, 0)[..],
        );
        for ch in 1..=13 {
            let l = p.limit_page(&Chan::ht20(ch), 0);
            assert!(l[0] > 0 && l[4] > 0, "RFE {rfe} channel {ch}: {l:?}");
        }
        assert!(p.cck.iter().all(|&v| v > 0));
    }
}
