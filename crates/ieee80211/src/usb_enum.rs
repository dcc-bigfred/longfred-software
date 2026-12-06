//! USB enumeration pieces for the dongle (host-testable): standard SETUP
//! packets, device / configuration descriptor parsing, endpoint selection
//! as `aic8800_fdrv` does it (`aicwf_parse_usb`: interface class
//! `FF/FF/FF`; first bulk IN/OUT = data, second = messages), and the
//! mass-storage eject (Bulk-Only Transport `START STOP UNIT`, `LoEj` = 1).

/// `bmRequestType` / `bRequest` values.
const GET_DESCRIPTOR: u8 = 6;
const SET_ADDRESS: u8 = 5;
const SET_CONFIGURATION: u8 = 9;
const CLEAR_FEATURE: u8 = 1;

pub const DESC_DEVICE: u8 = 1;
pub const DESC_CONFIG: u8 = 2;
const DESC_INTERFACE: u8 = 4;
const DESC_ENDPOINT: u8 = 5;

/// `GET_DESCRIPTOR(type, index)` reading `len` bytes.
#[must_use]
pub fn get_descriptor(kind: u8, index: u8, len: u16) -> [u8; 8] {
    let l = len.to_le_bytes();
    [0x80, GET_DESCRIPTOR, index, kind, 0, 0, l[0], l[1]]
}

#[must_use]
pub fn set_address(addr: u8) -> [u8; 8] {
    [0x00, SET_ADDRESS, addr, 0, 0, 0, 0, 0]
}

#[must_use]
pub fn set_configuration(value: u8) -> [u8; 8] {
    [0x00, SET_CONFIGURATION, value, 0, 0, 0, 0, 0]
}

/// `CLEAR_FEATURE(ENDPOINT_HALT)` on endpoint address `ep`.
#[must_use]
pub fn clear_halt(ep: u8) -> [u8; 8] {
    [0x02, CLEAR_FEATURE, 0, 0, ep, 0, 0, 0]
}

/// Device descriptor essentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceDesc {
    pub max_packet0: u8,
    pub vid: u16,
    pub pid: u16,
    pub num_configs: u8,
}

impl DeviceDesc {
    /// Parse (the first 8 bytes are enough for `max_packet0`).
    #[must_use]
    pub fn parse(d: &[u8]) -> Option<Self> {
        if d.get(1) != Some(&DESC_DEVICE) {
            return None;
        }
        Some(Self {
            max_packet0: *d.get(7)?,
            vid: u16::from_le_bytes(d.get(8..10)?.try_into().ok()?),
            pid: u16::from_le_bytes(d.get(10..12)?.try_into().ok()?),
            num_configs: *d.get(17)?,
        })
    }
}

/// One bulk endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BulkEp {
    pub address: u8,
    pub max_packet: u16,
}

/// What the configuration offers us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    /// Wi-Fi interface (vendor class): AIC8800, RTL8811AU, RTL8852BU.
    Wlan {
        interface: u8,
        data_in: BulkEp,
        data_out: BulkEp,
        msg_in: Option<BulkEp>,
        msg_out: Option<BulkEp>,
        /// All bulk-OUT endpoints in descriptor order (Realtek maps its
        /// TX queues on 2–4 of them, the RTL8852BU on 7).
        bulk_outs: [Option<BulkEp>; MAX_BULK_OUT],
    },
    /// Mass storage (Bulk-Only, SCSI) — the "driver CD" mode.
    MassStorage {
        interface: u8,
        bulk_in: BulkEp,
        bulk_out: BulkEp,
    },
}

/// Bulk-OUT endpoints kept per Wi-Fi function (`rtw8852bu_info.bulkout_id`
/// uses indices 0–6).
pub const MAX_BULK_OUT: usize = 8;

/// Parsed configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub value: u8,
    pub total_len: u16,
    pub function: Option<Function>,
}

/// `wTotalLength` from the first 9 bytes of a configuration descriptor.
#[must_use]
pub fn config_total_len(head: &[u8]) -> Option<u16> {
    (head.get(1) == Some(&DESC_CONFIG)).then_some(())?;
    Some(u16::from_le_bytes(head.get(2..4)?.try_into().ok()?))
}

