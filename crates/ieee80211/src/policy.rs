//! Where and when a station of a mesh network (one SSID, several APs with
//! their own BSSIDs on several channels) looks for an AP
//! (`docs/plans/common/wifi-review.md` S1, F3, R2, R4). Pure data and
//! decisions, no I/O: the `SoftMAC` station of the board and the AIC8800
//! station use the same rules.
//!
//! - [`KnownChannels`]: the channels the network was seen on; a connect
//!   scans those first, a full scan only when they miss (S1).
//! - [`roam_channels`]: the channels of a roaming scan — the neighbor
//!   report and the known channels, else the band (F3).
//! - [`Blocklist`]: an AP that deauthenticated or disassociated us is
//!   avoided for [`KICK_BLOCK`] while another AP of the network is visible
//!   (R4: a kick is steering).
//! - [`ranked`]: candidates of a connect, strongest first, a few of them
//!   (R2: the next one when the strongest fails).

use embassy_time::{Duration, Instant};
use heapless::Vec;

use crate::roam::Neighbors;
use crate::sme::is_dfs;

/// Channels kept per network (as many as the persisted record holds,
/// `longfred_proto::persist::MAX_NET_CHANNELS`).
pub const KNOWN_CHANNELS: usize = 8;

/// Channels of a roaming scan at most (neighbor report, known channels,
/// band).
pub const ROAM_CHANNELS: usize = 24;

/// A roaming scan leaves the AP for at most this many channels at a time
/// (three active channels: about 130 ms; three DFS channels: about 340 ms).
pub const ROAM_SCAN_PORTION: usize = 3;

/// Back on the AP's channel between two portions of a roaming scan: the
/// AP's buffered frames, beacons and management frames are served.
pub const ROAM_HOME_DWELL: Duration = Duration::from_millis(120);

/// An AP that deauthenticated / disassociated us is no candidate for this
/// long while another AP of the network is visible (R4).
pub const KICK_BLOCK: Duration = Duration::from_secs(15);

/// A connect tries at most this many APs of the network (R2) ...
pub const CONNECT_CANDIDATES: usize = 3;

/// ... and starts the next one only this soon after it began: the caller
/// gives a connect `SSID_CONNECTION_TIMEOUT_MS` (5 s) and then waits up to
/// `WIFI_SETTLE_TIMEOUT_MS` (3 s) more before dropping it.
pub const CONNECT_RETRY_BUDGET: Duration = Duration::from_millis(3000);

/// The channels a network was seen on, ascending, at most
/// [`KNOWN_CHANNELS`] (S1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownChannels(Vec<u8, KNOWN_CHANNELS>);

