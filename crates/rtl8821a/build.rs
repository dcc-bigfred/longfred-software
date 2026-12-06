//! Packs the chip tables (MAC, BB, AGC, RF, power by rate) with LZSS for the
//! flash image (`src/lz.rs` decodes them while they are applied); the plain
//! tables in `src/` stay the reference for the tests. The power limits stay
//! plain: they are looked up per rate at every channel change.

#[allow(dead_code, reason = "only the table constants are used here")]
#[path = "src/tables.rs"]
mod tables;
#[allow(dead_code, reason = "only the table constants are used here")]
#[path = "src/txpower_tables.rs"]
mod txpower_tables;

use std::fmt::Write as _;

/// Window 1024 bytes (10-bit offset), match 3..=66 bytes (6-bit length).
const WINDOW: usize = 1 << 10;
const MIN: usize = 3;
const MAX: usize = MIN + (1 << 6) - 1;

/// Greedy LZSS: per 8 items a flag byte (bit set = literal), a match is a
/// little-endian `u16` of `offset - 1` (bits 9:0) and `len - 3` (15:10).
fn pack(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let flag_at = out.len();
        out.push(0u8);
        for bit in 0..8 {
            if i >= data.len() {
                break;
            }
            let (mut best, mut best_off) = (0, 0);
            for j in i.saturating_sub(WINDOW)..i {
                let mut k = 0;
                while k < MAX && i + k < data.len() && data[j + k] == data[i + k] {
                    k += 1;
                }
                if k > best {
                    best = k;
                    best_off = i - j;
                }
            }
            if best >= MIN {
                let t = u16::try_from((best_off - 1) | (best - MIN) << 10).unwrap_or(0);
                out.extend_from_slice(&t.to_le_bytes());
                i += best;
            } else {
                out[flag_at] |= 1 << bit;
                out.push(data[i]);
                i += 1;
            }
        }
    }
    out
}

fn emit(src: &mut String, name: &str, doc: &str, data: &[u8]) {
    let p = pack(data);
    let _ = writeln!(src, "/// {doc} (LZSS, {} → {} bytes).", data.len(), p.len());
    let _ = write!(
        src,
        "pub const {name}: Packed = Packed {{ len: {}, data: &[",
        data.len()
    );
    for b in &p {
        let _ = write!(src, "{b},");
    }
    let _ = writeln!(src, "] }};");
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/tables.rs");
    println!("cargo:rerun-if-changed=src/txpower_tables.rs");
    let mut src = String::new();
    emit(
        &mut src,
        "MAC",
        "`rtw8821a_mac`",
        &words(tables::RTW8821A_MAC),
    );
    emit(
        &mut src,
        "AGC",
        "`rtw8821a_agc`",
        &words(tables::RTW8821A_AGC),
    );
    emit(&mut src, "BB", "`rtw8821a_bb`", &words(tables::RTW8821A_BB));
    emit(
        &mut src,
        "RF_A",
        "`rtw8821a_rf_a`",
        &words(tables::RTW8821A_RF_A),
    );
    let pg: Vec<u32> = txpower_tables::RTW8821A_BB_PG
        .iter()
        .flatten()
        .copied()
        .collect();
    emit(
        &mut src,
        "BB_PG",
        "`rtw8821a_bb_pg`, rows of 6 words",
        &words(&pg),
    );
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    if let Err(e) = std::fs::write(out.join("packed_tables.rs"), src) {
        println!("cargo:warning=packed tables not written: {e}");
    }
}