#[derive(Clone, Copy)]
struct Iface {
    number: u8,
    class: [u8; 3],
}

/// Parse a full configuration descriptor: the first vendor `FF/FF/FF`
/// interface (else the first mass-storage SCSI/BOT interface) and its bulk
/// endpoints in descriptor order.
#[must_use]
pub fn parse_config(d: &[u8]) -> Option<Config> {
    let total_len = config_total_len(d)?;
    let value = *d.get(5)?;
    let mut i = 0usize;
    let mut cur: Option<Iface> = None;
    let mut ins: heapless::Vec<BulkEp, 4> = heapless::Vec::new();
    let mut outs: heapless::Vec<BulkEp, MAX_BULK_OUT> = heapless::Vec::new();
    let mut chosen: Option<Function> = None;
    let finish = |iface: Option<Iface>, ins: &[BulkEp], outs: &[BulkEp]| -> Option<Function> {
        let iface = iface?;
        match iface.class {
            [0xFF, 0xFF, 0xFF] => Some(Function::Wlan {
                interface: iface.number,
                data_in: *ins.first()?,
                data_out: *outs.first()?,
                msg_in: ins.get(1).copied(),
                msg_out: outs.get(1).copied(),
                bulk_outs: core::array::from_fn(|i| outs.get(i).copied()),
            }),
            [0x08, 0x06, 0x50] => Some(Function::MassStorage {
                interface: iface.number,
                bulk_in: *ins.first()?,
                bulk_out: *outs.first()?,
            }),
            _ => None,
        }
    };
    let end = usize::from(total_len).min(d.len());
    while i + 2 <= end {
        let len = usize::from(d[i]);
        if len < 2 || i + len > end {
            break;
        }
        let desc = &d[i..i + len];
        match desc[1] {
            DESC_INTERFACE if len >= 9 => {
                let f = finish(cur, &ins, &outs);
                if matches!(f, Some(Function::Wlan { .. })) {
                    return Some(Config {
                        value,
                        total_len,
                        function: f,
                    });
                }
                if chosen.is_none() {
                    chosen = f;
                }
                // Alternate settings other than 0 are ignored.
                cur = (desc[3] == 0).then_some(Iface {
                    number: desc[2],
                    class: [desc[5], desc[6], desc[7]],
                });
                ins.clear();
                outs.clear();
            }
            DESC_ENDPOINT if len >= 7 && cur.is_some() && desc[3] & 0x03 == 2 => {
                let ep = BulkEp {
                    address: desc[2],
                    max_packet: u16::from_le_bytes([desc[4], desc[5]]) & 0x7FF,
                };
                let _ = if desc[2] & 0x80 != 0 {
                    ins.push(ep)
                } else {
                    outs.push(ep)
                };
            }
            _ => {}
        }
        i += len;
    }
    let f = finish(cur, &ins, &outs);
    let function = if matches!(f, Some(Function::Wlan { .. })) {
        f
    } else {
        chosen.or(f)
    };
    Some(Config {
        value,
        total_len,
        function,
    })
}

/// Bulk-Only command block wrapper: SCSI `START STOP UNIT` with `LoEj` = 1,
/// Start = 0 (eject the virtual CD, the dongle re-enumerates as Wi-Fi).
#[must_use]
pub fn cbw_eject(tag: u32) -> [u8; 31] {
    let mut c = [0u8; 31];
    c[0..4].copy_from_slice(b"USBC");
    c[4..8].copy_from_slice(&tag.to_le_bytes());
    // dCBWDataTransferLength 0, bmCBWFlags 0, LUN 0
    c[14] = 6;
    c[15..21].copy_from_slice(&[0x1B, 0, 0, 0, 0x02, 0]);
    c
}

/// Command status wrapper → `bCSWStatus` (0 = passed) when it answers `tag`.
#[must_use]
pub fn csw_status(csw: &[u8], tag: u32) -> Option<u8> {
    if csw.len() < 13 || &csw[0..4] != b"USBS" || csw[4..8] != tag.to_le_bytes() {
        return None;
    }
    Some(csw[12])
}