impl KnownChannels {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// From a stored list (zeros and repeats dropped).
    #[must_use]
    pub fn from_slice(channels: &[u8]) -> Self {
        let mut k = Self::new();
        let _ = k.learn(channels.iter().copied(), true);
        k
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Learn the channels a scan saw the network on (`seen`, strongest AP
    /// first). `replace`: the scan covered every channel because the list
    /// missed the network (the mesh moved), so the list becomes `seen`;
    /// otherwise `seen` is added (old channels give way when full). `true`
    /// when the list changed.
    pub fn learn(&mut self, seen: impl IntoIterator<Item = u8>, replace: bool) -> bool {
        let mut next: Vec<u8, KNOWN_CHANNELS> = Vec::new();
        for c in seen {
            if c != 0 && !next.contains(&c) && next.push(c).is_err() {
                break;
            }
        }
        if next.is_empty() {
            return false;
        }
        if !replace {
            for &c in &self.0 {
                if !next.contains(&c) && next.push(c).is_err() {
                    break;
                }
            }
        }
        // Ascending (insertion sort: a handful of entries).
        for i in 1..next.len() {
            let mut j = i;
            while j > 0 && next[j - 1] > next[j] {
                next.swap(j - 1, j);
                j -= 1;
            }
        }
        if next == self.0 {
            return false;
        }
        self.0 = next;
        true
    }

    /// The known channels the radio tunes to (`all`).
    #[must_use]
    pub fn within(&self, all: &[u8]) -> Vec<u8, KNOWN_CHANNELS> {
        self.0.iter().copied().filter(|c| all.contains(c)).collect()
    }
}

/// After a connect scanned only the known channels: `best` (dBm) is the
/// strongest AP of the network found there. Enough when it is at least the
/// radio's `roam_threshold` strong; weaker (or none) also needs the full
/// scan (S1): below the threshold the station would start roaming scans
/// right after joining, and the same SSID at another venue (another channel
/// plan, no neighbor report) may have far better APs on channels never seen
/// before, which the band-only roaming scan would not reach.
#[must_use]
pub fn known_channels_enough(best: Option<i8>, roam_threshold: i8) -> bool {
    best.is_some_and(|rssi| rssi >= roam_threshold)
}

/// Channels of a roaming or steering scan (F3): the neighbor report of the
/// AP and the known channels of the network; without either (or with
/// `widen`, when such a scan found nothing before) also the band of the
/// current channel `cur` without DFS channels (a short absence). Only
/// channels of `all` (the radio's), neighbors first.
#[must_use]
pub fn roam_channels(
    neighbors: &Neighbors,
    known: &KnownChannels,
    cur: u8,
    all: &[u8],
    widen: bool,
) -> Vec<u8, ROAM_CHANNELS> {
    let mut v: Vec<u8, ROAM_CHANNELS> = Vec::new();
    let mut add = |c: u8| {
        if all.contains(&c) && !v.contains(&c) {
            let _ = v.push(c);
        }
    };
    for n in neighbors {
        add(n.channel);
    }
    for &c in known.as_slice() {
        add(c);
    }
    let band_5g = cur > 14;
    if widen || (neighbors.is_empty() && known.is_empty()) {
        for &c in all {
            if (c > 14) == band_5g && !is_dfs(c) {
                add(c);
            }
        }
    }
    v
}

/// BSSIDs that deauthenticated or disassociated us recently (R4).
#[derive(Clone, Debug, Default)]
pub struct Blocklist {
    entries: Vec<([u8; 6], Instant), 4>,
}

impl Blocklist {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// `bssid` sent us away at `now`.
    pub fn block(&mut self, bssid: [u8; 6], now: Instant) {
        self.entries
            .retain(|(b, t)| *b != bssid && now.saturating_duration_since(*t) < KICK_BLOCK);
        if self.entries.is_full() {
            let _ = self.entries.remove(0);
        }
        let _ = self.entries.push((bssid, now));
    }

    /// `bssid` is still avoided at `now`.
    #[must_use]
    pub fn blocked(&self, bssid: [u8; 6], now: Instant) -> bool {
        self.entries
            .iter()
            .any(|(b, t)| *b == bssid && now.saturating_duration_since(*t) < KICK_BLOCK)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Indices of up to `N` entries of `items` that `fits`, strongest
/// (`rssi`) first. Entries that are `blocked` come only when no other
/// entry fits: a kicking AP is avoided while another AP of the network is
/// visible, never at the price of no connection (R4).
#[must_use]
pub fn ranked<T, const N: usize>(
    items: &[T],
    fits: impl Fn(&T) -> bool,
    rssi: impl Fn(&T) -> i8,
    blocked: impl Fn(&T) -> bool,
) -> Vec<usize, N> {
    let any_free = items.iter().any(|t| fits(t) && !blocked(t));
    let mut out: Vec<usize, N> = Vec::new();
    while !out.is_full() {
        let next = items
            .iter()
            .enumerate()
            .filter(|(i, t)| !out.contains(i) && fits(t) && !(any_free && blocked(t)))
            .max_by_key(|(i, t)| (rssi(t), core::cmp::Reverse(*i)))
            .map(|(i, _)| i);
        match next {
            Some(i) => {
                let _ = out.push(i);
            }
            None => break,
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test data")]
mod tests {
    use super::*;
    use crate::roam::Neighbor;

    #[test]
    fn known_channels_merge_replace_and_report_changes() {
        let mut k = KnownChannels::new();
        assert!(k.learn([11, 1, 6, 6], true));
        assert_eq!(k.as_slice(), &[1, 6, 11]);
        // The same set again (another order): no change, no flash write.
        assert!(!k.learn([6, 11, 1], false));
        assert!(!k.learn([], true), "an empty scan teaches nothing");
        // A partial scan adds a channel.
        assert!(k.learn([36], false));
        assert_eq!(k.as_slice(), &[1, 6, 11, 36]);
        // A full scan after the list missed: replaced.
        assert!(k.learn([3, 44], true));
        assert_eq!(k.as_slice(), &[3, 44]);
        // Full: the channels just seen stay, old ones give way.
        let mut k = KnownChannels::from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 0]);
        assert_eq!(k.as_slice().len(), KNOWN_CHANNELS);
        assert!(k.learn([100], false));
        assert!(k.as_slice().contains(&100));
        assert_eq!(k.within(&[1, 2, 100, 140]).as_slice(), &[1, 2, 100]);
    }

    /// S1: a strong AP on a known channel keeps the fast path; a weak one
    /// (below the roam threshold) or none asks for the full scan.
    #[test]
    fn known_channels_enough_only_with_a_strong_ap() {
        assert!(known_channels_enough(Some(-55), -70));
        assert!(known_channels_enough(Some(-70), -70));
        assert!(!known_channels_enough(Some(-71), -70));
        assert!(!known_channels_enough(None, -70));
    }

    #[test]
    fn roam_channels_prefer_neighbors_and_known_then_the_band() {
        let mut n = Neighbors::new();
        n.push(Neighbor {
            bssid: [1; 6],
            channel: 44,
            preference: 0,
        })
        .unwrap();
        let known = KnownChannels::from_slice(&[1, 6, 11, 52]);
        let all = crate::sme::CHANNELS_EU;
        // Neighbors first, then the known channels (DFS 52 too: the
        // network is there).
        assert_eq!(
            roam_channels(&n, &known, 6, &all, false).as_slice(),
            &[44, 1, 6, 11, 52]
        );
        // Neither: the 2.4 GHz band of the current channel.
        let none = KnownChannels::new();
        let band = roam_channels(&Neighbors::new(), &none, 6, &all, false);
        assert_eq!(
            band.as_slice(),
            &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]
        );
        // 5 GHz: the non-DFS channels.
        let band = roam_channels(&Neighbors::new(), &none, 36, &all, false);
        assert_eq!(band.as_slice(), &[36, 40, 44, 48]);
        // Widened: known channels first, then the band.
        let w = roam_channels(&Neighbors::new(), &known, 6, &all, true);
        assert_eq!(&w[..4], &[1, 6, 11, 52]);
        assert_eq!(w.len(), 4 + 10);
        // Only channels the radio tunes to.
        let two = roam_channels(&n, &known, 6, &all[..13], false);
        assert_eq!(two.as_slice(), &[1, 6, 11]);
    }

    #[test]
    fn blocklist_expires() {
        let t0 = Instant::from_secs(100);
        let mut b = Blocklist::new();
        b.block([1; 6], t0);
        assert!(b.blocked([1; 6], t0 + Duration::from_secs(14)));
        assert!(!b.blocked([1; 6], t0 + KICK_BLOCK));
        assert!(!b.blocked([2; 6], t0));
        for i in 0..6 {
            b.block([i; 6], t0);
        }
        assert!(b.blocked([5; 6], t0), "the newest stays when full");
    }

    /// R2 / R4: strongest first; a blocked AP only when nothing else fits.
    #[test]
    fn ranked_skips_the_blocked_ap_while_another_fits() {
        // (bssid byte, rssi, fits)
        let t = [
            (1u8, -40i8, true),
            (2, -60, true),
            (3, -30, false),
            (4, -50, true),
        ];
        let fits = |x: &(u8, i8, bool)| x.2;
        let rssi = |x: &(u8, i8, bool)| x.1;
        let r: Vec<usize, 3> = ranked(&t, fits, rssi, |_| false);
        assert_eq!(r.as_slice(), &[0, 3, 1]);
        let r: Vec<usize, 3> = ranked(&t, fits, rssi, |x| x.0 == 1);
        assert_eq!(r.as_slice(), &[3, 1], "the kicking AP left out");
        let only = [(1u8, -40i8, true)];
        let r: Vec<usize, 3> = ranked(&only, fits, rssi, |x| x.0 == 1);
        assert_eq!(r.as_slice(), &[0], "but joined when it is the only one");
    }
}
