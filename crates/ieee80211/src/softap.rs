//! Soft-AP SME for `SoftMAC` dongles (plan v1b D23, WR6; what hostapd does
//! with mac80211): probe / authentication / association responses, the
//! client table, the WPA2-PSK 4-way handshake per client with
//! [`longfred_wpa::Authenticator`], keys and port per client. The chip
//! implements [`ApRadio`] (beacon in hardware, per-station rate adaptation,
//! key table). Ported from the AIC8800 Soft-AP (`aic8800::softap`), which
//! drives the same steps through firmware messages.

use crate::brief::Brief;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer};
use heapless::{String, Vec};
use longfred_wpa::Authenticator;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::AuthEvent;
use longfred_wpa::rsn::{Gtk, RSNE_WPA2_PSK_CCMP};

use crate::mgmt::{self, ApConfig, BEACON_MAX, MgmtIn, find_ie, status};
use crate::sme::{ETHERTYPE_EAPOL, EapolFrame, MgmtFrame, Received, rate_bitmap};

/// Clients served at once.
pub const MAX_CLIENTS: usize = 4;
/// Message 1 retransmissions (hostapd `wpa_pairwise_update_count` 4).
const M1_TRIES: u8 = 4;
const M1_RETRY: Duration = Duration::from_secs(1);
const AKM_PSK: [u8; 4] = [0x00, 0x0F, 0xAC, 0x02];
const CCMP: [u8; 4] = [0x00, 0x0F, 0xAC, 0x04];
const REASON_UNSPECIFIED: u16 = 1;
const REASON_4WAY_TIMEOUT: u16 = 15;

/// Key for the AP's hardware encryption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApKey {
    /// Pairwise key of a client.
    Pairwise { mac: [u8; 6], tk: [u8; 16] },
    /// Group key (broadcast / multicast).
    Group { index: u8, key: [u8; 16] },
}

/// What the AP SME needs from a `SoftMAC` chip.
#[allow(async_fn_in_trait, reason = "single-threaded embassy executor")]
pub trait ApRadio {
    type Error: core::fmt::Debug;

    /// Own MAC address (= BSSID).
    fn mac(&self) -> [u8; 6];
    /// AP mode on `channel` with this beacon (sent by the hardware).
    async fn start_ap(&mut self, channel: u8, beacon: &[u8]) -> Result<(), Self::Error>;
    /// Send a management frame.
    async fn tx_mgmt(&mut self, frame: &[u8]) -> Result<(), Self::Error>;
    /// Send an EAPOL frame (Ethernet, `DA` = client), unencrypted.
    async fn tx_eapol(&mut self, eth: &[u8]) -> Result<(), Self::Error>;
    /// Next management frame or EAPOL frame from a client.
    async fn rx(&mut self) -> Result<Received, Self::Error>;
    /// Client associated: rate adaptation, firmware told.
    async fn add_station(&mut self, mac: [u8; 6], aid: u16, rates: u16) -> Result<(), Self::Error>;
    /// Client gone: keys and rate state removed.
    async fn remove_station(&mut self, mac: [u8; 6]) -> Result<(), Self::Error>;
    /// Install a key.
    async fn set_key(&mut self, key: &ApKey) -> Result<(), Self::Error>;
    /// Data to / from this client allowed.
    async fn port_open(&mut self, mac: [u8; 6]) -> Result<(), Self::Error>;
}

/// Soft-AP failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApError<E> {
    Radio(E),
    /// SSID longer than 32 bytes or beacon too large.
    Config,
}

impl<E> From<E> for ApError<E> {
    fn from(e: E) -> Self {
        Self::Radio(e)
    }
}

struct Client {
    mac: [u8; 6],
    aid: u16,
    auth: Option<Authenticator>,
    open: bool,
    m1_sent: u8,
    m1_at: Instant,
}

