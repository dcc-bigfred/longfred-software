//! AIC8800DW bring-up against a simulated dongle: the message sequence and
//! contents follow `aic8800_fdrv` (see `src/dw.rs` for the C function map).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    // One end-to-end trace check reads best as a single test.
    clippy::too_many_lines
)]

use std::collections::HashMap;

use longfred_aic8800::dbg::{self, BOOT_DUMMY, BOOT_FNCALL};
use longfred_aic8800::dongle::{BootError, Dongle, FirmwareFiles};
use longfred_aic8800::dw::{self, Variant};
use longfred_aic8800::frame::task;
use longfred_aic8800::lmac::{self, MeConfig};
use longfred_aic8800::msg_ids as m;
use longfred_aic8800::tables_dc as t;

#[derive(Debug, Clone)]
struct Sent {
    id: u16,
    dest: u16,
    params: Vec<u8>,
}

struct SimDongle {
    mem: HashMap<u32, u32>,
    log: Vec<Sent>,
}

fn w(p: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(p[i..i + 4].try_into().unwrap())
}

impl Dongle for SimDongle {
    type Error = ();
    async fn request(
        &mut self,
        id: u16,
        dest: u16,
        params: &[u8],
        _cfm: u16,
        out: &mut [u8],
    ) -> Result<usize, ()> {
        self.log.push(Sent {
            id,
            dest,
            params: params.to_vec(),
        });
        let reply: Vec<u8> = match id {
            m::DBG_MEM_READ_REQ => {
                let a = w(params, 0);
                let v = *self.mem.get(&a).unwrap_or(&0);
                [a.to_le_bytes(), v.to_le_bytes()].concat()
            }
            m::DBG_MEM_WRITE_REQ => {
                self.mem.insert(w(params, 0), w(params, 4));
                params.to_vec()
            }
            m::MM_SET_STACK_START_REQ => vec![0, 0],
            m::MM_GET_FW_VERSION_REQ => {
                let mut v = vec![0u8; 64];
                v[0] = 6;
                v[1..7].copy_from_slice(b"v6.4.3");
                v
            }
            m::MM_SET_RF_CALIB_REQ => (1..=16).collect(),
            m::MM_GET_MAC_ADDR_REQ => vec![0x88, 0x00, 0xDD, 0x01, 0x02, 0x03],
            m::MM_VERSION_REQ => {
                let mut v = vec![0u8; 28];
                v[24] = 4;
                v[26] = 2;
                v
            }
            _ => vec![0; 4],
        };
        out[..reply.len()].copy_from_slice(&reply);
        Ok(reply.len())
    }
}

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

fn dongle(sub_id: u32) -> SimDongle {
    let mut mem = HashMap::new();
    mem.insert(0x4020_0024, 0x0000_0119); // ROM wants the USB config
    mem.insert(0x4050_0000, 0x0203_0000); // chip id 3, bit 25 set → mcu_id 0
    mem.insert(0x0000_0020, sub_id);
    mem.insert(0x4050_0148, 1); // crystal from the CPU
    mem.insert(0x4050_5010, 0x0000_1234); // BBPLL not set yet
    mem.insert(0x0001_0164, 0x0011_0000); // wifisetting
    mem.insert(0x0001_016C, 0x0011_1000); // ldpc
    mem.insert(0x0001_0170, 0x0011_2000); // agc
    mem.insert(0x0001_0174, 0x0011_3000); // txgain
    mem.insert(0x0001_0178, 0x0011_4000); // misc RAM (bit masks 0 → calibrate)
    SimDongle {
        mem,
        log: Vec::new(),
    }
}

fn patch_tbl() -> Vec<u8> {
    let mut f = vec![0u8; 128 + 16];
    f[..4].copy_from_slice(&0x0019_0000u32.to_le_bytes());
    for (i, (a, v)) in [(0x0019_1000u32, 0xAAu32), (0x0019_1004, 0xBB)]
        .iter()
        .enumerate()
    {
        f[128 + i * 8..132 + i * 8].copy_from_slice(&a.to_le_bytes());
        f[132 + i * 8..136 + i * 8].copy_from_slice(&v.to_le_bytes());
    }
    f
}

