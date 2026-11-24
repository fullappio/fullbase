#!/usr/bin/env bash
# Runnable proof for the legacy `X-Appwrite-Response-Format` negotiation.
#
#   crates/fullboard/migration/fixtures/compat-proof.sh
#
# Compiles `crates/fullboard/worker/src/compat.rs` as a standalone test harness: it needs no
# Worker bundle, no D1 database and no `worker` runtime, and it keeps working while another
# agent's in-progress edits leave the rest of the crate uncompilable.
#
# The harness is `compat-proof.rs` in this directory; it covers the required matrix
# (V16/V27/V30, absent header, newer-header warning, unknown version) and all of the
# `#[cfg(test)]` unit tests declared in `compat.rs`.
#
# `CARGO_TARGET_DIR` is honoured; otherwise the workspace `target/` is searched for a
# `serde_json` rlib. If none exists, build the dependencies once:
#
#   cargo +1.99.1 build -p fullboard-worker --offline --lib
#
# (the crate itself may fail; the dependencies are built first).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
target="${CARGO_TARGET_DIR:-$root/target}"
source="$here/compat-proof.rs"
binary="$(mktemp "${TMPDIR:-/tmp}/compat-proof.XXXXXX")"
trap 'rm -f "$binary"' EXIT

candidates=()
while IFS= read -r candidate; do
  candidates+=("$candidate")
done < <(find "$target" -name 'libserde_json-*.rlib' -printf '%T@ %p\n' 2>/dev/null | sort -rn | cut -d' ' -f2-)

if [ "${#candidates[@]}" -eq 0 ]; then
  echo "compat-proof: no serde_json rlib under $target" >&2
  echo "compat-proof: run 'cargo +1.99.1 build -p fullboard-worker --offline --lib' once to build dependencies" >&2
  exit 1
fi

for serde_json in "${candidates[@]}"; do
  if rustup run 1.99.1 rustc --edition 2024 --test \
    -L "dependency=$(dirname "$serde_json")" \
    --extern "serde_json=$serde_json" \
    -o "$binary" "$source" 2>"$binary.log"; then
    rm -f "$binary.log"
    echo "compat-proof: compiling against $serde_json"
    "$binary" --test-threads=1
    exit $?
  fi
done

cat "$binary.log" >&2
rm -f "$binary.log"
echo "compat-proof: no usable serde_json rlib under $target" >&2
exit 1