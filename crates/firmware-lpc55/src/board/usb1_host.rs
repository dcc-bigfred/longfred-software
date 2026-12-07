//! USB1 high-speed host (IP3516HS) of the LPC55S69 for the Wi-Fi dongle
//! (plan v1b §9.2, W1). One device, no hub, control and bulk transfers on
//! the ATL list only.
//!
//! Follows the NXP `MCUXpresso` SDK host driver `usb_host_ip3516hs.c`
//! (BSD-3-Clause) and the clock/PHY set-up of `fsl_clock.c` /
//! `usb_phy.c`: PHY PLL from the 16 MHz crystal (×30), `ENUTMILEVEL2/3`,
//! PHY calibration `D_CAL 5, TXCAL45DP/DM 10` (`LPCXpresso55S69` board
//! values), controller reset, ATL PTD base, data payload base, `ATL_EN`,
//! port power.
//!
//! **PTD** (4 words, list 512-byte aligned): word 0 `V`, `MaxPacketLength`
//! (16..26), `Mult` (28..29); word 1 `EP` (0..3), device address (4..10),
//! `RL` (12..15); word 2 byte count (0..14), `I` (15), buffer address low
//! 16 bits (16..31, the high half is `DATAPAYLOAD`); word 3 transferred
//! (0..14), token (15..16: OUT 0, IN 1, SETUP 2), endpoint type (17..18),
//! `NakCnt` (19..22), `Cerr` (23..24), `DT` (25), `P` (26), `SC` (27), `X`
//! (28), `B` (29), `H` (30), `A` (31). `RL = NakCnt = 0`: the controller
//! retries NAKs forever (a bulk IN simply waits for data).
//!
//! Memory: PTD list and all buffers in the first 15 KiB of USB SRAM
//! (`0x4010_0000`); the last 1 KiB belongs to the USB0 device driver.
//!
//! [DO WERYFIKACJI na płytce, W1: całość — enumeracja TX1U, transfery
//! bulk, reset portu, odłączenie.]

#![allow(unsafe_code)]
// Addresses are 32-bit on this MCU (`usize` == `u32`).
#![allow(clippy::cast_possible_truncation)]

use core::future::poll_fn;
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::Poll;

use embassy_nxp::Peri;
use embassy_nxp::interrupt::typelevel::{self, Binding, Handler, Interrupt};
use embassy_nxp::pac;
use embassy_nxp::peripherals::USBHSD;
use embassy_sync::waitqueue::AtomicWaker;
use embassy_time::{Duration, Timer};

/// PTDs in the ATL list (we use one per pipe).
pub const PTD_COUNT: usize = 8;
const RAM_BASE: usize = 0x4010_0000;
const PTD_BASE: usize = RAM_BASE;
/// First data buffer (after the 512-byte PTD block).
const BUF_BASE: usize = RAM_BASE + 0x200;
/// End of the host's share of USB SRAM.
const BUF_END: usize = RAM_BASE + 0x3C00;

const USBCMD_RS: u32 = 1 << 0;
const USBCMD_HCRESET: u32 = 1 << 1;
const USBCMD_ATL_EN: u32 = 1 << 8;
const USBSTS_PCD: u32 = 1 << 2;
const USBSTS_ATL: u32 = 1 << 16;
const HCSPARAMS_PPC: u32 = 1 << 4;
const PORTSC_CCS: u32 = 1 << 0;
const PORTSC_CSC: u32 = 1 << 1;
const PORTSC_PED: u32 = 1 << 2;
const PORTSC_PEDC: u32 = 1 << 3;
const PORTSC_OCA: u32 = 1 << 4;
const PORTSC_OCC: u32 = 1 << 5;
const PORTSC_PR: u32 = 1 << 8;
const PORTSC_PP: u32 = 1 << 12;
const PORTSC_PSPD_SHIFT: u32 = 20;
/// Write-one-to-clear port status bits.
const PORTSC_WIC: u32 = PORTSC_CSC | PORTSC_PEDC | PORTSC_OCC;

