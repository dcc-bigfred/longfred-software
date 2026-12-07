//! WR1 against a simulated RTL8821AU: power sequence, chip cut, eFuse →
//! MAC, firmware download (page layout, USB block sizes, ready handshake).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]
// eFuse headers and block counts are written out as in the format description.
#![allow(clippy::identity_op, clippy::decimal_bitwise_operands)]

use embassy_futures::block_on;
use longfred_rtl8821a::efuse::{self, EfuseError, LOG_SIZE, PHYS_SIZE};
use longfred_rtl8821a::fw::{self, FwError, HDR_LEN};
use longfred_rtl8821a::power::{self, CARD_ENABLE_FLOW, PowerError};
use longfred_rtl8821a::{chip, regs};

const MAC: [u8; 6] = [0x50, 0x3E, 0xAA, 0x12, 0x34, 0x56];

mod sim;

use sim::{Files, Sim};

#[test]
fn power_on_flow_and_cut() {
    let mut sim = Sim::new();
    let v = block_on(chip::read_version(&mut sim)).unwrap();
    assert_eq!(v.cut, 1);
    block_on(power::run(&mut sim, &CARD_ENABLE_FLOW, v.cut)).unwrap();
    // Last steps of trans_cardemu_to_act: APFM on (0x05 bit 0) completed.
    assert_eq!(sim.regs[0x05] & 0x01, 0);
    assert_eq!(sim.regs[0x20] & 0x01, 0x01, "LDO enabled");
    assert!(sim.time_us >= 1000, "1 ms delay of the flow");

    let mut dead = Sim::new();
    dead.dead = true;
    assert_eq!(
        block_on(power::run(&mut dead, &CARD_ENABLE_FLOW, 1)),
        Err(PowerError::Poll(0x0006))
    );
    // 1 ms delay of the flow, then the 1 s poll budget.
    assert_eq!(dead.time_us, 1000 + u64::from(power::POLL_COUNT) * 50);
}

#[test]
fn efuse_maps_to_mac() {
    // Block 32 (2-byte header) word 3 = log 0x106..0x107; block 33 words 0..2
    // = log 0x108..0x10D. 2-byte header: hdr1 = blk[2:0] << 5 | 0x0F,
    // hdr2 = blk[6:3] << 4 | word_en (0 = present).
    let mut sim = Sim::new();
    let phy = [
        (32 & 7) << 5 | 0x0F,
        (32 >> 3) << 4 | 0b0111,
        0xEE,
        MAC[0],
        (33 & 7) << 5 | 0x0F,
        (33 >> 3) << 4 | 0b1000,
        MAC[1],
        MAC[2],
        MAC[3],
        MAC[4],
        MAC[5],
        0x77,
    ];
    sim.efuse[..phy.len()].copy_from_slice(&phy);
    let mut map = [0u8; PHYS_SIZE];
    block_on(efuse::read_physical(&mut sim, &mut map)).unwrap();
    assert_eq!(&map[..phy.len()], &phy);
    assert_eq!(
        sim.regs[usize::from(regs::REG_EFUSE_ACCESS)],
        0,
        "grant released"
    );
    let mut log = [0u8; LOG_SIZE];
    efuse::logical_map::<()>(&map, &mut log).unwrap();
    assert_eq!(efuse::mac(&log), Some(MAC));
    assert_eq!((log[0x106], log[0x10D], log[0]), (0xEE, 0x77, 0xFF));
    // Garbage that overflows the logical map is refused.
    let mut ovf = [0x0Fu8; PHYS_SIZE];
    ovf[1] = 0xF0; // block 127 → logical 0x3F8 > 512
    assert_eq!(
        efuse::logical_map::<()>(&ovf, &mut log),
        Err(EfuseError::Corrupt)
    );
}

