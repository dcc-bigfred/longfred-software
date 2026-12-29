//! AIC8800DC/DW on the expansion port (plan v1b §9.3, W1–W7; cecha
//! `wifi-aic8800`): bring-up from the `LFAB` files, interface, then the
//! runtime I/O loops — message endpoint → [`SHARED`], data endpoint → reorder
//! → [`NET`] / EAPOL, commands and frames out. The station / Soft-AP logic
//! runs in the Wi-Fi tasks ([`super::wifi`]).
//!
//! [DO WERYFIKACJI na płytce z TX1U: całość.]

use core::cell::RefCell;
use longfred_app::brief::Brief;

use embassy_futures::select::{Either, select, select4};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use longfred_80211::stages::Stages;
use longfred_aic8800::dw::{self, Variant};
use longfred_aic8800::link::{IndicationSink, MsgLink, MsgPipes};
use longfred_aic8800::reorder::{self, Timer as ReorderTimer};
use longfred_aic8800::runtime::Shared;
use longfred_aic8800::rx_path::{RxPath, Timers};
use longfred_aic8800::sta;
use longfred_aic8800::usb_enum::{self, Function};
use longfred_app::storage::ab::NorFlash;
use longfred_app::usb_port::{BringUp, PortDemand};

use super::dongle::{ADDRESS, LfabFiles, Mode, NET};
use super::usb1_host::{EpType, Pipe, Usb1Host, UsbError};

/// Frames held for 802.11 reordering.
const REORDER_POOL: usize = 8;
/// Bulk-IN transfer size (`AICWF_USB_MAX_PKT_SIZE`).
const RX_TRANSFER: usize = 2048;
/// `RWNX_80211_CMD_TIMEOUT_MS`.
const CMD_TIMEOUT: Duration = Duration::from_secs(4);

/// 802.11 reorder pool (12 KiB): static, not in the task future.
// Const-initialised (zeros, in `.bss`): `StaticCell::init_with` built the
// 12.7 KiB value in the dongle task's stack frame first.
static RX_PATH: static_cell::ConstStaticCell<RxPath<REORDER_POOL>> =
    static_cell::ConstStaticCell::new(RxPath::new());
/// Request / indication routing shared with the station.
pub static SHARED: Shared = Shared::new();

/// Message pipes for [`MsgLink`] (falls back to the data pipes when the
/// dongle has no separate message endpoints).
pub struct HostMsgPipes<'a> {
    out: &'a mut Pipe,
    inp: &'a mut Pipe,
}

impl MsgPipes for HostMsgPipes<'_> {
    type Error = UsbError;

    async fn send(&mut self, frame: &[u8]) -> Result<(), UsbError> {
        self.out.bulk_out(frame, true).await
    }

    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, UsbError> {
        self.inp.bulk_in(buf).await
    }
}

/// Bring-up indications are only logged.
pub struct LogSink;

impl IndicationSink for LogSink {
    fn indication(&mut self, id: u16, params: &[u8]) {
        log::debug!("aic: indication {id:#06x} ({} B)", params.len());
    }
}

/// Endpoints of an enumerated Wi-Fi dongle (`msg_*` = `None` when messages
/// share the data endpoints).
pub struct WlanPipes {
    pub data_in: Pipe,
    pub data_out: Pipe,
    pub msg_in: Option<Pipe>,
    pub msg_out: Option<Pipe>,
}

fn open_wlan_pipes(host: &mut Usb1Host, f: &Function) -> Option<WlanPipes> {
    let Function::Wlan {
        data_in,
        data_out,
        msg_in,
        msg_out,
        ..
    } = *f
    else {
        return None;
    };
    let open = |host: &mut Usb1Host, ep: usb_enum::BulkEp, len: usize| {
        host.pipe(ADDRESS, ep.address & 0x0F, EpType::Bulk, ep.max_packet, len)
    };
    let separate_in = msg_in.filter(|m| m.address != data_in.address);
    let separate_out = msg_out.filter(|m| m.address != data_out.address);
    Some(WlanPipes {
        data_in: open(host, data_in, RX_TRANSFER)?,
        data_out: open(host, data_out, 2048)?,
        msg_in: match separate_in {
            Some(ep) => Some(open(host, ep, RX_TRANSFER)?),
            None => None,
        },
        msg_out: match separate_out {
            Some(ep) => Some(open(host, ep, 1536)?),
            None => None,
        },
    })
}