const W3_A: u32 = 1 << 31;
const W3_H: u32 = 1 << 30;
const W3_B: u32 = 1 << 29;
const W3_X: u32 = 1 << 28;
const W3_DT: u32 = 1 << 25;

/// Token of a PTD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Token {
    Out = 0,
    In = 1,
    Setup = 2,
}

/// Endpoint type (`USB_ENDPOINT_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum EpType {
    Control = 0,
    Bulk = 2,
    Interrupt = 3,
}

/// Port speed after reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Low,
    Full,
    High,
}

/// Transfer failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbError {
    /// Endpoint halted (STALL).
    Stall,
    /// Babble / transaction error.
    Transfer,
    /// Buffer of the pipe too small.
    TooLarge,
    /// Device gone.
    Detached,
}

static DONE: AtomicU32 = AtomicU32::new(0);
static PTD_WAKERS: [AtomicWaker; PTD_COUNT] = [const { AtomicWaker::new() }; PTD_COUNT];
static PORT_WAKER: AtomicWaker = AtomicWaker::new();

/// USB1 interrupt.
pub struct InterruptHandler;

impl Handler<typelevel::USB1> for InterruptHandler {
    unsafe fn on_interrupt() {
        let r = pac::USBHSH;
        let st = r.usbsts().read().0 & r.usbintr().read().0;
        r.usbsts().write_value(pac::usbhsh::regs::Usbsts(st));
        if st & USBSTS_ATL != 0 {
            let done = r.atlptdd().read().0;
            r.atlptdd().write_value(pac::usbhsh::regs::Atlptdd(done));
            DONE.fetch_or(done, Ordering::AcqRel);
            for (i, w) in PTD_WAKERS.iter().enumerate() {
                if done & (1 << i) != 0 {
                    w.wake();
                }
            }
        }
        if st & USBSTS_PCD != 0 {
            PORT_WAKER.wake();
        }
    }
}

fn ptd_word(index: usize, word: usize) -> *mut u32 {
    (PTD_BASE + index * 16 + word * 4) as *mut u32
}

fn ptd_read(index: usize, word: usize) -> u32 {
    // SAFETY: PTD block reserved for this driver in USB SRAM.
    unsafe { ptd_word(index, word).read_volatile() }
}

fn ptd_write(index: usize, word: usize, v: u32) {
    // SAFETY: as above.
    unsafe { ptd_word(index, word).write_volatile(v) }
}

fn spin_us(us: u32) {
    // Only used before the executor-driven delays matter (PHY bring-up);
    // generous for any core clock ≤ 150 MHz.
    cortex_m::asm::delay(us.saturating_mul(150));
}

