//! 4-way and group-key handshakes for WPA2-PSK + CCMP (§12.7.6, §12.7.7):
//! AKM 00-0F-AC:2, 00-0F-AC:6 (PSK-SHA256) and 00-0F-AC:4 (FT-PSK initial
//! mobility domain association), with PMF (IGTK) when both
//! sides advertise MFPC. The AKM comes from the own RSN element.

use crate::crypto::{CryptoError, PMK_LEN, Ptk, TK_LEN, aes_unwrap, aes_wrap, derive_ptk_with};
use crate::eapol::{self, Frame, info};
use crate::ft;
use crate::rsn::{
    self as rsn, Akm, Gtk, Igtk, RsnInfo, find_gtk, find_igtk, find_rsne, pad_key_data,
    push_gtk_kde, push_igtk_kde,
};

/// Key data buffer (RSNE + GTK KDE, padded).
type KeyData = heapless::Vec<u8, 288>;
/// RSN element buffer.
pub type Rsne = heapless::Vec<u8, 64>;

const ZERO_NONCE: [u8; 32] = [0; 32];

/// Handshake failure. The caller drops the association on anything but
/// [`HandshakeError::Replay`] (a stale retransmission is just ignored).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandshakeError {
    /// Not a parsable EAPOL-Key frame.
    Malformed,
    /// Replay counter not newer than the last one (stale retransmission).
    Replay,
    /// MIC check failed (wrong passphrase or tampering).
    Mic,
    /// Key data could not be unwrapped.
    Decrypt,
    /// Message 3 / group message 1 without a GTK.
    NoGtk,
    /// PMF negotiated but message 3 carries no IGTK.
    NoIgtk,
    /// RSNE differs from the advertised one (downgrade attempt).
    RsneMismatch,
    /// Message out of order for the current state.
    UnexpectedMessage,
    /// Internal buffer too small.
    Buffer,
}

impl From<CryptoError> for HandshakeError {
    fn from(e: CryptoError) -> Self {
        match e {
            CryptoError::Unwrap => Self::Decrypt,
            CryptoError::Buffer => Self::Buffer,
        }
    }
}

/// Supplicant output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SuppEvent {
    /// Send `out`: message 2, or message 4 again for a retransmitted
    /// message 3 of the keys already in (nothing to install).
    Reply,
    /// Send `out` (message 4), then install the keys (a new PTK: after
    /// the first 4-way handshake also a PTK rekey by the AP).
    Completed {
        /// Pairwise temporal key.
        tk: [u8; TK_LEN],
        /// Group key.
        gtk: Gtk,
        /// Integrity group key (PMF).
        igtk: Option<Igtk>,
    },
    /// Send `out` (group message 2), then install the new GTK (and IGTK).
    GroupRekey {
        /// New group key.
        gtk: Gtk,
        /// New integrity group key (PMF).
        igtk: Option<Igtk>,
    },
}

fn unwrap_key_data(kek: &[u8; 16], data: &[u8]) -> Result<KeyData, HandshakeError> {
    if data.len() < 24 || !data.len().is_multiple_of(8) {
        return Err(HandshakeError::Decrypt);
    }
    let mut buf = [0u8; 288];
    let n = data.len() - 8;
    let out = buf.get_mut(..n).ok_or(HandshakeError::Buffer)?;
    aes_unwrap(kek, data, out)?;
    let mut kd = KeyData::new();
    kd.extend_from_slice(out)
        .map_err(|_| HandshakeError::Buffer)?;
    Ok(kd)
}

/// Station side.
pub struct Supplicant {
    pmk: [u8; PMK_LEN],
    aa: [u8; 6],
    spa: [u8; 6],
    own_rsne: Rsne,
    /// RSNE from the AP's beacon / probe response (checked against message 3).
    ap_rsne: Option<Rsne>,
    /// RSNXE of the association request (to message 2) and the AP's from
    /// its beacon (checked in message 3); SAE H2E.
    rsnxe: Option<(heapless::Vec<u8, 8>, heapless::Vec<u8, 16>)>,
    snonce: [u8; 32],
    /// `ANonce` of the PTK in use.
    anonce: Option<[u8; 32]>,
    /// PTK in use: set only by a MIC-verified message 3.
    ptk: Option<Ptk>,
    /// Temporary PTK of the last message 1 and its `ANonce` (TPTK,
    /// §12.7.6.2): message 1 carries no MIC, so it changes nothing else.
    tptk: Option<(Ptk, [u8; 32])>,
    /// Replay counter of the last MIC-verified frame.
    last_replay: Option<u64>,
    akm: Akm,
    /// Own MFPC (PMF negotiated when the AP has it too).
    mfpc: bool,
    /// FT initial mobility domain association (802.11r).
    ft: Option<FtInit>,
}

/// FT state of the 4-way handshake: PMK-R1 for the AP, the MDE and FTE of
/// the association response (sent back in message 2).
#[derive(Clone)]
struct FtInit {
    r0: ft::R0,
    pmk_r1: [u8; 32],
    r1_name: [u8; 16],
    ies: heapless::Vec<u8, 192>,
}

/// AKM and MFPC of an RSN element (PSK when unparsable).
fn akm_of(rsne: &[u8]) -> (Akm, bool) {
    let r = RsnInfo::parse(rsne).unwrap_or_default();
    let akm = r
        .akms
        .first()
        .and_then(|&s| Akm::from_suite(s))
        .unwrap_or(Akm::Psk);
    (akm, r.mfpc())
}

