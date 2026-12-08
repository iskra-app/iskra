#!/bin/bash
set -euo pipefail

if [[ $# != 2 || ( "$2" != classic && "$2" != classic-adapter && "$2" != classic-sdk && "$2" != serve-sdk-fixture && "$2" != native-smoke ) ]]; then
    printf 'Usage: bash run.sh /path/to/mdk classic|classic-adapter|classic-sdk|serve-sdk-fixture|native-smoke\n' >&2
    exit 2
fi

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
root=$(cd -- "$here/../../.." && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/iskra-marmot.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
bash "$here/prepare.sh" "$1" "$work/source"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$root/IskraX/target/marmot-interop"}"
export RUST_MIN_STACK=16777216
ulimit -s 32768
cargo build --offline --locked --features fixture --bin iskra-marmot-lifecycle --manifest-path "$work/source/runner/Cargo.toml"
binary="$CARGO_TARGET_DIR/debug/iskra-marmot-lifecycle"
if [[ $(uname -s) == Darwin ]]; then
    /usr/bin/sandbox-exec -f "$root/prototypes/iskra-x-stage0/loopback.sb" "$binary" "$2"
else
    "$binary" "$2"
fi