fn init_clocks_and_phy() {
    // Power: crystal 32 MHz + its LDO, USB HS PHY and its LDO (PDRUNCFG0 bits
    // 8, 20, 12, 18 — `CLOCK_EnableUsbhs0PhyPllClock`).
    pac::PMC
        .pdruncfgclr0()
        .write(|w| w.set_pdruncfgclr0((1 << 8) | (1 << 20) | (1 << 12) | (1 << 18)));
    // AHB clocks: analog control (CTRL2 bit 27), USB1 PHY (7), host (4), RAM (6).
    pac::SYSCON
        .ahbclkctrl2()
        .modify(|w| w.0 |= (1 << 27) | (1 << 7) | (1 << 4) | (1 << 6));
    spin_us(1000);
    // Pulse the USB1 resets (PRESETCTRL2 bits 4..7).
    pac::SYSCON.presetctrl2().modify(|w| w.0 |= 0xF << 4);
    pac::SYSCON.presetctrl2().modify(|w| w.0 &= !(0xF << 4));
    // Clock-in for the PHY PLL from the 16 MHz crystal.
    pac::SYSCON.clock_ctrl().modify(|w| w.0 |= 1 << 5);
    pac::ANACTRL.xo32m_ctrl().modify(|w| w.0 |= 1 << 23);

    let phy = pac::USBPHY;
    phy.ctrl_clr()
        .write_value(pac::usbphy::regs::CtrlClr(1 << 31)); // SFTRST
    // PLL ×30 from 16 MHz: DIV_SEL 6 (bits 22..24), regulator, power, USB clocks.
    let sic = phy.pll_sic().read().0 & !(0x7 << 22);
    phy.pll_sic()
        .write_value(pac::usbphy::regs::PllSic(sic | (6 << 22)));
    phy.pll_sic_set()
        .write_value(pac::usbphy::regs::PllSicSet(1 << 21));
    phy.pll_sic_clr()
        .write_value(pac::usbphy::regs::PllSicClr(1 << 16));
    phy.pll_sic_set()
        .write_value(pac::usbphy::regs::PllSicSet(1 << 12));
    phy.pll_sic_set()
        .write_value(pac::usbphy::regs::PllSicSet(1 << 6));
    phy.ctrl_clr()
        .write_value(pac::usbphy::regs::CtrlClr(1 << 30)); // CLKGATE
    let mut lock_wait = 0u32;
    while phy.pll_sic().read().0 & (1 << 31) == 0 && lock_wait < 10_000 {
        spin_us(10);
        lock_wait += 1;
    }
    // `USB_EhciPhyInit`: UTMI levels 2/3, power up, auto-clear, calibration.
    phy.ctrl_set()
        .write_value(pac::usbphy::regs::CtrlSet((1 << 14) | (1 << 15)));
    phy.pwd().write_value(pac::usbphy::regs::Pwd(0));
    phy.ctrl_set()
        .write_value(pac::usbphy::regs::CtrlSet((1 << 19) | (1 << 20)));
    let tx = phy.tx().read().0 & !(0xF | (0xF << 8) | (0xF << 16));
    phy.tx()
        .write_value(pac::usbphy::regs::Tx(tx | 5 | (10 << 8) | (10 << 16)));
    // Port to the host controller.
    pac::USBHSH.portmode().modify(|w| w.0 &= !(1 << 16));
}

/// The host controller.
pub struct Usb1Host {
    next_buf: usize,
    next_ptd: usize,
}

impl Usb1Host {
    /// Bring up PHY and controller and power the root port (`PORTSC.PP`; the
    /// boost converter itself is `USB_A_EN`, switched by the port policy).
    pub fn new(
        _usb: Peri<'static, USBHSD>,
        _irq: impl Binding<typelevel::USB1, InterruptHandler>,
    ) -> Self {
        init_clocks_and_phy();
        // Clear our USB SRAM share.
        for a in (RAM_BASE..BUF_END).step_by(4) {
            // SAFETY: host region of USB SRAM.
            unsafe { (a as *mut u32).write_volatile(0) };
        }
        let r = pac::USBHSH;
        r.usbcmd()
            .write_value(pac::usbhsh::regs::Usbcmd(USBCMD_HCRESET));
        let mut n = 0;
        while r.usbcmd().read().0 & USBCMD_HCRESET != 0 && n < 100_000 {
            n += 1;
        }
        r.atlptd()
            .write_value(pac::usbhsh::regs::Atlptd((PTD_BASE as u32) & 0xFFFF_FE00));
        r.lastptd()
            .write_value(pac::usbhsh::regs::Lastptd((PTD_COUNT as u32 - 1) & 0x1F));
        r.atlptds().write_value(pac::usbhsh::regs::Atlptds(0));
        r.datapayload().write_value(pac::usbhsh::regs::Datapayload(
            (RAM_BASE as u32) & 0xFFFF_0000,
        ));
        r.usbcmd().modify(|w| w.0 |= USBCMD_ATL_EN);
        if r.hcsparams().read().0 & HCSPARAMS_PPC != 0 {
            let ps = r.portsc1().read().0 & !PORTSC_WIC;
            r.portsc1()
                .write_value(pac::usbhsh::regs::Portsc1(ps | PORTSC_PP));
        }
        r.usbsts()
            .write_value(pac::usbhsh::regs::Usbsts(0xFFFF_FFFF));
        r.usbintr()
            .write_value(pac::usbhsh::regs::Usbintr(USBSTS_ATL | USBSTS_PCD));
        r.usbcmd().modify(|w| w.0 |= USBCMD_RS);
        typelevel::USB1::unpend();
        // SAFETY: the handler only touches this driver's statics and registers.
        unsafe { typelevel::USB1::enable() };
        Self {
            next_buf: BUF_BASE,
            next_ptd: 0,
        }
    }

