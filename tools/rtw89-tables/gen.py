#!/usr/bin/env python3
"""rtw8852b_tables.bin for the LFAB container (plan v1b D34, tor WX2).

Reads the table sources of Linux rtw89 (`rtw8852b_table.c`,
`rtw8852b_rfk_table.c`; SPDX GPL-2.0 OR BSD-3-Clause), keeps only the array
definitions and the enum blocks of `core.h` / `phy.h` / `fw.h` they use, and
compiles a small C program that writes the arrays as the C compiler laid
them out: no value is retyped or parsed here.

    python3 -I tools/rtw89-tables/gen.py <rtw89 dir> <out dir>

Writes <out dir>/rtw8852b_tables.bin, <out dir>/tables_layout.rs and
<out dir>/chip_tables.rs (small constant tables of rtw8852b_common.c kept in
the MCU flash: gain registers, CCK thresholds, reg3 lists).

File format (little endian):
    "LF89", u16 version (2), u16 count,
    count x { name: 48 bytes NUL padded, kind u16, elem u16, offset u32, len u32 },
    data.
kind: 1 reg2 (addr u32, data u32), 2 reg5 (flag u8, path u8, 0 u16, addr,
mask, data u32), 3 byrate (band, nss, rs, shf, len u8, 0 x3, data u32),
4 raw bytes (s8 / u8 arrays, C layout; dimensions in tables_layout.rs).
"""

import os
import re
import subprocess
import sys
import tempfile

TABLE_FILES = ["rtw8852b_table.c", "rtw8852b_rfk_table.c"]
ENUM_HEADERS = ["core.h", "phy.h", "fw.h"]
# Containers that only point at the arrays (not dumped).
SKIP_TYPES = (
    "struct rtw89_phy_table",
    "struct rtw89_txpwr_table",
    "struct rtw89_fw_txpwr_track_cfg",
    "struct rtw89_rfe_parms",
    "struct rtw89_rfk_tbl",
)
# Enum constants the driver needs besides the array dimensions.
EXTRA_CONSTS = [
    "RTW89_WW", "RTW89_ETSI", "RTW89_FCC", "RTW89_MKK", "RTW89_REGD_NUM",
    "RTW89_RS_CCK", "RTW89_RS_OFDM", "RTW89_RS_MCS", "RTW89_RS_HEDCM",
    "RTW89_RS_OFFSET", "RTW89_RS_NUM", "RTW89_RS_LMT_NUM", "RTW89_RS_TX_SHAPE_NUM",
    "RTW89_BAND_2G", "RTW89_BAND_5G", "RTW89_BAND_NUM",
    "RTW89_NSS_1", "RTW89_NSS_2", "RTW89_NTX_NUM", "RTW89_BF_NUM",
    "RTW89_2G_BW_NUM", "RTW89_5G_BW_NUM", "RTW89_2G_CH_NUM", "RTW89_5G_CH_NUM",
    "RTW89_RU_NUM", "DELTA_SWINGIDX_SIZE",
    "RTW89_RFK_F_WRF", "RTW89_RFK_F_WM", "RTW89_RFK_F_WS", "RTW89_RFK_F_WC",
    "RTW89_RFK_F_DELAY",
]

SHIM = r"""
#include <stdint.h>
#include <stdio.h>
#include <stdbool.h>
typedef uint8_t u8; typedef int8_t s8; typedef uint16_t u16; typedef uint32_t u32;
#define BIT(n) (1UL << (n))
#define GENMASK(h, l) (((~0UL) << (l)) & (~0UL >> (63 - (h))))
#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))
#define __packed __attribute__((packed))
struct rtw89_reg2_def { u32 addr; u32 data; };
struct rtw89_reg5_def { u8 flag; u8 path; u32 addr; u32 mask; u32 data; };
"""


def blocks(text, start_re):
    """Text blocks from a line matching start_re up to the closing '};'."""
    lines = text.splitlines()
    out, i = [], 0
    while i < len(lines):
        if re.match(start_re, lines[i]):
            j = i
            # Up to the line that closes the definition ("};", also at the
            # end of a line of values).
            while not (lines[j].startswith("}") or lines[j].rstrip().endswith("};")):
                j += 1
            out.append("\n".join(lines[i : j + 1]))
            i = j + 1
        else:
            i += 1
    return out


