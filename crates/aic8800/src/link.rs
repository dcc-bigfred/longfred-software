//! [`Dongle`] over the dongle's message endpoints (`aic8800_fdrv`
//! `aicwf_set_cmd_tx` / `aicwf_usb_bus_txmsg`): commands go to the second
//! bulk-OUT endpoint (message EP, ZLP after a full packet), confirmations and
//! indications come from the second bulk-IN endpoint. Messages that are not
//! the awaited confirmation are handed to an [`IndicationSink`].

use crate::dongle::Dongle;
use crate::frame::{CMD_BUF_MAX, RxPacket, RxSplit, encode_cmd};

/// Raw USB message pipes (implemented by the USB1 host driver).
#[allow(async_fn_in_trait)]
pub trait MsgPipes {
    type Error: core::fmt::Debug;
    /// One bulk-OUT transfer on the message endpoint (driver adds the ZLP).
    async fn send(&mut self, frame: &[u8]) -> Result<(), Self::Error>;
    /// One bulk-IN transfer from the message endpoint; returns its length.
    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error>;
}

/// Receives every firmware message that is not the awaited confirmation
/// (scan results, connect/disconnect, TX credits, …).
pub trait IndicationSink {
    fn indication(&mut self, id: u16, params: &[u8]);
}

/// Largest bulk-IN message transfer accepted (an `SM_CONNECT_IND` is 852 B).
pub const RX_BUF: usize = 2048;

/// Message link: commands out, confirmations matched by id.
pub struct MsgLink<P, S> {
    pub pipes: P,
    pub sink: S,
    rx: [u8; RX_BUF],
}

/// Link failure.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkError<E> {
    Pipe(E),
    /// Command larger than the dongle's command buffer.
    TooLarge,
    /// Confirmation larger than the caller's buffer.
    Overflow,
}

impl<P: MsgPipes, S: IndicationSink> MsgLink<P, S> {
    pub const fn new(pipes: P, sink: S) -> Self {
        Self {
            pipes,
            sink,
            rx: [0; RX_BUF],
        }
    }

    /// Read transfers until `cfm` arrives; everything else goes to the sink.
    /// The caller bounds the wait (driver: 4000 ms).
    pub async fn wait_for(
        &mut self,
        cfm: u16,
        out: &mut [u8],
    ) -> Result<usize, LinkError<P::Error>> {
        loop {
            let n = self
                .pipes
                .recv(&mut self.rx)
                .await
                .map_err(LinkError::Pipe)?;
            let mut found = None;
            for pkt in RxSplit::new(&self.rx[..n.min(RX_BUF)]) {
                if let RxPacket::Msg(m) = pkt {
                    if found.is_none() && m.id == cfm {
                        let dst = out.get_mut(..m.params.len()).ok_or(LinkError::Overflow)?;
                        dst.copy_from_slice(m.params);
                        found = Some(m.params.len());
                    } else {
                        self.sink.indication(m.id, m.params);
                    }
                }
            }
            if let Some(len) = found {
                return Ok(len);
            }
        }
    }
}

impl<P: MsgPipes, S: IndicationSink> Dongle for MsgLink<P, S> {
    type Error = LinkError<P::Error>;

    async fn request(
        &mut self,
        id: u16,
        dest: u16,
        params: &[u8],
        cfm: u16,
        out: &mut [u8],
    ) -> Result<usize, Self::Error> {
        let mut frame = [0u8; CMD_BUF_MAX];
        let n = encode_cmd(id, dest, params, &mut frame).ok_or(LinkError::TooLarge)?;
        self.pipes
            .send(&frame[..n])
            .await
            .map_err(LinkError::Pipe)?;
        self.wait_for(cfm, out).await
    }
}
