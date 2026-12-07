//! `aic_userconfig_8800dw.txt` / `_8800dc.txt`: transmit power and crystal
//! settings sent to the firmware during bring-up. Defaults are the driver's
//! compiled-in `userconfig_info` (`rwnx_platform.c`); the file, when present in
//! the `LFAB` container, overrides them with the same parser rules as
//! `rwnx_plat_userconfig_parsing`: `key=value` lines, `#` comment lines, only
//! `-` and digits of the value are kept.

/// `txpwr_lvl_conf_v2_t` (35 bytes on the wire).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxPwrLvlV2 {
    pub enable: u8,
    /// 1M, 2M, 5M5, 11M, 6M, 9M, 12M, 18M, 24M, 36M, 48M, 54M
    pub pwrlvl_11b_11ag_2g4: [i8; 12],
    /// MCS0..MCS9
    pub pwrlvl_11n_11ac_2g4: [i8; 10],
    /// MCS0..MCS11
    pub pwrlvl_11ax_2g4: [i8; 12],
}

/// `txpwr_ofst_conf_t` (8 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TxPwrOfst {
    pub enable: u8,
    pub chan_1_4: i8,
    pub chan_5_9: i8,
    pub chan_10_13: i8,
    pub chan_36_64: i8,
    pub chan_100_120: i8,
    pub chan_122_140: i8,
    pub chan_142_165: i8,
}

/// Bring-up settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserConfig {
    pub txpwr_lvl_v2: TxPwrLvlV2,
    pub loss_enable_2g4: u8,
    pub loss_value_2g4: i8,
    pub txpwr_ofst: TxPwrOfst,
    pub xtal_enable: u8,
    pub xtal_cap: u8,
    pub xtal_cap_fine: u8,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            txpwr_lvl_v2: TxPwrLvlV2 {
                enable: 1,
                pwrlvl_11b_11ag_2g4: [20, 20, 20, 20, 20, 20, 20, 20, 18, 18, 16, 16],
                pwrlvl_11n_11ac_2g4: [20, 20, 20, 20, 18, 18, 16, 16, 16, 16],
                pwrlvl_11ax_2g4: [20, 20, 20, 20, 18, 18, 16, 16, 16, 16, 15, 15],
            },
            loss_enable_2g4: 0,
            loss_value_2g4: 0,
            // Driver default: offsets enabled (all zero) — sent unless the
            // file says `ofst_enable=0` (the shipped DW file does).
            txpwr_ofst: TxPwrOfst {
                enable: 1,
                ..TxPwrOfst::default()
            },
            xtal_enable: 0,
            xtal_cap: 24,
            xtal_cap_fine: 31,
        }
    }
}

/// `rwnx_atoi`: optional leading `-`, decimal digits.
fn atoi(v: &str) -> i32 {
    let (neg, digits) = v.strip_prefix('-').map_or((false, v), |d| (true, d));
    let mut r: i32 = 0;
    for c in digits.bytes() {
        if !c.is_ascii_digit() {
            return 0;
        }
        r = r.wrapping_mul(10).wrapping_add(i32::from(c - b'0'));
    }
    if neg { -r } else { r }
}

