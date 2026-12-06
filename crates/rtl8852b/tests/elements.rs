//! Firmware elements: a synthetic element file (selection rules of rtw89),
//! and the real `rtw8852b_fw-2.bin` when `LONGFRED_RTW8852B_FW` names it.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use embassy_futures::block_on;
use longfred_80211::files::FirmwareFiles;
use longfred_rtl8852b::elements::{self, Elements, id};

struct One(Vec<u8>);

impl FirmwareFiles for One {
    type Error = ();
    async fn size(&mut self, name: &str) -> Result<Option<u32>, ()> {
        Ok((name == elements::FILE).then(|| self.0.len() as u32))
    }
    async fn read(&mut self, _: &str, offset: u32, buf: &mut [u8]) -> Result<(), ()> {
        let o = offset as usize;
        buf.copy_from_slice(&self.0[o..o + buf.len()]);
        Ok(())
    }
}

fn elem(out: &mut Vec<u8>, eid: u32, aid: u16, head: [u8; 8], content: &[u8]) {
    out.extend(eid.to_le_bytes());
    out.extend((content.len() as u32).to_le_bytes());
    out.extend([0, 0, 0x44, 0]);
    out.extend(aid.to_le_bytes());
    out.extend([0u8; 10]);
    out.extend(head);
    out.extend(content);
    out.resize(out.len().next_multiple_of(16), 0);
}

#[test]
fn phy_tables_by_path_and_aid_txpwr_by_rfe() {
    let mut f = Vec::new();
    elem(&mut f, id::RADIO_A, 0x1234, [0; 8], &[9; 8]); // other chip: skipped
    elem(&mut f, id::RADIO_A, 0, [0; 8], &[1; 16]);
    elem(&mut f, id::RADIO_B, 0, [1, 0, 0, 0, 0, 0, 0, 0], &[2; 24]);
    elem(
        &mut f,
        id::TXPWR_BYRATE,
        0,
        [0, 0, 0, 9, 1, 0, 0, 0],
        &[0; 9],
    );
    elem(
        &mut f,
        id::TXPWR_BYRATE,
        0,
        [0, 0, 5, 9, 2, 0, 0, 0],
        &[0; 18],
    );
    elem(
        &mut f,
        id::TXPWR_BYRATE,
        0,
        [0, 0, 0, 9, 3, 0, 0, 0],
        &[0; 27],
    );
    f.extend([0u8; 40]); // tail
    block_on(async {
        let mut files = One(f);
        let mut e = Elements::open(&mut files, 0).await.unwrap().unwrap();
        let a = e.phy_table(id::RADIO_A, Some(0)).await.unwrap().unwrap();
        assert_eq!(a.count(), 2);
        let b = e.phy_table(id::RADIO_B, Some(1)).await.unwrap().unwrap();
        assert_eq!(b.count(), 3);
        assert!(e.phy_table(id::BB_REG, None).await.unwrap().is_none());
        // RFE 5 matches; the later default does not override it.
        let t = e.txpwr(id::TXPWR_BYRATE, 5).await.unwrap().unwrap();
        assert_eq!((t.rfe_type, t.num_ents), (5, 2));
        // RFE 7: no match, the last default.
        let t = e.txpwr(id::TXPWR_BYRATE, 7).await.unwrap().unwrap();
        assert_eq!((t.rfe_type, t.num_ents), (0, 3));
    });
}

#[test]
fn elements_of_the_linux_firmware_file() {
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
    block_on(async {
        let mut files = One(tail);
        let mut e = Elements::open(&mut files, 0).await.unwrap().unwrap();
        let mut ids = Vec::new();
        e.walk(|h| {
            ids.push(h.id);
            true
        })
        .await
        .unwrap();
        eprintln!("element ids: {ids:?}");
        let bb = e.phy_table(id::BB_REG, None).await.unwrap().unwrap();
        let rf_b = e.phy_table(id::RADIO_B, Some(1)).await.unwrap().unwrap();
        let nctl = e.phy_table(id::RF_NCTL, None).await.unwrap().unwrap();
        eprintln!(
            "BB {} RF B {} NCTL {}",
            bb.count(),
            rf_b.count(),
            nctl.count()
        );
        assert_eq!(bb.count(), 8144 / 8);
        assert_eq!(rf_b.count(), 82560 / 8);
        let mut c = bb.cursor();
        let first = c.next_reg2(e.files()).await.unwrap().unwrap();
        eprintln!("BB first {first:x?}");
        let lmt = e.txpwr(id::TXPWR_LMT_2GHZ, 0x0B).await.unwrap().unwrap();
        assert_eq!(lmt.rfe_type, 0x0B);
        assert_eq!(lmt.table.len, lmt.num_ents * u32::from(lmt.ent_sz));
        assert!(ids.contains(&id::REGD));
    });
}
