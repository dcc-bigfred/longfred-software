//! LocoNet UART on LPC55S69 (plan v1b §6.11, 006 §3.3): TX on `FC2` (`PIO1_25`,
//! inverted for the open-collector Q8), RX on `FC7` (`PIO0_20`), line level read
//! through the GPIO PIN register for cable detection.
//!
//! The `FC7` interrupt wakes the session when the RX FIFO gets a byte. The byte
//! stays in the hardware FIFO until it is returned, so [`LnUart::read_byte`] is
//! cancel-safe (the async DMA read of `embassy-nxp` is not). 16 666 baud =
//! 600 µs per byte, and the FIFO holds 16 of them.

use core::future::poll_fn;
use core::task::Poll;

use embassy_nxp::interrupt::typelevel::{self, Binding, Handler, Interrupt};
use embassy_nxp::pac;
use embassy_nxp::pac::iocon::vals::{PioDigimode, PioFunc, PioMode};
use embassy_nxp::pac::usart::vals::Txbrken;
use embassy_nxp::peripherals::{PIO0_20, PIO0_27, PIO1_25, USART2, USART7};
use embassy_nxp::usart::{Config, UsartRx, UsartTx};
use embassy_nxp::{Blocking, Peri};
use embassy_sync::waitqueue::AtomicWaker;
use embassy_time::{Duration, Timer};
use longfred_app::loconet::LnUart;
use longfred_proto::loconet::{BAUD, BIT_TIME_US, BREAK_BITS};

use super::pins;

/// The session waiting for a byte.
static RX_WAKER: AtomicWaker = AtomicWaker::new();

/// `FC7` interrupt: the RX FIFO is not empty. It stays pending until the byte is
/// read, so it is switched off here and on again by the next wait.
pub struct InterruptHandler;

#[allow(unsafe_code)]
impl Handler<typelevel::FLEXCOMM7> for InterruptHandler {
    unsafe fn on_interrupt() {
        pac::USART7.fifointenclr().write(|w| w.set_rxlvl(true));
        RX_WAKER.wake();
    }
}

/// LocoNet bus UART.
pub struct LpcLnUart {
    tx: UsartTx<'static, Blocking>,
    _rx: UsartRx<'static, Blocking>,
}

impl LpcLnUart {
    /// Configure `FC2` (TX, inverted) and `FC7` (RX) at 16 666 baud 8N1.
    ///
    /// The `nxp-pac` pin metadata lacks `PIO1_25` as `FC2_TXD` (it is function 1 in
    /// the `LPC55S6x` datasheet, table 3; plan 006 §3.3). The USART is therefore
    /// brought up on the free pin `PIO0_27` (`FC2_TXD` in the metadata) and IOCON
    /// then routes `FC2_TXD` to `PIO1_25` and returns `PIO0_27` to a pulled-down GPIO.
    /// TXPOL is already set at that point, so pin 77 goes from Z (Q8 held off by
    /// R78) straight to the inverted idle level (low): no pulse on the bus (§6.11).
    /// [DO WERYFIKACJI oscyloskopem, L1.]
    ///
    /// `_tx_pin` is taken only to keep `PIO1_25` away from any other driver.
    #[must_use]
    pub fn new(
        usart2: Peri<'static, USART2>,
        _tx_pin: Peri<'static, PIO1_25>,
        scratch_tx: Peri<'static, PIO0_27>,
        usart7: Peri<'static, USART7>,
        rx_pin: Peri<'static, PIO0_20>,
        _irq: impl Binding<typelevel::FLEXCOMM7, InterruptHandler>,
    ) -> Self {
        let mut tx_cfg = Config::default();
        tx_cfg.baudrate = BAUD;
        tx_cfg.invert_tx = true;
        let mut rx_cfg = Config::default();
        rx_cfg.baudrate = BAUD;
        let tx = UsartTx::new_blocking(usart2, scratch_tx, tx_cfg);
        pac::IOCON.pio1(25).modify(|w| {
            w.set_mode(PioMode::Inactive);
            w.set_digimode(PioDigimode::Digital);
            w.set_func(PioFunc::Alt1);
        });
        pac::IOCON.pio0(27).modify(|w| {
            w.set_func(PioFunc::Alt0);
            w.set_mode(PioMode::PullDown);
        });
        let rx = UsartRx::new_blocking(usart7, rx_pin, rx_cfg);
        // The driver leaves the error interrupt on; the handler would not clear it.
        pac::USART7.fifointenclr().write(|w| w.set_rxerr(true));
        pac::USART7.fifotrig().modify(|w| {
            w.set_rxlvl(0);
            w.set_rxlvlena(true);
        });
        typelevel::FLEXCOMM7::unpend();
        // SAFETY: the handler is bound (`_irq`) and only wakes `RX_WAKER`.
        #[allow(unsafe_code)]
        unsafe {
            typelevel::FLEXCOMM7::enable();
        }
        Self { tx, _rx: rx }
    }

    /// Next byte of the RX FIFO.
    fn take_byte() -> Option<u8> {
        let st = pac::USART7.fifostat().read();
        if st.rxerr() {
            // Overrun: clear and continue; the framer resynchronises.
            pac::USART7.fifostat().write(|w| w.set_rxerr(true));
        }
        // Framing errors still deliver the byte: the LocoNet framer drops
        // the broken message (checksum / resync on the next opcode).
        st.rxnotempty()
            .then(|| (pac::USART7.fiford().read().rxdata() & 0xFF) as u8)
    }
}

impl LnUart for LpcLnUart {
    async fn read_byte(&mut self) -> u8 {
        poll_fn(|cx| {
            if let Some(b) = Self::take_byte() {
                return Poll::Ready(b);
            }
            RX_WAKER.register(cx.waker());
            pac::USART7.fifointenset().write(|w| w.set_rxlvl(true));
            // A byte may have come before the interrupt was on.
            Self::take_byte().map_or(Poll::Pending, Poll::Ready)
        })
        .await
    }

    fn clear_rx(&mut self) {
        while Self::take_byte().is_some() {}
    }

    async fn write_byte(&mut self, b: u8) {
        if self.tx.blocking_write(&[b]).is_err() {
            log::warn!("loconet: tx error");
        }
    }

    async fn send_break(&mut self) {
        pac::USART2
            .ctl()
            .modify(|w| w.set_txbrken(Txbrken::Continous));
        Timer::after(Duration::from_micros(u64::from(BREAK_BITS * BIT_TIME_US))).await;
        pac::USART2.ctl().modify(|w| w.set_txbrken(Txbrken::Normal));
    }

    fn line_high(&mut self) -> bool {
        pac::GPIO.pin(pins::LN_RX_PORT).read().port() & (1 << pins::LN_RX_BIT) != 0
    }
}
