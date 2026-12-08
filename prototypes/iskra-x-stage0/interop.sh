#!/bin/bash
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 || "$1" != /private/tmp/* || ! -d "$1" ||
      ( $# -eq 2 && "$2" != --lifecycle && "$2" != --lifecycle-policy ) ]]; then
    printf 'Usage: bash interop.sh /private/tmp/iskra-x-stage0-upstream [--lifecycle|--lifecycle-policy]\n' >&2
    exit 2
fi

lab="$(cd -- "$1" && pwd -P)"
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
mdk="$lab/mdk"
amethyst="$lab/amethyst"
mdk_pin=6ef5a3480b93e1f7ba7ab2f12b997b6ce535b91b
amethyst_pin=5b2b9e8afd8ccdfcf7b1e55232a088860045aead
[[ "$(git -C "$mdk" rev-parse HEAD)" == "$mdk_pin" ]]
[[ "$(git -C "$amethyst" rev-parse HEAD)" == "$amethyst_pin" ]]
[[ -x "$lab/amy/amy/bin/amy" && -x "$lab/protoc/bin/protoc" ]]
[[ -x "$mdk/target/debug/wn" && -x "$mdk/target/debug/wnd" ]]

# The upstream script expects these locations when running with --no-build.
mkdir -p "$amethyst/cli/build/install" "$mdk/target/release"
for binary in wn wnd; do
    test -e "$mdk/target/release/$binary" ||
        ln -s "../debug/$binary" "$mdk/target/release/$binary"
    [[ "$mdk/target/release/$binary" -ef "$mdk/target/debug/$binary" ]]
done
test -e "$amethyst/cli/build/install/amy" ||
    ln -s "$lab/amy/amy" "$amethyst/cli/build/install/amy"
[[ "$amethyst/cli/build/install/amy/bin/amy" -ef "$lab/amy/amy/bin/amy" ]]

cases=(
    test_01_keypackage_discovery
    test_02_a_creates_group
    test_03_b_creates_group
    test_04_three_member_group
    test_06_member_removal
    test_10_concurrent_commits
    test_12_offline_catchup
    test_24_media_v2_amy_to_wn
    test_25_media_v2_wn_to_amy
)
if [[ "${2:-}" == --lifecycle* ]]; then
    cases=(test_40_link_amy_new_to_wn_existing)
    if [[ "$2" == --lifecycle-policy ]]; then
        cases+=(iskra_test_initial_inactivity_protection)
    fi
    cases+=(
        test_41_prelink_chat_reaches_amy
        test_42_link_wn_new_to_amy_existing
        test_44_amy_adds_wn_device_to_chats
        iskra_test_linked_leaves
        test_43_amy_removes_wn_device
        iskra_test_chat_after_device_revocation
        iskra_test_replace_account_in_chat
    )
    selected_cases=("${cases[@]}")
else
    read -r -a selected_cases <<< "${ISKRA_INTEROP_CASES:-${cases[*]}}"
fi

umask 077
socket_dir="$(mktemp -d /private/tmp/iskra-x-sockets.XXXXXX)"
export PATH="$lab/protoc/bin:$PATH"
export WN_REPO="$mdk"
export MDK_PIN="$mdk_pin"
export B_SOCKET="$socket_dir/b.sock" C_SOCKET="$socket_dir/c.sock"
export BLOSSOM_PORT="${ISKRA_TEST_BLOSSOM_PORT:-18456}"
export NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost
unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY
export RUST_MIN_STACK=16777216
ulimit -s 32768

# Only disposable accounts, local relay, and the upstream test Blossom server.
# Keep the entire fixture outside Iskra and keep the client processes in the
# same loopback-only sandbox even if they try to discover default public relays.
runner_dir="$amethyst/cli/tests/marmot"
driver="$runner_dir/marmot-interop-headless.sh"
temporary_driver=""
cleanup() {
    if [[ -n "$temporary_driver" ]]; then
        rm -f -- "$temporary_driver"
    fi
    rmdir "$socket_dir" 2>/dev/null || true
}
trap cleanup EXIT
if [[ "${2:-}" == --lifecycle* ]]; then
    temporary_driver="$(mktemp "$runner_dir/.iskra-lifecycle.XXXXXX")"
    export ISKRA_LIFECYCLE_CASES="$here/lifecycle-cases.sh"
    # Source our cases in a disposable copy beside the upstream driver.
    # Its checkout and the dependency sources stay byte-for-byte unchanged.
    git -C "$amethyst" show "$amethyst_pin:cli/tests/marmot/marmot-interop-headless.sh" |
        awk '/^ALL_TESTS=\(/ { print "source \"$ISKRA_LIFECYCLE_CASES\"" } { print }' >"$temporary_driver"
    driver="$temporary_driver"
fi
state="$runner_dir/state-headless"
started="$(date +%Y%m%d-%H%M%S)"
/usr/bin/sandbox-exec -f "$here/loopback.sb" /bin/bash \
    "$driver" \
    --no-build --host 127.0.0.1 --port "${ISKRA_TEST_RELAY_PORT:-17777}" \
    --tests "${selected_cases[*]}"

# The upstream shell displays totals even when it exits zero with failed cases.
results=("$state"/results-*.tsv)
latest="${results[${#results[@]}-1]}"
[[ -s "$latest" && "${latest##*/}" > "results-$started" ]]
awk -F '\t' -v expected="${#selected_cases[@]}" \
    '$2 != "pass" { fail = 1 } END { exit (NR != expected || fail) }' "$latest"