impl Supplicant {
    /// `snonce` must come from a hardware RNG.
    #[must_use]
    pub fn new(
        pmk: [u8; PMK_LEN],
        aa: [u8; 6],
        spa: [u8; 6],
        own_rsne: &[u8],
        snonce: [u8; 32],
    ) -> Self {
        let mut rsne = Rsne::new();
        let _ = rsne.extend_from_slice(own_rsne);
        let (akm, mfpc) = akm_of(own_rsne);
        Self {
            pmk,
            aa,
            spa,
            own_rsne: rsne,
            ap_rsne: None,
            rsnxe: None,
            snonce,
            anonce: None,
            ptk: None,
            tptk: None,
            last_replay: None,
            akm,
            mfpc,
            ft: None,
        }
    }

    /// FT initial mobility domain association: `mde` and `fte` (elements
    /// with headers) from the association response, `ssid` of the network.
    /// Call before message 1.
    ///
    /// # Errors
    /// [`HandshakeError::Malformed`] when the FTE lacks R0KH-ID / R1KH-ID.
    pub fn set_ft(&mut self, ssid: &[u8], mde: &[u8], fte: &[u8]) -> Result<(), HandshakeError> {
        let (mdid, _) = ft::parse_mde(mde).ok_or(HandshakeError::Malformed)?;
        let f = ft::parse_fte(fte).ok_or(HandshakeError::Malformed)?;
        let (r0kh, r1kh) = f.r0kh.zip(f.r1kh).ok_or(HandshakeError::Malformed)?;
        let r0 =
            ft::R0::derive(&self.pmk, ssid, mdid, r0kh, self.spa).ok_or(HandshakeError::Buffer)?;
        let (pmk_r1, r1_name) = ft::pmk_r1(&r0.pmk_r0, &r0.r0_name, r1kh, self.spa);
        let mut ies = heapless::Vec::new();
        ies.extend_from_slice(mde)
            .map_err(|_| HandshakeError::Buffer)?;
        ies.extend_from_slice(fte)
            .map_err(|_| HandshakeError::Buffer)?;
        self.ft = Some(FtInit {
            r0,
            pmk_r1,
            r1_name,
            ies,
        });
        Ok(())
    }

    /// After an FT transition to `aa`: its PTK (group handshakes follow
    /// with it), replay counter restarted.
    pub fn after_ft(&mut self, aa: [u8; 6], ptk: Ptk) {
        self.aa = aa;
        self.ptk = Some(ptk);
        self.tptk = None;
        self.last_replay = None;
        self.anonce = None;
    }

    /// PMK-R0 level after an FT association (for transitions).
    #[must_use]
    pub fn ft_r0(&self) -> Option<&ft::R0> {
        self.ft.as_ref().map(|f| &f.r0)
    }

    /// PMK known only after the association started (SAE by external
    /// authentication on a `FullMAC` dongle); before message 1.
    pub fn set_pmk(&mut self, pmk: [u8; PMK_LEN]) {
        self.pmk = pmk;
    }

    /// RSNXE we sent in the association request (`own`, empty = none;
    /// repeated in message 2) and the AP's from its beacon (`ap`, empty =
    /// none): message 3 must carry the same as the beacon, also none for
    /// none (downgrade protection, as `wpa_supplicant`). An `ap` too long to
    /// keep fails message 3 (never a skipped check).
    pub fn set_rsnxe(&mut self, own: &[u8], ap: &[u8]) {
        let o = heapless::Vec::from_slice(own).unwrap_or_default();
        let a = heapless::Vec::from_slice(ap).unwrap_or_else(|_| {
            // No RSNXE has this length: never equal to message 3's.
            let mut bad = heapless::Vec::new();
            let _ = bad.extend_from_slice(&[0, 0xFF]);
            bad
        });
        self.rsnxe = Some((o, a));
    }

    /// RSNE advertised by the AP (enables the downgrade check on message 3).
    /// One too long to keep fails message 3 (never a skipped check).
    pub fn expect_ap_rsne(&mut self, rsne: &[u8]) {
        let mut r = Rsne::new();
        if r.extend_from_slice(rsne).is_err() {
            r.clear();
        }
        self.ap_rsne = Some(r);
    }

    /// Handle one EAPOL-Key frame from the AP; the reply (if any) is in `out`.
    ///
    /// # Errors
    /// See [`HandshakeError`].
    pub fn on_eapol(&mut self, frame: &[u8], out: &mut Frame) -> Result<SuppEvent, HandshakeError> {
        let k = eapol::parse(frame).ok_or(HandshakeError::Malformed)?;
        if !k.has(info::ACK) || k.info & info::VER_MASK != self.akm.descriptor_version() {
            return Err(HandshakeError::UnexpectedMessage);
        }
        // Against the last MIC-verified counter only: an unauthenticated
        // message 1 must not block the AP's next frames.
        if self.last_replay.is_some_and(|r| k.replay <= r) {
            return Err(HandshakeError::Replay);
        }
        let pairwise = k.has(info::PAIRWISE);
        if pairwise && !k.has(info::MIC) {
            return self.on_msg1(&k, out);
        }
        if pairwise && k.has(info::INSTALL) {
            return self.on_msg3(frame, &k, out);
        }
        // Everything else carries a MIC under the PTK in use.
        let ptk = self.ptk.as_ref().ok_or(HandshakeError::UnexpectedMessage)?;
        if !eapol::verify(frame, &ptk.kck) {
            return Err(HandshakeError::Mic);
        }
        if !pairwise && k.has(info::SECURE) {
            self.on_group1(&k, out)
        } else {
            Err(HandshakeError::UnexpectedMessage)
        }
    }

    /// PMF negotiated: both sides MFPC (AP side from its beacon RSNE).
    fn pmf(&self) -> bool {
        self.mfpc
            && self
                .ap_rsne
                .as_ref()
                .and_then(|r| RsnInfo::parse(r))
                .is_some_and(|r| r.mfpc())
    }

