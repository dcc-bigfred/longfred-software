//! Soft-AP over [`Shared`] (plan v1b D23, W6): what hostapd does on Linux
//! with `aic8800_fdrv` — beacon template, `APM_START`, group key, then the
//! AP SME (probe / authentication / association responses through the
//! management TX path, `ME_STA_ADD`) and the WPA2-PSK 4-way handshake per
//! client with [`longfred_wpa::Authenticator`].
//!
//! [DO WERYFIKACJI na TX1U: czy fmacfw sam odpowiada na probe request
//! (wtedy nasza odpowiedź jest zdublowana, ale nieszkodliwa).]

use embassy_futures::select::{Either3, select3};
use embassy_time::{Duration, Instant, Timer};
use heapless::{String, Vec};
use longfred_80211::brief::Brief;
use longfred_wpa::Authenticator;
use longfred_wpa::eapol::Frame;
use longfred_wpa::fourway::AuthEvent;
use longfred_wpa::rsn::{Gtk, RSNE_WPA2_PSK_CCMP};

use crate::ap::{self, ApConfig, MgmtIn, status};
use crate::data;
use crate::frame::task;
use crate::msg_ids as m;
use crate::net::NetBridge;
use crate::runtime::{AP_MAX_CLIENTS, RequestError, Shared};
use crate::sta::{self, CIPHER_CCMP, STA_IDX_GROUP};
use crate::wpa_sta::ETHERTYPE_EAPOL;

/// Message 1 retransmissions (hostapd: `wpa_pairwise_update_count` 4).
const M1_TRIES: u8 = 4;
const M1_RETRY: Duration = Duration::from_secs(1);
/// RSN AKM 00-0F-AC:2 (PSK) and cipher 00-0F-AC:4 (CCMP).
const AKM_PSK: [u8; 4] = [0x00, 0x0F, 0xAC, 0x02];
const CCMP: [u8; 4] = [0x00, 0x0F, 0xAC, 0x04];
/// Deauthentication reasons.
const REASON_UNSPECIFIED: u16 = 1;
const REASON_4WAY_TIMEOUT: u16 = 15;

/// Soft-AP failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApError {
    Request(RequestError),
    /// Firmware refused (`APM_START_CFM` / `MM_KEY_ADD_CFM` status).
    Refused(u8),
    /// SSID longer than 32 bytes or beacon too large.
    Config,
    /// The dongle went away.
    Gone,
}

impl From<RequestError> for ApError {
    fn from(e: RequestError) -> Self {
        Self::Request(e)
    }
}

struct Client {
    mac: [u8; 6],
    sta_idx: u8,
    aid: u16,
    auth: Option<Authenticator>,
    /// Port open (handshake done or open network).
    open: bool,
    m1_sent: u8,
    m1_at: Instant,
}

/// Running Soft-AP state.
pub struct SoftAp<'a, const RX: usize, const TX: usize, R: FnMut() -> u32> {
    sh: &'a Shared,
    net: &'a NetBridge<RX, TX>,
    ssid: String<32>,
    bssid: [u8; 6],
    channel: u8,
    /// PMK of the passphrase (`None` = open AP).
    pmk: Option<[u8; 32]>,
    gtk: Gtk,
    vif: u8,
    clients: Vec<Client, AP_MAX_CLIENTS>,
    rng: R,
}