/// Running Soft-AP.
pub struct SoftAp<R: FnMut() -> u32> {
    ssid: String<32>,
    bssid: [u8; 6],
    channel: u8,
    /// PMK of the passphrase (`None` = open AP).
    pmk: Option<[u8; 32]>,
    gtk: Gtk,
    clients: Vec<Client, MAX_CLIENTS>,
    rng: R,
}

fn eth_frame(da: [u8; 6], sa: [u8; 6], body: &[u8]) -> EapolFrame {
    let mut v = EapolFrame::new();
    let _ = v.extend_from_slice(&da);
    let _ = v.extend_from_slice(&sa);
    let _ = v.extend_from_slice(&ETHERTYPE_EAPOL);
    let _ = v.extend_from_slice(body);
    v
}

impl<R: FnMut() -> u32> SoftAp<R> {
    /// `pmk` from the passphrase (`None`: open AP), `rng` from the TRNG
    /// (GTK, `ANonce`).
    ///
    /// # Errors
    /// [`ApError::Config`] for an SSID over 32 bytes.
    pub fn new<E>(
        ssid: &str,
        channel: u8,
        pmk: Option<[u8; 32]>,
        mut rng: R,
    ) -> Result<Self, ApError<E>> {
        let mut s = String::new();
        s.push_str(ssid).map_err(|_| ApError::Config)?;
        let mut key = Vec::new();
        for _ in 0..4 {
            let _ = key.extend_from_slice(&rng().to_le_bytes());
        }
        Ok(Self {
            ssid: s,
            bssid: [0; 6],
            channel: channel.clamp(1, 13),
            pmk,
            gtk: Gtk {
                index: 1,
                key,
                rsc: 0,
            },
            clients: Vec::new(),
            rng,
        })
    }

