#!/usr/bin/env bash
# Fail if a Cargo variant feature name appears outside board/variants.
#
# Hardware selection is `cfg(feature = "variant-…")` only in
# crates/firmware*/src/board/variants/. Callers ask VariantDescriptor
# (registered at boot, `board::platform`) or board::spawn_inputs.
# The shared crate crates/app must not name variants at all.
# See ARCHITECTURE.md §1.6 and §10, docs/plans/v1b/software.md §3.1.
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
exit "$status"
