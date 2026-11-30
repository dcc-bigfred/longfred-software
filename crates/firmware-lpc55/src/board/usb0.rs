//! USB0 full-speed device controller of the LPC55S69 as an
//! [`embassy_usb_driver::Driver`] (plan v1b §11.2, B6). `embassy-nxp` has no
//! USB driver yet.
//!
//! Hardware model (UM11126, "USB0 full-speed device controller"): an endpoint
//! command/status list in RAM, two 32-bit entries per endpoint direction
//! (buffer 0/1; only buffer 0 is used — no double buffering). Entry bits:
//! `A` active (hardware clears it when the packet is done), `D` disabled,
//! `S` stall, `TR` toggle reset, `NBytes` (25:16, counts down on OUT) and the
//! buffer address offset in 64-byte units (15:0) from `DATABUFSTART`.
//! A SETUP packet always lands in the buffer of the "EP0 SETUP" entry, sets
//! `DEVCMDSTAT.SETUP` and clears `A`/`S` of both EP0 entries.
//!
//! Memory: the list and all packet buffers sit in the last 1 KiB of the 16 KiB
//! USB SRAM (`0x4010_0000`), the rest is left for the USB1 host (W1).
//!
//! Clocks (as `CLOCK_EnableUsbfs0DeviceClock` in the NXP SDK): FRO 96 MHz
//! output with USB clock recovery (`USBCLKADJ`), USB0 clock = `FRO_HF` / 2 =
//! 48 MHz, FS PHY powered, controller switched to device mode in `PORTMODE`.
//!
//! [DO WERYFIKACJI na płytce, B6: enumeracja pod Linuksem i Windows, Web Serial.]

#![allow(unsafe_code)]
// Addresses are 32-bit on this MCU (`usize` == `u32`).
#![allow(clippy::cast_possible_truncation)]

use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU16, Ordering};
use core::task::Poll;

use embassy_futures::select::{Either, select};
use embassy_nxp::Peri;
use embassy_nxp::interrupt::typelevel::{self, Binding, Handler, Interrupt};
use embassy_nxp::pac;
use embassy_nxp::pac::iocon::vals::{PioDigimode, PioFunc, PioMode};
use embassy_nxp::pac::usb0::regs::{Databufstart, Devcmdstat, Epliststart, Inten, Intstat};
use embassy_nxp::peripherals::{PIO0_22, USB0};
use embassy_sync::waitqueue::AtomicWaker;
use embassy_time::{Duration, Timer};
use embassy_usb_driver::{
    self as driver, Direction, EndpointAddress, EndpointAllocError, EndpointConfig, EndpointError,
    EndpointInfo, EndpointType, Event, Unsupported,
};

/// Logical endpoints of the controller (EP0..EP4).
const EP_COUNT: usize = 5;
/// Full-speed max packet size (bulk/interrupt/control).
const MPS: u16 = 64;

const RAM_BASE: usize = 0x4010_3C00;
const EP_LIST: usize = RAM_BASE;
const BUF_EP0_OUT: usize = RAM_BASE + 0x100;
const BUF_SETUP: usize = RAM_BASE + 0x140;
const BUF_EP0_IN: usize = RAM_BASE + 0x180;
const BUF_EPN: usize = RAM_BASE + 0x1C0;
/// 4 MiB-aligned window holding the USB SRAM (buffer offsets are 16 × 64 B).
const DATA_BUF_START: usize = 0x4000_0000;

const CS_A: u32 = 1 << 31;
const CS_D: u32 = 1 << 30;
const CS_S: u32 = 1 << 29;
const CS_TR: u32 = 1 << 28;
const NBYTES_SHIFT: u32 = 16;
const NBYTES_MASK: u32 = 0x3FF;

const DEV_ADDR_MASK: u32 = 0x7F;
const DEV_EN: u32 = 1 << 7;
const SETUP: u32 = 1 << 8;
const DCON: u32 = 1 << 16;
const DSUS: u32 = 1 << 17;
const DCON_C: u32 = 1 << 24;
const DSUS_C: u32 = 1 << 25;
const DRES_C: u32 = 1 << 26;
const VBUSDEBOUNCED: u32 = 1 << 28;
/// Write-one-to-clear bits of `DEVCMDSTAT`: never write them back by accident.
const W1C: u32 = SETUP | DCON_C | DSUS_C | DRES_C;
const DEV_INT: u32 = 1 << 31;

