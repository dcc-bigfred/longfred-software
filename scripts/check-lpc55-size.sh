#!/usr/bin/env bash
# LongFred v1b (LPC55S69): release build + flash/RAM budget (plan v1b §5.3).
#
#   ./scripts/check-lpc55-size.sh            # build and check the three images
#   ./scripts/check-lpc55-size.sh --no-build # check the existing default ELF
#
# Images (plan v1b D33), one Wi-Fi driver each: longfred-v1b (AIC8800,
# default features), longfred-v1b-rtl (feature image-rtl, RTL8811AU),
# longfred-v1b-ax (feature image-ax, RTL8852BU). Non-default images are built
# into target/<image>/.
#
# Budgets: application <= 608 KiB flash (ACTIVE slot 612 KiB, 0x4000..0x9D000,
# minus a margin); static RAM (.data + .bss + .uninit) <= 224 KiB of the
# 256 KiB RAM region. Bootloader (crates/bootloader-lpc55) <= 16 KiB flash
# (0x0..0x4000).
#
# Stack (mem-optimizations.md S2): `longfred-image stack-depth` finds the
# deepest chain of direct calls (frames from the code, no indirect calls) and
# fails unless the RAM above the statics holds it + 20 % + 4 KiB for
# interrupts. The real high-water mark still needs a measurement on the board.
#
# Panic locations (A1): the release images must not carry source paths
# (`/home/...`, `/rustc/...`, cargo registry) — they come back with every
# `Location` when something formats `PanicInfo` again. At most PATHS_MAX
# strings (log call sites of `warn` / `error` keep ~20).
#
# Driver overlay (D36, D37, image longfred-v1b-ax): two phases that take
# turns in SRAMX (32 KiB) and SRAM4 (16 KiB) — `.ovl_start_x` / `.ovl_start_4`
# and `.ovl_run_x` / `.ovl_run_4` — are not in the flash; the linker enforces
# their regions, here the U2 slot (124 KiB of data, both phases) and
# `longfred-image overlay-refs` (only the AX dongle session may refer to the
# overlay, and neither phase to the other one). `.text_keep` (driver code
# the overlay patterns must leave resident) counts as flash.
set -euo pipefail
export LC_ALL=C  # decimal point for printf / bc

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRATE="$ROOT/crates/firmware-lpc55"
ELF="$CRATE/target/thumbv8m.main-none-eabihf/release/longfred-v1b"
FLASH_BUDGET=$((608 * 1024))
OVL_BUDGET=$((124 * 1024))
BOOT_BUDGET=$((16 * 1024))
RAM_BUDGET=$((224 * 1024))
PATHS_MAX=48

check() {
    local name="$1" elf="$2"
    [[ -f "$elf" ]] || { echo "error: missing ELF $elf" >&2; return 1; }
    local vt text rodata data bss ovl ovl_start ovl_run
    read -r vt text rodata data bss ovl_start ovl_run < <(size -A "$elf" | awk '
        $1==".vector_table"{v=$2} $1==".text"||$1==".text_keep"{t+=$2} $1==".rodata"{r=$2}
        $1==".data"{d=$2} $1==".bss"||$1==".uninit"{b+=$2}
        $1 ~ /^\.ovl_start_/{s+=$2} $1 ~ /^\.ovl_run_/{u+=$2}
        END{print v+0, t+0, r+0, d+0, b+0, s+0, u+0}')
    ovl=$((ovl_start + ovl_run))
    local flash=$((vt + text + rodata + data))
    local ram=$((data + bss))
    printf '%-26s flash %6.1f KiB / %d KiB (%3d%%)   static RAM %6.1f KiB / %d KiB (%3d%%)\n' \
        "$name" "$(echo "$flash/1024" | bc -l)" $((FLASH_BUDGET / 1024)) $((flash * 100 / FLASH_BUDGET)) \
        "$(echo "$ram/1024" | bc -l)" $((RAM_BUDGET / 1024)) $((ram * 100 / RAM_BUDGET))
    local st=0
    (( flash <= FLASH_BUDGET )) || { echo "error: $name: flash budget exceeded" >&2; st=1; }
    (( ram <= RAM_BUDGET )) || { echo "error: $name: static RAM budget exceeded" >&2; st=1; }
    local paths
    local ro_off ro_size
    read -r ro_off ro_size < <(readelf -SW "$elf" | sed 's/^ *\[ *[0-9]*\]//' |
        awk '$1==".rodata"{print strtonum("0x"$4), strtonum("0x"$5)}')
    paths=$(tail -c +$((ro_off + 1)) "$elf" | head -c "$ro_size" | strings -n 8 |
        grep -c -e '/home/' -e '/rustc/' -e '/.cargo/' || true)
    (( paths <= PATHS_MAX )) || {
        echo "error: $name: $paths source paths in .rodata (> $PATHS_MAX; panic locations back?)" >&2
        st=1
    }
    (cd "$ROOT" && cargo run -q -p longfred-image-tool --target x86_64-unknown-linux-gnu -- \
        stack-depth "$elf") || st=1
    if (( ovl > 0 )); then
        printf '%-26s overlay %4.1f KiB / %d KiB (U2 slot): phase start %4.1f, run %4.1f KiB / 48 KiB\n' "" \
            "$(echo "$ovl/1024" | bc -l)" $((OVL_BUDGET / 1024)) \
            "$(echo "$ovl_start/1024" | bc -l)" "$(echo "$ovl_run/1024" | bc -l)"
        (( ovl <= OVL_BUDGET )) || { echo "error: $name: overlay larger than its U2 slot" >&2; st=1; }
        (cd "$ROOT" && cargo run -q -p longfred-image-tool --target x86_64-unknown-linux-gnu -- \
            overlay-refs "$elf") || st=1
    fi
    return "$st"
}

status=0
if [[ "${1:-}" == "--no-build" ]]; then
    check "longfred-v1b" "$ELF" || status=1
    exit "$status"
fi
BOOT="$ROOT/crates/bootloader-lpc55"
(cd "$BOOT" && cargo build --release --quiet)
boot_elf="$BOOT/target/thumbv8m.main-none-eabihf/release/longfred-v1b-boot"
boot_flash=$(size -A "$boot_elf" | awk '$1==".vector_table"||$1==".text"||$1==".rodata"||$1==".data"{s+=$2} END{print s+0}')
printf '%-26s flash %6.1f KiB / %d KiB\n' "bootloader" "$(echo "$boot_flash/1024" | bc -l)" $((BOOT_BUDGET / 1024))
(( boot_flash <= BOOT_BUDGET )) || { echo "error: bootloader larger than 16 KiB" >&2; status=1; }
(cd "$CRATE" && cargo build --release)
check "longfred-v1b (AIC8800)" "$ELF" || status=1
for img in rtl ax; do
    dir="$CRATE/target/longfred-v1b-$img"
    (cd "$CRATE" && cargo build --release --quiet --target-dir "$dir" \
        --no-default-features --features "image-$img")
    check "longfred-v1b-$img" "$dir/thumbv8m.main-none-eabihf/release/longfred-v1b" || status=1
done
exit "$status"