    fn cfg(&self) -> ApConfig<'_> {
        ApConfig {
            ssid: self.ssid.as_bytes(),
            bssid: self.bssid,
            channel: self.channel,
            rsne: self.pmk.map(|_| &RSNE_WPA2_PSK_CCMP[..]),
        }
    }

    fn nonce(&mut self) -> [u8; 32] {
        let mut n = [0u8; 32];
        for c in n.chunks_exact_mut(4) {
            c.copy_from_slice(&(self.rng)().to_le_bytes());
        }
        n
    }

    /// Clients with an open port.
    #[must_use]
    pub fn authorized(&self) -> usize {
        self.clients.iter().filter(|c| c.open).count()
    }

    /// Beacon and group key, then serve clients until the radio fails.
    pub async fn run<A: ApRadio>(&mut self, radio: &mut A) -> ApError<A::Error> {
        if let Err(e) = self.start(radio).await {
            return e;
        }
        loop {
            let next = self
                .clients
                .iter()
                .filter(|c| c.auth.is_some() && !c.open)
                .map(|c| c.m1_at + M1_RETRY)
                .min();
            let retry = async {
                match next {
                    Some(at) => Timer::at(at).await,
                    None => core::future::pending().await,
                }
            };
            let r = match select(radio.rx(), retry).await {
                Either::First(Ok(Received::Mgmt(f, _))) => self.on_mgmt(radio, &f).await,
                Either::First(Ok(Received::Eapol(e))) => self.on_eapol(radio, &e).await,
                Either::First(Err(e)) => Err(e),
                Either::Second(()) => self.retry_m1(radio).await,
            };
            if let Err(e) = r {
                return ApError::Radio(e);
            }
        }
    }

    async fn start<A: ApRadio>(&mut self, radio: &mut A) -> Result<(), ApError<A::Error>> {
        self.bssid = radio.mac();
        let mut bcn = [0u8; BEACON_MAX];
        let (len, _) = mgmt::beacon(&self.cfg(), &mut bcn).ok_or(ApError::Config)?;
        radio.start_ap(self.channel, &bcn[..len]).await?;
        if self.pmk.is_some() {
            let key: [u8; 16] = self
                .gtk
                .key
                .get(..16)
                .and_then(|k| k.try_into().ok())
                .ok_or(ApError::Config)?;
            radio
                .set_key(&ApKey::Group {
                    index: self.gtk.index,
                    key,
                })
                .await?;
        }
        log::info!(
            "softap: '{}' on channel {} ({})",
            self.ssid.as_str(),
            self.channel,
            if self.pmk.is_some() {
                "WPA2-PSK"
            } else {
                "open"
            }
        );
        Ok(())
    }

    async fn on_mgmt<A: ApRadio>(&mut self, radio: &mut A, f: &MgmtFrame) -> Result<(), A::Error> {
        let mut out = [0u8; 400];
        match mgmt::parse_mgmt(f) {
            MgmtIn::ProbeReq { sa, ssid } if ssid.is_empty() || ssid == self.ssid.as_bytes() => {
                if let Some(n) = mgmt::probe_response(&self.cfg(), &sa, &mut out) {
                    radio.tx_mgmt(&out[..n]).await?;
                }
            }
            MgmtIn::Auth {
                sa,
                bssid,
                alg,
                seq,
            } if bssid == self.bssid && seq == 1 => {
                let st = if alg == 0 {
                    status::SUCCESS
                } else {
                    status::UNSUPPORTED_AUTH_ALG
                };
                if let Some(n) = mgmt::auth_response(&self.bssid, &sa, st, &mut out) {
                    radio.tx_mgmt(&out[..n]).await?;
                }
            }
            MgmtIn::AssocReq {
                sa,
                bssid,
                reassoc,
                ies,
            } if bssid == self.bssid => self.on_assoc(radio, sa, reassoc, ies).await?,
            MgmtIn::Leave { sa, bssid } if bssid == self.bssid => self.remove(radio, sa).await?,
            _ => {}
        }
        Ok(())
    }

    fn rsne_ok(&self, ies: &[u8]) -> u16 {
        if self.pmk.is_none() {
            return status::SUCCESS;
        }
        match find_ie(ies, 48) {
            None => status::INVALID_IE,
            Some(r) if !r.windows(4).any(|w| w == AKM_PSK) => status::INVALID_AKMP,
            Some(r) if !r.windows(4).any(|w| w == CCMP) => status::INVALID_IE,
            Some(_) => status::SUCCESS,
        }
    }

    async fn reply_assoc<A: ApRadio>(
        &self,
        radio: &mut A,
        sa: [u8; 6],
        reassoc: bool,
        st: u16,
        aid: u16,
    ) -> Result<(), A::Error> {
        let mut out = [0u8; 128];
        if let Some(n) = mgmt::assoc_response(&self.cfg(), &sa, reassoc, st, aid, &mut out) {
            radio.tx_mgmt(&out[..n]).await?;
        }
        Ok(())
    }

    async fn on_assoc<A: ApRadio>(
        &mut self,
        radio: &mut A,
        sa: [u8; 6],
        reassoc: bool,
        ies: &[u8],
    ) -> Result<(), A::Error> {
        // A reconnecting client starts from scratch.
        self.remove(radio, sa).await?;
        let st = self.rsne_ok(ies);
        if st != status::SUCCESS {
            return self.reply_assoc(radio, sa, reassoc, st, 0).await;
        }
        if self.clients.is_full() {
            return self
                .reply_assoc(radio, sa, reassoc, status::AP_FULL, 0)
                .await;
        }
        let aid = (1..=u16::try_from(MAX_CLIENTS).unwrap_or(1))
            .find(|a| !self.clients.iter().any(|c| c.aid == *a))
            .unwrap_or(1);
        let (rates, _) = rate_bitmap(ies, self.channel > 14);
        radio.add_station(sa, aid, rates).await?;
        self.reply_assoc(radio, sa, reassoc, status::SUCCESS, aid)
            .await?;
        log::info!("softap: {sa:02x?} associated (AID {aid})");
        let mut c = Client {
            mac: sa,
            aid,
            auth: None,
            open: false,
            m1_sent: 0,
            m1_at: Instant::now(),
        };
        let Some(pmk) = self.pmk else {
            c.open = true;
            let _ = self.clients.push(c);
            return radio.port_open(sa).await;
        };
        let anonce = self.nonce();
        c.auth = Some(Authenticator::new(
            pmk,
            self.bssid,
            sa,
            &RSNE_WPA2_PSK_CCMP,
            self.gtk.clone(),
            anonce,
        ));
        let _ = self.clients.push(c);
        self.send_m1(radio, sa).await
    }

    async fn send_m1<A: ApRadio>(&mut self, radio: &mut A, sa: [u8; 6]) -> Result<(), A::Error> {
        let bssid = self.bssid;
        let Some(c) = self.clients.iter_mut().find(|c| c.mac == sa) else {
            return Ok(());
        };
        let Some(auth) = c.auth.as_mut() else {
            return Ok(());
        };
        let mut m1 = Frame::new();
        if auth.start(&mut m1).is_err() {
            return Ok(());
        }
        c.m1_sent += 1;
        c.m1_at = Instant::now();
        radio.tx_eapol(&eth_frame(sa, bssid, &m1)).await
    }

    async fn retry_m1<A: ApRadio>(&mut self, radio: &mut A) -> Result<(), A::Error> {
        let now = Instant::now();
        let due: Vec<([u8; 6], bool), MAX_CLIENTS> = self
            .clients
            .iter()
            .filter(|c| c.auth.is_some() && !c.open && c.m1_at + M1_RETRY <= now)
            .map(|c| (c.mac, c.m1_sent >= M1_TRIES))
            .collect();
        for (mac, give_up) in due {
            if give_up {
                log::warn!("softap: {mac:02x?} 4-way timeout");
                self.kick(radio, mac, REASON_4WAY_TIMEOUT).await?;
            } else {
                self.send_m1(radio, mac).await?;
            }
        }
        Ok(())
    }

    async fn on_eapol<A: ApRadio>(&mut self, radio: &mut A, eth: &[u8]) -> Result<(), A::Error> {
        let (Some(sa), Some(body)) = (eth.get(6..12), eth.get(14..)) else {
            return Ok(());
        };
        let Ok(sa) = <[u8; 6]>::try_from(sa) else {
            return Ok(());
        };
        let bssid = self.bssid;
        let Some(c) = self.clients.iter_mut().find(|c| c.mac == sa) else {
            return Ok(());
        };
        let Some(auth) = c.auth.as_mut() else {
            return Ok(());
        };
        let mut out = Frame::new();
        match auth.on_eapol(body, &mut out) {
            Ok(AuthEvent::Send) => radio.tx_eapol(&eth_frame(sa, bssid, &out)).await,
            Ok(AuthEvent::Completed { tk }) => {
                c.open = true;
                radio.set_key(&ApKey::Pairwise { mac: sa, tk }).await?;
                radio.port_open(sa).await?;
                log::info!("softap: {sa:02x?} authorized");
                Ok(())
            }
            Err(e) => {
                log::warn!("softap: {sa:02x?} handshake failed: {e:?}", e = Brief(&e));
                self.kick(radio, sa, REASON_UNSPECIFIED).await
            }
        }
    }

    /// Deauthenticate and forget a client.
    async fn kick<A: ApRadio>(
        &mut self,
        radio: &mut A,
        mac: [u8; 6],
        reason: u16,
    ) -> Result<(), A::Error> {
        let mut out = [0u8; 32];
        if let Some(n) = mgmt::deauth(&self.bssid, &mac, reason, &mut out) {
            radio.tx_mgmt(&out[..n]).await?;
        }
        self.remove(radio, mac).await
    }

    async fn remove<A: ApRadio>(&mut self, radio: &mut A, mac: [u8; 6]) -> Result<(), A::Error> {
        let Some(pos) = self.clients.iter().position(|c| c.mac == mac) else {
            return Ok(());
        };
        self.clients.swap_remove(pos);
        radio.remove_station(mac).await?;
        log::info!("softap: {mac:02x?} left");
        Ok(())
    }
}