static BUS_WAKER: AtomicWaker = AtomicWaker::new();
static OUT_WAKERS: [AtomicWaker; EP_COUNT] = [const { AtomicWaker::new() }; EP_COUNT];
static IN_WAKERS: [AtomicWaker; EP_COUNT] = [const { AtomicWaker::new() }; EP_COUNT];
/// Bit `2 * ep + is_in`: endpoint enabled by the stack.
static ENABLED: AtomicU16 = AtomicU16::new(0b11);
/// Bit `ep`: an OUT buffer was armed and not yet consumed (survives a
/// cancelled `read`).
static OUT_ARMED: AtomicU16 = AtomicU16::new(0);

fn enabled_bit(ep: usize, dir_in: bool) -> u16 {
    1 << (2 * ep + usize::from(dir_in))
}

fn is_enabled(ep: usize, dir_in: bool) -> bool {
    ENABLED.load(Ordering::Acquire) & enabled_bit(ep, dir_in) != 0
}

fn buf_addr(ep: usize, dir_in: bool) -> usize {
    match (ep, dir_in) {
        (0, false) => BUF_EP0_OUT,
        (0, true) => BUF_EP0_IN,
        _ => BUF_EPN + ((ep - 1) * 2 + usize::from(dir_in)) * usize::from(MPS),
    }
}

#[allow(clippy::cast_possible_truncation)]
fn offset(addr: usize) -> u32 {
    ((addr - DATA_BUF_START) >> 6) as u32 & 0xFFFF
}

/// Entry index: `(ep * 2 + is_in) * 2 + buffer`; EP0 OUT buffer 1 is the SETUP entry.
fn entry(ep: usize, dir_in: bool, buffer: usize) -> *mut u32 {
    (EP_LIST + ((ep * 2 + usize::from(dir_in)) * 2 + buffer) * 4) as *mut u32
}

fn read_entry(ep: usize, dir_in: bool) -> u32 {
    // SAFETY: fixed, aligned address in USB SRAM reserved for this driver.
    unsafe { entry(ep, dir_in, 0).read_volatile() }
}

fn write_entry(ep: usize, dir_in: bool, value: u32) {
    // SAFETY: as above.
    unsafe { entry(ep, dir_in, 0).write_volatile(value) }
}

fn copy_from_usb_ram(src: usize, dst: &mut [u8]) {
    for (i, b) in dst.iter_mut().enumerate() {
        // SAFETY: `src..src + dst.len()` lies inside one 64-byte packet buffer.
        *b = unsafe { ((src + i) as *const u8).read_volatile() };
    }
}

fn copy_to_usb_ram(src: &[u8], dst: usize) {
    for (i, b) in src.iter().enumerate() {
        // SAFETY: as above.
        unsafe { ((dst + i) as *mut u8).write_volatile(*b) };
    }
}

fn devcmdstat() -> u32 {
    pac::USB0.devcmdstat().read().0
}

/// Update the non-W1C bits of `DEVCMDSTAT`.
fn devcmd_modify(f: impl FnOnce(u32) -> u32) {
    let v = devcmdstat() & !W1C;
    pac::USB0.devcmdstat().write_value(Devcmdstat(f(v) & !W1C));
}

/// Clear W1C status bits.
fn devcmd_clear(bits: u32) {
    let v = devcmdstat() & !W1C;
    pac::USB0
        .devcmdstat()
        .write_value(Devcmdstat(v | (bits & W1C)));
}

/// USB0 interrupt: acknowledge and wake whoever waits.
pub struct InterruptHandler;

impl Handler<typelevel::USB0> for InterruptHandler {
    unsafe fn on_interrupt() {
        let st = pac::USB0.intstat().read().0;
        pac::USB0.intstat().write_value(Intstat(st));
        for ep in 0..EP_COUNT {
            if st & (1 << (2 * ep)) != 0 {
                OUT_WAKERS[ep].wake();
            }
            if st & (1 << (2 * ep + 1)) != 0 {
                IN_WAKERS[ep].wake();
            }
        }
        if st & DEV_INT != 0 {
            BUS_WAKER.wake();
            OUT_WAKERS[0].wake();
            IN_WAKERS[0].wake();
        }
    }
}