impl<'a, const RX: usize, const TX: usize, R: FnMut() -> u32> SoftAp<'a, RX, TX, R> {
    /// `pmk` = `pmk_from_passphrase(psk, ssid)` (`None`: open AP), `rng` from
    /// the TRNG (GTK, `ANonce`).
    pub fn new(
        sh: &'a Shared,
        net: &'a NetBridge<RX, TX>,
        ssid: &str,
        channel: u8,
        pmk: Option<[u8; 32]>,
        mut rng: R,
    ) -> Result<Self, ApError> {
        let mut s = String::new();
        s.push_str(ssid).map_err(|_| ApError::Config)?;
        let mut key = Vec::new();
        for _ in 0..4 {
            let _ = key.extend_from_slice(&rng().to_le_bytes());
        }
        Ok(Self {
            sh,
            net,
            ssid: s,
            bssid: [0; 6],
            channel: channel.clamp(1, 13),
            pmk,
            gtk: Gtk {
                index: 1,
                key,
                rsc: 0,
            },
            vif: 0,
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

    /// Beacon, `APM_START`, group key. The dongle must have been opened with
    /// an AP interface ([`crate::sta::open_iface`] with [`crate::sta::MM_AP`]).
    ///
    /// # Errors
    /// [`ApError`].
    pub async fn start(&mut self) -> Result<(), ApError> {
        self.vif = self
            .sh
            .vif()
            .ok_or(ApError::Request(RequestError::NotReady))?;
        self.bssid = self.sh.mac().await;
        let mut bcn = [0u8; ap::BEACON_MAX];
        let (len, tim) = ap::beacon(&self.cfg(), &mut bcn).ok_or(ApError::Config)?;
        let mut p = [0u8; ap::APM_SET_BEACON_IE_LEN];
        let n = ap::apm_set_beacon_ie(self.vif, &bcn[..len], &mut p).ok_or(ApError::Config)?;
        let mut cfm = [0u8; 4];
        self.sh
            .request(
                m::APM_SET_BEACON_IE_REQ,
                task::APM,
                &p[..n],
                m::APM_SET_BEACON_IE_CFM,
                &mut cfm,
            )
            .await?;
        let n = ap::apm_start(self.vif, &self.cfg(), len, tim, &mut p).ok_or(ApError::Config)?;
        self.sh
            .request(
                m::APM_START_REQ,
                task::APM,
                &p[..n],
                m::APM_START_CFM,
                &mut cfm,
            )
            .await?;
        if cfm[0] != 0 {
            return Err(ApError::Refused(cfm[0]));
        }
        let bcmc = cfm[3];
        if self.pmk.is_some() {
            let mut k = [0u8; sta::MM_KEY_ADD_LEN];
            let n = sta::mm_key_add(
                self.vif,
                STA_IDX_GROUP,
                false,
                &self.gtk.key,
                self.gtk.index,
                CIPHER_CCMP,
                &mut k,
            )
            .ok_or(ApError::Config)?;
            let mut out = [0u8; 4];
            self.sh
                .request(
                    m::MM_KEY_ADD_REQ,
                    task::MM,
                    &k[..n],
                    m::MM_KEY_ADD_CFM,
                    &mut out,
                )
                .await?;
            if out[0] != 0 {
                return Err(ApError::Refused(out[0]));
            }
        }
        self.sh.set_ap(Some((self.vif, bcmc)));
        self.net.set_link(true);
        log::info!(
            "aic: Soft-AP '{}' on channel {} ({})",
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

    /// Number of clients with an open port.
    #[must_use]
    pub fn authorized(&self) -> usize {
        self.clients.iter().filter(|c| c.open).count()
    }

    /// Serve clients until the dongle goes away.
    pub async fn run(&mut self) -> ApError {
        loop {
            let next_retry = self
                .clients
                .iter()
                .filter(|c| c.auth.is_some() && !c.open)
                .map(|c| c.m1_at + M1_RETRY)
                .min();
            let retry = async {
                match next_retry {
                    Some(at) => Timer::at(at).await,
                    None => core::future::pending().await,
                }
            };
            match select3(
                self.sh.mgmt_rx.receive(),
                self.sh.eapol_rx.receive(),
                async { embassy_futures::select::select(self.sh.ind.receive(), retry).await },
            )
            .await
            {
                Either3::First(f) => self.on_mgmt(&f).await,
                Either3::Second(e) => self.on_eapol(&e).await,
                Either3::Third(embassy_futures::select::Either::First(i)) => {
                    if i.id == m::SM_DISCONNECT_IND && self.sh.vif().is_none() {
                        self.clients.clear();
                        self.net.set_link(false);
                        return ApError::Gone;
                    }
                }
                Either3::Third(embassy_futures::select::Either::Second(())) => {
                    self.retry_m1().await;
                }
            }
        }
    }

    async fn send_mgmt(&self, frame: &[u8], sta_idx: u8, cfm: bool) {
        let mut out = [0u8; 640];
        let idx = cfm.then(|| self.sh.next_cfm_index());
        if let Some(n) = data::encode_mgmt_tx(frame, self.vif, sta_idx, idx, &mut out) {
            self.sh.send_raw(&out[..n]).await;
        }
    }

    async fn on_mgmt(&mut self, f: &[u8]) {
        let mut out = [0u8; 400];
        match ap::parse_mgmt(f) {
            MgmtIn::ProbeReq { sa, ssid } if ssid.is_empty() || ssid == self.ssid.as_bytes() => {
                if let Some(n) = ap::probe_response(&self.cfg(), &sa, &mut out) {
                    self.send_mgmt(&out[..n], STA_IDX_GROUP, false).await;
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
                if let Some(n) = ap::auth_response(&self.bssid, &sa, st, &mut out) {
                    self.send_mgmt(&out[..n], STA_IDX_GROUP, false).await;
                }
            }
            MgmtIn::AssocReq {
                sa,
                bssid,
                reassoc,
                ies,
            } if bssid == self.bssid => self.on_assoc(sa, reassoc, ies).await,
            MgmtIn::Leave { sa, bssid } if bssid == self.bssid => self.remove(sa).await,
            _ => {}
        }
    }

    fn rsne_ok(&self, ies: &[u8]) -> u16 {
        if self.pmk.is_none() {
            return status::SUCCESS;
        }
        match ap::find_ie(ies, 48) {
            None => status::INVALID_IE,
            Some(r) if !r.windows(4).any(|w| w == AKM_PSK) => status::INVALID_AKMP,
            Some(r) if !r.windows(4).any(|w| w == CCMP) => status::INVALID_IE,
            Some(_) => status::SUCCESS,
        }
    }

    async fn reply_assoc(&self, sa: [u8; 6], reassoc: bool, st: u16, aid: u16, sta_idx: u8) {
        let mut out = [0u8; 128];
        if let Some(n) = ap::assoc_response(&self.cfg(), &sa, reassoc, st, aid, &mut out) {
            self.send_mgmt(&out[..n], sta_idx, true).await;
        }
    }

    async fn on_assoc(&mut self, sa: [u8; 6], reassoc: bool, ies: &[u8]) {
        // A reconnecting client starts from scratch.
        self.remove(sa).await;
        let st = self.rsne_ok(ies);
        if st != status::SUCCESS {
            self.reply_assoc(sa, reassoc, st, 0, STA_IDX_GROUP).await;
            return;
        }
        if self.clients.is_full() {
            self.reply_assoc(sa, reassoc, status::AP_FULL, 0, STA_IDX_GROUP)
                .await;
            return;
        }
        let aid = (1..=u16::try_from(AP_MAX_CLIENTS).unwrap_or(1))
            .find(|a| !self.clients.iter().any(|c| c.aid == *a))
            .unwrap_or(1);
        let rates = ap::station_rates(ies);
        let mut p = [0u8; ap::ME_STA_ADD_LEN];
        let Some(n) = ap::me_sta_add(self.vif, &sa, &rates, aid, &mut p) else {
            return;
        };
        let mut cfm = [0u8; 4];
        let added = self
            .sh
            .request(
                m::ME_STA_ADD_REQ,
                task::ME,
                &p[..n],
                m::ME_STA_ADD_CFM,
                &mut cfm,
            )
            .await;
        if added.is_err() || cfm[1] != 0 {
            log::warn!(
                "aic: AP: ME_STA_ADD refused ({added:?}, status {})",
                cfm[1],
                added = Brief(&added)
            );
            self.reply_assoc(sa, reassoc, status::UNSPECIFIED, 0, STA_IDX_GROUP)
                .await;
            return;
        }
        let sta_idx = cfm[0];
        self.sh.set_ap_client(sa, Some(sta_idx));
        self.reply_assoc(sa, reassoc, status::SUCCESS, aid, sta_idx)
            .await;
        log::info!("aic: AP: {sa:02x?} associated (station {sta_idx}, AID {aid})");
        let mut client = Client {
            mac: sa,
            sta_idx,
            aid,
            auth: None,
            open: false,
            m1_sent: 0,
            m1_at: Instant::now(),
        };
        let Some(pmk) = self.pmk else {
            client.open = true;
            let _ = self.clients.push(client);
            self.open_port(sta_idx).await;
            return;
        };
        let anonce = self.nonce();
        client.auth = Some(Authenticator::new(
            pmk,
            self.bssid,
            sa,
            &RSNE_WPA2_PSK_CCMP,
            self.gtk.clone(),
            anonce,
        ));
        let _ = self.clients.push(client);
        // Let the association response leave first.
        let _ = embassy_time::with_timeout(Duration::from_millis(100), self.sh.tx_cfm.wait()).await;
        self.send_m1(sa).await;
    }

    async fn send_m1(&mut self, sa: [u8; 6]) {
        let bssid = self.bssid;
        let Some(c) = self.clients.iter_mut().find(|c| c.mac == sa) else {
            return;
        };
        let Some(auth) = c.auth.as_mut() else {
            return;
        };
        let mut m1 = Frame::new();
        if auth.start(&mut m1).is_err() {
            return;
        }
        c.m1_sent += 1;
        c.m1_at = Instant::now();
        let eth = eth_frame(sa, bssid, &m1);
        self.sh.send_eapol(&eth).await;
    }

    async fn retry_m1(&mut self) {
        let now = Instant::now();
        let due: Vec<([u8; 6], bool), AP_MAX_CLIENTS> = self
            .clients
            .iter()
            .filter(|c| c.auth.is_some() && !c.open && c.m1_at + M1_RETRY <= now)
            .map(|c| (c.mac, c.m1_sent >= M1_TRIES))
            .collect();
        for (mac, give_up) in due {
            if give_up {
                log::warn!("aic: AP: {mac:02x?} 4-way timeout");
                self.kick(mac, REASON_4WAY_TIMEOUT).await;
            } else {
                self.send_m1(mac).await;
            }
        }
    }

    async fn on_eapol(&mut self, eth: &[u8]) {
        let (Some(sa), Some(body)) = (eth.get(6..12), eth.get(14..)) else {
            return;
        };
        if eth.get(12..14) != Some(&ETHERTYPE_EAPOL[..]) {
            return;
        }
        let Ok(sa) = <[u8; 6]>::try_from(sa) else {
            return;
        };
        let bssid = self.bssid;
        let Some(c) = self.clients.iter_mut().find(|c| c.mac == sa) else {
            return;
        };
        let Some(auth) = c.auth.as_mut() else {
            return;
        };
        let mut out = Frame::new();
        match auth.on_eapol(body, &mut out) {
            Ok(AuthEvent::Send) => {
                let reply = eth_frame(sa, bssid, &out);
                self.sh.send_eapol(&reply).await;
            }
            Ok(AuthEvent::Completed { tk }) => {
                let sta_idx = c.sta_idx;
                c.open = true;
                let mut k = [0u8; sta::MM_KEY_ADD_LEN];
                if let Some(n) =
                    sta::mm_key_add(self.vif, sta_idx, true, &tk, 0, CIPHER_CCMP, &mut k)
                {
                    let _ = self
                        .sh
                        .request(
                            m::MM_KEY_ADD_REQ,
                            task::MM,
                            &k[..n],
                            m::MM_KEY_ADD_CFM,
                            &mut [0u8; 4],
                        )
                        .await;
                }
                self.open_port(sta_idx).await;
                log::info!("aic: AP: {sa:02x?} authorized");
            }
            Err(e) => {
                log::warn!("aic: AP: {sa:02x?} handshake failed: {e:?}", e = Brief(&e));
                self.kick(sa, REASON_UNSPECIFIED).await;
            }
        }
    }

    async fn open_port(&self, sta_idx: u8) {
        let p = sta::me_set_control_port(sta_idx, true);
        let _ = self
            .sh
            .request(
                m::ME_SET_CONTROL_PORT_REQ,
                task::ME,
                &p,
                m::ME_SET_CONTROL_PORT_CFM,
                &mut [0u8; 4],
            )
            .await;
    }

    /// Deauthenticate and forget a client.
    async fn kick(&mut self, mac: [u8; 6], reason: u16) {
        let mut out = [0u8; 32];
        let sta_idx = self
            .clients
            .iter()
            .find(|c| c.mac == mac)
            .map_or(STA_IDX_GROUP, |c| c.sta_idx);
        if let Some(n) = ap::deauth(&self.bssid, &mac, reason, &mut out) {
            self.send_mgmt(&out[..n], sta_idx, false).await;
        }
        self.remove(mac).await;
    }

    /// `ME_STA_DEL` and drop the client (no-op when unknown).
    async fn remove(&mut self, mac: [u8; 6]) {
        let Some(pos) = self.clients.iter().position(|c| c.mac == mac) else {
            return;
        };
        let c = self.clients.swap_remove(pos);
        self.sh.set_ap_client(mac, None);
        let p = ap::me_sta_del(c.sta_idx);
        let _ = self
            .sh
            .request(
                m::ME_STA_DEL_REQ,
                task::ME,
                &p,
                m::ME_STA_DEL_CFM,
                &mut [0u8; 4],
            )
            .await;
        log::info!("aic: AP: {mac:02x?} left");
    }
}

fn eth_frame(da: [u8; 6], sa: [u8; 6], body: &[u8]) -> Vec<u8, 512> {
    let mut v = Vec::new();
    let _ = v.extend_from_slice(&da);
    let _ = v.extend_from_slice(&sa);
    let _ = v.extend_from_slice(&ETHERTYPE_EAPOL);
    let _ = v.extend_from_slice(body);
    v
}
