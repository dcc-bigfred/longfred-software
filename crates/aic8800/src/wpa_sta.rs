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
use longfred_wpa::rsn::{Gtk, RSNE_WPA2_PSK_CCMP};

use crate::sta::{self, CIPHER_CCMP, Connect, ConnectInd, STA_IDX_GROUP};

/// EAPOL ethertype.
pub const ETHERTYPE_EAPOL: [u8; 2] = [0x88, 0x8E];

/// Messages to send after a completed handshake, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyInstall {
    /// `MM_KEY_ADD_REQ` parameters, pairwise TK for the AP.
    pub pairwise: [u8; sta::MM_KEY_ADD_LEN],
    /// `MM_KEY_ADD_REQ` parameters, group key.
    pub group: [u8; sta::MM_KEY_ADD_LEN],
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
    /// Send the reply (group message 2), then this `MM_KEY_ADD_REQ`.
    GroupRekey {
        reply: usize,
        group: [u8; sta::MM_KEY_ADD_LEN],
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
        let mut sup = Supplicant::new(pmk, ap, own, &RSNE_WPA2_PSK_CCMP, snonce);
        if let Some(r) = ap_rsne {
            sup.expect_ap_rsne(r);
        }
        Self {
            sup,
            own,
            ap,
            vif_idx,
            ap_idx: None,
        }
    }

    /// `SM_CONNECT_REQ` parameters for this association.
    #[must_use]
    pub fn connect_request<'a>(&self, ssid: &'a [u8], freq: Option<u16>) -> Connect<'a> {
        Connect {
            vif_idx: self.vif_idx,
            ssid,
            bssid: Some(self.ap),
            freq,
            flags: sta::CONTROL_PORT_HOST | sta::WPA_WPA2_IN_USE,
            auth_type: sta::AUTH_OPEN,
            ies: &RSNE_WPA2_PSK_CCMP,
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
    ) -> Result<[u8; sta::MM_KEY_ADD_LEN], WpaStaError> {
        let mut p = [0u8; sta::MM_KEY_ADD_LEN];
        sta::mm_key_add(
            self.vif_idx,
            sta_idx,
            pairwise,
            key,
            key_idx,
            CIPHER_CCMP,
            &mut p,
        )
        .ok_or(WpaStaError::Buffer)?;
        Ok(p)
    }

    fn group(&self, gtk: &Gtk) -> Result<[u8; sta::MM_KEY_ADD_LEN], WpaStaError> {
        self.key_add(STA_IDX_GROUP, false, &gtk.key, gtk.index)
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
            SuppEvent::Completed { tk, gtk } => Step::Completed {
                reply: n,
                keys: KeyInstall {
                    pairwise: self.key_add(ap_idx, true, &tk, 0)?,
                    group: self.group(&gtk)?,
                    port: sta::me_set_control_port(ap_idx, true),
                },
            },
            SuppEvent::GroupRekey(gtk) => Step::GroupRekey {
                reply: n,
                group: self.group(&gtk)?,
            },
        })
    }
}
