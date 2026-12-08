//! Keys of a station and the CCMP framing around a chip that encrypts and
//! decrypts in hardware but leaves the CCMP header to the host
//! (mac80211 `IEEE80211_KEY_FLAG_GENERATE_IV`, `RX_FLAG_DECRYPTED` without
//! `RX_FLAG_IV_STRIPPED` / `RX_FLAG_MIC_STRIPPED`): rtw88 (RTL8821A) and
//! rtw89 (RTL8852B) alike.
//!
//! - transmit: [`add_ccmp_header`] with the next packet number of
//!   [`StaKeys`], the chip encrypts and appends the MIC;
//! - receive: [`sta_rx_key`] picks key and replay counter, [`open`]
//!   removes the CCMP header and MIC of a frame the hardware decrypted (or
//!   decrypts it in software), [`StaKeys::accept`] checks the packet
//!   number (mac80211 `ieee80211_crypto_ccmp_decrypt`). Unicast data has a
//!   counter per TID and is checked where it leaves the Block Ack reorder
//!   buffer ([`crate::rxq`]), as mac80211 decrypts after reordering:
//!   retransmitted A-MPDU subframes come with a lower PN than frames
//!   already received. [`sta_key`] + [`unprotect`] do both at once (frames
//!   that are never reordered);
//! - robust management frames (PMF) are encrypted in software
//!   (`IEEE80211_KEY_FLAG_SW_MGMT_TX`) with `longfred_wpa::ccmp::encrypt`.

use longfred_wpa::ccmp;

use crate::sme::Key;

/// Unicast data replay counters: one per TID, the last for non-`QoS` data
/// (mac80211 `IEEE80211_NUM_TIDS + 1`). TIDs 8–15 (TSPEC, never set up
/// here) count with 0–7, as the reorder buffer keys them.
pub const DATA_COUNTERS: usize = 9;
const NON_QOS: usize = DATA_COUNTERS - 1;

/// Replay counter of a received protected frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxPn {
    /// Unicast management frame (PMF).
    Mgmt,
    /// Group-addressed frame, key index.
    Group(u8),
    /// Unicast data of a TID (`None` = non-`QoS` data).
    Data(Option<u8>),
}

/// Keys and packet numbers of a station (software copy of the chip's key
/// table, PN counters).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaKeys {
    /// Pairwise key.
    pub tk: Option<[u8; 16]>,
    /// Group keys by index.
    pub gtk: [Option<[u8; 16]>; 4],
    /// Last PN used on transmit (pairwise key).
    pub tx_pn: u64,
    /// Last PN accepted: unicast data per TID ([`DATA_COUNTERS`]), unicast
    /// management, group by index.
    pub rx_pn: [u64; DATA_COUNTERS],
    pub rx_mgmt_pn: u64,
    pub rx_group_pn: [u64; 4],
}

impl Default for StaKeys {
    fn default() -> Self {
        Self {
            tk: None,
            gtk: [None; 4],
            tx_pn: 0,
            rx_pn: [0; DATA_COUNTERS],
            rx_mgmt_pn: 0,
            rx_group_pn: [0; 4],
        }
    }
}

impl StaKeys {
    /// Next transmit PN of the pairwise key.
    pub fn next_pn(&mut self) -> u64 {
        self.tx_pn += 1;
        self.tx_pn
    }

    /// A robust management frame encrypted in software with the pairwise
    /// key (mac80211 `SW_MGMT_TX`) into `out`; `None` without the key.
    pub fn protect_mgmt(&mut self, frame: &[u8], out: &mut [u8]) -> Option<usize> {
        let tk = self.tk?;
        let pn = self.next_pn();
        ccmp::encrypt(&tk, frame, pn, 0, out)
    }

    /// Install `key`: a new pairwise key restarts its counters, a new group
    /// key starts at its RSC. The key already installed changes nothing
    /// (no counter goes back: no nonce reuse on transmit, no replays let
    /// in).
    pub fn install(&mut self, key: &Key) {
        match *key {
            Key::Pairwise(tk) => {
                if self.tk == Some(tk) {
                    return;
                }
                self.tk = Some(tk);
                self.tx_pn = 0;
                self.rx_pn = [0; DATA_COUNTERS];
                self.rx_mgmt_pn = 0;
            }
            Key::Group { index, key, rsc } => {
                let i = usize::from(index & 3);
                if self.gtk[i] == Some(key) {
                    return;
                }
                self.gtk[i] = Some(key);
                self.rx_group_pn[i] = rsc;
            }
        }
    }

