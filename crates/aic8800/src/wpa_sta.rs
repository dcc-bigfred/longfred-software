//! WPA2-PSK station on the FullMAC dongle (plan v1b §9.4, W5), sans-IO:
//! the caller sends what this returns. Mirrors what `wpa_supplicant` +
//! cfg80211 make `aic8800_fdrv` send:
//!
//! 1. `SM_CONNECT_REQ` with the RSN element, `CONTROL_PORT_HOST |
//!    WPA_WPA2_IN_USE` (the 4-way runs on the host);
//! 2. `SM_CONNECT_IND` → AP station index;
//! 3. EAPOL-Key frames arrive as Ethernet frames (type `0x888E`) on the data
//!    path; replies go back through [`crate::data::encode_tx`] (confirmed);
//! 4. after message 4: `MM_KEY_ADD` pairwise (TK), `MM_KEY_ADD` group
//!    (GTK), `ME_SET_CONTROL_PORT` open.

use longfred_wpa::Supplicant;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::{HandshakeError, SuppEvent};
use longfred_wpa::rsn::{self as rsn, CAP_MFPC, Gtk, Igtk, RSNE_WPA2_PSK_CCMP, RsnInfo};

use crate::sta::{self, CIPHER_BIP_CMAC_128, CIPHER_CCMP, Connect, ConnectInd, STA_IDX_GROUP};

/// EAPOL ethertype.
pub const ETHERTYPE_EAPOL: [u8; 2] = [0x88, 0x8E];

/// Messages to send after a completed handshake, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyInstall {
    /// `MM_KEY_ADD_REQ` parameters, pairwise TK for the AP.
    pub pairwise: [u8; sta::MM_KEY_ADD_LEN],
    /// `MM_KEY_ADD_REQ` parameters, group key.
    pub group: [u8; sta::MM_KEY_ADD_LEN],
    /// `MM_KEY_ADD_REQ` parameters, integrity group key (PMF).
    pub igtk: Option<[u8; sta::MM_KEY_ADD_LEN]>,
    /// `ME_SET_CONTROL_PORT_REQ` parameters (open).
    pub port: [u8; 2],
}

