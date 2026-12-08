//! Host-testable helpers for values typed in the menus.

pub const PW_BLANK_CHAR: u8 = 164;

/// Parses 17 digits `###.###.###.###:#####` (no separators).
pub fn parse_ip_endpoint(digits: &str) -> Option<([u8; 4], u16)> {
    if digits.len() != 17 {
        return None;
    }
    let oct = |s: &str| s.parse::<u8>().ok();
    let ip = [
        oct(&digits[0..3])?,
        oct(&digits[3..6])?,
        oct(&digits[6..9])?,
        oct(&digits[9..12])?,
    ];
    let port: u16 = digits[12..17].parse().ok()?;
    Some((ip, port))
}

/// Password picker step (ASCII 32..126, blank = 164).
pub fn step_pw_char(cur: u8, cw: bool) -> u8 {
    if cur == PW_BLANK_CHAR {
        return if cw { b'B' } else { b'@' };
    }
    let mut c = cur as i32;
    if cw {
        c -= 1;
        if c < 32 {
            c = 126;
        }
    } else {
        c += 1;
        if c > 126 {
            c = 32;
        }
    }
    c as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_endpoint() {
        let (ip, port) = parse_ip_endpoint("19216800400102560").unwrap();
        assert_eq!(ip, [192, 168, 4, 1]);
        assert_eq!(port, 2560);
    }

    #[test]
    fn pw_char_step() {
        assert_eq!(step_pw_char(PW_BLANK_CHAR, true), b'B');
        assert_eq!(step_pw_char(b'A', false), b'B');
    }
}