/// A dongle that is up: pipes, interface, MAC.
pub struct Up {
    pipes: WlanPipes,
    vif: u8,
    mac: [u8; 6],
}

/// Bring-up of an AIC8800DC/DW (WLAN function) and its interface.
///
/// # Errors
/// The [`BringUp`] outcome for the port policy (no firmware, failure).
pub async fn bring_up<F: NorFlash>(
    host: &mut Usb1Host,
    f: &Function,
    flash: &mut F,
    pid: u16,
    mode: Mode,
) -> Result<Up, BringUp> {
    let iface = match mode {
        Mode::Station => sta::MM_STA,
        Mode::AccessPoint => sta::MM_AP,
    };
    // Stage times of the bring-up (review S5); `dw::bring_up` logs its own
    // steps.
    let mut st = Stages::new();
    let mut files = LfabFiles::open(&mut *flash, longfred_app::usbcfg::blob::BLOB_BASE).await;
    if !files.present() {
        return Err(BringUp::NoFirmware);
    }
    let open_ms = st.lap();
    let Some(mut p) = open_wlan_pipes(host, f) else {
        return Err(BringUp::Failed);
    };
    let pipes = HostMsgPipes {
        out: p.msg_out.as_mut().unwrap_or(&mut p.data_out),
        inp: p.msg_in.as_mut().unwrap_or(&mut p.data_in),
    };
    let mut link = MsgLink::new(pipes, LogSink);
    let variant = if pid == 0x88DC {
        Variant::Dc
    } else {
        Variant::Dw
    };
    match with_timeout(
        Duration::from_secs(30),
        dw::bring_up(&mut link, &mut files, variant),
    )
    .await
    {
        Ok(Ok(info)) => {
            let dw_ms = st.lap();
            let (u2_bytes, u2_ms) = files.io();
            log::info!(
                "aic: bring-up {} ms (container {} ms, patch+calibration {} ms; \
                 U2 {} B in {} ms)",
                st.total(),
                open_ms,
                dw_ms,
                u2_bytes,
                u2_ms
            );
            log::info!(
                "aic: chip {:#x}/{} fw {} mac {:02x?}",
                info.chip_id,
                info.sub_id,
                info.fw_version.as_str(),
                info.mac
            );
            match with_timeout(CMD_TIMEOUT, sta::open_iface(&mut link, &info.mac, iface)).await {
                Ok(Ok(vif)) => {
                    log::info!("aic: interface {vif} (type {iface})");
                    Ok(Up {
                        pipes: p,
                        vif,
                        mac: info.mac,
                    })
                }
                other => {
                    log::error!("aic: open_sta failed: {other:?}", other = Brief(&other));
                    Err(BringUp::Failed)
                }
            }
        }
        Ok(Err(e)) => {
            log::error!("aic: bring-up failed: {e:?}", e = Brief(&e));
            Err(BringUp::Failed)
        }
        Err(_) => Err(BringUp::Failed),
    }
}

/// Per-task AIC state (the reorder pool lives in a static).
pub struct AicRuntime {
    rx: &'static mut RxPath<REORDER_POOL>,
}

impl AicRuntime {
    /// Call once (dongle task start): takes the static reorder pool.
    #[must_use]
    pub fn init() -> Self {
        Self { rx: RX_PATH.take() }
    }

    /// Runtime until the dongle goes away or Wi-Fi is no longer wanted.
    pub async fn run_session(
        &mut self,
        host: &Usb1Host,
        up: Up,
        wanted: &mut impl FnMut() -> PortDemand,
    ) {
        NET.set_mac(up.mac);
        SHARED.set_ready(Some((up.vif, up.mac))).await;
        serve(host, up.pipes, self.rx, wanted).await;
        SHARED.set_ready(None).await;
        NET.set_link(false);
    }
}