fn init_clocks() {
    // FRO 96 MHz output + USB clock recovery from SOF.
    pac::ANACTRL.fro192m_ctrl().modify(|w| {
        w.set_ena_96mhzclk(true);
        w.set_usbclkadj(true);
    });
    // Power the FS PHY (PDRUNCFG0 bit 11).
    pac::PMC
        .pdruncfgclr0()
        .write(|w| w.set_pdruncfgclr0(1 << 11));
    // USB0 clock: FRO_HF (sel 3) / 2 = 48 MHz.
    pac::SYSCON
        .usb0clksel()
        .write(|w| w.set_sel(pac::syscon::vals::Usb0clkselSel::Enum0x3));
    pac::SYSCON.usb0clkdiv().write(|w| w.0 = 1);
    let mut spins = 0u32;
    while pac::SYSCON.usb0clkdiv().read().0 & (1 << 31) != 0 && spins < 100_000 {
        spins += 1;
    }
    // AHB clocks: USB0 device (CTRL1 bit 25), USB SRAM (CTRL2 bit 6),
    // USB0 host slave (CTRL2 bit 17, only to reach PORTMODE).
    pac::SYSCON.ahbclkctrl1().modify(|w| w.0 |= 1 << 25);
    pac::SYSCON
        .ahbclkctrl2()
        .modify(|w| w.0 |= (1 << 6) | (1 << 17));
    // Pulse resets: device (PRESETCTRL1 bit 25), host master/slave (CTRL2 16/17).
    pac::SYSCON.presetctrl1().modify(|w| w.0 |= 1 << 25);
    pac::SYSCON
        .presetctrl2()
        .modify(|w| w.0 |= (1 << 16) | (1 << 17));
    pac::SYSCON.presetctrl1().modify(|w| w.0 &= !(1 << 25));
    pac::SYSCON
        .presetctrl2()
        .modify(|w| w.0 &= !((1 << 16) | (1 << 17)));
    // Port to device mode, then stop the host clock again.
    pac::USBFSH.portmode().modify(|w| w.set_dev_enable(true));
    pac::SYSCON.ahbclkctrl2().modify(|w| w.0 &= !(1 << 17));
}

fn reset_endpoint_list() {
    for i in 0..(EP_COUNT * 4) {
        // SAFETY: inside the reserved list.
        unsafe { ((EP_LIST + i * 4) as *mut u32).write_volatile(CS_D) };
    }
    write_entry(0, false, offset(BUF_EP0_OUT));
    // SAFETY: SETUP entry (EP0 OUT buffer 1).
    unsafe { entry(0, false, 1).write_volatile(offset(BUF_SETUP)) };
    write_entry(0, true, offset(BUF_EP0_IN));
    // SAFETY: EP0 IN buffer 1 is reserved; keep it 0.
    unsafe { entry(0, true, 1).write_volatile(0) };
    ENABLED.store(0b11, Ordering::Release);
    OUT_ARMED.store(0, Ordering::Release);
}

/// The USB0 device driver (consumed by `embassy_usb::Builder`).
pub struct Driver<'d> {
    used_in: u8,
    used_out: u8,
    _p: PhantomData<&'d ()>,
}

impl<'d> Driver<'d> {
    /// Bring up clocks, PHY, VBUS sensing (`PIO0_22` = `USB0_VBUS`, function 7)
    /// and the endpoint list. The pull-up connects only in `Bus::enable`.
    pub fn new(
        _usb: Peri<'d, USB0>,
        _vbus: Peri<'d, PIO0_22>,
        _irq: impl Binding<typelevel::USB0, InterruptHandler> + 'd,
    ) -> Self {
        pac::IOCON.pio0(22).modify(|w| {
            w.set_func(PioFunc::Alt7);
            w.set_mode(PioMode::Inactive);
            w.set_digimode(PioDigimode::Digital);
        });
        init_clocks();
        reset_endpoint_list();
        pac::USB0
            .epliststart()
            .write_value(Epliststart(EP_LIST as u32));
        pac::USB0
            .databufstart()
            .write_value(Databufstart(DATA_BUF_START as u32));
        pac::USB0.intstat().write_value(Intstat(0xFFFF_FFFF));
        pac::USB0
            .inten()
            .write_value(Inten(DEV_INT | ((1 << (2 * EP_COUNT)) - 1)));
        typelevel::USB0::unpend();
        // SAFETY: the handler only touches this driver's statics.
        unsafe { typelevel::USB0::enable() };
        Self {
            used_in: 1,
            used_out: 1,
            _p: PhantomData,
        }
    }