impl Function {
    /// Number of bulk-OUT endpoints of a Wi-Fi function (0 otherwise).
    #[must_use]
    pub fn bulk_out_count(&self) -> u8 {
        match self {
            Self::Wlan { bulk_outs, .. } => {
                u8::try_from(bulk_outs.iter().flatten().count()).unwrap_or(0)
            }
            Self::MassStorage { .. } => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TX1U_LIKE: [u8; 9 + 9 + 7 * 4] = [
        9, 2, 46, 0, 1, 1, 0, 0x80, 0xFA, // config, total 46
        9, 4, 0, 0, 4, 0xFF, 0xFF, 0xFF, 0, // vendor interface 0
        7, 5, 0x81, 2, 0x00, 0x02, 0, // bulk IN 1, 512
        7, 5, 0x01, 2, 0x00, 0x02, 0, // bulk OUT 1
        7, 5, 0x82, 2, 0x00, 0x02, 0, // bulk IN 2 (messages)
        7, 5, 0x02, 2, 0x00, 0x02, 0, // bulk OUT 2 (messages)
    ];

    #[test]
    fn setup_packets() {
        assert_eq!(
            get_descriptor(DESC_DEVICE, 0, 18),
            [0x80, 6, 0, 1, 0, 0, 18, 0]
        );
        assert_eq!(set_address(1), [0, 5, 1, 0, 0, 0, 0, 0]);
        assert_eq!(set_configuration(1), [0, 9, 1, 0, 0, 0, 0, 0]);
        assert_eq!(clear_halt(0x81), [2, 1, 0, 0, 0x81, 0, 0, 0]);
    }

    #[test]
    fn device_descriptor() {
        let d = [
            18, 1, 0, 2, 0, 0, 0, 64, 0x9C, 0xA6, 0xDD, 0x88, 0, 1, 1, 2, 3, 1,
        ];
        let dd = DeviceDesc::parse(&d).unwrap_or_else(|| unreachable!());
        assert_eq!(
            (dd.max_packet0, dd.vid, dd.pid, dd.num_configs),
            (64, 0xA69C, 0x88DD, 1)
        );
    }

    #[test]
    fn wlan_endpoints_follow_driver_order() {
        let c = parse_config(&TX1U_LIKE).unwrap_or_else(|| unreachable!());
        assert_eq!(c.value, 1);
        let Some(Function::Wlan {
            data_in,
            data_out,
            msg_in,
            msg_out,
            ..
        }) = c.function
        else {
            unreachable!("{c:?}");
        };
        assert_eq!((data_in.address, data_out.address), (0x81, 0x01));
        assert_eq!(msg_in.map(|e| e.address), Some(0x82));
        assert_eq!(msg_out.map(|e| e.address), Some(0x02));
        assert_eq!(data_in.max_packet, 512);
    }

    #[test]
    fn mass_storage_mode() {
        let msc = [
            9, 2, 32, 0, 1, 1, 0, 0x80, 0x32, //
            9, 4, 0, 0, 2, 0x08, 0x06, 0x50, 0, //
            7, 5, 0x81, 2, 0x00, 0x02, 0, //
            7, 5, 0x02, 2, 0x00, 0x02, 0,
        ];
        let c = parse_config(&msc).unwrap_or_else(|| unreachable!());
        assert!(
            matches!(c.function, Some(Function::MassStorage { bulk_in, bulk_out, .. }) if bulk_in.address == 0x81 && bulk_out.address == 0x02)
        );
    }

    #[test]
    fn eject_cbw_and_csw() {
        let c = cbw_eject(7);
        assert_eq!(&c[0..4], b"USBC");
        assert_eq!(c[14], 6);
        assert_eq!(&c[15..21], &[0x1B, 0, 0, 0, 2, 0]);
        let mut csw = [0u8; 13];
        csw[0..4].copy_from_slice(b"USBS");
        csw[4..8].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(csw_status(&csw, 7), Some(0));
        assert_eq!(csw_status(&csw, 8), None);
    }

    #[test]
    fn garbage_does_not_panic() {
        // Truncated: no usable function, no panic.
        assert_eq!(
            parse_config(&[9, 2, 200, 0, 1, 1]).and_then(|c| c.function),
            None
        );
        let mut junk = TX1U_LIKE;
        junk[9] = 1; // zero-ish length descriptor
        let _ = parse_config(&junk);
        assert!(parse_config(&[0; 3]).is_none());
    }
}