    fn portsc() -> u32 {
        pac::USBHSH.portsc1().read().0
    }

    /// `true` while a device is attached.
    #[must_use]
    pub fn connected(&self) -> bool {
        Self::portsc() & PORTSC_CCS != 0
    }

    /// Over-current reported by the port (`OCA`).
    #[must_use]
    pub fn over_current(&self) -> bool {
        Self::portsc() & PORTSC_OCA != 0
    }

    /// Wait until a device is attached and stays attached for 100 ms.
    pub async fn wait_connect(&mut self) {
        loop {
            if self.connected() {
                Timer::after(Duration::from_millis(100)).await;
                if self.connected() {
                    return;
                }
            }
            let _ = embassy_futures::select::select(
                poll_fn(|cx| {
                    PORT_WAKER.register(cx.waker());
                    if Self::portsc() & PORTSC_CSC != 0 {
                        let ps = Self::portsc() & !PORTSC_WIC;
                        pac::USBHSH
                            .portsc1()
                            .write_value(pac::usbhsh::regs::Portsc1(ps | PORTSC_CSC));
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                }),
                Timer::after(Duration::from_millis(50)),
            )
            .await;
        }
    }

    /// Port reset (50 ms), then report the negotiated speed.
    ///
    /// # Errors
    /// [`UsbError::Detached`] when the device left or the port did not enable.
    pub async fn reset_port(&mut self) -> Result<Speed, UsbError> {
        let r = pac::USBHSH;
        let ps = Self::portsc() & !PORTSC_WIC;
        r.portsc1()
            .write_value(pac::usbhsh::regs::Portsc1(ps | PORTSC_PR));
        Timer::after(Duration::from_millis(50)).await;
        let ps = Self::portsc() & !(PORTSC_WIC | PORTSC_PR);
        r.portsc1().write_value(pac::usbhsh::regs::Portsc1(ps));
        for _ in 0..100 {
            if Self::portsc() & PORTSC_PR == 0 {
                break;
            }
            Timer::after(Duration::from_millis(1)).await;
        }
        // Reset recovery (USB 2.0: 10 ms).
        Timer::after(Duration::from_millis(10)).await;
        let ps = Self::portsc();
        if ps & PORTSC_CCS == 0 || ps & PORTSC_PED == 0 {
            return Err(UsbError::Detached);
        }
        Ok(match (ps >> PORTSC_PSPD_SHIFT) & 3 {
            0 => Speed::Low,
            1 => Speed::Full,
            _ => Speed::High,
        })
    }

    /// Allocate a pipe with its own PTD and a buffer of `buf_len` bytes
    /// (multiple of the packet size). `None` when PTDs or USB SRAM run out.
    pub fn pipe(
        &mut self,
        address: u8,
        ep: u8,
        ep_type: EpType,
        max_packet: u16,
        buf_len: usize,
    ) -> Option<Pipe> {
        let len = buf_len.next_multiple_of(64);
        if self.next_ptd >= PTD_COUNT || self.next_buf + len > BUF_END {
            return None;
        }
        let p = Pipe {
            ptd: self.next_ptd,
            buf: self.next_buf,
            buf_len: len,
            address,
            ep,
            ep_type,
            max_packet,
            toggle: false,
            armed: false,
        };
        self.next_ptd += 1;
        self.next_buf += len;
        p.reset_ptd();
        Some(p)
    }

    /// Release all pipes (after a detach / before re-enumeration). A
    /// transfer abandoned half-way may still be active: the PTDs are skipped
    /// while they are cleared (as in [`Pipe::disarm`]).
    pub fn free_pipes(&mut self) {
        let all = (1u32 << PTD_COUNT) - 1;
        pac::USBHSH
            .atlptds()
            .write_value(pac::usbhsh::regs::Atlptds(all));
        for i in 0..PTD_COUNT {
            for w in 0..4 {
                ptd_write(i, w, 0);
            }
        }
        pac::USBHSH
            .atlptds()
            .write_value(pac::usbhsh::regs::Atlptds(0));
        DONE.store(0, Ordering::Release);
        self.next_ptd = 0;
        self.next_buf = BUF_BASE;
    }
}

/// One endpoint: PTD + buffer in USB SRAM.
pub struct Pipe {
    ptd: usize,
    buf: usize,
    buf_len: usize,
    pub address: u8,
    pub ep: u8,
    ep_type: EpType,
    pub max_packet: u16,
    /// Data toggle kept between bulk transfers (the controller updates `DT`
    /// in the PTD; read back after each transfer).
    toggle: bool,
    /// The PTD was activated and its completion not seen: the transfer
    /// future was dropped half-way (timeout, `select`). Cleaned up by the
    /// next transfer on this pipe ([`Pipe::disarm`]) or [`Usb1Host::free_pipes`].
    armed: bool,
}

impl Pipe {
    /// Deactivate the PTD of a transfer abandoned half-way, before the pipe
    /// buffer or PTD is touched again.
    ///
    /// Lazily here instead of a `Drop` guard in [`Pipe::run`]: a guard makes
    /// every future that contains a USB transfer non-trivially droppable —
    /// ~16 KiB of drop glue in the AX image, 4.7 KiB of it in the driver
    /// overlay (`mem-optimizations.md` A2). The buffer and the PTD belong to
    /// the pipe, so a transfer left active until then only writes memory of
    /// this pipe; a late IN packet in that window is acknowledged and lost.
    /// [DO WERYFIKACJI na płytce: timeout EP0 w trakcie startu dongla,
    /// odłączenie w trakcie transferu bulk, ponowna enumeracja.]
    fn disarm(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let bit = 1 << self.ptd;
        let skip = pac::USBHSH.atlptds().read().0;
        pac::USBHSH
            .atlptds()
            .write_value(pac::usbhsh::regs::Atlptds(skip | bit));
        ptd_write(self.ptd, 3, ptd_read(self.ptd, 3) & !W3_A);
        ptd_write(self.ptd, 0, ptd_read(self.ptd, 0) & !1);
        pac::USBHSH
            .atlptds()
            .write_value(pac::usbhsh::regs::Atlptds(skip & !bit));
        DONE.fetch_and(!bit, Ordering::AcqRel);
    }