    fn alloc(used: &mut u8, config: &EndpointConfig) -> Result<usize, EndpointAllocError> {
        if config.ep_type == EndpointType::Isochronous || config.max_packet_size > MPS {
            return Err(EndpointAllocError);
        }
        let idx = match config.addr {
            Some(a) => a.index(),
            None => (1..EP_COUNT)
                .find(|i| *used & (1 << i) == 0)
                .ok_or(EndpointAllocError)?,
        };
        if idx == 0 || idx >= EP_COUNT || *used & (1 << idx) != 0 {
            return Err(EndpointAllocError);
        }
        *used |= 1 << idx;
        Ok(idx)
    }
}

fn info(idx: usize, dir: Direction, config: &EndpointConfig) -> EndpointInfo {
    EndpointInfo {
        addr: EndpointAddress::from_parts(idx, dir),
        ep_type: config.ep_type,
        max_packet_size: config.max_packet_size,
        interval_ms: config.interval_ms,
        max_burst: 0,
    }
}

impl<'d> driver::Driver<'d> for Driver<'d> {
    type EndpointOut = Endpoint<'d, Out>;
    type EndpointIn = Endpoint<'d, In>;
    type ControlPipe = ControlPipe<'d>;
    type Bus = Bus<'d>;

    fn alloc_endpoint_out(
        &mut self,
        config: &EndpointConfig,
    ) -> Result<Self::EndpointOut, EndpointAllocError> {
        let idx = Self::alloc(&mut self.used_out, config)?;
        Ok(Endpoint {
            info: info(idx, Direction::Out, config),
            _p: PhantomData,
        })
    }

    fn alloc_endpoint_in(
        &mut self,
        config: &EndpointConfig,
    ) -> Result<Self::EndpointIn, EndpointAllocError> {
        let idx = Self::alloc(&mut self.used_in, config)?;
        Ok(Endpoint {
            info: info(idx, Direction::In, config),
            _p: PhantomData,
        })
    }

    fn start(self, control_max_packet_size: u16) -> (Self::Bus, Self::ControlPipe) {
        (
            Bus {
                power: false,
                _p: PhantomData,
            },
            ControlPipe {
                max_packet_size: control_max_packet_size.min(MPS),
                _p: PhantomData,
            },
        )
    }
}

/// Bus control.
pub struct Bus<'d> {
    power: bool,
    _p: PhantomData<&'d ()>,
}

impl Bus<'_> {
    fn check(&mut self) -> Option<Event> {
        let v = devcmdstat();
        let vbus = v & VBUSDEBOUNCED != 0;
        if vbus != self.power {
            self.power = vbus;
            return Some(if vbus {
                Event::PowerDetected
            } else {
                Event::PowerRemoved
            });
        }
        if v & DRES_C != 0 {
            devcmd_clear(DRES_C);
            reset_endpoint_list();
            devcmd_modify(|v| v & !DEV_ADDR_MASK);
            for w in OUT_WAKERS.iter().chain(IN_WAKERS.iter()) {
                w.wake();
            }
            return Some(Event::Reset);
        }
        if v & DSUS_C != 0 {
            devcmd_clear(DSUS_C);
            return Some(if v & DSUS != 0 {
                Event::Suspend
            } else {
                Event::Resume
            });
        }
        if v & DCON_C != 0 {
            devcmd_clear(DCON_C);
        }
        None
    }
}

impl driver::Bus for Bus<'_> {
    async fn enable(&mut self) {
        devcmd_modify(|v| v | DEV_EN | DCON);
    }

    async fn disable(&mut self) {
        devcmd_modify(|v| v & !DCON);
    }

    async fn poll(&mut self) -> Event {
        loop {
            // VBUS changes raise no interrupt: re-check every 100 ms.
            let ev = select(
                poll_fn(|cx| {
                    BUS_WAKER.register(cx.waker());
                    match self.check() {
                        Some(e) => Poll::Ready(e),
                        None => Poll::Pending,
                    }
                }),
                Timer::after(Duration::from_millis(100)),
            )
            .await;
            if let Either::First(e) = ev {
                return e;
            }
            if let Some(e) = self.check() {
                return e;
            }
        }
    }

    fn endpoint_set_enabled(&mut self, ep_addr: EndpointAddress, enabled: bool) {
        let (ep, dir_in) = (ep_addr.index(), ep_addr.is_in());
        if ep == 0 || ep >= EP_COUNT {
            return;
        }
        let off = offset(buf_addr(ep, dir_in));
        if enabled {
            // Data toggle back to DATA0 (TR with TV = 0).
            write_entry(ep, dir_in, CS_TR | off);
            ENABLED.fetch_or(enabled_bit(ep, dir_in), Ordering::AcqRel);
        } else {
            write_entry(ep, dir_in, CS_D | off);
            ENABLED.fetch_and(!enabled_bit(ep, dir_in), Ordering::AcqRel);
            if !dir_in {
                OUT_ARMED.fetch_and(!(1 << ep), Ordering::AcqRel);
            }
        }
        if dir_in {
            IN_WAKERS[ep].wake();
        } else {
            OUT_WAKERS[ep].wake();
        }
    }

    fn endpoint_set_stalled(&mut self, ep_addr: EndpointAddress, stalled: bool) {
        set_stalled(ep_addr.index(), ep_addr.is_in(), stalled);
    }

    fn endpoint_is_stalled(&mut self, ep_addr: EndpointAddress) -> bool {
        read_entry(ep_addr.index(), ep_addr.is_in()) & CS_S != 0
    }

    async fn remote_wakeup(&mut self) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
}

