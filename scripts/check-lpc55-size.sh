#!/usr/bin/env bash
# LongFred v1b (LPC55S69): release build + flash/RAM budget (plan v1b §5.3).
#
#   ./scripts/check-lpc55-size.sh            # build, report, check
#   ./scripts/check-lpc55-size.sh --no-build # check the existing ELF
#
# Budgets: application <= 560 KiB flash (ACTIVE slot 596 KiB minus margin for
# the embassy-boot layout, W9); static RAM (.data + .bss) <= 224 KiB of the
# 256 KiB RAM region so at least 32 KiB stay for the stack.
set -euo pipefail
export LC_ALL=C  # decimal point for printf / bc

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRATE="$ROOT/crates/firmware-lpc55"
ELF="$CRATE/target/thumbv8m.main-none-eabihf/release/longfred-v1b"
FLASH_BUDGET=$((560 * 1024))
RAM_BUDGET=$((224 * 1024))

if [[ "${1:-}" != "--no-build" ]]; then
    (cd "$CRATE" && cargo build --release)
fi
[[ -f "$ELF" ]] || { echo "error: missing ELF $ELF" >&2; exit 1; }

read -r text rodata data bss < <(size -A "$ELF" | awk '
    $1==".text"{t=$2} $1==".rodata"{r=$2} $1==".data"{d=$2} $1==".bss"{b=$2}
    END{print t+0, r+0, d+0, b+0}')
flash=$((text + rodata + data))
ram=$((data + bss))
printf 'longfred-v1b  flash %6.1f KiB / %d KiB (%3d%%)   static RAM %6.1f KiB / %d KiB (%3d%%)\n' \
    "$(echo "$flash/1024" | bc -l)" $((FLASH_BUDGET / 1024)) $((flash * 100 / FLASH_BUDGET)) \
    "$(echo "$ram/1024" | bc -l)" $((RAM_BUDGET / 1024)) $((ram * 100 / RAM_BUDGET))
status=0
(( flash <= FLASH_BUDGET )) || { echo "error: flash budget exceeded" >&2; status=1; }
(( ram <= RAM_BUDGET )) || { echo "error: static RAM budget exceeded" >&2; status=1; }
exit "$status"