    fn reset_ptd(&self) {
        for w in 0..4 {
            ptd_write(self.ptd, w, 0);
        }
    }

    /// Change the device address (after `SET_ADDRESS`) or packet size.
    pub fn retarget(&mut self, address: u8, max_packet: u16) {
        self.address = address;
        self.max_packet = max_packet;
    }

    /// Reset the data toggle (after `CLEAR_FEATURE(ENDPOINT_HALT)`).
    pub fn reset_toggle(&mut self) {
        self.toggle = false;
    }

    /// Largest single transfer of this pipe.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.buf_len
    }

    /// One PTD transaction: `len` bytes (OUT data already in the buffer;
    /// callers [`Pipe::disarm`] before filling it).
    async fn run(&mut self, token: Token, len: usize, dt: Option<bool>) -> Result<usize, UsbError> {
        if len > self.buf_len || len > 0x7FFF {
            return Err(UsbError::TooLarge);
        }
        let toggle = dt.unwrap_or(self.toggle);
        let w0 = 1 | (u32::from(self.max_packet & 0x7FF) << 16) | (1 << 28);
        let w1 = u32::from(self.ep & 0xF) | (u32::from(self.address & 0x7F) << 4);
        let w2 = (len as u32 & 0x7FFF) | (1 << 15) | (((self.buf as u32) & 0xFFFF) << 16);
        let w3 = W3_A
            | (3 << 23) // Cerr
            | ((self.ep_type as u32) << 17)
            | ((token as u32) << 15)
            | if toggle { W3_DT } else { 0 };
        DONE.fetch_and(!(1 << self.ptd), Ordering::AcqRel);
        ptd_write(self.ptd, 1, w1);
        ptd_write(self.ptd, 2, w2);
        ptd_write(self.ptd, 3, w3);
        self.armed = true;
        ptd_write(self.ptd, 0, w0);
        let ptd = self.ptd;
        let st = poll_fn(|cx| {
            PTD_WAKERS[ptd].register(cx.waker());
            let st = ptd_read(ptd, 3);
            if DONE.load(Ordering::Acquire) & (1 << ptd) != 0 || st & W3_A == 0 {
                Poll::Ready(st)
            } else if Usb1Host::portsc() & PORTSC_CCS == 0 {
                Poll::Ready(u32::MAX)
            } else {
                Poll::Pending
            }
        })
        .await;
        self.armed = false;
        DONE.fetch_and(!(1 << ptd), Ordering::AcqRel);
        if st == u32::MAX {
            return Err(UsbError::Detached);
        }
        if st & W3_H != 0 {
            return Err(UsbError::Stall);
        }
        if st & (W3_B | W3_X) != 0 {
            return Err(UsbError::Transfer);
        }
        self.toggle = st & W3_DT != 0;
        Ok((st & 0x7FFF) as usize)
    }