    fn counter(&mut self, class: RxPn) -> &mut u64 {
        match class {
            RxPn::Mgmt => &mut self.rx_mgmt_pn,
            RxPn::Group(i) => &mut self.rx_group_pn[usize::from(i & 3)],
            RxPn::Data(Some(tid)) => &mut self.rx_pn[usize::from(tid & 7)],
            RxPn::Data(None) => &mut self.rx_pn[NON_QOS],
        }
    }

    /// Replay check: `pn` newer than the last one of `class` (then the
    /// counter moves on), else `false` (drop).
    pub fn accept(&mut self, class: RxPn, pn: u64) -> bool {
        let last = self.counter(class);
        if pn <= *last {
            return false;
        }
        *last = pn;
        true
    }
}

/// TID of a `QoS` data frame, 0–7 (`None`: not `QoS` data).
#[must_use]
pub fn data_tid(f: &[u8]) -> Option<u8> {
    let fc0 = *f.first()?;
    if fc0 & 0x0C != 0x08 || fc0 & 0x80 == 0 {
        return None;
    }
    // QoS Control after the 3-address header, or the 4th address.
    let at = if f.get(1)? & 0x03 == 0x03 { 30 } else { 24 };
    Some(f.get(at)? & 0x07)
}

/// Remove the CCMP header and MIC of a frame the hardware decrypted:
/// `(length in out, PN, key ID)`.
#[must_use]
pub fn strip_ccmp(f: &[u8], out: &mut [u8]) -> Option<(usize, u64, u8)> {
    let h = ccmp::header_len(f)?;
    let (pn, kid) = ccmp::pn_of(f)?;
    let body = f.get(h + ccmp::HDR_LEN..f.len().checked_sub(ccmp::MIC_LEN)?)?;
    let n = h + body.len();
    let o = out.get_mut(..n)?;
    o[..h].copy_from_slice(&f[..h]);
    o[h..].copy_from_slice(body);
    Some((n, pn, kid))
}

/// Key and replay counter class of a protected frame received as a
/// station with address `mac`; `None` = not for us.
#[must_use]
pub fn sta_rx_key(f: &[u8], keys: &StaKeys, mac: [u8; 6]) -> Option<(Option<[u8; 16]>, RxPn)> {
    let group = f.get(4).is_some_and(|b| b & 1 != 0);
    let (_, kid) = ccmp::pn_of(f)?;
    if group {
        let i = kid & 3;
        return Some((keys.gtk[usize::from(i)], RxPn::Group(i)));
    }
    if f.get(4..10) != Some(&mac[..]) {
        return None;
    }
    let class = if f[0] & 0x0C == 0 {
        RxPn::Mgmt
    } else {
        RxPn::Data(data_tid(f))
    };
    Some((keys.tk, class))
}

/// [`sta_rx_key`] with the counter itself, for an immediate check with
/// [`unprotect`].
pub fn sta_key<'k>(
    f: &[u8],
    keys: &'k mut StaKeys,
    mac: [u8; 6],
) -> Option<(Option<[u8; 16]>, &'k mut u64)> {
    let (key, class) = sta_rx_key(f, keys, mac)?;
    Some((key, keys.counter(class)))
}

/// Plaintext of a protected frame (hardware-decrypted when `hw`, else in
/// software with `key`) and its packet number, not replay-checked; the
/// protected bit stays set. `None` = drop.
pub fn open(f: &[u8], hw: bool, key: Option<[u8; 16]>, out: &mut [u8]) -> Option<(usize, u64)> {
    let (n, pn, _) = if hw {
        strip_ccmp(f, out)?
    } else {
        ccmp::decrypt(&key?, f, out).ok()?
    };
    *out.get_mut(1)? |= 0x40;
    Some((n, pn))
}

