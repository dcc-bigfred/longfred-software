//! 4-way and group-key handshakes for WPA2-PSK + CCMP (§12.7.6, §12.7.7).

use crate::crypto::{CryptoError, PMK_LEN, Ptk, TK_LEN, aes_unwrap, aes_wrap, derive_ptk};
use crate::eapol::{self, Frame, info};
use crate::rsn::{Gtk, find_gtk, find_rsne, pad_key_data, push_gtk_kde};

/// Key data buffer (RSNE + GTK KDE, padded).
type KeyData = heapless::Vec<u8, 128>;
/// RSN element buffer.
pub type Rsne = heapless::Vec<u8, 64>;

const VER: u16 = info::VER_HMAC_SHA1_AES;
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
    /// Send `out` (message 2).
    Reply,
    /// Send `out` (message 4), then install the keys.
    Completed {
        /// Pairwise temporal key.
        tk: [u8; TK_LEN],
        /// Group key.
        gtk: Gtk,
    },
    /// Send `out` (group message 2), then install the new GTK.
    GroupRekey(Gtk),
}

fn unwrap_key_data(kek: &[u8; 16], data: &[u8]) -> Result<KeyData, HandshakeError> {
    if data.len() < 24 || !data.len().is_multiple_of(8) {
        return Err(HandshakeError::Decrypt);
    }
    let mut buf = [0u8; 128];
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
    snonce: [u8; 32],
    anonce: Option<[u8; 32]>,
    ptk: Option<Ptk>,
    last_replay: Option<u64>,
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
        Self {
            pmk,
            aa,
            spa,
            own_rsne: rsne,
            ap_rsne: None,
            snonce,
            anonce: None,
            ptk: None,
            last_replay: None,
        }
    }

    /// RSNE advertised by the AP (enables the downgrade check on message 3).
    pub fn expect_ap_rsne(&mut self, rsne: &[u8]) {
        let mut r = Rsne::new();
        if r.extend_from_slice(rsne).is_ok() {
            self.ap_rsne = Some(r);
        }
    }

    /// Handle one EAPOL-Key frame from the AP; the reply (if any) is in `out`.
    ///
    /// # Errors
    /// See [`HandshakeError`].
    pub fn on_eapol(&mut self, frame: &[u8], out: &mut Frame) -> Result<SuppEvent, HandshakeError> {
        let k = eapol::parse(frame).ok_or(HandshakeError::Malformed)?;
        if !k.has(info::ACK) || k.info & info::VER_MASK != VER {
            return Err(HandshakeError::UnexpectedMessage);
        }
        if self.last_replay.is_some_and(|r| k.replay <= r) {
            return Err(HandshakeError::Replay);
        }
        let pairwise = k.has(info::PAIRWISE);
        if pairwise && !k.has(info::MIC) {
            return self.on_msg1(&k, out);
        }
        // Everything else carries a MIC under our PTK.
        let ptk = self.ptk.as_ref().ok_or(HandshakeError::UnexpectedMessage)?;
        if !eapol::verify(frame, &ptk.kck) {
            return Err(HandshakeError::Mic);
        }
        if pairwise && k.has(info::INSTALL) {
            self.on_msg3(&k, out)
        } else if !pairwise && k.has(info::SECURE) {
            self.on_group1(&k, out)
        } else {
            Err(HandshakeError::UnexpectedMessage)
        }
    }

    fn on_msg1(
        &mut self,
        k: &eapol::KeyFrame<'_>,
        out: &mut Frame,
    ) -> Result<SuppEvent, HandshakeError> {
        let anonce = *k.nonce;
        let ptk = derive_ptk(&self.pmk, &self.aa, &self.spa, &anonce, &self.snonce);
        eapol::build(
            out,
            VER | info::PAIRWISE | info::MIC,
            0,
            k.replay,
            &self.snonce,
            &self.own_rsne,
        )
        .ok_or(HandshakeError::Buffer)?;
        eapol::sign(out, &ptk.kck);
        self.anonce = Some(anonce);
        self.ptk = Some(ptk);
        self.last_replay = Some(k.replay);
        Ok(SuppEvent::Reply)
    }

    fn on_msg3(
        &mut self,
        k: &eapol::KeyFrame<'_>,
        out: &mut Frame,
    ) -> Result<SuppEvent, HandshakeError> {
        if self.anonce.as_ref() != Some(k.nonce) {
            return Err(HandshakeError::UnexpectedMessage);
        }
        let ptk = self.ptk.as_ref().ok_or(HandshakeError::UnexpectedMessage)?;
        if !k.has(info::ENC_DATA) {
            return Err(HandshakeError::Decrypt);
        }
        let kd = unwrap_key_data(&ptk.kek, k.key_data)?;
        if let Some(expected) = &self.ap_rsne
            && find_rsne(&kd) != Some(expected.as_slice())
        {
            return Err(HandshakeError::RsneMismatch);
        }
        let gtk = find_gtk(&kd).ok_or(HandshakeError::NoGtk)?;
        eapol::build(
            out,
            VER | info::PAIRWISE | info::MIC | info::SECURE,
            0,
            k.replay,
            &ZERO_NONCE,
            &[],
        )
        .ok_or(HandshakeError::Buffer)?;
        eapol::sign(out, &ptk.kck);
        self.last_replay = Some(k.replay);
        Ok(SuppEvent::Completed { tk: ptk.tk, gtk })
    }

    fn on_group1(
        &mut self,
        k: &eapol::KeyFrame<'_>,
        out: &mut Frame,
    ) -> Result<SuppEvent, HandshakeError> {
        let ptk = self.ptk.as_ref().ok_or(HandshakeError::UnexpectedMessage)?;
        let kd = unwrap_key_data(&ptk.kek, k.key_data)?;
        let gtk = find_gtk(&kd).ok_or(HandshakeError::NoGtk)?;
        eapol::build(
            out,
            VER | info::MIC | info::SECURE,
            0,
            k.replay,
            &ZERO_NONCE,
            &[],
        )
        .ok_or(HandshakeError::Buffer)?;
        eapol::sign(out, &ptk.kck);
        self.last_replay = Some(k.replay);
        Ok(SuppEvent::GroupRekey(gtk))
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
        }
    }

    /// Build message 1 (also for a retransmission with a new replay counter).
    ///
    /// # Errors
    /// Buffer overflow (never with the default buffer).
    pub fn start(&mut self, out: &mut Frame) -> Result<(), HandshakeError> {
        self.replay += 1;
        eapol::build(
            out,
            VER | info::PAIRWISE | info::ACK,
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
        let ptk = derive_ptk(&self.pmk, &self.aa, &self.spa, &self.anonce, k.nonce);
        // Wrong passphrase on the station shows up here.
        if !eapol::verify(frame, &ptk.kck) {
            return Err(HandshakeError::Mic);
        }
        if find_rsne(k.key_data) != Some(self.rsne.as_slice()) {
            return Err(HandshakeError::RsneMismatch);
        }
        let mut kd = KeyData::new();
        kd.extend_from_slice(&self.rsne)
            .map_err(|_| HandshakeError::Buffer)?;
        push_gtk_kde(&mut kd, &self.gtk).ok_or(HandshakeError::Buffer)?;
        pad_key_data(&mut kd).ok_or(HandshakeError::Buffer)?;
        let mut wrapped = [0u8; 136];
        let wlen = kd.len() + 8;
        let wbuf = wrapped.get_mut(..wlen).ok_or(HandshakeError::Buffer)?;
        aes_wrap(&ptk.kek, &kd, wbuf)?;
        self.replay += 1;
        let bits = VER
            | info::PAIRWISE
            | info::INSTALL
            | info::ACK
            | info::MIC
            | info::SECURE
            | info::ENC_DATA;
        eapol::build(out, bits, 16, self.replay, &self.anonce, &wrapped[..wlen])
            .ok_or(HandshakeError::Buffer)?;
        eapol::sign(out, &ptk.kck);
        self.ptk = Some(ptk);
        self.state = AuthState::SentMsg3;
        Ok(AuthEvent::Send)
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
        Gtk { index: 1, key }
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
        // Replayed message 1 (same counter) is ignored.
        let mut scratch = Frame::new();
        assert_eq!(sta.on_eapol(&m1, &mut scratch), Err(HandshakeError::Replay));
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
}
