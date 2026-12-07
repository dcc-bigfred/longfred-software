//! 802.11 management frames shared by the Wi-Fi drivers (plan v1b D26):
//! Soft-AP beacon / probe / authentication / association responses,
//! deauthentication, element lookup, parser of received management frames.
//! The AP is 802.11b/g only (no HT/WMM elements): enough for provisioning.

/// Largest beacon template (AIC8800 `bcn_ie[512]`; plenty for RTL too).
pub const BEACON_MAX: usize = 512;
/// Beacon interval (TU) and DTIM period (hostapd defaults).
pub const BEACON_INT: u16 = 100;
pub const DTIM_PERIOD: u8 = 2;
/// Length of the TIM element `rwnx_build_bcn` inserts after the head.
pub const TIM_LEN: usize = 6;

/// 1, 2, 5.5, 11 Mb/s (basic) and 6, 9, 12, 18 Mb/s.
pub const RATES: [u8; 8] = [0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24];
/// 24, 36, 48, 54 Mb/s.
pub const EXT_RATES: [u8; 4] = [0x30, 0x48, 0x60, 0x6C];

const CAP_ESS: u16 = 1 << 0;
const CAP_PRIVACY: u16 = 1 << 4;
const CAP_SHORT_PREAMBLE: u16 = 1 << 5;
const CAP_SHORT_SLOT: u16 = 1 << 10;

/// IEEE 802.11 status codes used here.
pub mod status {
    pub const SUCCESS: u16 = 0;
    pub const UNSPECIFIED: u16 = 1;
    pub const UNSUPPORTED_AUTH_ALG: u16 = 13;
    pub const AP_FULL: u16 = 17;
    pub const INVALID_IE: u16 = 40;
    pub const INVALID_AKMP: u16 = 43;
}

/// AP parameters.
#[derive(Clone, Copy, Debug)]
pub struct ApConfig<'a> {
    pub ssid: &'a [u8],
    pub bssid: [u8; 6],
    /// 2.4 GHz channel 1–13.
    pub channel: u8,
    /// Own RSN element (`None` = open network).
    pub rsne: Option<&'a [u8]>,
}

impl ApConfig<'_> {
    #[must_use]
    pub const fn freq(&self) -> u16 {
        2407 + 5 * self.channel as u16
    }

    /// Capability information of beacons and responses.
    #[must_use]
    pub fn capability(&self) -> u16 {
        let mut c = CAP_ESS | CAP_SHORT_PREAMBLE | CAP_SHORT_SLOT;
        if self.rsne.is_some() {
            c |= CAP_PRIVACY;
        }
        c
    }
}

pub(crate) struct W<'a> {
    pub(crate) out: &'a mut [u8],
    pub(crate) n: usize,
}

impl W<'_> {
    pub(crate) fn put(&mut self, b: &[u8]) -> Option<()> {
        self.out
            .get_mut(self.n..self.n + b.len())?
            .copy_from_slice(b);
        self.n += b.len();
        Some(())
    }

    pub(crate) fn ie(&mut self, id: u8, body: &[u8]) -> Option<()> {
        self.put(&[id, u8::try_from(body.len()).ok()?])?;
        self.put(body)
    }

    pub(crate) fn header(
        &mut self,
        fc: u8,
        da: [u8; 6],
        sa: [u8; 6],
        bssid: [u8; 6],
    ) -> Option<()> {
        self.put(&[fc, 0, 0, 0])?;
        self.put(&da)?;
        self.put(&sa)?;
        self.put(&bssid)?;
        self.put(&[0, 0])
    }
}

/// Beacon or probe response body after the header: timestamp, interval,
/// capability, SSID, rates, DS parameter set.
fn head_body(w: &mut W<'_>, cfg: &ApConfig<'_>) -> Option<()> {
    w.put(&[0; 8])?;
    w.put(&BEACON_INT.to_le_bytes())?;
    w.put(&cfg.capability().to_le_bytes())?;
    w.ie(0, cfg.ssid)?;
    w.ie(1, &RATES)?;
    w.ie(3, &[cfg.channel])
}

fn tail(w: &mut W<'_>, cfg: &ApConfig<'_>) -> Option<()> {
    w.ie(42, &[0])?; // ERP: no protection
    w.ie(50, &EXT_RATES)?;
    if let Some(r) = cfg.rsne {
        w.put(r)?;
    }
    Some(())
}

/// Beacon template as `rwnx_build_bcn` lays it out (head, TIM, tail).
/// Returns `(length, tim_oft)`.
#[must_use]
pub fn beacon(cfg: &ApConfig<'_>, out: &mut [u8]) -> Option<(usize, usize)> {
    let mut w = W { out, n: 0 };
    w.header(0x80, [0xFF; 6], cfg.bssid, cfg.bssid)?;
    head_body(&mut w, cfg)?;
    let tim_oft = w.n;
    w.put(&[5, 4, 0, DTIM_PERIOD, 0, 0])?;
    tail(&mut w, cfg)?;
    (w.n <= BEACON_MAX).then_some((w.n, tim_oft))
}