    fn copy_in(&self, src: &[u8]) {
        for (i, b) in src.iter().enumerate() {
            // SAFETY: inside this pipe's buffer (length checked by callers).
            unsafe { ((self.buf + i) as *mut u8).write_volatile(*b) };
        }
    }

    fn copy_out(&self, dst: &mut [u8]) {
        for (i, b) in dst.iter_mut().enumerate() {
            // SAFETY: as above.
            *b = unsafe { ((self.buf + i) as *const u8).read_volatile() };
        }
    }

    /// Bulk OUT of `data` (≤ capacity). A transfer that ends on a full packet
    /// is followed by a zero-length packet when `zlp` (`URB_ZERO_PACKET`).
    ///
    /// # Errors
    /// [`UsbError`].
    pub async fn bulk_out(&mut self, data: &[u8], zlp: bool) -> Result<(), UsbError> {
        if data.len() > self.buf_len {
            return Err(UsbError::TooLarge);
        }
        self.disarm();
        self.copy_in(data);
        self.run(Token::Out, data.len(), None).await?;
        if zlp
            && !data.is_empty()
            && data
                .len()
                .is_multiple_of(usize::from(self.max_packet.max(1)))
        {
            self.run(Token::Out, 0, None).await?;
        }
        Ok(())
    }

    /// Bulk IN of up to `buf.len()` bytes (one transfer, ends on a short
    /// packet). Waits as long as the device NAKs.
    ///
    /// # Errors
    /// [`UsbError`].
    pub async fn bulk_in(&mut self, buf: &mut [u8]) -> Result<usize, UsbError> {
        self.disarm();
        let want = buf.len().min(self.buf_len) / usize::from(self.max_packet.max(1))
            * usize::from(self.max_packet.max(1));
        let n = self
            .run(Token::In, want.max(usize::from(self.max_packet)), None)
            .await?;
        let n = n.min(buf.len());
        self.copy_out(&mut buf[..n]);
        Ok(n)
    }

    /// Control transfer on endpoint 0: SETUP, optional data stage
    /// (direction from `setup[0]` bit 7), status stage.
    ///
    /// # Errors
    /// [`UsbError`].
    pub async fn control(&mut self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, UsbError> {
        self.disarm();
        self.copy_in(&setup);
        self.run(Token::Setup, 8, Some(false)).await?;
        let len = usize::from(u16::from_le_bytes([setup[6], setup[7]])).min(data.len());
        let dir_in = setup[0] & 0x80 != 0;
        let mut done = 0;
        let mut dt = true;
        while done < len {
            let chunk = (len - done).min(self.buf_len);
            if !dir_in {
                self.copy_in(&data[done..done + chunk]);
            }
            let n = self
                .run(if dir_in { Token::In } else { Token::Out }, chunk, Some(dt))
                .await?;
            if dir_in {
                self.copy_out(&mut data[done..done + n]);
            }
            done += n;
            dt = self.toggle;
            if n < chunk {
                break;
            }
        }
        let status = if dir_in && len > 0 {
            Token::Out
        } else {
            Token::In
        };
        self.run(status, 0, Some(true)).await?;
        Ok(done)
    }
}