/// [`open`] and the replay check against `last` at once. `None` = drop.
pub fn unprotect(
    f: &[u8],
    hw: bool,
    key: Option<[u8; 16]>,
    last: &mut u64,
    out: &mut [u8],
) -> Option<usize> {
    let (n, pn) = open(f, hw, key, out)?;
    if pn <= *last {
        return None;
    }
    *last = pn;
    Some(n)
}

/// Insert a CCMP header after the data header (24 bytes, 26 with `QoS
/// Control`) of `f[..n]` and set the protected bit (the chip encrypts).
/// Returns the new length.
pub fn add_ccmp_header(f: &mut [u8], n: usize, pn: u64, key_id: u8) -> Option<usize> {
    let h = if f.first()? & 0x80 != 0 { 26 } else { 24 };
    let m = n + ccmp::HDR_LEN;
    if m > f.len() || n < h {
        return None;
    }
    f.copy_within(h..n, h + ccmp::HDR_LEN);
    f[h..h + ccmp::HDR_LEN].copy_from_slice(&ccmp::ccmp_header(pn, key_id));
    f[1] |= 0x40;
    Some(m)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test data")]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const AP: [u8; 6] = [2, 0, 0, 0, 0, 0xAA];
    const TK: [u8; 16] = [7; 16];

    /// QoS data To-DS to the AP with `body`.
    fn qos_data(body: &[u8]) -> ([u8; 128], usize) {
        let mut f = [0u8; 128];
        f[0] = 0x88;
        f[1] = 0x01;
        f[4..10].copy_from_slice(&AP);
        f[10..16].copy_from_slice(&MAC);
        f[16..22].copy_from_slice(&AP);
        f[26..26 + body.len()].copy_from_slice(body);
        (f, 26 + body.len())
    }

    #[test]
    fn header_goes_after_the_qos_header() {
        let (mut f, n) = qos_data(&[1, 2, 3, 4]);
        let m = add_ccmp_header(&mut f, n, 5, 0).unwrap();
        assert_eq!(m, n + 8);
        assert_eq!(f[1] & 0x40, 0x40);
        assert_eq!(&f[26..34], &ccmp::ccmp_header(5, 0));
        assert_eq!(&f[34..38], &[1, 2, 3, 4]);
        assert_eq!(ccmp::pn_of(&f[..m]), Some((5, 0)));
    }

    /// A frame from the AP as the hardware delivers it after decryption:
    /// data header, CCMP header, plaintext, MIC.
    fn from_ap(fc0: u8, da: [u8; 6], pn: u64, kid: u8) -> ([u8; 128], usize) {
        let mut f = [0u8; 128];
        f[0] = fc0;
        f[1] = 0x42;
        f[4..10].copy_from_slice(&da);
        f[10..16].copy_from_slice(&AP);
        f[16..22].copy_from_slice(&AP);
        f[24..32].copy_from_slice(&ccmp::ccmp_header(pn, kid));
        f[32..36].copy_from_slice(&[9, 8, 7, 6]);
        (f, 36 + ccmp::MIC_LEN)
    }

    #[test]
    fn hardware_decrypted_frames_are_stripped_and_replay_checked() {
        let mut keys = StaKeys::default();
        keys.install(&Key::Pairwise(TK));
        keys.install(&Key::Group {
            index: 1,
            key: TK,
            rsc: 0,
        });
        let mut out = [0u8; 128];
        let (f, n) = from_ap(0x08, MAC, 3, 0);
        let (key, last) = sta_key(&f[..n], &mut keys, MAC).unwrap();
        assert_eq!(unprotect(&f[..n], true, key, last, &mut out), Some(28));
        assert_eq!(&out[24..28], &[9, 8, 7, 6]);
        assert_eq!(out[1] & 0x40, 0x40);
        assert_eq!(keys.rx_pn[NON_QOS], 3);
        // replay
        let (key, last) = sta_key(&f[..n], &mut keys, MAC).unwrap();
        assert_eq!(unprotect(&f[..n], true, key, last, &mut out), None);
        // group frame: own counter per index
        let (g, gn) = from_ap(0x08, [0xFF; 6], 1, 1);
        let (key, last) = sta_key(&g[..gn], &mut keys, MAC).unwrap();
        assert!(unprotect(&g[..gn], true, key, last, &mut out).is_some());
        assert_eq!(keys.rx_group_pn[1], 1);
        // unicast to someone else
        let (o, on) = from_ap(0x08, AP, 9, 0);
        assert!(sta_key(&o[..on], &mut keys, MAC).is_none());
        // management frames count separately
        let (m, mn) = from_ap(0x00, MAC, 1, 0);
        let (key, last) = sta_key(&m[..mn], &mut keys, MAC).unwrap();
        assert!(unprotect(&m[..mn], true, key, last, &mut out).is_some());
        assert_eq!((keys.rx_mgmt_pn, keys.rx_pn[NON_QOS]), (1, 3));
    }

    /// W4: unicast data counts per TID (frames of different TIDs may
    /// overtake each other).
    #[test]
    fn data_counters_are_per_tid() {
        let mut keys = StaKeys::default();
        keys.install(&Key::Pairwise(TK));
        let qos = |tid: u8, pn: u64| {
            let mut f = [0u8; 128];
            f[0] = 0x88;
            f[1] = 0x42;
            f[4..10].copy_from_slice(&MAC);
            f[10..16].copy_from_slice(&AP);
            f[24] = tid;
            f[26..34].copy_from_slice(&ccmp::ccmp_header(pn, 0));
            (f, 34 + 4 + ccmp::MIC_LEN)
        };
        let (a, an) = qos(5, 10);
        let (b, bn) = qos(0, 4);
        assert_eq!(
            sta_rx_key(&a[..an], &keys, MAC),
            Some((Some(TK), RxPn::Data(Some(5))))
        );
        let mut out = [0u8; 128];
        for (f, n) in [(a, an), (b, bn)] {
            let (key, class) = sta_rx_key(&f[..n], &keys, MAC).unwrap();
            let (_, pn) = open(&f[..n], true, key, &mut out).unwrap();
            assert!(keys.accept(class, pn), "TID 0 PN 4 after TID 5 PN 10");
        }
        assert!(!keys.accept(RxPn::Data(Some(5)), 10), "replay");
    }

    /// W6: the same key again keeps its counters; a group key starts at its
    /// RSC.
    #[test]
    fn reinstalling_a_key_keeps_its_counters() {
        let mut keys = StaKeys::default();
        keys.install(&Key::Pairwise(TK));
        assert_eq!(keys.next_pn(), 1);
        assert!(keys.accept(RxPn::Data(Some(0)), 7));
        keys.install(&Key::Pairwise(TK));
        assert_eq!(keys.next_pn(), 2, "no TX nonce reuse");
        assert!(!keys.accept(RxPn::Data(Some(0)), 7), "no replay let in");
        keys.install(&Key::Pairwise([8; 16]));
        assert_eq!(keys.next_pn(), 1, "a new key restarts");
        let g = Key::Group {
            index: 2,
            key: TK,
            rsc: 40,
        };
        keys.install(&g);
        assert!(!keys.accept(RxPn::Group(2), 40), "up to the RSC: replays");
        assert!(keys.accept(RxPn::Group(2), 41));
        keys.install(&g);
        assert!(!keys.accept(RxPn::Group(2), 41));
    }

    #[test]
    fn software_path_round_trips() {
        let mut keys = StaKeys::default();
        keys.install(&Key::Pairwise(TK));
        let (f, n) = qos_data(&[1, 2, 3]);
        // As the AP would send it to us.
        let mut plain = f;
        plain[1] = 0x02;
        plain[4..10].copy_from_slice(&MAC);
        plain[10..16].copy_from_slice(&AP);
        let mut enc = [0u8; 128];
        let m = ccmp::encrypt(&TK, &plain[..n], 1, 0, &mut enc).unwrap();
        let mut out = [0u8; 128];
        let (key, last) = sta_key(&enc[..m], &mut keys, MAC).unwrap();
        assert_eq!(unprotect(&enc[..m], false, key, last, &mut out), Some(n));
        assert_eq!(&out[26..n], &[1, 2, 3]);
    }
}