    fn on_msg1(
        &mut self,
        k: &eapol::KeyFrame<'_>,
        out: &mut Frame,
    ) -> Result<SuppEvent, HandshakeError> {
        let anonce = *k.nonce;
        let mut kd = KeyData::new();
        let ptk = if let Some(f) = &self.ft {
            // RSNE with PMKR1Name, MDE and FTE of the association response.
            kd.extend_from_slice(&rsn::with_pmkid(&self.own_rsne, &f.r1_name))
                .map_err(|_| HandshakeError::Buffer)?;
            kd.extend_from_slice(&f.ies)
                .map_err(|_| HandshakeError::Buffer)?;
            ft::ptk(
                &f.pmk_r1,
                &f.r1_name,
                &self.snonce,
                &anonce,
                self.spa,
                self.aa,
            )
            .0
        } else {
            kd.extend_from_slice(&self.own_rsne)
                .map_err(|_| HandshakeError::Buffer)?;
            derive_ptk_with(
                &self.pmk,
                &self.aa,
                &self.spa,
                &anonce,
                &self.snonce,
                self.akm.sha256(),
            )
        };
        if let Some((own, _)) = &self.rsnxe {
            kd.extend_from_slice(own)
                .map_err(|_| HandshakeError::Buffer)?;
        }
        eapol::build(
            out,
            self.akm.descriptor_version() | info::PAIRWISE | info::MIC,
            0,
            k.replay,
            &self.snonce,
            &kd,
        )
        .ok_or(HandshakeError::Buffer)?;
        eapol::sign(out, &ptk.kck);
        // Only a tentative key: the PTK in use, its `ANonce` and the replay
        // counter change with a MIC-verified message 3 (`wpa_supplicant`
        // TPTK).
        self.tptk = Some((ptk, anonce));
        Ok(SuppEvent::Reply)
    }

    /// Message 3: a new PTK when the MIC verifies under the TPTK of the last
    /// message 1 with the same `ANonce`, else a retransmission for the PTK
    /// in use (message 4 again, nothing to install).
    fn on_msg3(
        &mut self,
        frame: &[u8],
        k: &eapol::KeyFrame<'_>,
        out: &mut Frame,
    ) -> Result<SuppEvent, HandshakeError> {
        let tptk = self
            .tptk
            .as_ref()
            .filter(|(_, a)| a == k.nonce)
            .map(|(p, _)| p);
        let current = self
            .ptk
            .as_ref()
            .filter(|_| self.anonce.as_ref() == Some(k.nonce));
        if tptk.is_none() && current.is_none() {
            return Err(HandshakeError::UnexpectedMessage);
        }
        let (ptk, fresh) = if let Some(p) = tptk.filter(|p| eapol::verify(frame, &p.kck)) {
            (p, true)
        } else if let Some(p) = current.filter(|p| eapol::verify(frame, &p.kck)) {
            (p, false)
        } else {
            return Err(HandshakeError::Mic);
        };
        if !k.has(info::ENC_DATA) {
            return Err(HandshakeError::Decrypt);
        }
        let kd = unwrap_key_data(&ptk.kek, k.key_data)?;
        if let Some(expected) = &self.ap_rsne {
            let got = find_rsne(&kd);
            let ok = match &self.ft {
                // FT: same RSNE as the beacon plus PMKR1Name as PMKID.
                Some(f) => got.and_then(RsnInfo::parse).is_some_and(|mut g| {
                    let ids = core::mem::take(&mut g.pmkids);
                    ids.first() == Some(&f.r1_name)
                        && RsnInfo::parse(expected).is_some_and(|mut e| {
                            e.pmkids.clear();
                            e == g
                        })
                }),
                None => got == Some(expected.as_slice()),
            };
            if !ok {
                return Err(HandshakeError::RsneMismatch);
            }
        }
        if let Some((_, ap)) = &self.rsnxe
            && rsn::find_elem(&kd, 244).unwrap_or(&[]) != ap.as_slice()
        {
            return Err(HandshakeError::RsneMismatch);
        }
        let mut gtk = find_gtk(&kd).ok_or(HandshakeError::NoGtk)?;
        gtk.rsc = k.rsc;
        let igtk = find_igtk(&kd);
        if self.pmf() && igtk.is_none() {
            return Err(HandshakeError::NoIgtk);
        }
        eapol::build(
            out,
            self.akm.descriptor_version() | info::PAIRWISE | info::MIC | info::SECURE,
            0,
            k.replay,
            &ZERO_NONCE,
            &[],
        )
        .ok_or(HandshakeError::Buffer)?;
        eapol::sign(out, &ptk.kck);
        let tk = ptk.tk;
        let ptk = ptk.clone();
        self.last_replay = Some(k.replay);
        if !fresh {
            return Ok(SuppEvent::Reply);
        }
        self.ptk = Some(ptk);
        self.anonce = Some(*k.nonce);
        self.tptk = None;
        Ok(SuppEvent::Completed { tk, gtk, igtk })
    }

    fn on_group1(
        &mut self,
        k: &eapol::KeyFrame<'_>,
        out: &mut Frame,
    ) -> Result<SuppEvent, HandshakeError> {
        let ptk = self.ptk.as_ref().ok_or(HandshakeError::UnexpectedMessage)?;
        let kd = unwrap_key_data(&ptk.kek, k.key_data)?;
        let mut gtk = find_gtk(&kd).ok_or(HandshakeError::NoGtk)?;
        gtk.rsc = k.rsc;
        let igtk = find_igtk(&kd);
        eapol::build(
            out,
            self.akm.descriptor_version() | info::MIC | info::SECURE,
            0,
            k.replay,
            &ZERO_NONCE,
            &[],
        )
        .ok_or(HandshakeError::Buffer)?;
        eapol::sign(out, &ptk.kck);
        self.last_replay = Some(k.replay);
        Ok(SuppEvent::GroupRekey { gtk, igtk })
    }
}