fn files() -> Files {
    let mut f = HashMap::new();
    f.insert(
        "fmacfw_patch_8800dc_u02.bin",
        (0..1000u32).map(|i| i as u8).collect(),
    );
    f.insert("fmacfw_patch_tbl_8800dc_u02.bin", patch_tbl());
    f.insert("fmacfw_calib_8800dc_u02.bin", vec![0x5A; 600]);
    f.insert(
        "aic_userconfig_8800dw.txt",
        b"ofst_enable=0\nxtal_enable=0\n".to_vec(),
    );
    Files(f)
}

fn run(d: &mut SimDongle, f: &mut Files) -> Result<dw::DwInfo, BootError<(), ()>> {
    embassy_futures::block_on(dw::bring_up(d, f, Variant::Dw))
}

#[test]
fn dw_u02_sequence_matches_driver() {
    let mut d = dongle(1);
    let info = run(&mut d, &mut files()).unwrap();
    assert_eq!(
        (info.chip_id, info.sub_id, info.mcu_id, info.h_chip),
        (3, 1, 0, false)
    );
    assert_eq!(info.fw_version.as_str(), "v6.4.3");
    assert_eq!(info.mac, [0x88, 0x00, 0xDD, 0x01, 0x02, 0x03]);
    assert!(info.dpd.is_some());
    let log = &d.log;

    // 1-2: usb config, chip ids, BBPLL fix, system tables.
    let reads: Vec<u32> = log
        .iter()
        .filter(|s| s.id == m::DBG_MEM_READ_REQ)
        .map(|s| w(&s.params, 0))
        .collect();
    assert_eq!(
        &reads[..6],
        &[
            0x4020_0024,
            0x4050_0000,
            0x20,
            0x4050_0148,
            0x4050_5010,
            0x4050_0010
        ]
    );
    let writes: Vec<(u32, u32)> = log
        .iter()
        .filter(|s| s.id == m::DBG_MEM_WRITE_REQ)
        .map(|s| (w(&s.params, 0), w(&s.params, 4)))
        .collect();
    assert_eq!(writes[0], (0x4020_0028, 0x0021_047E));
    assert_eq!(writes[1], (0x4020_0024, 0x0000_011D));
    assert_eq!(writes[2], (0x4050_5010, 0x6000_1234));
    assert_eq!(
        &writes[3..5],
        &[
            (t::SYSCFG_TBL_8800DC[0][0], t::SYSCFG_TBL_8800DC[0][1]),
            (t::SYSCFG_TBL_8800DC[1][0], t::SYSCFG_TBL_8800DC[1][1])
        ]
    );
    let masks: Vec<[u32; 3]> = log
        .iter()
        .filter(|s| s.id == m::DBG_MEM_MASK_WRITE_REQ)
        .map(|s| [w(&s.params, 0), w(&s.params, 4), w(&s.params, 8)])
        .collect();
    let n_sys = t::SYSCFG_TBL_MASKED_8800DC
        .iter()
        .take_while(|e| e[0] != 0)
        .count();
    assert_eq!(masks.len(), n_sys + 1, "system masks + watchdog (sub id 1)");
    for (got, want) in masks.iter().zip(t::SYSCFG_TBL_MASKED_8800DC).take(n_sys) {
        let mut want = want;
        if want[0] == 0x7000_1000 {
            want[1] |= 0x8100;
            want[2] |= 0x8100;
        }
        assert_eq!(*got, want);
    }
    assert_eq!(masks[n_sys], t::WDT_TBL_MASKED[0]);

    // 3-5: block writes: patch 2, LDPC 3, AGC 4, TX gain 1, patch table 1, calib 2.
    let blocks: Vec<(u32, u32)> = log
        .iter()
        .filter(|s| s.id == m::DBG_MEM_BLOCK_WRITE_REQ)
        .map(|s| {
            assert_eq!(s.params.len(), dbg::BLOCK_WRITE_LEN);
            (w(&s.params, 0), w(&s.params, 4))
        })
        .collect();
    assert_eq!(
        blocks,
        vec![
            (0x0018_0000, 512),
            (0x0018_0200, 488),
            (0x0011_1000, 512),
            (0x0011_1200, 512),
            (0x0011_1400, 316),
            (0x0011_2000, 512),
            (0x0011_2200, 512),
            (0x0011_2400, 512),
            (0x0011_2600, 512),
            (0x0011_3000, 384),
            (0x0019_0000, 128),
            (0x0013_0000, 512),
            (0x0013_0200, 88),
        ]
    );
    let wifisetting: Vec<(u32, u32)> = t::PATCH_TBL_WIFISETTING
        .iter()
        .map(|[o, v]| (0x0011_0000 + o, *v))
        .collect();
    assert!(writes.windows(2).any(|p| p == wifisetting.as_slice()));
    assert!(
        writes
            .windows(2)
            .any(|p| p == [(0x0019_1000, 0xAA), (0x0019_1004, 0xBB)])
    );

    // Calibration call, then LMAC start.
    let starts: Vec<(u32, u32)> = log
        .iter()
        .filter(|s| s.id == m::DBG_START_APP_REQ)
        .map(|s| (w(&s.params, 0), w(&s.params, 4)))
        .collect();
    assert_eq!(
        starts,
        vec![(0x0013_0009, BOOT_FNCALL), (0x0015_0000, BOOT_DUMMY)]
    );
    // DPD read-back: 4 masks before, 4 + 96 + 18 after the call.
    let misc_reads = reads
        .iter()
        .filter(|a| (0x0011_4000..0x0011_5000).contains(*a))
        .count();
    assert_eq!(misc_reads, 4 + 4 + 96 + 18);

    // 8: FullMAC messages in driver order (ofst disabled by the file).
    let fullmac: Vec<(u16, u16)> = log
        .iter()
        .filter(|s| s.dest != task::DBG)
        .map(|s| (s.id, s.dest))
        .collect();
    assert_eq!(
        fullmac,
        vec![
            (m::MM_SET_STACK_START_REQ, task::MM),
            (m::MM_GET_FW_VERSION_REQ, task::MM),
            (m::MM_SET_TXPWR_IDX_LVL_REQ, task::MM),
            (m::MM_SET_RF_CONFIG_REQ, task::MM),
            (m::MM_SET_RF_CONFIG_REQ, task::MM),
            (m::MM_SET_RF_CONFIG_REQ, task::MM),
            (m::MM_SET_RF_CONFIG_REQ, task::MM),
            (m::MM_SET_RF_CALIB_REQ, task::MM),
            (m::MM_GET_MAC_ADDR_REQ, task::MM),
            (m::MM_RESET_REQ, task::MM),
            (m::MM_VERSION_REQ, task::MM),
            (m::ME_CONFIG_REQ, task::ME),
            (m::ME_CHAN_CONFIG_REQ, task::ME),
        ]
    );
    let find = |id| log.iter().find(|s| s.id == id).unwrap();
    assert_eq!(find(m::MM_SET_STACK_START_REQ).params, [1, 0, 0, 0]);
    assert_eq!(find(m::MM_GET_FW_VERSION_REQ).params, [0]);
    assert_eq!(find(m::MM_SET_TXPWR_IDX_LVL_REQ).params.len(), 95);
    let rf: Vec<&Sent> = log
        .iter()
        .filter(|s| s.id == m::MM_SET_RF_CONFIG_REQ)
        .collect();
    assert_eq!(
        rf.iter()
            .map(|s| (s.params[0], s.params[1]))
            .collect::<Vec<_>>(),
        vec![(1, 0), (1, 16), (0, 0), (0, 32)]
    );
    assert_eq!(
        &rf[0].params[4..8],
        &t::WIFI_TXGAIN_TABLE_24G_8800DCDW[0].to_le_bytes()
    );
    assert_eq!(find(m::MM_RESET_REQ).params.len(), 0);
    let mut me = [0u8; 112];
    let _ = MeConfig::dcdw_default().encode(&mut me);
    assert_eq!(find(m::ME_CONFIG_REQ).params, me);
    let mut ch = [0u8; 254];
    let _ = lmac::me_chan_config_2g4(&lmac::CHANNELS_2G4, 20, &mut ch);
    assert_eq!(find(m::ME_CHAN_CONFIG_REQ).params, ch);
}

