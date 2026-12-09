//! Client of the `BigFred` handset API: registers the handset when the domain asks
//! for it, and reports its status in between. One task, so one socket.

use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use log::{info, warn};
use longfred_proto::bigfred::handset_api::{
    self, BatteryReport, Charge, HandsetRef, PAIR_WITH_CODE_PATH, PairingAnswer, REGISTER_PATH,
    REPORT_PATH, Report, ReportAnswer,
};
use longfred_proto::caps::Probe;
use longfred_proto::persist::{MAX_BIGFRED_LOGIN_LEN, MAX_BIGFRED_PIN_LEN};

use super::http::{self, Target};
use super::report::{ReportSchedule, ReportSession};
use super::{CONN, ConnState, DEVICE, SERVER, STA_NET, ServerEndpoint, WIFI_HOSTNAME, WIFI_LINK};
use crate::domain::registration::{PairingCode, Proof};
use crate::power::charger::{CHARGER, ChargeStat};
use crate::power::state::BATTERY;

const TCP_BUF: usize = 1024;
/// Holds the JSON body of the request, then the whole response.
const HTTP_BUF: usize = 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

/// Pair this handset. `login` and `pin` are empty when `proof` is a code.
#[derive(Clone, Debug)]
pub struct PairingRequest {
    pub endpoint: ServerEndpoint,
    pub proof: Proof,
    pub login: heapless::String<MAX_BIGFRED_LOGIN_LEN>,
    pub pin: heapless::String<MAX_BIGFRED_PIN_LEN>,
    pub code: PairingCode,
    /// For the reports that follow.
    pub dhcp: bool,
}

#[derive(Clone, Debug)]
pub struct PairingResult {
    pub endpoint: ServerEndpoint,
    pub proof: Proof,
    /// The code the request carried, to be saved when it worked.
    pub code: PairingCode,
    pub answer: PairingAnswer,
}

pub static PAIRING_CTRL: Channel<CriticalSectionRawMutex, PairingRequest, 1> = Channel::new();
pub static PAIRING_RESULT: Channel<CriticalSectionRawMutex, PairingResult, 1> = Channel::new();

struct Client {
    stack: Stack<'static>,
    rx: &'static mut [u8; TCP_BUF],
    tx: &'static mut [u8; TCP_BUF],
    buf: &'static mut [u8; HTTP_BUF],
}

impl Client {
    /// POST the first `body_len` bytes of `buf`; the response replaces them.
    async fn post(
        &mut self,
        ep: ServerEndpoint,
        path: &str,
        token: Option<&str>,
        body_len: usize,
    ) -> Option<&[u8]> {
        let Probe::HttpGet { port, .. } = ep.protocol.probe() else {
            return None;
        };
        let mut head = heapless::String::<256>::new();
        core::fmt::write(
            &mut head,
            format_args!(
                "POST {path} HTTP/1.1\r\nHost: bigfred\r\nContent-Type: application/json\r\n\
                 Content-Length: {body_len}\r\nConnection: close\r\n"
            ),
        )
        .ok()?;
        if let Some(token) = token {
            core::fmt::write(&mut head, format_args!("Authorization: Bearer {token}\r\n")).ok()?;
        }
        head.push_str("\r\n").ok()?;
        let to = Target {
            ip: ep.ip,
            port,
            timeout: TIMEOUT,
        };
        let n = http::exchange(self.stack, to, &head, self.buf, body_len, self.rx, self.tx).await?;
        self.buf.get(..n)
    }

    async fn pair(&mut self, req: &PairingRequest) -> PairingAnswer {
        let uuid = device_uuid();
        let who = HandsetRef {
            uuid: uuid.as_str(),
            port: req.endpoint.port,
        };
        let (path, body) = match req.proof {
            Proof::Account => (
                REGISTER_PATH,
                handset_api::encode_register(self.buf, who, &req.login, &req.pin),
            ),
            Proof::SavedCode | Proof::TypedCode => (
                PAIR_WITH_CODE_PATH,
                handset_api::encode_pair(self.buf, who, &req.code),
            ),
        };
        let Some(len) = body else {
            warn!("handset api: request does not fit");
            return PairingAnswer::Failed;
        };
        match self.post(req.endpoint, path, None, len).await {
            Some(response) => handset_api::pairing_answer(response),
            None => PairingAnswer::Failed,
        }
    }