#[test]
fn firmware_download_pages_blocks_and_ready() {
    let body: Vec<u8> = (0..9005u32).map(|i| (i * 7 + i / 13) as u8).collect();
    let mut img = vec![0u8; HDR_LEN];
    img[0..2].copy_from_slice(&0x2101u16.to_le_bytes());
    img[4..6].copy_from_slice(&42u16.to_le_bytes());
    img[6] = 3;
    img.extend_from_slice(&body);
    let mut sim = Sim::new();
    let info = block_on(fw::download(&mut sim, &mut Files(img))).unwrap();
    assert_eq!(
        (info.signature, info.version, info.subversion),
        (0x2101, 42, 3)
    );
    assert_eq!(info.size as usize, body.len());
    assert_eq!(sim.fw, body, "pages land at their offsets");
    // 9005 = 4096 + 4096 + 813; per page 196-byte blocks, then 8s, then 1s:
    // 4096 = 20 × 196 + 22 × 8; 813 = 4 × 196 + 3 × 8 + 5 × 1.
    let full = sim.fw_writes.iter().filter(|&&n| n == fw::BLOCK).count();
    assert_eq!(full, 20 + 20 + 4);
    assert_eq!(
        sim.fw_writes.iter().filter(|&&n| n == 8).count(),
        22 + 22 + 3
    );
    assert_eq!(sim.fw_writes.iter().filter(|&&n| n == 1).count(), 0 + 0 + 5);
    let ctrl = sim.r32(0x80);
    assert_eq!(ctrl & regs::FW_READY_LEGACY, regs::FW_READY_LEGACY);
    assert_eq!(ctrl & regs::BIT_MCUFWDL_EN, 0, "download window closed");

    let mut missing = Sim::new();
    assert_eq!(
        block_on(fw::download(&mut missing, &mut Files(Vec::new()))),
        Err(FwError::Truncated)
    );
}

#[test]
fn init_power_on_enables_mac_engines() {
    let mut sim = Sim::new();
    sim.regs[0xF3] = 0x01; // REG_SYS_CFG1 + 3 bit 0
    block_on(power::init_power_on(&mut sim, 1)).unwrap();
    assert_eq!(
        u16::from_le_bytes([sim.regs[0x100], sim.regs[0x101]]),
        0x063F
    );
    assert_eq!(sim.regs[0x7C] & 0x40, 0x40);
}

fn fw_image() -> Vec<u8> {
    let mut img = vec![0u8; HDR_LEN];
    img.extend((0..5000u32).map(|i| i as u8));
    img
}

#[test]
fn mac_power_on_sequence() {
    use longfred_rtl8821a::mac_init::{self, InitError};
    let mut sim = Sim::new();
    let up = block_on(mac_init::power_on(&mut sim, &mut Files(fw_image()), 3)).unwrap();
    assert_eq!((up.cut, up.btcoex, up.firmware.size), (1, false, 5000));
    // LLT: 0..247 chained to the boundary (248), then 248..255 as a ring.
    assert_eq!(sim.llt.len(), 256);
    assert_eq!(sim.llt[&0], 1);
    assert_eq!(sim.llt[&247], 0xFF);
    assert_eq!(sim.llt[&248], 249);
    assert_eq!(sim.llt[&255], 248);
    // 3 bulk-OUT endpoints: HQ 8, LQ 8, public 248 - 8 - 8 - 1 = 231.
    assert_eq!(sim.r32(0x200), 0x8000_0000 | 231 << 16 | 8 << 8 | 8);
    let pq = u16::from_le_bytes([sim.regs[0x10C], sim.regs[0x10D]]);
    assert_eq!(pq, 3 << 14 | 3 << 12 | 1 << 10 | 1 << 8 | 2 << 6 | 3 << 4);
    assert_eq!(sim.regs[0x424], 248, "beacon queue boundary");
    assert_eq!(
        u16::from_le_bytes([sim.regs[0x116], sim.regs[0x117]]),
        16_128 - 128 - 1
    );
    // MAC table entry (unconditional): 0x421 = 0x0F.
    assert_eq!(sim.regs[0x421], 0x0F);
    // CR: DMA/protocol engines from power-on, MAC TX/RX, bits 17:16 = 2.
    assert_eq!(sim.regs[0x100], 0xFF);
    assert_eq!(sim.regs[0x102] & 0x03, 0x02);
    assert_eq!(sim.r32(0x444 + 4), 0xFFFF_F000, "ARFRH0");
    assert_eq!(sim.regs[0x290], 0x1E, "RX DMA burst 512");
    assert_eq!(
        block_on(mac_init::power_on(
            &mut Sim::new(),
            &mut Files(fw_image()),
            5
        ))
        .err(),
        Some(InitError::Endpoints(5))
    );
}

#[test]
fn hw_reset_when_8051_was_running() {
    use longfred_rtl8821a::mac_init;
    let mut sim = Sim::new();
    sim.regs[0x80] = regs::BIT_RAM_DL_SEL as u8; // left over from a previous session
    sim.regs[0x1F] = 0x07; // RF on
    block_on(mac_init::power_on(&mut sim, &mut Files(fw_image()), 4)).unwrap();
    assert_eq!(sim.regs[0x1F], 0, "RF reset");
    assert_eq!(sim.regs[0x5A7], 0xFF, "HIQ no limit with 4 endpoints");
}

