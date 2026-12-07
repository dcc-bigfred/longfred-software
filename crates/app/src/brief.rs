//! Errors in `warn` / `error` logs.
//!
//! [`Brief`]`(&e)` formats like `e` in development images. With the feature
//! `brief-log` (v1b release images, `log-warn` of `longfred-firmware-lpc55`;
//! not in the ESP32-C6 images) it prints only the variant of an enum: `#2` is the
//! third variant, or the explicit discriminant if the enum has one. The
//! `Debug` code of the error types, of their nested errors and their names
//! then stays out of the flash (AX image −7 KiB, `mem-optimizations.md`
//! §10). Full errors: a development image (`make … V1B_LOG=dev`).
//!
//! The same module is in `longfred-80211` (`longfred_80211::brief`, for the
//! drivers); `longfred-app` does not depend on that crate.

use core::fmt;
use core::hash::{Hash, Hasher};

/// Log wrapper of an enum value (see the module docs). Use it only with
/// enums: for other types the variant number is meaningless.
pub struct Brief<'a, T>(pub &'a T);

impl<T: fmt::Debug> fmt::Debug for Brief<'_, T> {
    #[cfg(feature = "brief-log")]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_variant(f, variant(self.0))
    }

    #[cfg(not(feature = "brief-log"))]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0, f)
    }
}

/// Variant number of an enum value, or its explicit discriminant.
///
/// It reads the integer that [`core::mem::discriminant`] feeds to a hasher
/// (`Hash` of `Discriminant` hashes only that integer). That keeps the
/// generic part to a tag read per type, where `Debug` of `Discriminant`
/// would format again for every type.
#[must_use]
pub fn variant<T>(v: &T) -> u64 {
    let mut tag = Tag(0);
    core::mem::discriminant(v).hash(&mut tag);
    tag.0
}

/// Not generic, so it is in the image once.
#[cfg_attr(not(feature = "brief-log"), allow(dead_code))]
fn write_variant(f: &mut fmt::Formatter<'_>, n: u64) -> fmt::Result {
    write!(f, "#{n}")
}

/// Hasher that keeps the last integer written to it (little-endian targets).
struct Tag(u64);

impl Hasher for Tag {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut b = [0u8; 8];
        let n = bytes.len().min(8);
        b[..n].copy_from_slice(&bytes[..n]);
        self.0 = u64::from_le_bytes(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    #[allow(dead_code)]
    enum Plain {
        A,
        B(u8),
        C { x: u16 },
    }

    #[derive(Debug)]
    #[repr(u8)]
    #[allow(dead_code)]
    enum Explicit {
        Low = 3,
        High = 0x81,
    }

    #[derive(Debug)]
    #[allow(dead_code)]
    enum Nested {
        Io(Plain),
        Timeout(&'static str),
    }

    #[test]
    fn variant_numbers() {
        assert_eq!(variant(&Plain::A), 0);
        assert_eq!(variant(&Plain::B(7)), 1);
        assert_eq!(variant(&Plain::C { x: 9 }), 2);
        assert_eq!(variant(&Explicit::Low), 3);
        assert_eq!(variant(&Explicit::High), 0x81);
        // Niche layout: the tag is not a stored byte.
        assert_eq!(variant(&Nested::Io(Plain::C { x: 1 })), 0);
        assert_eq!(variant(&Nested::Timeout("t")), 1);
        assert_eq!(variant(&Some(core::num::NonZeroU8::MIN)), 1);
        assert_eq!(variant(&None::<core::num::NonZeroU8>), 0);
        assert_eq!(variant(&Err::<u8, Plain>(Plain::A)), 1);
    }

    #[test]
    fn formatting() {
        extern crate std;
        let s = std::format!("{:?}", Brief(&Nested::Io(Plain::B(2))));
        if cfg!(feature = "brief-log") {
            assert_eq!(s, "#0");
        } else {
            assert_eq!(s, "Io(B(2))");
        }
    }
}