/// Authenticator output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthEvent {
    /// Send `out` (message 3).
    Send,
    /// Station confirmed; install `tk` for it.
    Completed {
        /// Pairwise temporal key of the station.
        tk: [u8; TK_LEN],
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthState {
    Idle,
    SentMsg1,
    SentMsg3,
    Done,
}

/// Soft-AP side for one station (plan v1b D23: Soft-AP with WPA2-PSK).
pub struct Authenticator {
    pmk: [u8; PMK_LEN],
    aa: [u8; 6],
    spa: [u8; 6],
    rsne: Rsne,
    gtk: Gtk,
    anonce: [u8; 32],
    ptk: Option<Ptk>,
    replay: u64,
    state: AuthState,
    akm: Akm,
    igtk: Option<Igtk>,
    /// FT (tests / Soft-AP): SSID, MDID, R0KH-ID, R1KH-ID.
    ft: Option<AuthFt>,
    /// Own RSNXE (to message 3) and the station's of its association
    /// request (required in message 2), as hostapd.
    rsnxe: Option<(heapless::Vec<u8, 16>, heapless::Vec<u8, 8>)>,
    /// The station's RSNE of its association request when it differs from
    /// ours (a PMKID: PMKSA caching); message 2 must repeat it.
    sta_rsne: Option<Rsne>,
}

/// FT parameters of the authenticator.
#[derive(Clone)]
struct AuthFt {
    ssid: heapless::Vec<u8, 32>,
    mdid: [u8; 2],
    r0kh: heapless::Vec<u8, { ft::R0KH_MAX }>,
    r1kh: [u8; 6],
}

impl Authenticator {
    /// `anonce` must come from a hardware RNG.
    #[must_use]
    pub fn new(
        pmk: [u8; PMK_LEN],
        aa: [u8; 6],
        spa: [u8; 6],
        rsne: &[u8],
        gtk: Gtk,
        anonce: [u8; 32],
    ) -> Self {
        let mut r = Rsne::new();
        let _ = r.extend_from_slice(rsne);
        Self {
            pmk,
            aa,
            spa,
            rsne: r,
            gtk,
            anonce,
            ptk: None,
            replay: 0,
            state: AuthState::Idle,
            akm: akm_of(rsne).0,
            igtk: None,
            ft: None,
            rsnxe: None,
            sta_rsne: None,
        }
    }

    /// The station's RSNE from its association request (with a PMKID under
    /// PMKSA caching), which message 2 must repeat (hostapd compares it with
    /// the request, not with its own RSNE). Default: our own RSNE.
    #[must_use]
    pub fn with_sta_rsne(mut self, rsne: &[u8]) -> Self {
        self.sta_rsne = Rsne::from_slice(rsne).ok();
        self
    }

    /// RSN extension elements: `own` in message 3, `sta` (the station's from
    /// its association request, empty = none) must be in message 2.
    #[must_use]
    pub fn with_rsnxe(mut self, own: &[u8], sta: &[u8]) -> Self {
        if let (Ok(o), Ok(s)) = (
            heapless::Vec::from_slice(own),
            heapless::Vec::from_slice(sta),
        ) {
            self.rsnxe = Some((o, s));
        }
        self
    }

    /// FT initial mobility domain association (the station's MDE / FTE are
    /// checked by the caller).
    #[must_use]
    pub fn with_ft(mut self, ssid: &[u8], mdid: [u8; 2], r0kh: &[u8], r1kh: [u8; 6]) -> Self {
        self.ft = Some(AuthFt {
            ssid: heapless::Vec::from_slice(ssid).unwrap_or_default(),
            mdid,
            r0kh: heapless::Vec::from_slice(r0kh).unwrap_or_default(),
            r1kh,
        });
        self
    }

    /// Send this IGTK in message 3 (PMF).
    #[must_use]
    pub fn with_igtk(mut self, igtk: Igtk) -> Self {
        self.igtk = Some(igtk);
        self
    }

    /// Build message 1 (also for a retransmission with a new replay counter).
    ///
    /// # Errors
    /// Buffer overflow (never with the default buffer).
    pub fn start(&mut self, out: &mut Frame) -> Result<(), HandshakeError> {
        self.replay += 1;
        eapol::build(
            out,
            self.akm.descriptor_version() | info::PAIRWISE | info::ACK,
            16,
            self.replay,
            &self.anonce,
            &[],
        )
        .ok_or(HandshakeError::Buffer)?;
        self.state = AuthState::SentMsg1;
        Ok(())
    }

    /// Handle message 2 or 4 from the station.
    ///
    /// # Errors
    /// See [`HandshakeError`].
    pub fn on_eapol(&mut self, frame: &[u8], out: &mut Frame) -> Result<AuthEvent, HandshakeError> {
        let k = eapol::parse(frame).ok_or(HandshakeError::Malformed)?;
        if k.has(info::ACK) || !k.has(info::MIC | info::PAIRWISE) {
            return Err(HandshakeError::UnexpectedMessage);
        }
        if k.replay != self.replay {
            return Err(HandshakeError::Replay);
        }
        match self.state {
            AuthState::SentMsg1 => self.on_msg2(frame, &k, out),
            AuthState::SentMsg3 => {
                let ptk = self.ptk.as_ref().ok_or(HandshakeError::UnexpectedMessage)?;
                if !k.has(info::SECURE) || !eapol::verify(frame, &ptk.kck) {
                    return Err(HandshakeError::Mic);
                }
                self.state = AuthState::Done;
                Ok(AuthEvent::Completed { tk: ptk.tk })
            }
            AuthState::Idle | AuthState::Done => Err(HandshakeError::UnexpectedMessage),
        }
    }

    fn on_msg2(
        &mut self,
        frame: &[u8],
        k: &eapol::KeyFrame<'_>,
        out: &mut Frame,
    ) -> Result<AuthEvent, HandshakeError> {
        let (ptk, rsne) = match &self.ft {
            Some(f) => {
                let (r0, r0n) = ft::pmk_r0(&self.pmk, &f.ssid, f.mdid, &f.r0kh, self.spa);
                let (r1, r1n) = ft::pmk_r1(&r0, &r0n, f.r1kh, self.spa);
                let snonce: [u8; 32] = *k.nonce;
                let p = ft::ptk(&r1, &r1n, &snonce, &self.anonce, self.spa, self.aa).0;
                (p, rsn::with_pmkid(&self.rsne, &r1n))
            }
            None => (
                derive_ptk_with(
                    &self.pmk,
                    &self.aa,
                    &self.spa,
                    &self.anonce,
                    k.nonce,
                    self.akm.sha256(),
                ),
                self.rsne.clone(),
            ),
        };
        // Wrong passphrase on the station shows up here.
        if !eapol::verify(frame, &ptk.kck) {
            return Err(HandshakeError::Mic);
        }
        let sta_rsne = self.sta_rsne.as_ref().unwrap_or(&rsne);
        if find_rsne(k.key_data) != Some(sta_rsne.as_slice()) {
            return Err(HandshakeError::RsneMismatch);
        }
        if let Some((_, sta)) = &self.rsnxe
            && rsn::find_elem(k.key_data, 244).unwrap_or(&[]) != sta.as_slice()
        {
            return Err(HandshakeError::RsneMismatch);
        }
        let mut kd = KeyData::new();
        kd.extend_from_slice(&rsne)
            .map_err(|_| HandshakeError::Buffer)?;
        if let Some((own, _)) = &self.rsnxe {
            kd.extend_from_slice(own)
                .map_err(|_| HandshakeError::Buffer)?;
        }
        push_gtk_kde(&mut kd, &self.gtk).ok_or(HandshakeError::Buffer)?;
        if let Some(i) = &self.igtk {
            push_igtk_kde(&mut kd, i).ok_or(HandshakeError::Buffer)?;
        }
        pad_key_data(&mut kd).ok_or(HandshakeError::Buffer)?;
        let mut wrapped = [0u8; 296];
        let wlen = kd.len() + 8;
        let wbuf = wrapped.get_mut(..wlen).ok_or(HandshakeError::Buffer)?;
        aes_wrap(&ptk.kek, &kd, wbuf)?;
        self.replay += 1;
        let bits = self.akm.descriptor_version()
            | info::PAIRWISE
            | info::INSTALL
            | info::ACK
            | info::MIC
            | info::SECURE
            | info::ENC_DATA;
        eapol::build(out, bits, 16, self.replay, &self.anonce, &wrapped[..wlen])
            .ok_or(HandshakeError::Buffer)?;
        eapol::set_rsc(out, self.gtk.rsc);
        eapol::sign(out, &ptk.kck);
        self.ptk = Some(ptk);
        self.state = AuthState::SentMsg3;
        Ok(AuthEvent::Send)
    }

    /// PTK rekey: a new `ANonce` (hardware RNG), then [`Authenticator::start`]
    /// sends message 1 again.
    pub fn renew_anonce(&mut self, anonce: [u8; 32]) {
        self.anonce = anonce;
    }

    /// Group message 1 with `gtk` (its RSC in the frame) under the PTK of
    /// the completed handshake (group rekey).
    ///
    /// # Errors
    /// [`HandshakeError::UnexpectedMessage`] before message 2; buffer
    /// overflow.
    pub fn group_rekey(&mut self, gtk: &Gtk, out: &mut Frame) -> Result<(), HandshakeError> {
        let ptk = self.ptk.as_ref().ok_or(HandshakeError::UnexpectedMessage)?;
        let mut kd = KeyData::new();
        push_gtk_kde(&mut kd, gtk).ok_or(HandshakeError::Buffer)?;
        if let Some(i) = &self.igtk {
            push_igtk_kde(&mut kd, i).ok_or(HandshakeError::Buffer)?;
        }
        pad_key_data(&mut kd).ok_or(HandshakeError::Buffer)?;
        let mut wrapped = [0u8; 296];
        let wlen = kd.len() + 8;
        let wbuf = wrapped.get_mut(..wlen).ok_or(HandshakeError::Buffer)?;
        aes_wrap(&ptk.kek, &kd, wbuf)?;
        self.replay += 1;
        let bits = self.akm.descriptor_version()
            | info::ACK
            | info::MIC
            | info::SECURE
            | info::ENC_DATA
            | u16::from(gtk.index & 3) << 4;
        eapol::build(out, bits, 0, self.replay, &ZERO_NONCE, &wrapped[..wlen])
            .ok_or(HandshakeError::Buffer)?;
        eapol::set_rsc(out, gtk.rsc);
        eapol::sign(out, &ptk.kck);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::pmk_from_passphrase;
    use crate::rsn::RSNE_WPA2_PSK_CCMP;

    const AA: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
    const SPA: [u8; 6] = [0x02, 0, 0, 0, 0, 2];

    fn gtk() -> Gtk {
        let mut key = heapless::Vec::new();
        let _ = key.extend_from_slice(&[0x42; 16]);
        Gtk {
            index: 1,
            key,
            rsc: 0,
        }
    }

    fn pair(sta_pass: &[u8]) -> (Supplicant, Authenticator) {
        let ap_pmk = pmk_from_passphrase(b"k3x9q0ab", b"longfred_prog_a1b2c3");
        let sta_pmk = pmk_from_passphrase(sta_pass, b"longfred_prog_a1b2c3");
        let mut sta = Supplicant::new(sta_pmk, AA, SPA, &RSNE_WPA2_PSK_CCMP, [0x11; 32]);
        sta.expect_ap_rsne(&RSNE_WPA2_PSK_CCMP);
        let ap = Authenticator::new(ap_pmk, AA, SPA, &RSNE_WPA2_PSK_CCMP, gtk(), [0x22; 32]);
        (sta, ap)
    }

    #[test]
    fn full_handshake_station_and_soft_ap_agree() {
        let (mut sta, mut ap) = pair(b"k3x9q0ab");
        let mut m1 = Frame::new();
        assert!(ap.start(&mut m1).is_ok());
        let mut m2 = Frame::new();
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        let mut m3 = Frame::new();
        assert_eq!(ap.on_eapol(&m2, &mut m3), Ok(AuthEvent::Send));
        let mut m4 = Frame::new();
        let SuppEvent::Completed {
            tk: sta_tk,
            gtk: got,
            ..
        } = sta.on_eapol(&m3, &mut m4).expect("message 3")
        else {
            panic!("expected Completed");
        };
        assert_eq!(got, gtk());
        let mut unused = Frame::new();
        assert_eq!(
            ap.on_eapol(&m4, &mut unused),
            Ok(AuthEvent::Completed { tk: sta_tk })
        );
    }

    /// Messages 1–4 between `sta` and `ap`; the station's TK.
    fn complete(sta: &mut Supplicant, ap: &mut Authenticator) -> [u8; TK_LEN] {
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        assert_eq!(ap.on_eapol(&m2, &mut m3), Ok(AuthEvent::Send));
        let Ok(SuppEvent::Completed { tk, .. }) = sta.on_eapol(&m3, &mut m4) else {
            panic!("message 3");
        };
        let mut unused = Frame::new();
        assert_eq!(
            ap.on_eapol(&m4, &mut unused),
            Ok(AuthEvent::Completed { tk })
        );
        tk
    }

    /// Message 1 as anybody can forge it: no MIC.
    fn forged_message_1(replay: u64, anonce: &[u8; 32]) -> Frame {
        let mut f = Frame::new();
        let bits = Akm::Psk.descriptor_version() | info::PAIRWISE | info::ACK;
        assert!(eapol::build(&mut f, bits, 16, replay, anonce, &[]).is_some());
        f
    }

    fn other_gtk() -> Gtk {
        let mut key = heapless::Vec::new();
        let _ = key.extend_from_slice(&[0x77; 16]);
        Gtk {
            index: 2,
            key,
            rsc: 0x0102_0304,
        }
    }

    /// W2: after the 4-way handshake an injected message 1 with a huge
    /// replay counter and a random `ANonce` changes nothing: the genuine
    /// group message 1 (real KCK) is still accepted, with its RSC.
    #[test]
    fn forged_message_1_does_not_block_the_group_rekey() {
        let (mut sta, mut ap) = pair(b"k3x9q0ab");
        complete(&mut sta, &mut ap);
        let mut scratch = Frame::new();
        let forged = forged_message_1(u64::MAX - 7, &[0x5E; 32]);
        // Answered under a TPTK (as `wpa_supplicant`), nothing else moves.
        assert_eq!(sta.on_eapol(&forged, &mut scratch), Ok(SuppEvent::Reply));
        let mut g1 = Frame::new();
        assert!(ap.group_rekey(&other_gtk(), &mut g1).is_ok());
        assert_eq!(
            sta.on_eapol(&g1, &mut scratch),
            Ok(SuppEvent::GroupRekey {
                gtk: other_gtk(),
                igtk: None
            })
        );
        // The replay counter moved with the verified frame only.
        assert_eq!(sta.on_eapol(&g1, &mut scratch), Err(HandshakeError::Replay));
    }

    /// A forged message 1 between the AP's message 1 and 3 cannot replace
    /// the PTK in use either; a later genuine PTK rekey still works.
    #[test]
    fn forged_message_1_cannot_replace_the_ptk_and_rekey_still_works() {
        let (mut sta, mut ap) = pair(b"k3x9q0ab");
        let tk = complete(&mut sta, &mut ap);
        let mut scratch = Frame::new();
        let forged = forged_message_1(1000, &[0x5E; 32]);
        assert_eq!(sta.on_eapol(&forged, &mut scratch), Ok(SuppEvent::Reply));
        // PTK rekey by the AP: new ANonce, messages 1-4 under the old PTK's
        // replay counter.
        ap.renew_anonce([0x99; 32]);
        let new = complete(&mut sta, &mut ap);
        assert_ne!(new, tk, "new PTK installed");
    }

    /// A retransmitted message 1 (the AP's, next counter, same `ANonce`) and
    /// a retransmitted message 3 after completion: message 4 again, nothing
    /// to install (no TK reinstallation).
    #[test]
    fn retransmissions_of_the_real_ap_keep_working() {
        let (mut sta, mut ap) = pair(b"k3x9q0ab");
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        // Message 2 lost: the AP sends message 1 again.
        assert!(ap.start(&mut m1).is_ok());
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        assert_eq!(ap.on_eapol(&m2, &mut m3), Ok(AuthEvent::Send));
        assert!(matches!(
            sta.on_eapol(&m3, &mut m4),
            Ok(SuppEvent::Completed { .. })
        ));
        // Message 4 lost: message 3 again with the next replay counter.
        let mut again = m3.clone();
        // (messages 1, 1 again, 3 used counters 1–3)
        again[9..17].copy_from_slice(&4u64.to_be_bytes());
        let kck = sta.ptk.as_ref().map(|p| p.kck).unwrap_or_default();
        eapol::sign(&mut again, &kck);
        let mut m4b = Frame::new();
        assert_eq!(sta.on_eapol(&again, &mut m4b), Ok(SuppEvent::Reply));
        assert_eq!(eapol::parse(&m4b).map(|k| k.replay), Some(4));
    }

    #[test]
    fn group_key_rsc_of_message_3_is_kept() {
        let (mut sta, _) = pair(b"k3x9q0ab");
        let pmk = pmk_from_passphrase(b"k3x9q0ab", b"longfred_prog_a1b2c3");
        let mut g = gtk();
        g.rsc = 0x00AB_CDEF_0123;
        let mut ap = Authenticator::new(pmk, AA, SPA, &RSNE_WPA2_PSK_CCMP, g.clone(), [0x22; 32]);
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        assert!(sta.on_eapol(&m1, &mut m2).is_ok());
        assert!(ap.on_eapol(&m2, &mut m3).is_ok());
        let Ok(SuppEvent::Completed { gtk: got, .. }) = sta.on_eapol(&m3, &mut m4) else {
            panic!("message 3");
        };
        assert_eq!(got, g);
    }

    /// W5: the RSNXE of message 3 is compared with the beacon's also
    /// without SAE H2E: one removed from the beacon (or added in message
    /// 3) fails.
    #[test]
    fn rsnxe_of_message_3_must_match_the_beacon() {
        let rsnxe = [244u8, 1, 0x20];
        for (beacon, msg3) in [(&rsnxe[..], &[][..]), (&[][..], &rsnxe[..])] {
            let (mut sta, _) = pair(b"k3x9q0ab");
            sta.set_rsnxe(&[], beacon);
            let pmk = pmk_from_passphrase(b"k3x9q0ab", b"longfred_prog_a1b2c3");
            let mut ap = Authenticator::new(pmk, AA, SPA, &RSNE_WPA2_PSK_CCMP, gtk(), [0x22; 32])
                .with_rsnxe(msg3, &[]);
            let (mut m1, mut m2, mut m3, mut m4) =
                (Frame::new(), Frame::new(), Frame::new(), Frame::new());
            assert!(ap.start(&mut m1).is_ok());
            assert!(sta.on_eapol(&m1, &mut m2).is_ok());
            assert!(ap.on_eapol(&m2, &mut m3).is_ok());
            assert_eq!(
                sta.on_eapol(&m3, &mut m4),
                Err(HandshakeError::RsneMismatch)
            );
        }
    }

    #[test]
    fn ft_initial_association_uses_the_ft_key_hierarchy() {
        use crate::ft;
        use crate::rsn::{Akm, build_rsne};
        let rsne = build_rsne(Akm::FtPsk, 0);
        let pmk = pmk_from_passphrase(b"k3x9q0ab", b"Yard");
        let mut sta = Supplicant::new(pmk, AA, SPA, &rsne, [0x11; 32]);
        sta.expect_ap_rsne(&rsne);
        let mde = ft::mde([0xA1, 0xB2], 1);
        let mut fte = [0u8; 128];
        let n = ft::build_fte(0, &[0; 16], &[0; 32], &[0; 32], Some(AA), b"r0kh", &mut fte)
            .unwrap_or(0);
        assert!(sta.set_ft(b"Yard", &mde, &fte[..n]).is_ok());
        let mut ap = Authenticator::new(pmk, AA, SPA, &rsne, gtk(), [0x22; 32]).with_ft(
            b"Yard",
            [0xA1, 0xB2],
            b"r0kh",
            AA,
        );
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        // Message 2 carries RSNE with PMKR1Name, the MDE and the FTE.
        let r0 = sta.ft_r0().cloned();
        assert!(r0.is_some());
        assert_eq!(ap.on_eapol(&m2, &mut m3), Ok(AuthEvent::Send));
        let ev = sta.on_eapol(&m3, &mut m4);
        let Ok(SuppEvent::Completed { tk, .. }) = ev else {
            unreachable!("message 3: {ev:?}");
        };
        // The TK is the FT one (PMK-R1 based), not the plain PSK PTK.
        let r0 = r0.unwrap_or_else(|| unreachable!());
        let (r1, r1n) = ft::pmk_r1(&r0.pmk_r0, &r0.r0_name, AA, SPA);
        let (p, _) = ft::ptk(&r1, &r1n, &[0x11; 32], &[0x22; 32], SPA, AA);
        assert_eq!(tk, p.tk);
        let mut unused = Frame::new();
        assert_eq!(
            ap.on_eapol(&m4, &mut unused),
            Ok(AuthEvent::Completed { tk })
        );
    }

    #[test]
    fn wrong_passphrase_fails_at_message_2() {
        let (mut sta, mut ap) = pair(b"wrongpass");
        let mut m1 = Frame::new();
        assert!(ap.start(&mut m1).is_ok());
        let mut m2 = Frame::new();
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        let mut m3 = Frame::new();
        assert_eq!(ap.on_eapol(&m2, &mut m3), Err(HandshakeError::Mic));
    }

    #[test]
    fn tampered_message_3_and_replays_are_rejected() {
        let (mut sta, mut ap) = pair(b"k3x9q0ab");
        let mut m1 = Frame::new();
        assert!(ap.start(&mut m1).is_ok());
        let mut m2 = Frame::new();
        assert!(sta.on_eapol(&m1, &mut m2).is_ok());
        // A repeated message 1 (no MIC: it changes nothing but the TPTK) is
        // answered with the same message 2.
        let mut scratch = Frame::new();
        assert_eq!(sta.on_eapol(&m1, &mut scratch), Ok(SuppEvent::Reply));
        assert_eq!(scratch, m2);
        let mut m3 = Frame::new();
        assert!(ap.on_eapol(&m2, &mut m3).is_ok());
        let mut bad = m3.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        assert_eq!(sta.on_eapol(&bad, &mut scratch), Err(HandshakeError::Mic));
        // The genuine message still completes.
        assert!(matches!(
            sta.on_eapol(&m3, &mut scratch),
            Ok(SuppEvent::Completed { .. })
        ));
    }

    #[test]
    fn downgraded_rsne_in_message_3_is_rejected() {
        let ap_pmk = pmk_from_passphrase(b"k3x9q0ab", b"net");
        let mut sta = Supplicant::new(ap_pmk, AA, SPA, &RSNE_WPA2_PSK_CCMP, [0x11; 32]);
        // Beacon advertised a different (e.g. PMF-capable) RSNE.
        let mut other = RSNE_WPA2_PSK_CCMP;
        other[21] = 0x80;
        sta.expect_ap_rsne(&other);
        let mut ap = Authenticator::new(ap_pmk, AA, SPA, &RSNE_WPA2_PSK_CCMP, gtk(), [0x22; 32]);
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        assert!(sta.on_eapol(&m1, &mut m2).is_ok());
        assert!(ap.on_eapol(&m2, &mut m3).is_ok());
        assert_eq!(
            sta.on_eapol(&m3, &mut m4),
            Err(HandshakeError::RsneMismatch)
        );
    }

    #[test]
    fn psk_sha256_with_pmf_delivers_igtk() {
        use crate::rsn::{CAP_MFPC, build_rsne};
        let rsne = build_rsne(Akm::PskSha256, CAP_MFPC);
        let pmk = pmk_from_passphrase(b"k3x9q0ab", b"net");
        let mut sta = Supplicant::new(pmk, AA, SPA, &rsne, [0x11; 32]);
        sta.expect_ap_rsne(&rsne);
        let igtk = Igtk {
            key_id: 4,
            ipn: [0; 6],
            key: [0x77; 16],
        };
        let mut ap =
            Authenticator::new(pmk, AA, SPA, &rsne, gtk(), [0x22; 32]).with_igtk(igtk.clone());
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        // Descriptor version 3 (AES-CMAC) on the wire.
        assert_eq!(m1[6] & 0x07, 3);
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        assert_eq!(ap.on_eapol(&m2, &mut m3), Ok(AuthEvent::Send));
        let Ok(SuppEvent::Completed { tk, igtk: got, .. }) = sta.on_eapol(&m3, &mut m4) else {
            panic!("expected Completed");
        };
        assert_eq!(got, Some(igtk));
        // TK from KDF-SHA256, not PRF-SHA1.
        let sha1 = crate::crypto::derive_ptk(&pmk, &AA, &SPA, &[0x22; 32], &[0x11; 32]);
        assert_ne!(tk, sha1.tk);
        let mut unused = Frame::new();
        assert_eq!(
            ap.on_eapol(&m4, &mut unused),
            Ok(AuthEvent::Completed { tk })
        );
    }

    #[test]
    fn sae_uses_akm_defined_descriptor() {
        use crate::rsn::{CAP_MFPC, CAP_MFPR, build_rsne};
        let rsne = build_rsne(Akm::Sae, CAP_MFPC | CAP_MFPR);
        let pmk = [0x4E; 32];
        let mut sta = Supplicant::new(pmk, AA, SPA, &rsne, [0x11; 32]);
        sta.expect_ap_rsne(&rsne);
        let igtk = Igtk {
            key_id: 4,
            ipn: [0; 6],
            key: [0x77; 16],
        };
        let mut ap = Authenticator::new(pmk, AA, SPA, &rsne, gtk(), [0x22; 32]).with_igtk(igtk);
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        // Version 0 on the wire; MIC AES-CMAC, PTK by KDF-SHA256.
        assert_eq!(m1[6] & 0x07, 0);
        assert_eq!(sta.on_eapol(&m1, &mut m2), Ok(SuppEvent::Reply));
        assert_eq!(m2[6] & 0x07, 0);
        assert_eq!(ap.on_eapol(&m2, &mut m3), Ok(AuthEvent::Send));
        let Ok(SuppEvent::Completed { tk, .. }) = sta.on_eapol(&m3, &mut m4) else {
            panic!("expected Completed");
        };
        let mut unused = Frame::new();
        assert_eq!(
            ap.on_eapol(&m4, &mut unused),
            Ok(AuthEvent::Completed { tk })
        );
    }

    #[test]
    fn pmf_without_igtk_is_rejected() {
        use crate::rsn::{CAP_MFPC, build_rsne};
        let rsne = build_rsne(Akm::Psk, CAP_MFPC);
        let pmk = pmk_from_passphrase(b"k3x9q0ab", b"net");
        let mut sta = Supplicant::new(pmk, AA, SPA, &rsne, [0x11; 32]);
        sta.expect_ap_rsne(&rsne);
        let mut ap = Authenticator::new(pmk, AA, SPA, &rsne, gtk(), [0x22; 32]);
        let (mut m1, mut m2, mut m3, mut m4) =
            (Frame::new(), Frame::new(), Frame::new(), Frame::new());
        assert!(ap.start(&mut m1).is_ok());
        assert!(sta.on_eapol(&m1, &mut m2).is_ok());
        assert!(ap.on_eapol(&m2, &mut m3).is_ok());
        assert_eq!(sta.on_eapol(&m3, &mut m4), Err(HandshakeError::NoIgtk));
    }
}