#[test]
fn bb_rf_config_from_tables() {
    use longfred_rtl8821a::phy::{self, PhyEfuse};
    use longfred_rtl8821a::phy_table::{PhyCond, entries};
    use longfred_rtl8821a::tables::RTW8821A_RF_A;
    let mut sim = Sim::new();
    let mut map = [0xFFu8; LOG_SIZE];
    map[0xB9] = 0x25; // crystal
    let efuse = PhyEfuse::from_map(&map);
    let cond = PhyCond::usb(1, 0);
    block_on(phy::bb_rf_config(&mut sim, cond, &efuse)).unwrap();
    let rf_writes = entries(RTW8821A_RF_A.iter().copied(), cond)
        .filter(|(a, _)| *a != 0xFFE && *a != 0xFE)
        .count();
    assert_eq!(
        sim.rf_writes, rf_writes,
        "every applicable RF entry written"
    );
    // Last value per RF register equals the table's last applicable entry.
    let last18 = entries(RTW8821A_RF_A.iter().copied(), cond)
        .filter(|(a, _)| *a == 0x18)
        .last()
        .unwrap()
        .1;
    assert_eq!(sim.rf[0x18], last18);
    // Crystal cap in REG_AFE_CTRL3[23:12] = cap | cap << 6.
    assert_eq!((sim.r32(0x2C) >> 12) & 0xFFF, 0x25 | 0x25 << 6);
    assert_eq!(sim.regs[0x1F], 0x07, "RF enabled");
    assert_eq!(sim.regs[0x02] & 0x07, 0x07, "USBA, BB reset released");
}

#[test]
fn channel_and_bandwidth() {
    use longfred_rtl8821a::phy::{self, Bw, PhyEfuse, sc};
    let mut sim = Sim::new();
    let efuse = PhyEfuse::from_map(&[0xFFu8; LOG_SIZE]);
    block_on(phy::set_channel(
        &mut sim,
        6,
        Bw::B20,
        sc::DONT_CARE,
        false,
        &efuse,
    ))
    .unwrap();
    assert_eq!(sim.rf[0x18] & 0xFF, 6);
    assert_eq!((sim.rf[0x18] >> 10) & 3, 3, "RF bandwidth 20 MHz");
    assert_eq!(sim.regs[0x454] & 0x80, 0, "still 2.4 GHz");
    // 5 GHz channel 36, 80 MHz, primary 20 MHz lowest: band switch.
    block_on(phy::set_channel(
        &mut sim,
        36,
        Bw::B80,
        sc::LOWEST_20,
        false,
        &efuse,
    ))
    .unwrap();
    assert_eq!(sim.regs[0x454] & 0x80, 0x80, "CCK off = 5 GHz");
    assert_eq!(sim.rf[0x18] & 0xFF, 36);
    assert_eq!(
        sim.rf[0x18] & 0x7_0300,
        0x1_0100,
        "rf_mod_ag 0x101 in band bits"
    );
    assert_eq!((sim.rf[0x18] >> 10) & 3, 0, "RF bandwidth 80 MHz");
    assert_eq!(
        (sim.r32(0x860) >> 17) & 0xFFF,
        0x494,
        "frequency area 36–48"
    );
    assert_eq!(sim.regs[0x483], sc::LOWEST_20 | sc::LOWER_40 << 4);
    assert_eq!(
        u16::from_le_bytes([sim.regs[0x668], sim.regs[0x669]]) & 0x180,
        0x100
    );
    assert_eq!(
        (sim.r32(0xCB4) >> 28) & 3,
        2,
        "external band switch → 5 GHz"
    );
}