fn set_stalled(ep: usize, dir_in: bool, stalled: bool) {
    if ep >= EP_COUNT {
        return;
    }
    let off = offset(buf_addr(ep, dir_in));
    if stalled {
        write_entry(ep, dir_in, CS_S | off);
    } else {
        // Clearing a halt resets the data toggle (USB 2.0 §9.4.5).
        write_entry(ep, dir_in, CS_TR | off);
        if !dir_in {
            OUT_ARMED.fetch_and(!(1 << ep), Ordering::AcqRel);
        }
    }
}

/// Direction marker: device → host.
pub enum In {}
/// Direction marker: host → device.
pub enum Out {}

/// A non-control endpoint.
pub struct Endpoint<'d, Dir> {
    info: EndpointInfo,
    _p: PhantomData<(&'d (), Dir)>,
}

trait DirIn {
    const IN: bool;
}
impl DirIn for In {
    const IN: bool = true;
}
impl DirIn for Out {
    const IN: bool = false;
}

impl<Dir: DirIn> driver::Endpoint for Endpoint<'_, Dir> {
    fn info(&self) -> &EndpointInfo {
        &self.info
    }

    async fn wait_enabled(&mut self) {
        let ep = self.info.addr.index();
        poll_fn(|cx| {
            if Dir::IN {
                IN_WAKERS[ep].register(cx.waker());
            } else {
                OUT_WAKERS[ep].register(cx.waker());
            }
            if is_enabled(ep, Dir::IN) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }

    fn set_stall(&mut self, stalled: bool) -> Result<(), Unsupported> {
        set_stalled(self.info.addr.index(), Dir::IN, stalled);
        Ok(())
    }

    fn is_stalled(&self) -> Result<bool, Unsupported> {
        Ok(read_entry(self.info.addr.index(), Dir::IN) & CS_S != 0)
    }
}

/// Wait until the entry is no longer active; `Err` when the endpoint gets
/// disabled (bus reset, de-configuration) meanwhile.
async fn wait_done(ep: usize, dir_in: bool) -> Result<u32, EndpointError> {
    poll_fn(|cx| {
        if dir_in {
            IN_WAKERS[ep].register(cx.waker());
        } else {
            OUT_WAKERS[ep].register(cx.waker());
        }
        if !is_enabled(ep, dir_in) {
            return Poll::Ready(Err(EndpointError::Disabled));
        }
        let e = read_entry(ep, dir_in);
        if e & CS_A == 0 {
            Poll::Ready(Ok(e))
        } else {
            Poll::Pending
        }
    })
    .await
}

fn received(entry: u32, armed_len: u16) -> usize {
    usize::from(armed_len).saturating_sub(((entry >> NBYTES_SHIFT) & NBYTES_MASK) as usize)
}

impl driver::EndpointOut for Endpoint<'_, Out> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, EndpointError> {
        let ep = self.info.addr.index();
        let mps = self.info.max_packet_size;
        let addr = buf_addr(ep, false);
        if !is_enabled(ep, false) {
            return Err(EndpointError::Disabled);
        }
        // Re-arm only if no buffer from a cancelled read is still pending.
        if OUT_ARMED.fetch_or(1 << ep, Ordering::AcqRel) & (1 << ep) == 0 {
            write_entry(
                ep,
                false,
                CS_A | (u32::from(mps) << NBYTES_SHIFT) | offset(addr),
            );
        }
        let e = wait_done(ep, false).await?;
        OUT_ARMED.fetch_and(!(1 << ep), Ordering::AcqRel);
        let n = received(e, mps);
        let dst = buf.get_mut(..n).ok_or(EndpointError::BufferOverflow)?;
        copy_from_usb_ram(addr, dst);
        Ok(n)
    }
}

