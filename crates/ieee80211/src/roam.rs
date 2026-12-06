//! 802.11k neighbor reports and 802.11v BSS transition management for a
//! station (what `wpa_supplicant` does with `rrm` / `bss_transition`):
//! frames and parsers, no I/O. The SME ([`crate::sme`]) sends and answers
//! them; the roaming decision stays with the caller.

use heapless::Vec;

use crate::mgmt::W;

/// RM Enabled Capabilities (neighbor report, byte 0 bit 1) and Extended
/// Capabilities (BSS transition, bit 19) for (re)association requests.
pub const STA_CAPS: [u8; 12] = [70, 5, 0x02, 0, 0, 0, 0, 127, 3, 0, 0, 0x08];

/// Action categories and actions.
const CAT_RADIO_MEASUREMENT: u8 = 5;
const RM_NEIGHBOR_REQUEST: u8 = 4;
const RM_NEIGHBOR_RESPONSE: u8 = 5;
const CAT_WNM: u8 = 10;
const WNM_BTM_REQUEST: u8 = 7;
const WNM_BTM_RESPONSE: u8 = 8;
/// Neighbor Report element.
const NEIGHBOR_REPORT: u8 = 52;

/// A neighbor / candidate AP: BSSID and channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Neighbor {
    pub bssid: [u8; 6],
    pub channel: u8,
    /// BSS transition candidate preference (subelement 3; 0 = none given).
    pub preference: u8,
}

/// Up to this many neighbors are kept.
pub type Neighbors = Vec<Neighbor, 8>;

/// Neighbor Report elements of an element list (`BSSID, BSSID info (4),
/// operating class, channel, PHY type, subelements`), best preference
/// first.
#[must_use]
pub fn parse_neighbors(mut ies: &[u8]) -> Neighbors {
    let mut out = Neighbors::new();
    while ies.len() >= 2 {
        let n = 2 + usize::from(ies[1]);
        let Some(e) = ies.get(..n) else { break };
        if e[0] == NEIGHBOR_REPORT && e.len() >= 2 + 13 {
            let mut preference = 0;
            let mut sub = &e[15..];
            while sub.len() >= 2 {
                let l = 2 + usize::from(sub[1]);
                if sub[0] == 3 && l >= 3 {
                    preference = sub[2];
                }
                sub = sub.get(l..).unwrap_or(&[]);
            }
            let mut bssid = [0u8; 6];
            bssid.copy_from_slice(&e[2..8]);
            let _ = out.push(Neighbor {
                bssid,
                channel: e[13],
                preference,
            });
        }
        ies = &ies[n..];
    }
    crate::sort_desc_by_key(&mut out, |n| n.preference);
    out
}

/// Neighbor report request to the AP (SSID element: "same ESS").
#[must_use]
pub fn neighbor_request(
    sa: [u8; 6],
    bssid: [u8; 6],
    token: u8,
    ssid: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0xD0, bssid, sa, bssid)?;
    w.put(&[CAT_RADIO_MEASUREMENT, RM_NEIGHBOR_REQUEST, token])?;
    w.ie(0, ssid)?;
    Some(w.n)
}

/// A received action frame the station handles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Neighbor report response.
    Neighbors(Neighbors),
    /// BSS transition management request: dialog token, disassociation
    /// imminent, candidates (best first).
    BtmRequest {
        token: u8,
        imminent: bool,
        candidates: Neighbors,
    },
}

/// Parse an action frame body (from the category byte).
#[must_use]
pub fn parse_action(body: &[u8]) -> Option<Action> {
    match (*body.first()?, *body.get(1)?) {
        (CAT_RADIO_MEASUREMENT, RM_NEIGHBOR_RESPONSE) => {
            Some(Action::Neighbors(parse_neighbors(body.get(3..)?)))
        }
        (CAT_WNM, WNM_BTM_REQUEST) => {
            let token = *body.get(2)?;
            let mode = *body.get(3)?;
            // token, mode, disassociation timer (2), validity interval.
            let mut p = 7;
            if mode & 0x08 != 0 {
                p += 12; // BSS termination duration subelement
            }
            if mode & 0x10 != 0 {
                p += 1 + usize::from(*body.get(p)?); // session information URL
            }
            let candidates = if mode & 0x01 != 0 {
                parse_neighbors(body.get(p..).unwrap_or(&[]))
            } else {
                Neighbors::new()
            };
            Some(Action::BtmRequest {
                token,
                imminent: mode & 0x04 != 0,
                candidates,
            })
        }
        _ => None,
    }
}

/// BSS transition management response: accept with `target`, or reject
/// (status 7: no suitable candidate).
#[must_use]
pub fn btm_response(
    sa: [u8; 6],
    bssid: [u8; 6],
    token: u8,
    target: Option<[u8; 6]>,
    out: &mut [u8],
) -> Option<usize> {
    let mut w = W { out, n: 0 };
    w.header(0xD0, bssid, sa, bssid)?;
    w.put(&[
        CAT_WNM,
        WNM_BTM_RESPONSE,
        token,
        if target.is_some() { 0 } else { 7 },
        0,
    ])?;
    if let Some(t) = target {
        w.put(&t)?;
    }
    Some(w.n)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test data")]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;

    fn nr(bssid: u8, ch: u8, pref: Option<u8>) -> std::vec::Vec<u8> {
        let mut e = vec![
            NEIGHBOR_REPORT,
            13,
            bssid,
            0,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            81,
            ch,
            7,
        ];
        if let Some(p) = pref {
            e.extend([3, 1, p]);
        }
        e[1] = u8::try_from(e.len() - 2).unwrap();
        e
    }

    #[test]
    fn neighbor_response_and_btm_request() {
        let mut body = vec![CAT_RADIO_MEASUREMENT, RM_NEIGHBOR_RESPONSE, 9];
        body.extend(nr(1, 6, None));
        body.extend(nr(2, 36, None));
        let Some(Action::Neighbors(n)) = parse_action(&body) else {
            panic!()
        };
        assert_eq!(
            n.iter().map(|x| x.channel).collect::<std::vec::Vec<_>>(),
            [6, 36]
        );

        // BTM: candidate list + disassociation imminent; preference sorts.
        let mut b = vec![CAT_WNM, WNM_BTM_REQUEST, 4, 0x05, 0, 0, 0];
        b.extend(nr(1, 6, Some(10)));
        b.extend(nr(2, 11, Some(200)));
        let Some(Action::BtmRequest {
            token,
            imminent,
            candidates,
        }) = parse_action(&b)
        else {
            panic!()
        };
        assert_eq!(
            (
                token,
                imminent,
                candidates[0].bssid[0],
                candidates[0].channel
            ),
            (4, true, 2, 11)
        );
        let mut out = [0u8; 40];
        let n = btm_response([1; 6], [2; 6], 4, Some(candidates[0].bssid), &mut out).unwrap();
        assert_eq!(&out[24..29], &[CAT_WNM, WNM_BTM_RESPONSE, 4, 0, 0]);
        assert_eq!(n, 35);
    }
}