#[test]
fn defaults_without_userconfig_send_offsets() {
    let mut d = dongle(1);
    let mut f = files();
    f.0.remove("aic_userconfig_8800dw.txt");
    run(&mut d, &mut f).unwrap();
    let ofst = d
        .log
        .iter()
        .find(|s| s.id == m::MM_SET_TXPWR_OFST_REQ)
        .unwrap();
    assert_eq!(ofst.params.len(), 86);
    assert_eq!(ofst.params[0], 1);
}

#[test]
fn valid_calibration_skips_calib_firmware() {
    let mut d = dongle(1);
    d.mem.insert(0x0011_4004, 0x8000_0000);
    let mut f = files();
    f.0.remove("fmacfw_calib_8800dc_u02.bin");
    let info = run(&mut d, &mut f).unwrap();
    assert!(info.dpd.is_none());
    assert!(
        !d.log
            .iter()
            .any(|s| s.id == m::DBG_START_APP_REQ && w(&s.params, 0) == 0x0013_0009)
    );
}

#[test]
fn h_chip_uses_h_tables_and_no_watchdog() {
    let mut d = dongle(2);
    d.mem.insert(0x4050_0000, 0x00C3_0000);
    let mut f = files();
    for (from, to) in [
        (
            "fmacfw_patch_8800dc_u02.bin",
            "fmacfw_patch_8800dc_h_u02.bin",
        ),
        (
            "fmacfw_patch_tbl_8800dc_u02.bin",
            "fmacfw_patch_tbl_8800dc_h_u02.bin",
        ),
        (
            "fmacfw_calib_8800dc_u02.bin",
            "fmacfw_calib_8800dc_h_u02.bin",
        ),
    ] {
        let v = f.0.remove(from).unwrap();
        f.0.insert(to, v);
    }
    let info = run(&mut d, &mut f).unwrap();
    assert!(info.h_chip);
    assert_eq!(info.mcu_id, 1);
    let masks = d
        .log
        .iter()
        .filter(|s| s.id == m::DBG_MEM_MASK_WRITE_REQ)
        .count();
    assert_eq!(
        masks,
        t::SYSCFG_TBL_MASKED_8800DC_H
            .iter()
            .take_while(|e| e[0] != 0)
            .count()
    );
    let tx = d
        .log
        .iter()
        .find(|s| s.id == m::MM_SET_RF_CONFIG_REQ)
        .unwrap();
    assert_eq!(
        &tx.params[4..8],
        &t::WIFI_TXGAIN_TABLE_24G_8800DCDW_H[0].to_le_bytes()
    );
}

#[test]
fn errors() {
    let mut d = dongle(0);
    assert_eq!(
        run(&mut d, &mut files()).err(),
        Some(BootError::UnsupportedRevision(0))
    );
    let mut d = dongle(1);
    let mut f = files();
    f.0.remove("fmacfw_patch_tbl_8800dc_u02.bin");
    assert_eq!(
        run(&mut d, &mut f).err(),
        Some(BootError::MissingFile("fmacfw_patch_tbl_8800dc_u02.bin"))
    );
}