    async fn report(&mut self, session: &ReportSession) -> ReportAnswer {
        let Some(len) = encode_status(self.buf, session) else {
            warn!("handset api: report does not fit");
            return ReportAnswer::Failed;
        };
        let token = Some(session.token.as_str());
        match self.post(session.endpoint, REPORT_PATH, token, len).await {
            Some(response) => handset_api::report_answer(response),
            None => ReportAnswer::Failed,
        }
    }
}

fn device_uuid() -> heapless::String<{ longfred_proto::persist::UUID_TEXT_LEN }> {
    DEVICE.try_get().unwrap_or_default().uuid.to_text()
}

fn encode_status(buf: &mut [u8], session: &ReportSession) -> Option<usize> {
    let device = DEVICE.try_get().unwrap_or_default();
    let uuid = device.uuid.to_text();
    let hostname = WIFI_HOSTNAME.try_get().unwrap_or_default();
    let link = WIFI_LINK.try_get().flatten();
    let charge = CHARGER.try_get().flatten().map(|c| match c.charge {
        ChargeStat::NotCharging => Charge::Idle,
        ChargeStat::PreCharge => Charge::Pre,
        ChargeStat::FastCharge => Charge::Fast,
        ChargeStat::Done => Charge::Done,
    });
    let report = Report {
        hostname: hostname.as_str(),
        name: device.name.as_str(),
        variant: crate::board::platform::variant().id,
        firmware: crate::ui::i18n::FW_VERSION,
        battery: BATTERY.try_get().flatten().map(|b| BatteryReport {
            percent: b.percent,
            millivolts: b.millivolts,
            usb_power: b.charging,
            charge,
        }),
        link: link.as_ref(),
        net: STA_NET.try_get().flatten(),
        dhcp: session.dhcp,
    };
    let who = HandsetRef {
        uuid: uuid.as_str(),
        port: session.endpoint.port,
    };
    handset_api::encode_report(buf, who, &report)
}

/// The connection that was registered is still the one in use.
fn is_live(ep: ServerEndpoint) -> bool {
    !crate::link::current().is_loconet()
        && CONN.try_get() == Some(ConnState::Connected)
        && SERVER.try_get().flatten() == Some(ep)
}

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

#[embassy_executor::task]
pub async fn task(stack: Stack<'static>) {
    static RX: static_cell::ConstStaticCell<[u8; TCP_BUF]> =
        static_cell::ConstStaticCell::new([0; TCP_BUF]);
    static TX: static_cell::ConstStaticCell<[u8; TCP_BUF]> =
        static_cell::ConstStaticCell::new([0; TCP_BUF]);
    static BUF: static_cell::ConstStaticCell<[u8; HTTP_BUF]> =
        static_cell::ConstStaticCell::new([0; HTTP_BUF]);
    let mut client = Client {
        stack,
        rx: RX.take(),
        tx: TX.take(),
        buf: BUF.take(),
    };
    let requests = PAIRING_CTRL.receiver();
    let mut reports = ReportSchedule::new();

    loop {
        let next_report = async {
            match reports.due_ms() {
                Some(t) => Timer::at(Instant::from_millis(t)).await,
                None => core::future::pending().await,
            }
        };
        if let Either::First(req) = select(requests.receive(), next_report).await {
            let answer = client.pair(&req).await;
            match &answer {
                PairingAnswer::Paired { token, created } => {
                    info!("handset api: paired, new={}", created);
                    reports.start(
                        ReportSession {
                            endpoint: req.endpoint,
                            token: token.clone(),
                            dhcp: req.dhcp,
                        },
                        *created,
                        now_ms(),
                    );
                }
                _ => warn!("handset api: pairing failed"),
            }
            PAIRING_RESULT
                .send(PairingResult {
                    endpoint: req.endpoint,
                    proof: req.proof,
                    code: req.code,
                    answer,
                })
                .await;
            continue;
        }
        let Some(session) = reports.session().filter(|s| is_live(s.endpoint)).cloned() else {
            reports.stop();
            continue;
        };
        // Pairing decides whether the handset can drive, so it goes first: the
        // report is dropped with its socket and sent again afterwards.
        if let Either::First(answer) =
            select(client.report(&session), requests.ready_to_receive()).await
        {
            reports.answered(answer, now_ms());
        }
    }
}