/// Probe response to `da` (the beacon without TIM).
#[must_use]
pub fn probe_response(cfg: &ApConfig<'_>, da: &[u8; 6], out: &mut [u8]) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0x50, *da, cfg.bssid, cfg.bssid)?;
    head_body(&mut w, cfg)?;
    tail(&mut w, cfg)?;
    Some(w.n)
}

/// Open System authentication response (sequence 2).
#[must_use]
pub fn auth_response(bssid: &[u8; 6], da: &[u8; 6], status: u16, out: &mut [u8]) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0xB0, *da, *bssid, *bssid)?;
    w.put(&[0, 0, 2, 0])?;
    w.put(&status.to_le_bytes())?;
    Some(w.n)
}

/// (Re)association response.
#[must_use]
pub fn assoc_response(
    cfg: &ApConfig<'_>,
    da: &[u8; 6],
    reassoc: bool,
    status: u16,
    aid: u16,
    out: &mut [u8],
) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(if reassoc { 0x30 } else { 0x10 }, *da, cfg.bssid, cfg.bssid)?;
    w.put(&cfg.capability().to_le_bytes())?;
    w.put(&status.to_le_bytes())?;
    w.put(&(aid | 0xC000).to_le_bytes())?;
    w.ie(1, &RATES)?;
    w.ie(50, &EXT_RATES)?;
    Some(w.n)
}

/// Deauthentication of `da`.
#[must_use]
pub fn deauth(bssid: &[u8; 6], da: &[u8; 6], reason: u16, out: &mut [u8]) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0xC0, *da, *bssid, *bssid)?;
    w.put(&reason.to_le_bytes())?;
    Some(w.n)
}

/// Find element `id` in an IE list.
#[must_use]
pub fn find_ie(mut ies: &[u8], id: u8) -> Option<&[u8]> {
    while ies.len() >= 2 {
        let len = usize::from(ies[1]);
        let body = ies.get(2..2 + len)?;
        if ies[0] == id {
            return Some(body);
        }
        ies = &ies[2 + len..];
    }
    None
}

/// Management frame received in AP mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MgmtIn<'a> {
    ProbeReq {
        sa: [u8; 6],
        /// Empty = wildcard.
        ssid: &'a [u8],
    },
    Auth {
        sa: [u8; 6],
        bssid: [u8; 6],
        alg: u16,
        seq: u16,
    },
    AssocReq {
        sa: [u8; 6],
        bssid: [u8; 6],
        reassoc: bool,
        ies: &'a [u8],
    },
    /// Deauthentication or disassociation.
    Leave {
        sa: [u8; 6],
        bssid: [u8; 6],
    },
    Other,
}

/// Classify an 802.11 management frame.
#[must_use]
pub fn parse_mgmt(f: &[u8]) -> MgmtIn<'_> {
    parse(f).unwrap_or(MgmtIn::Other)
}

fn parse(f: &[u8]) -> Option<MgmtIn<'_>> {
    let mac = |i: usize| -> Option<[u8; 6]> { f.get(i..i + 6)?.try_into().ok() };
    let (sa, bssid) = (mac(10)?, mac(16)?);
    let body = f.get(24..)?;
    let u16_at = |i: usize| -> Option<u16> {
        Some(u16::from_le_bytes(body.get(i..i + 2)?.try_into().ok()?))
    };
    Some(match *f.first()? {
        0x40 => MgmtIn::ProbeReq {
            sa,
            ssid: find_ie(body, 0).unwrap_or(&[]),
        },
        0xB0 => MgmtIn::Auth {
            sa,
            bssid,
            alg: u16_at(0)?,
            seq: u16_at(2)?,
        },
        0x00 => MgmtIn::AssocReq {
            sa,
            bssid,
            reassoc: false,
            ies: body.get(4..)?,
        },
        0x20 => MgmtIn::AssocReq {
            sa,
            bssid,
            reassoc: true,
            ies: body.get(10..)?,
        },
        0xA0 | 0xC0 => MgmtIn::Leave { sa, bssid },
        _ => MgmtIn::Other,
    })
}

/// Rates of an association request (supported + extended), up to 12.
#[must_use]
pub fn station_rates(ies: &[u8]) -> heapless::Vec<u8, 12> {
    let mut v = heapless::Vec::new();
    for id in [1, 50] {
        for &r in find_ie(ies, id).unwrap_or(&[]) {
            let _ = v.push(r);
        }
    }
    v
}