def defines(text, names_re):
    """#define lines (with continuations) whose name matches names_re."""
    lines = text.splitlines()
    out, i = [], 0
    while i < len(lines):
        if re.match(r"#define (%s)\b" % names_re, lines[i]):
            block = [lines[i]]
            while block[-1].endswith("\\"):
                i += 1
                block.append(lines[i])
            out.append("\n".join(block))
        i += 1
    return out


def arrays(text):
    """(type, name, definition) of the array definitions of a table file."""
    # Join a lone "static" with the next line.
    text = re.sub(r"^static\s*\n", "static ", text, flags=re.M)
    out = []
    for b in blocks(text, r"^(static )?const "):
        head = b.split("=")[0]
        if any(t in head for t in SKIP_TYPES):
            continue
        m = re.match(r"(?:static )?const (struct \w+|s8|u8) (\w+)\s*\[", head)
        if not m:
            sys.exit("unexpected definition: " + head.splitlines()[0])
        out.append((m.group(1), m.group(2), b))
    return out


# Small tables of rtw8852b_common.c for the flash image: (name, C type).
CHIP_TABLES = [
    ("rtw8852bx_btc_preagc_en_defs", "reg3"),
    ("rtw8852bx_btc_preagc_dis_defs", "reg3"),
    ("rtw8852bx_pmac_ht20_mcs7_tbl", "reg3"),
    ("rtw8852bx_sco_barker_threshold", "u32"),
    ("rtw8852bx_sco_cck_threshold", "u32"),
    ("bb_gain_lna", "bb_gain"),
    ("bb_gain_tia", "bb_gain"),
]