impl driver::EndpointIn for Endpoint<'_, In> {
    async fn write(&mut self, buf: &[u8]) -> Result<(), EndpointError> {
        let ep = self.info.addr.index();
        if buf.len() > usize::from(self.info.max_packet_size) {
            return Err(EndpointError::BufferOverflow);
        }
        self.wait_enabled_or_err()?;
        let addr = buf_addr(ep, true);
        copy_to_usb_ram(buf, addr);
        #[allow(clippy::cast_possible_truncation)]
        let len = buf.len() as u32;
        write_entry(ep, true, CS_A | (len << NBYTES_SHIFT) | offset(addr));
        wait_done(ep, true).await.map(|_| ())
    }
}

impl Endpoint<'_, In> {
    fn wait_enabled_or_err(&self) -> Result<(), EndpointError> {
        if is_enabled(self.info.addr.index(), true) {
            Ok(())
        } else {
            Err(EndpointError::Disabled)
        }
    }
}

/// Endpoint 0.
pub struct ControlPipe<'d> {
    max_packet_size: u16,
    _p: PhantomData<&'d ()>,
}

/// Wait for EP0 completion in `dir_in`; a new SETUP aborts the stage.
async fn ep0_wait(dir_in: bool) -> Result<u32, EndpointError> {
    poll_fn(|cx| {
        if dir_in {
            IN_WAKERS[0].register(cx.waker());
        } else {
            OUT_WAKERS[0].register(cx.waker());
        }
        if devcmdstat() & SETUP != 0 {
            return Poll::Ready(Err(EndpointError::Disabled));
        }
        let e = read_entry(0, dir_in);
        if e & CS_A == 0 {
            Poll::Ready(Ok(e))
        } else {
            Poll::Pending
        }
    })
    .await
}

fn ep0_arm_out() {
    write_entry(
        0,
        false,
        CS_A | (u32::from(MPS) << NBYTES_SHIFT) | offset(BUF_EP0_OUT),
    );
}

fn ep0_arm_in(len: usize) {
    #[allow(clippy::cast_possible_truncation)]
    let len = len as u32;
    write_entry(0, true, CS_A | (len << NBYTES_SHIFT) | offset(BUF_EP0_IN));
}

impl driver::ControlPipe for ControlPipe<'_> {
    fn max_packet_size(&self) -> usize {
        usize::from(self.max_packet_size)
    }

    async fn setup(&mut self) -> [u8; 8] {
        poll_fn(|cx| {
            OUT_WAKERS[0].register(cx.waker());
            if devcmdstat() & SETUP != 0 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        let mut req = [0u8; 8];
        copy_from_usb_ram(BUF_SETUP, &mut req);
        // Hardware already cleared A/S on both EP0 entries.
        devcmd_clear(SETUP);
        req
    }

    async fn data_out(
        &mut self,
        buf: &mut [u8],
        _first: bool,
        _last: bool,
    ) -> Result<usize, EndpointError> {
        ep0_arm_out();
        let e = ep0_wait(false).await?;
        let n = received(e, MPS);
        let dst = buf.get_mut(..n).ok_or(EndpointError::BufferOverflow)?;
        copy_from_usb_ram(BUF_EP0_OUT, dst);
        Ok(n)
    }

    async fn data_in(
        &mut self,
        data: &[u8],
        _first: bool,
        last: bool,
    ) -> Result<(), EndpointError> {
        if data.len() > usize::from(MPS) {
            return Err(EndpointError::BufferOverflow);
        }
        copy_to_usb_ram(data, BUF_EP0_IN);
        ep0_arm_in(data.len());
        ep0_wait(true).await?;
        if last {
            // Status stage: accept the host's zero-length OUT.
            ep0_arm_out();
        }
        Ok(())
    }

    async fn accept(&mut self) {
        ep0_arm_in(0);
        let _ = ep0_wait(true).await;
    }

    async fn reject(&mut self) {
        // Cleared by hardware on the next SETUP.
        write_entry(0, false, CS_S | offset(BUF_EP0_OUT));
        write_entry(0, true, CS_S | offset(BUF_EP0_IN));
    }

    async fn accept_set_address(&mut self, addr: u8) {
        // The new address applies after the status stage completed.
        self.accept().await;
        devcmd_modify(|v| (v & !DEV_ADDR_MASK) | u32::from(addr) | DEV_EN);
    }
}
