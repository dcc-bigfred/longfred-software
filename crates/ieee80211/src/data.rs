//! 802.11 data frames to Ethernet (what mac80211 does for both chips):
//! 3-address MPDU header, LLC/SNAP → 802.3, A-MSDU subframes.

/// Largest Ethernet frame (header + 1500).
pub const MTU_FRAME: usize = 1514;

/// Decoded 802.11 data MPDU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataMpdu<'a> {
    /// Sequence number (12 bits) and fragment number.
    pub seq: u16,
    pub frag: u8,
    pub more_frag: bool,
    pub da: [u8; 6],
    pub sa: [u8; 6],
    pub tid: u8,
    pub amsdu: bool,
    /// Body after the MAC and security headers (LLC/SNAP or A-MSDU subframes).
    pub body: &'a [u8],
}

/// Parse a 3-address data frame; `sec_len` = security header left in front of
/// the decrypted body (CCMP 8, WEP 4, none 0) (STA or AP side; 4-address frames are
/// refused like the driver without `CONFIG_SUPPORT_4ADDR`).
#[must_use]
pub fn parse_data(frame: &[u8], sec_len: usize) -> Option<DataMpdu<'_>> {
    let (fc0, fc1) = (*frame.first()?, *frame.get(1)?);
    if fc0 & 0x0C != 0x08 {
        return None;
    }
    let mut hdr = 24;
    let (mut tid, mut amsdu) = (0, false);
    if fc0 & 0x80 != 0 {
        let qos = *frame.get(24)?;
        tid = qos & 0x0F;
        amsdu = qos & 0x80 != 0;
        hdr += 2;
    }
    if fc1 & 0x80 != 0 {
        hdr += 4;
    }
    let a = |i: usize| -> Option<[u8; 6]> { frame.get(i..i + 6)?.try_into().ok() };
    let (da, sa) = match fc1 & 0x03 {
        0 => (a(4)?, a(10)?),
        1 => (a(16)?, a(10)?),
        2 => (a(4)?, a(16)?),
        _ => return None,
    };
    let sc = u16::from_le_bytes(frame.get(22..24)?.try_into().ok()?);
    Some(DataMpdu {
        seq: sc >> 4,
        frag: sc.to_le_bytes()[0] & 0x0F,
        more_frag: fc1 & 0x04 != 0,
        da,
        sa,
        tid,
        amsdu,
        body: frame.get(hdr + sec_len..)?,
    })
}

pub const RFC1042: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00];
pub const BRIDGE_TUNNEL: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0xF8];

/// Write `DA | SA | ethertype | payload` from an LLC/SNAP body. Non-SNAP
/// bodies are refused (TCP/IP only needs SNAP).
#[must_use]
pub fn snap_to_ethernet(da: &[u8; 6], sa: &[u8; 6], llc: &[u8], out: &mut [u8]) -> Option<usize> {
    let snap = llc.get(..6)?;
    if snap != RFC1042 && snap != BRIDGE_TUNNEL {
        return None;
    }
    let payload = llc.get(8..)?;
    let n = 14 + payload.len();
    let o = out.get_mut(..n)?;
    o[0..6].copy_from_slice(da);
    o[6..12].copy_from_slice(sa);
    o[12..14].copy_from_slice(llc.get(6..8)?);
    o[14..].copy_from_slice(payload);
    Some(n)
}

/// One A-MSDU subframe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subframe<'a> {
    pub da: [u8; 6],
    pub sa: [u8; 6],
    /// LLC/SNAP + payload.
    pub llc: &'a [u8],
}

/// Iterator over A-MSDU subframes (`DA SA length(BE) body`, padded to 4).
pub struct Amsdu<'a> {
    rest: &'a [u8],
}

impl<'a> Amsdu<'a> {
    #[must_use]
    pub const fn new(body: &'a [u8]) -> Self {
        Self { rest: body }
    }
}

impl<'a> Iterator for Amsdu<'a> {
    type Item = Subframe<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let b = self.rest;
        let len = usize::from(u16::from_be_bytes(b.get(12..14)?.try_into().ok()?));
        let llc = b.get(14..14 + len)?;
        let item = Subframe {
            da: b.get(0..6)?.try_into().ok()?,
            sa: b.get(6..12)?.try_into().ok()?,
            llc,
        };
        let used = (14 + len).div_ceil(4) * 4;
        self.rest = b.get(used..).unwrap_or(&[]);
        Some(item)
    }
}

/// 802.11 data frame to the AP from an Ethernet frame (station, To-DS,
/// non-QoS, RFC 1042 SNAP as mac80211 for IP/ARP): `A1` BSSID, `A2` own
/// address, `A3` destination. Returns the frame length.
#[must_use]
pub fn ethernet_to_data(eth: &[u8], bssid: &[u8; 6], seq: u16, out: &mut [u8]) -> Option<usize> {
    to_data(eth, *bssid, seq, false, out)
}

/// 802.11 data frame from the AP to a client (From-DS): `A1` destination,
/// `A2` BSSID, `A3` source.
#[must_use]
pub fn ethernet_to_data_from_ds(
    eth: &[u8],
    bssid: &[u8; 6],
    seq: u16,
    out: &mut [u8],
) -> Option<usize> {
    to_data(eth, *bssid, seq, true, out)
}

/// Quality-of-service data frame to the AP (To-DS, `tid` in the
/// `QoS Control` field, normal ack):
/// 26-byte header, otherwise as [`ethernet_to_data`].
#[must_use]
pub fn ethernet_to_qos_data(
    eth: &[u8],
    bssid: &[u8; 6],
    seq: u16,
    tid: u8,
    out: &mut [u8],
) -> Option<usize> {
    to_frame(eth, *bssid, seq, false, Some(tid), out)
}

fn to_data(eth: &[u8], bssid: [u8; 6], seq: u16, from_ds: bool, out: &mut [u8]) -> Option<usize> {
    to_frame(eth, bssid, seq, from_ds, None, out)
}

fn to_frame(
    eth: &[u8],
    bssid: [u8; 6],
    seq: u16,
    from_ds: bool,
    qos: Option<u8>,
    out: &mut [u8],
) -> Option<usize> {
    let (da, sa, ty, payload) = (
        eth.get(0..6)?,
        eth.get(6..12)?,
        eth.get(12..14)?,
        eth.get(14..)?,
    );
    let h = if qos.is_some() { 26 } else { 24 };
    let n = h + 8 + payload.len();
    let o = out.get_mut(..n)?;
    let (a1, a2, a3) = if from_ds {
        (da, &bssid[..], sa)
    } else {
        (&bssid[..], sa, da)
    };
    let fc0 = if qos.is_some() { 0x88 } else { 0x08 };
    o[0..4].copy_from_slice(&[fc0, if from_ds { 0x02 } else { 0x01 }, 0, 0]);
    o[4..10].copy_from_slice(a1);
    o[10..16].copy_from_slice(a2);
    o[16..22].copy_from_slice(a3);
    o[22..24].copy_from_slice(&((seq & 0x0FFF) << 4).to_le_bytes());
    if let Some(tid) = qos {
        o[24..26].copy_from_slice(&[tid & 0x0F, 0]);
    }
    o[h..h + 6].copy_from_slice(&RFC1042);
    o[h + 6..h + 8].copy_from_slice(ty);
    o[h + 8..].copy_from_slice(payload);
    Some(n)
}