def chip_tables(src, tmp, out_dir):
    """chip_tables.rs from the static tables of rtw8852b_common.c (listed)
    and rtw8852b_rfk.c (every one-dimensional u32 / reg3 table)."""
    rd = lambda f: open(os.path.join(src, f), encoding="utf-8").read()
    text = rd("rtw8852b_common.c")
    rfk = rd("rtw8852b_rfk.c")
    want = {n for n, _ in CHIP_TABLES}
    emit = list(CHIP_TABLES)
    defs = []
    for b in blocks(text, r"^static const "):
        m = re.match(r"static const (?:struct \w+|u32) (\w+)\s*\[", b)
        if m and m.group(1) in want:
            defs.append(b)
    for b in blocks(rfk, r"^static const (u32|struct rtw89_reg3_def) "):
        head = b.split("=")[0]
        m = re.match(r"static const (struct rtw89_reg3_def|u32) (\w+)\s*\[[^\]]*\]\s*$", head.strip())
        if not m:
            continue  # two-dimensional tables are not emitted
        defs.append(b)
        emit.append((m.group(2), "reg3" if m.group(1).startswith("struct") else "u32"))
    struct = blocks(text, r"^struct rtw8852bx_bb_gain \{")
    macros = (
        defines(rd("rtw8852b_common.h"), r"BB_PATH_NUM_8852BX")
        + defines(rd("core.h"), r"LNA_GAIN_NUM|TIA_GAIN_NUM")
        + defines(rd("rtw8852b.h"), r"RF_PATH_NUM_8852B")
        + defines(rfk, r"RTW8852B_\w+_NR")
    )
    c = [SHIM, "struct rtw89_reg3_def { u32 addr; u32 mask; u32 data; };", *macros, *struct, *defs]
    c.append("int main(void) {")
    c.append('    printf("//! Small constant tables of `rtw8852b_common.c` / `rtw8852b_rfk.c`, written by\\n'
             '//! `tools/rtw89-tables/gen.py` from Linux `rtw89` (GPL-2.0 OR BSD-3-Clause):\\n'
             '//! values printed by the C compiler.\\n\\n#![allow(missing_docs, clippy::unreadable_literal)]\\n\\n");')
    c.append('    printf("/// `struct rtw8852bx_bb_gain`: registers of paths A / B on 2 GHz\\n'
             '/// (`g`) and 5 GHz (`a`), and the field.\\npub struct BbGainRegs {\\n'
             '    pub g: [u32; 2],\\n    pub a: [u32; 2],\\n    pub mask: u32,\\n}\\n\\n");')
    for name, kind in emit:
        up = name.upper().lstrip("_")
        if kind == "reg3":
            c.append('    printf("/// `%s`: (addr, mask, data).\\npub const %s: [(u32, u32, u32); %%zu] = [\\n", ARRAY_SIZE(%s));' % (name, up, name))
            c.append('    for (size_t i = 0; i < ARRAY_SIZE(%s); i++) printf("    (0x%%x, 0x%%x, 0x%%x),\\n", %s[i].addr, %s[i].mask, %s[i].data);' % (name, name, name, name))
        elif kind == "u32":
            c.append('    printf("/// `%s`.\\npub const %s: [u32; %%zu] = [\\n", ARRAY_SIZE(%s));' % (name, up, name))
            c.append('    for (size_t i = 0; i < ARRAY_SIZE(%s); i++) printf("    0x%%x,\\n", %s[i]);' % (name, name))
        else:
            c.append('    printf("/// `%s`.\\npub const %s: [BbGainRegs; %%zu] = [\\n", ARRAY_SIZE(%s));' % (name, up, name))
            c.append('    for (size_t i = 0; i < ARRAY_SIZE(%s); i++) printf("    BbGainRegs { g: [0x%%x, 0x%%x], a: [0x%%x, 0x%%x], mask: 0x%%x },\\n",'
                     ' %s[i].gain_g[0], %s[i].gain_g[1], %s[i].gain_a[0], %s[i].gain_a[1], %s[i].gain_mask);' % ((name,) * 6))
        c.append('    printf("];\\n");')
    c.append("    return 0;\n}")
    path = os.path.join(tmp, "chip.c")
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(c))
    exe = os.path.join(tmp, "chip")
    subprocess.run(["cc", "-std=gnu11", "-w", "-o", exe, path], check=True)
    with open(os.path.join(out_dir, "chip_tables.rs"), "w", encoding="utf-8") as f:
        subprocess.run([exe], check=True, stdout=f)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    src, out_dir = sys.argv[1], sys.argv[2]
    read = lambda f: open(os.path.join(src, f), encoding="utf-8").read()
    tables = []
    for f in TABLE_FILES:
        tables += arrays(read(f))
    names = [t[1] for t in tables]
    if len(set(names)) != len(names):
        sys.exit("duplicate table names")
    macro_src = read("core.h") + "\n" + read("phy.h")
    macros = defines(
        macro_src, r"DELTA_SWINGIDX_SIZE|RTW89_DECL_RFK_\w+|RTW89_[256]G_(?:CH|BW)_NUM"
    )
    all_enums = []
    for h in ENUM_HEADERS:
        all_enums += blocks(read(h), r"^enum \w+ \{")
    # Only the enums the tables (and the constants below) need, transitively.
    words = lambda t: set(re.findall(r"\b[A-Za-z_]\w*\b", t))
    need = words(" ".join(t[2] for t in tables) + " ".join(macros) + " ".join(EXTRA_CONSTS))
    need |= {"rtw89_band", "rtw89_nss", "rtw89_rate_section"}
    enums, changed = [], True
    while changed:
        changed = False
        for e in all_enums:
            if e in enums:
                continue
            tag = re.match(r"enum (\w+)", e).group(1)
            members = set(re.findall(r"^\s*([A-Z_][A-Z0-9_]*)\s*[=,]", e, flags=re.M))
            if tag in need or members & need:
                enums.append(e)
                need |= words(e)
                changed = True
    kinds = {
        "struct rtw89_reg2_def": (1, 8),
        "struct rtw89_reg5_def": (2, 16),
        "struct rtw89_txpwr_byrate_cfg": (3, 12),
        "s8": (4, 1),
        "u8": (4, 1),
    }
    c = [SHIM, *enums, *macros]
    c.append(
        "struct rtw89_txpwr_byrate_cfg { enum rtw89_band band; enum rtw89_nss nss;"
        " enum rtw89_rate_section rs; u8 shf; u8 len; u32 data; };"
    )
    c += [t[2] for t in tables]
    c.append(
        r"""
static FILE *bin;
static void w8(u8 v) { fputc(v, bin); }
static void w16(u16 v) { w8(v); w8(v >> 8); }
static void w32(u32 v) { w16(v); w16(v >> 16); }
static void reg2(const struct rtw89_reg2_def *d, size_t n) {
    for (size_t i = 0; i < n; i++) { w32(d[i].addr); w32(d[i].data); } }
static void reg5(const struct rtw89_reg5_def *d, size_t n) {
    for (size_t i = 0; i < n; i++) {
        w8(d[i].flag); w8(d[i].path); w16(0); w32(d[i].addr); w32(d[i].mask); w32(d[i].data); } }
static void byr(const struct rtw89_txpwr_byrate_cfg *d, size_t n) {
    for (size_t i = 0; i < n; i++) {
        w8(d[i].band); w8(d[i].nss); w8(d[i].rs); w8(d[i].shf); w8(d[i].len);
        w8(0); w8(0); w8(0); w32(d[i].data); } }
static void raw(const void *p, size_t n) { fwrite(p, 1, n, bin); }
int main(int argc, char **argv) {
    bin = fopen(argv[1], "wb");
    FILE *rs = fopen(argv[2], "w");
"""
    )
    n = len(tables)
    c.append('    raw("LF89", 4); w16(2); w16(%d);' % n)
    c.append("    u32 off = 8 + %d * 60;" % n)
    for ty, name, _ in tables:
        kind, elem = kinds[ty]
        if len(name) >= 48:
            sys.exit("table name too long: " + name)
        c.append('    { char nm[48] = "%s"; raw(nm, 48); }' % name)
        c.append("    w16(%d); w16(%d); w32(off);" % (kind, elem))
        if kind == 4:
            c.append("    w32(sizeof(%s)); off += sizeof(%s);" % (name, name))
        else:
            c.append("    w32(ARRAY_SIZE(%s) * %d); off += ARRAY_SIZE(%s) * %d;" % (name, elem, name, elem))
    for ty, name, _ in tables:
        kind, _ = kinds[ty]
        f = {1: "reg2", 2: "reg5", 3: "byr"}.get(kind)
        if f:
            c.append("    %s(%s, ARRAY_SIZE(%s));" % (f, name, name))
        else:
            c.append("    raw(%s, sizeof(%s));" % (name, name))
    c.append(
        '    fprintf(rs, "//! Layout of `rtw8852b_tables.bin`, written by `tools/rtw89-tables/gen.py`\\n'
        '//! from Linux `rtw89` (GPL-2.0 OR BSD-3-Clause): values printed by the C compiler.\\n\\n'
        '#![allow(missing_docs)]\\n\\n");'
    )
    for k in EXTRA_CONSTS:
        c.append('    fprintf(rs, "pub const %s: usize = %%lu;\\n", (unsigned long)(%s));' % (k, k))
    for ty, name, _ in tables:
        if kinds[ty][0] == 4:
            c.append(
                '    fprintf(rs, "/// `%s` (bytes).\\npub const %s_LEN: usize = %%lu;\\n", '
                "(unsigned long)sizeof(%s));" % (name, name.upper(), name)
            )
    c.append("    fclose(bin); fclose(rs); return 0;\n}")
    with tempfile.TemporaryDirectory(prefix="rtw89-tables-") as tmp:
        dump_c = os.path.join(tmp, "dump.c")
        with open(dump_c, "w", encoding="utf-8") as f:
            f.write("\n".join(c))
        exe = os.path.join(tmp, "dump")
        subprocess.run(["cc", "-std=gnu11", "-w", "-o", exe, dump_c], check=True)
        os.makedirs(out_dir, exist_ok=True)
        subprocess.run(
            [exe, os.path.join(out_dir, "rtw8852b_tables.bin"), os.path.join(out_dir, "tables_layout.rs")],
            check=True,
        )
        chip_tables(src, tmp, out_dir)
    print("%d tables" % n)


if __name__ == "__main__":
    main()