#[allow(clippy::cast_possible_truncation)]
fn as_i8(v: i32) -> i8 {
    v as i8
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn as_u8(v: i32) -> u8 {
    v as u8
}

impl UserConfig {
    /// Apply a userconfig file (ASCII). Unknown keys are ignored.
    pub fn parse(&mut self, text: &[u8]) {
        for line in text.split(|&b| b == b'\n' || b == b'\r') {
            if line.first() == Some(&b'#') {
                continue;
            }
            let Some(eq) = line.iter().position(|&b| b == b'=') else {
                continue;
            };
            let (key, value) = (&line[..eq], &line[eq + 1..]);
            let mut buf = [0u8; 16];
            let mut n = 0;
            for &b in value {
                if (b == b'-' || b.is_ascii_digit()) && n < buf.len() {
                    buf[n] = b;
                    n += 1;
                }
            }
            if key.is_empty() || n == 0 {
                continue;
            }
            let (Ok(key), Ok(value)) = (core::str::from_utf8(key), core::str::from_utf8(&buf[..n]))
            else {
                continue;
            };
            self.set(key, atoi(value));
        }
    }

    fn set(&mut self, key: &str, v: i32) {
        const B: [&str; 12] = [
            "1m", "2m", "5m5", "11m", "6m", "9m", "12m", "18m", "24m", "36m", "48m", "54m",
        ];
        let lvl = &mut self.txpwr_lvl_v2;
        if let Some(rate) = key
            .strip_prefix("lvl_11b_11ag_")
            .and_then(|k| k.strip_suffix("_2g4"))
        {
            if let Some(i) = B.iter().position(|r| *r == rate) {
                lvl.pwrlvl_11b_11ag_2g4[i] = as_i8(v);
            }
            return;
        }
        if let Some(i) = key
            .strip_prefix("lvl_11n_11ac_mcs")
            .and_then(|k| k.strip_suffix("_2g4"))
            .and_then(|k| k.parse::<usize>().ok())
        {
            if let Some(slot) = lvl.pwrlvl_11n_11ac_2g4.get_mut(i) {
                *slot = as_i8(v);
            }
            return;
        }
        if let Some(i) = key
            .strip_prefix("lvl_11ax_mcs")
            .and_then(|k| k.strip_suffix("_2g4"))
            .and_then(|k| k.parse::<usize>().ok())
        {
            if let Some(slot) = lvl.pwrlvl_11ax_2g4.get_mut(i) {
                *slot = as_i8(v);
            }
            return;
        }
        let o = &mut self.txpwr_ofst;
        match key {
            "enable" => lvl.enable = as_u8(v),
            "loss_enable_2g4" => self.loss_enable_2g4 = as_u8(v),
            "loss_value_2g4" => self.loss_value_2g4 = as_i8(v),
            "ofst_enable" => o.enable = as_u8(v),
            "ofst_chan_1_4" => o.chan_1_4 = as_i8(v),
            "ofst_chan_5_9" => o.chan_5_9 = as_i8(v),
            "ofst_chan_10_13" => o.chan_10_13 = as_i8(v),
            "ofst_chan_36_64" => o.chan_36_64 = as_i8(v),
            "ofst_chan_100_120" => o.chan_100_120 = as_i8(v),
            "ofst_chan_122_140" => o.chan_122_140 = as_i8(v),
            "ofst_chan_142_165" => o.chan_142_165 = as_i8(v),
            "xtal_enable" => self.xtal_enable = as_u8(v),
            "xtal_cap" => self.xtal_cap = as_u8(v),
            "xtal_cap_fine" => self.xtal_cap_fine = as_u8(v),
            _ => {}
        }
    }

    /// Power levels as sent (`rwnx_send_txpwr_lvl_req`: the 2.4 GHz loss is
    /// subtracted when enabled).
    #[must_use]
    pub fn effective_txpwr_lvl(&self) -> TxPwrLvlV2 {
        let mut l = self.txpwr_lvl_v2;
        if self.loss_enable_2g4 == 1 {
            let loss = self.loss_value_2g4;
            for p in l
                .pwrlvl_11b_11ag_2g4
                .iter_mut()
                .chain(l.pwrlvl_11n_11ac_2g4.iter_mut())
                .chain(l.pwrlvl_11ax_2g4.iter_mut())
            {
                *p = p.wrapping_sub(loss);
            }
        }
        l
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The DW file shipped with the driver (values equal the defaults except
    /// `ofst_enable=0`).
    const SHIPPED_DW: &str = "# comment\nenable=1\nlvl_11b_11ag_1m_2g4=20\nlvl_11b_11ag_24m_2g4=18\n\
lvl_11n_11ac_mcs9_2g4=16\nlvl_11ax_mcs11_2g4=15\nloss_enable_2g4=0\nloss_value_2g4=2\n\
ofst_enable=0\nofst_chan_1_4=0\nxtal_enable=0\nxtal_cap=24\nxtal_cap_fine=31\n";

    #[test]
    fn shipped_file_disables_offsets_only() {
        let mut c = UserConfig::default();
        c.parse(SHIPPED_DW.as_bytes());
        let mut expect = UserConfig::default();
        expect.txpwr_ofst.enable = 0;
        expect.loss_value_2g4 = 2;
        assert_eq!(c, expect);
    }

    #[test]
    fn values_negative_garbage_and_loss() {
        let mut c = UserConfig::default();
        c.parse(b"lvl_11ax_mcs3_2g4 = 1 2\r\nofst_chan_5_9=-3\nloss_enable_2g4=1\nloss_value_2g4=2\nbogus\n");
        // Key with a space before '=' does not match (driver: strcmp).
        assert_eq!(c.txpwr_lvl_v2.pwrlvl_11ax_2g4[3], 20);
        assert_eq!(c.txpwr_ofst.chan_5_9, -3);
        let e = c.effective_txpwr_lvl();
        assert_eq!(e.pwrlvl_11b_11ag_2g4[0], 18);
        assert_eq!(e.pwrlvl_11ax_2g4[11], 13);
    }

    #[test]
    fn atoi_matches_driver() {
        assert_eq!(atoi("12"), 12);
        assert_eq!(atoi("-5"), -5);
        assert_eq!(atoi("1-2"), 0);
    }
}
