#!/usr/bin/env bash
# Fail if a Cargo variant feature name appears outside board/variants.
#
# Hardware selection is `cfg(feature = "variant-…")` only in
# crates/firmware*/src/board/variants/. A board feature enables capability
# features in Cargo.toml (`expander-tca9555`, `power-lipo`, …); drivers are
# gated by those, and callers ask VariantDescriptor (registered at boot,
# `board::platform`) or the board constants (`board::pins`).
# The shared crate crates/app must not name variants at all, and its only
# Cargo feature is `brief-log` (log format, not hardware).
# See ARCHITECTURE.md §1.6 and §10, docs/plans/v1a/software.md §2 (D38, O-A8).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

status=0
for src in crates/firmware*/src; do
    [[ -d "$src" ]] || continue
    hits="$(grep -RIn --exclude-dir=variants 'variant-' "$src" || true)"
    if [[ -n "$hits" ]]; then
        printf '%s\n' "$hits" >&2
        echo "error: \`variant-\` outside $src/board/variants/" >&2
        status=1
    fi
done

hits="$(grep -RIn 'variant-' crates/app/src || true)"
if [[ -n "$hits" ]]; then
    printf '%s\n' "$hits" >&2
    echo "error: \`variant-\` in crates/app (shared code must not know the board)" >&2
    status=1
fi
hits="$(grep -RIn 'feature = "' crates/app/src | grep -v 'feature = "brief-log"' || true)"
if [[ -n "$hits" ]]; then
    printf '%s\n' "$hits" >&2
    echo "error: Cargo feature in crates/app other than brief-log (hardware goes to the chip crates)" >&2
    status=1
fi
exit "$status"