#[test]
fn tx_power_registers() {
    use longfred_rtl8821a::phy::{Band, Bw};
    use longfred_rtl8821a::txpower::{Regd, TxPower, rate, training};
    let mut map = [0xFFu8; LOG_SIZE];
    map[0x10..0x16].fill(0x28); // CCK base
    map[0x16..0x1B].fill(0x2A); // BW40 base 2.4 GHz
    map[0x1B] = 0x00; // no OFDM / BW20 difference
    let pwr = TxPower::new(&map, Regd::Etsi);
    let mut sim = Sim::new();
    sim.regs[0xC44..0xC48].copy_from_slice(&[0, 0, 0xAB, 0xCD]);
    let tbl = block_on(pwr.apply(&mut sim, Band::G2, Bw::B20, [1, 0, 0], false)).unwrap();
    // CCK 1M..11M packed in 0xC20, MCS0..3 in 0xC2C, VHT MCS0..3 in 0xC3C.
    let pack = |r: u8| u32::from_le_bytes(core::array::from_fn(|i| tbl[usize::from(r) + i]));
    assert_eq!(sim.r32(0xC20), pack(rate::R1M));
    assert_eq!(sim.r32(0xC2C), pack(rate::MCS0));
    assert_eq!(sim.r32(0xC3C), pack(rate::VHT1SS_MCS0));
    // VHT MCS8/9 only in the low half of 0xC44 (1 path).
    assert_eq!(sim.r32(0xC44) >> 16, 0xCDAB);
    assert_eq!(
        sim.r32(0xC44) & 0xFFFF,
        u32::from(tbl[0x34]) | u32::from(tbl[0x35]) << 8
    );
    assert_eq!(
        sim.r32(0xC54) & 0xFF_FFFF,
        training(tbl[usize::from(rate::MCS7)])
    );
    assert!(tbl.iter().all(|&p| p <= 0x3F));
    // 11M is the CCK base rate: offset 0, so base + min(0, limit).
    assert!(tbl[usize::from(rate::R11M)] <= 0x28);

    // 5 GHz while scanning: no CCK, nothing above OFDM.
    let mut sim = Sim::new();
    block_on(pwr.apply(&mut sim, Band::G5, Bw::B20, [36, 0, 0], true)).unwrap();
    assert_eq!(sim.r32(0xC20), 0, "CCK untouched on 5 GHz");
    assert_ne!(sim.r32(0xC24), 0, "OFDM written");
    assert_eq!(sim.r32(0xC2C), 0, "HT skipped while scanning");
}

#[test]
fn iqk_restores_state_and_fills_results() {
    use longfred_rtl8821a::calib;
    use longfred_rtl8821a::phy::{Band, Bw};
    let mut sim = Sim::new();
    let macbb = [0x520usize, 0x550, 0x808, 0xA04, 0x90C, 0xC00, 0x838, 0x82C];
    for (i, &a) in macbb.iter().enumerate() {
        let v = 0x1100_0010 * (i as u32 + 1) & !(1 << 31);
        sim.regs[a..a + 4].copy_from_slice(&v.to_le_bytes());
    }
    sim.rf[0x65] = 0x1_2345;
    sim.rf[0x8F] = 0x2_3456;
    sim.rf[0x00] = 0x3_4567;
    // IQK result field (bits 26:16) = 0x7FE → −2; RX fail bit 11 clear.
    sim.regs[0xD00..0xD04].copy_from_slice(&(0x7FEu32 << 16).to_le_bytes());
    let before: Vec<u32> = macbb.iter().map(|&a| sim.r32(a)).collect();
    let res = block_on(calib::do_iqk(&mut sim, Band::G2, Bw::B20, false)).unwrap();
    assert_eq!(res.tx, Some((-2, -2)));
    assert_eq!(res.rx, Some((-2, -2)));
    let after: Vec<u32> = macbb.iter().map(|&a| sim.r32(a)).collect();
    assert_eq!(before, after, "MAC/BB restored, page C last");
    assert_eq!(
        (sim.rf[0x65], sim.rf[0x8F], sim.rf[0x00]),
        (0x1_2345, 0x2_3456, 0x3_4567)
    );
    // TX fill: 11-bit X/Y; RX fill: unsigned >> 1 into 10-bit fields.
    assert_eq!(sim.r32(0xCD4) & 0x7FF, 0x7FE);
    assert_eq!(sim.r32(0xCCC) & 0x7FF, 0x7FE);
    assert_eq!(sim.r32(0xC10) & 0x3FF, 0x3FF);
    assert_eq!((sim.r32(0xC10) >> 16) & 0x3FF, 0x3FF);
    // 3 rounds × (LOK + TX + RX) shots × 10 ms
    // (+ RF access settle times).
    assert!(
        (90_000..95_000).contains(&sim.time_us),
        "{} µs",
        sim.time_us
    );
    assert_eq!(sim.r32(0xCB8), 0, "RFE control released");

    // RX never passes: TX filled, RX stays at the fail-path default.
    let mut sim = Sim::new();
    sim.regs[0xD00..0xD04].copy_from_slice(&(0x10u32 << 16 | 1 << 11).to_le_bytes());
    let res = block_on(calib::do_iqk(&mut sim, Band::G5, Bw::B80, false)).unwrap();
    assert_eq!(
        res,
        calib::Iqk {
            tx: Some((0x10, 0x10)),
            rx: None
        }
    );
    assert_eq!(
        sim.r32(0xC10) & 0x3FF,
        0x100,
        "0x200 >> 1 after failed shots"
    );
}