fn arm(deadlines: &mut [Option<Instant>; 8], timers: &Timers) {
    for (d, t) in deadlines.iter_mut().zip(timers) {
        match t {
            Some(ReorderTimer::Start) if d.is_none() => {
                *d = Some(Instant::now() + Duration::from_millis(reorder::TIMEOUT_MS));
            }
            Some(ReorderTimer::Stop) => *d = None,
            _ => {}
        }
    }
}

/// Runtime I/O until the dongle goes away, a pipe fails or Wi-Fi is no
/// longer wanted.
async fn serve(
    host: &Usb1Host,
    pipes: WlanPipes,
    rx: &mut RxPath<REORDER_POOL>,
    wanted: &mut impl FnMut() -> PortDemand,
) {
    let WlanPipes {
        mut data_in,
        mut data_out,
        mut msg_in,
        mut msg_out,
    } = pipes;
    rx.reset();
    let rx = RefCell::new(rx);
    let deadlines = RefCell::new([None::<Instant>; 8]);
    let rearm: Signal<NoopRawMutex, ()> = Signal::new();

    let watch = async {
        while host.connected() && wanted().keep() {
            Timer::after(Duration::from_millis(200)).await;
        }
        log::info!("dongle: runtime stops (detached, not wanted or battery low)");
    };
    let messages = async {
        let Some(inp) = msg_in.as_mut() else {
            return core::future::pending::<()>().await;
        };
        let mut buf = [0u8; RX_TRANSFER];
        loop {
            match inp.bulk_in(&mut buf).await {
                Ok(n) => SHARED.on_msg_transfer(&buf[..n]).await,
                Err(e) => {
                    log::warn!("dongle: message pipe {e:?}", e = Brief(&e));
                    return;
                }
            }
        }
    };
    let data = async {
        let mut buf = [0u8; RX_TRANSFER];
        loop {
            match data_in.bulk_in(&mut buf).await {
                Ok(n) => {
                    let t = rx
                        .borrow_mut()
                        .on_transfer(&buf[..n], &mut SHARED.data_sink(&NET));
                    arm(&mut deadlines.borrow_mut(), &t);
                    rearm.signal(());
                }
                Err(e) => {
                    log::warn!("dongle: data pipe {e:?}", e = Brief(&e));
                    return;
                }
            }
        }
    };
    let reorder = async {
        loop {
            let next = deadlines.borrow().iter().flatten().min().copied();
            match next {
                Some(at) => {
                    if let Either::First(()) = select(Timer::at(at), rearm.wait()).await {
                        let now = Instant::now();
                        let mut sink = SHARED.data_sink(&NET);
                        for tid in 0..8u8 {
                            let due =
                                deadlines.borrow()[usize::from(tid)].is_some_and(|d| d <= now);
                            if due {
                                deadlines.borrow_mut()[usize::from(tid)] = None;
                                let t = rx.borrow_mut().on_timeout(tid, &mut sink);
                                let mut all: Timers = [None; 8];
                                all[usize::from(tid)] = Some(t);
                                arm(&mut deadlines.borrow_mut(), &all);
                            }
                        }
                    }
                }
                None => rearm.wait().await,
            }
        }
    };
    let out = async {
        let mut frame = [0u8; 1600];
        loop {
            let r = match select(SHARED.next_cmd(), SHARED.next_data_tx(&NET, &mut frame)).await {
                Either::First(cmd) => match msg_out.as_mut() {
                    Some(p) => p.bulk_out(&cmd, true).await,
                    None => data_out.bulk_out(&cmd, true).await,
                },
                // [DO WERYFIKACJI: ZLP on the data endpoint as on messages.]
                Either::Second(n) => data_out.bulk_out(&frame[..n], true).await,
            };
            if let Err(e) = r {
                log::warn!("dongle: OUT pipe {e:?}", e = Brief(&e));
                return;
            }
        }
    };
    let _ = select4(watch, messages, select(data, reorder), out).await;
}