/// What to do after an EAPOL frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send the Ethernet frame of this length from `out` (message 2).
    Reply(usize),
    /// Send the reply (message 4), then the key messages.
    Completed { reply: usize, keys: KeyInstall },
    /// Send the reply (group message 2), then these `MM_KEY_ADD_REQ`s.
    GroupRekey {
        reply: usize,
        group: [u8; sta::MM_KEY_ADD_LEN],
        igtk: Option<[u8; sta::MM_KEY_ADD_LEN]>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum WpaStaError {
    /// Not an EAPOL frame from our AP.
    NotForUs,
    /// EAPOL before `SM_CONNECT_IND`.
    NotAssociated,
    Handshake(HandshakeError),
    Buffer,
}

impl From<HandshakeError> for WpaStaError {
    fn from(e: HandshakeError) -> Self {
        Self::Handshake(e)
    }
}

/// One WPA2-PSK association.
pub struct WpaStation {
    sup: Supplicant,
    own: [u8; 6],
    ap: [u8; 6],
    vif_idx: u8,
    ap_idx: Option<u8>,
    /// Elements of `SM_CONNECT_REQ`: the RSNE (and the RSNXE with SAE H2E).
    connect_ies: heapless::Vec<u8, 80>,
    pmf: bool,
    sae: bool,
}

/// `true` when we can join an AP with this RSN element (PSK or PSK-SHA256,
/// CCMP; PMF as the AP wants it; or WPA3-SAE).
#[must_use]
pub fn supported(ap_rsne: &[u8]) -> bool {
    RsnInfo::parse(ap_rsne).is_some_and(|r| rsn::select(&r).is_some() || sae_choice(&r).is_some())
}

/// WPA2 (PSK / PSK-SHA256) possible with this AP.
#[must_use]
pub fn psk_supported(ap_rsne: &[u8]) -> bool {
    RsnInfo::parse(ap_rsne).is_some_and(|r| rsn::select(&r).is_some())
}

/// SAE for this AP (not FT-SAE: no FT with this firmware).
fn sae_choice(r: &RsnInfo) -> Option<(rsn::Akm, u16)> {
    rsn::select_sae(r, false).filter(|(a, _)| !a.ft())
}

/// The AP offers WPA3-SAE we can do.
#[must_use]
pub fn sae_offered(ap_rsne: &[u8]) -> bool {
    RsnInfo::parse(ap_rsne).is_some_and(|r| sae_choice(&r).is_some())
}

impl WpaStation {
    /// `pmk` from [`longfred_wpa::crypto::pmk_from_passphrase`] (or the PMK
    /// cache), `ap_rsne` from the scan result (downgrade check), `snonce`
    /// from the TRNG.
    #[must_use]
    pub fn new(
        pmk: [u8; 32],
        own: [u8; 6],
        ap: [u8; 6],
        ap_rsne: Option<&[u8]>,
        snonce: [u8; 32],
        vif_idx: u8,
    ) -> Self {
        Self::with_sae(pmk, own, ap, ap_rsne, snonce, vif_idx, false)
    }

    /// As [`WpaStation::new`]; with `sae` WPA3-SAE when the AP offers it
    /// (the PMK then comes from the external authentication,
    /// [`WpaStation::set_pmk`]).
    #[must_use]
    pub fn with_sae(
        pmk: [u8; 32],
        own: [u8; 6],
        ap: [u8; 6],
        ap_rsne: Option<&[u8]>,
        snonce: [u8; 32],
        vif_idx: u8,
        sae: bool,
    ) -> Self {
        let info = ap_rsne.and_then(RsnInfo::parse);
        let chosen = info.as_ref().and_then(|r| {
            sae.then(|| sae_choice(r))
                .flatten()
                .or_else(|| rsn::select(r))
        });
        let own_rsne = match chosen {
            Some((akm, caps)) => rsn::build_rsne(akm, caps),
            None => heapless::Vec::from_slice(&RSNE_WPA2_PSK_CCMP).unwrap_or_default(),
        };
        let pmf = chosen.is_some_and(|(_, caps)| caps & CAP_MFPC != 0);
        let mut sup = Supplicant::new(pmk, ap, own, &own_rsne, snonce);
        if let Some(r) = ap_rsne {
            sup.expect_ap_rsne(r);
        }
        let connect_ies = heapless::Vec::from_slice(&own_rsne).unwrap_or_default();
        Self {
            sup,
            own,
            ap,
            vif_idx,
            ap_idx: None,
            connect_ies,
            pmf,
            sae: chosen.is_some_and(|(a, _)| a.sae()),
        }
    }

    /// WPA3-SAE association (external authentication first).
    #[must_use]
    pub const fn sae(&self) -> bool {
        self.sae
    }

    /// SAE hash-to-element in use: our RSNXE in the request and message 2,
    /// the AP's (`ap_rsnxe`, from its beacon) expected in message 3.
    pub fn set_h2e(&mut self, ap_rsnxe: &[u8]) {
        let _ = self
            .connect_ies
            .extend_from_slice(&longfred_wpa::sae::RSNXE_H2E);
        self.sup.set_rsnxe(&longfred_wpa::sae::RSNXE_H2E, ap_rsnxe);
    }

    /// Without H2E: the AP's RSNXE from its beacon (empty = none), which
    /// message 3 must repeat (downgrade check, also none for none).
    pub fn expect_ap_rsnxe(&mut self, ap_rsnxe: &[u8]) {
        self.sup.set_rsnxe(&[], ap_rsnxe);
    }

    /// PMK of the SAE exchange (before message 1).
    pub fn set_pmk(&mut self, pmk: [u8; 32]) {
        self.sup.set_pmk(pmk);
    }

    /// `SM_CONNECT_REQ` parameters for this association.
    #[must_use]
    pub fn connect_request<'a>(&'a self, ssid: &'a [u8], freq: Option<u16>) -> Connect<'a> {
        Connect {
            vif_idx: self.vif_idx,
            ssid,
            bssid: Some(self.ap),
            freq,
            flags: sta::CONTROL_PORT_HOST
                | sta::WPA_WPA2_IN_USE
                | if self.pmf { sta::MFP_IN_USE } else { 0 },
            auth_type: if self.sae {
                sta::AUTH_SAE
            } else {
                sta::AUTH_OPEN
            },
            ies: &self.connect_ies,
        }
    }

    /// Association result. Returns `false` when it failed.
    pub fn on_connect(&mut self, ind: &ConnectInd) -> bool {
        if ind.status_code == 0 {
            self.ap_idx = Some(ind.ap_idx);
            true
        } else {
            false
        }
    }

    fn key_add(
        &self,
        sta_idx: u8,
        pairwise: bool,
        key: &[u8],
        key_idx: u8,
        cipher: u8,
    ) -> Result<[u8; sta::MM_KEY_ADD_LEN], WpaStaError> {
        let mut p = [0u8; sta::MM_KEY_ADD_LEN];
        sta::mm_key_add(
            self.vif_idx,
            sta_idx,
            pairwise,
            key,
            key_idx,
            cipher,
            &mut p,
        )
        .ok_or(WpaStaError::Buffer)?;
        Ok(p)
    }

    fn group(&self, gtk: &Gtk) -> Result<[u8; sta::MM_KEY_ADD_LEN], WpaStaError> {
        self.key_add(STA_IDX_GROUP, false, &gtk.key, gtk.index, CIPHER_CCMP)
    }

    /// IGTK (key ID 4/5) as a BIP-CMAC-128 group key, as `rwnx_cfg80211_add_key`.
    fn igtk(&self, igtk: Option<&Igtk>) -> Result<Option<[u8; sta::MM_KEY_ADD_LEN]>, WpaStaError> {
        let Some(i) = igtk else {
            return Ok(None);
        };
        let idx = u8::try_from(i.key_id).map_err(|_| WpaStaError::Buffer)?;
        self.key_add(STA_IDX_GROUP, false, &i.key, idx, CIPHER_BIP_CMAC_128)
            .map(Some)
    }

    /// Handle an Ethernet frame from the data path; the reply Ethernet frame
    /// (if any) is written to `out`.
    ///
    /// # Errors
    /// [`WpaStaError`].
    pub fn on_eth(&mut self, eth: &[u8], out: &mut [u8]) -> Result<Step, WpaStaError> {
        if eth.get(12..14) != Some(&ETHERTYPE_EAPOL[..]) || eth.get(6..12) != Some(&self.ap[..]) {
            return Err(WpaStaError::NotForUs);
        }
        let ap_idx = self.ap_idx.ok_or(WpaStaError::NotAssociated)?;
        let mut reply = Frame::new();
        let event = self.sup.on_eapol(&eth[14..], &mut reply)?;
        let n = 14 + reply.len();
        let o = out.get_mut(..n).ok_or(WpaStaError::Buffer)?;
        o[0..6].copy_from_slice(&self.ap);
        o[6..12].copy_from_slice(&self.own);
        o[12..14].copy_from_slice(&ETHERTYPE_EAPOL);
        o[14..].copy_from_slice(&reply);
        Ok(match event {
            SuppEvent::Reply => Step::Reply(n),
            SuppEvent::Completed { tk, gtk, igtk } => Step::Completed {
                reply: n,
                keys: KeyInstall {
                    pairwise: self.key_add(ap_idx, true, &tk, 0, CIPHER_CCMP)?,
                    group: self.group(&gtk)?,
                    igtk: self.igtk(igtk.as_ref())?,
                    port: sta::me_set_control_port(ap_idx, true),
                },
            },
            SuppEvent::GroupRekey { gtk, igtk } => Step::GroupRekey {
                reply: n,
                group: self.group(&gtk)?,
                igtk: self.igtk(igtk.as_ref())?,
            },
        })
    }
}