#[test]
fn power_tracking_scale_remnant_and_iqk() {
    use longfred_rtl8821a::phy::{Band, PhyEfuse};
    use longfred_rtl8821a::pwrtrack::{PwrTrack, TXSCALE, Track};
    use longfred_rtl8821a::txpower::{Regd, TxPower, rate};
    let mut map = [0xFFu8; LOG_SIZE];
    map[0xBA] = 0x20; // thermal at calibration
    let pe = PhyEfuse::from_map(&map);
    let mut pwr = TxPower::new(&map, Regd::Etsi);
    let mut sim = Sim::new();
    let mut t = PwrTrack::new(&pe, Band::G2);

    // First call only starts the meter (RF 0x42 bits 17:16).
    let r = block_on(t.step(&mut sim, &mut pwr, 1, rate::MCS7)).unwrap();
    assert_eq!(r, Track::default());
    assert_eq!((sim.rf[0x42] >> 16) & 3, 3);

    // +6: swing +3 (2.4 GHz table) on top of index 24 (0x200), under the
    // MCS7 limit of 28 → TXSCALE[27], no remnant, no IQK.
    sim.rf[0x42] = (0x20 + 6) << 10;
    let r = block_on(t.step(&mut sim, &mut pwr, 1, rate::MCS7)).unwrap();
    assert_eq!(r, Track::default());
    assert_eq!(sim.r32(0xC1C) >> 21, TXSCALE[27]);
    assert_eq!((pwr.remnant_cck, pwr.remnant_ofdm), (0, 0));

    // Fresh tracker, +20: swing +10 → 34 > 28: scale at the limit, the rest
    // as remnant (CCK in s8 arithmetic: 10 − 28), TX power again, IQK.
    let mut t = PwrTrack::new(&pe, Band::G2);
    block_on(t.step(&mut sim, &mut pwr, 1, rate::MCS7)).unwrap();
    sim.rf[0x42] = (0x20 + 20) << 10;
    let r = block_on(t.step(&mut sim, &mut pwr, 1, rate::MCS7)).unwrap();
    assert_eq!(
        r,
        Track {
            tx_power: true,
            iqk: true
        }
    );
    assert_eq!(sim.r32(0xC1C) >> 21, TXSCALE[28]);
    assert_eq!((pwr.remnant_cck, pwr.remnant_ofdm), (-18, 6));

    // Unprogrammed thermal meter: tracking off.
    let mut t = PwrTrack::new(&PhyEfuse::from_map(&[0xFF; LOG_SIZE]), Band::G2);
    block_on(t.step(&mut sim, &mut pwr, 1, rate::MCS7)).unwrap();
    assert_eq!(
        block_on(t.step(&mut sim, &mut pwr, 1, rate::MCS7)).unwrap(),
        Track::default()
    );
}

#[test]
fn dig_follows_false_alarms_and_rssi() {
    use longfred_rtl8821a::dig::{CVRG_MIN, Dig};
    use longfred_rtl8821a::phy::Band;
    let mut sim = Sim::new();
    sim.regs[0xC50] = 0x20;
    let mut dig = block_on(Dig::new(&mut sim)).unwrap();
    assert_eq!(dig.igi(), 0x20);
    // Not associated, 6000 OFDM false alarms: +4 −2 per round up to 0x2A.
    sim.regs[0xF48..0xF4A].copy_from_slice(&6000u16.to_le_bytes());
    for want in [0x22, 0x24, 0x26, 0x28, 0x2A, 0x2A] {
        block_on(dig.step(&mut sim, Band::G2, None)).unwrap();
        assert_eq!(sim.regs[0xC50] & 0x7F, want);
    }
    // Quiet: −2 per round down to the coverage minimum.
    sim.regs[0xF48..0xF4A].copy_from_slice(&0u16.to_le_bytes());
    for _ in 0..10 {
        block_on(dig.step(&mut sim, Band::G2, None)).unwrap();
    }
    assert_eq!(dig.igi(), CVRG_MIN);
    // Associated at RSSI 50: lower bound = RSSI → 0x32; CCK PD level 2.
    block_on(dig.step(&mut sim, Band::G2, Some(50))).unwrap();
    assert_eq!(sim.regs[0xC50] & 0x7F, 0x32);
    assert_eq!(sim.regs[0xA0A], 0xCD);
    // Scan: maximum coverage, then back.
    block_on(dig.scan_start(&mut sim)).unwrap();
    assert_eq!(sim.regs[0xC50] & 0x7F, CVRG_MIN);
    block_on(dig.scan_end(&mut sim)).unwrap();
    assert_eq!(sim.regs[0xC50] & 0x7F, 0x32);
}
