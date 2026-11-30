//! RSN element and key data encapsulations (§9.4.2.24, §12.7.2).

/// RSN element for WPA2-PSK with CCMP (group and pairwise), no PMF:
/// version 1, group 00-0F-AC:4, pairwise {00-0F-AC:4}, AKM {00-0F-AC:2},
/// capabilities 0.
pub const RSNE_WPA2_PSK_CCMP: [u8; 22] = [
    0x30, 0x14, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00,
    0x00, 0x0F, 0xAC, 0x02, 0x00, 0x00,
];

/// GTK KDE: type 0xDD, OUI 00-0F-AC, data type 1.
const KDE_GTK: [u8; 4] = [0x00, 0x0F, 0xAC, 0x01];

/// Group key received in message 3 / group message 1.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Gtk {
    /// Key index (1..=3).
    pub index: u8,
    /// Key bytes (16 for CCMP).
    pub key: heapless::Vec<u8, 32>,
}

/// Walk decrypted key data and return the GTK KDE, if any.
#[must_use]
pub fn find_gtk(key_data: &[u8]) -> Option<Gtk> {
    let mut i = 0;
    while i + 2 <= key_data.len() {
        let id = key_data[i];
        let len = usize::from(key_data[i + 1]);
        // 0xDD with length 0 is padding: rest is padding.
        if id == 0xDD && len == 0 {
            break;
        }
        let body = key_data.get(i + 2..i + 2 + len)?;
        if id == 0xDD && len >= 6 && body[..4] == KDE_GTK {
            let index = body[4] & 0x03;
            let mut key = heapless::Vec::new();
            key.extend_from_slice(&body[6..]).ok()?;
            return Some(Gtk { index, key });
        }
        i += 2 + len;
    }
    None
}

/// First RSN element (0x30) in decrypted key data.
#[must_use]
pub fn find_rsne(key_data: &[u8]) -> Option<&[u8]> {
    let mut i = 0;
    while i + 2 <= key_data.len() {
        let id = key_data[i];
        let len = usize::from(key_data[i + 1]);
        if id == 0xDD && len == 0 {
            break;
        }
        let elem = key_data.get(i..i + 2 + len)?;
        if id == 0x30 {
            return Some(elem);
        }
        i += 2 + len;
    }
    None
}

/// Append a GTK KDE.
pub fn push_gtk_kde<const N: usize>(out: &mut heapless::Vec<u8, N>, gtk: &Gtk) -> Option<()> {
    let len = u8::try_from(6 + gtk.key.len()).ok()?;
    out.extend_from_slice(&[0xDD, len]).ok()?;
    out.extend_from_slice(&KDE_GTK).ok()?;
    out.extend_from_slice(&[gtk.index & 0x03, 0]).ok()?;
    out.extend_from_slice(&gtk.key).ok()
}

/// Pad key data for AES key wrap: at least 16 bytes, multiple of 8, padding
/// `0xDD 0x00 ...` (§12.7.2).
pub fn pad_key_data<const N: usize>(out: &mut heapless::Vec<u8, N>) -> Option<()> {
    if out.len() < 16 || !out.len().is_multiple_of(8) {
        out.push(0xDD).ok()?;
        while out.len() < 16 || !out.len().is_multiple_of(8) {
            out.push(0x00).ok()?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gtk_kde_roundtrip_with_padding() {
        let mut kd: heapless::Vec<u8, 128> = heapless::Vec::new();
        let _ = kd.extend_from_slice(&RSNE_WPA2_PSK_CCMP);
        let mut key = heapless::Vec::new();
        let _ = key.extend_from_slice(&[9u8; 16]);
        let gtk = Gtk { index: 1, key };
        assert!(push_gtk_kde(&mut kd, &gtk).is_some());
        assert!(pad_key_data(&mut kd).is_some());
        assert_eq!(kd.len() % 8, 0);
        assert_eq!(find_gtk(&kd), Some(gtk));
        assert_eq!(find_rsne(&kd), Some(&RSNE_WPA2_PSK_CCMP[..]));
    }
}
