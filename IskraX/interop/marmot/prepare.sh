#!/bin/bash
set -euo pipefail

if [[ $# != 2 || -e "$2" || -L "$2" ]]; then
    printf 'Usage: bash prepare.sh /path/to/mdk /path/to/new-build-directory\n' >&2
    exit 2
fi

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
root=$(cd -- "$here/../../.." && pwd -P)
mdk_pin=6ef5a3480b93e1f7ba7ab2f12b997b6ce535b91b
if [[ "$(git -C "$1" rev-parse HEAD)" != "$mdk_pin" ]]; then
    printf 'MDK checkout must be at %s\n' "$mdk_pin" >&2
    exit 2
fi
work="$2"
mkdir -p "$work/mdk" "$work/runner/src"
git -C "$1" archive "$mdk_pin" | tar -x -C "$work/mdk"
git -C "$work/mdk" apply "$root/prototypes/iskra-x-stage0/mdk-draft08-rng.patch"
git -C "$work/mdk" apply "$here/mdk-classic-host-storage.patch"
cp "$here/"*.rs "$work/runner/src/"
cp "$here/"*.sql "$work/runner/src/"
cp "$here/runner.lock" "$work/runner/Cargo.lock"

# JSON string escaping is valid for this TOML path. Patched MDK lives beside
# this package, so all MDK dependencies retain relocatable paths.
python3 - "$here/runner.toml" "$root/IskraX/crates/iskra-core" > "$work/runner/Cargo.toml" <<'PY'
import json
import pathlib
import sys

template = pathlib.Path(sys.argv[1]).read_text()
print(template.replace("@ISKRA_CORE@", json.dumps(sys.argv[2])))
PY
