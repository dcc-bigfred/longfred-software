//! USB0 CDC-ACM port for the Web Serial configuration link (plan v1b §11.2)
//! and the ROM ISP entry (§10.1).

use embassy_usb::class::cdc_acm::device::CdcAcmClass;
use embassy_usb::driver::EndpointError;
use longfred_app::usbcfg::SerialPort;

use super::usb0;

/// Full-speed bulk packet size.
const PACKET: usize = 64;

/// USB identity. `1209:0001` is the pid.codes test PID — a dedicated PID
/// must be requested from pid.codes (open hardware) before the kit ships.
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0001;

/// CDC-ACM class as a [`SerialPort`].
pub struct CdcPort<'d> {
    class: CdcAcmClass<'d, usb0::Driver<'d>>,
}

impl<'d> CdcPort<'d> {
    #[must_use]
    pub fn new(class: CdcAcmClass<'d, usb0::Driver<'d>>) -> Self {
        Self { class }
    }
}

impl SerialPort for CdcPort<'_> {
    type Error = EndpointError;

    async fn wait_connected(&mut self) {
        self.class.wait_connection().await;
    }

    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        loop {
            let n = self.class.read_packet(buf).await?;
            if n > 0 {
                return Ok(n);
            }
        }
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), Self::Error> {
        for chunk in data.chunks(PACKET) {
            self.class.write_packet(chunk).await?;
        }
        // A full last packet needs a ZLP to end the host's bulk transfer.
        if !data.is_empty() && data.len().is_multiple_of(PACKET) {
            self.class.write_packet(&[]).await?;
        }
        Ok(())
    }
}

/// ROM bootloader API tree of the `LPC55S6x`; `runBootloader` is its first
/// entry. [DO WERYFIKACJI w UM11126, rozdz. ROM API: adres drzewa.]
const ROM_API_TREE: usize = 0x1300_10F0;
/// `runBootloader` argument: tag `0xEB` (31:24), boot mode 1 = ISP (23:20),
/// interface 0 = auto-detect, USB0 HID among others (19:16).
/// [DO WERYFIKACJI w UM11126.]
const ISP_ARG: u32 = 0xEB10_0000;
/// ROM address range (sanity check before jumping).
const ROM: core::ops::Range<usize> = 0x1300_0000..0x1302_0000;

/// Enter the NXP ROM in-system programming mode; resets if the ROM entry
/// does not look valid.
#[allow(unsafe_code)]
pub fn enter_isp() -> ! {
    // SAFETY: reads one word of the boot ROM.
    let f = unsafe { (ROM_API_TREE as *const usize).read_volatile() };
    if ROM.contains(&f) {
        cortex_m::interrupt::disable();
        let arg = ISP_ARG;
        // SAFETY: documented ROM entry point taking a pointer to the option word;
        // it does not return.
        let run: extern "C" fn(*const u32) = unsafe { core::mem::transmute(f) };
        run(&raw const arg);
    }
    log::error!("isp: ROM API pointer {f:#010x} invalid, resetting");
    cortex_m::peripheral::SCB::sys_reset()
}
