#!/bin/bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
    printf 'Usage: %s <signed IskraXNotificationLab.app> <sim-device-type> <sim-runtime>\n' "$0" >&2
    exit 2
fi

app=$(cd -- "$1" && pwd -P)
bundle=wtf.iskra.notification-lab
extension="$app/PlugIns/NotificationLabService.appex"
plist=/usr/libexec/PlistBuddy
[[ $("$plist" -c 'Print :CFBundleIdentifier' "$app/Info.plist") == "$bundle" ]]
[[ $("$plist" -c 'Print :CFBundleSupportedPlatforms:0' "$app/Info.plist") == iPhoneSimulator ]]
[[ $("$plist" -c 'Print :CFBundleIdentifier' "$extension/Info.plist") == "$bundle.service" ]]
[[ $("$plist" -c 'Print :NSExtension:NSExtensionPointIdentifier' "$extension/Info.plist") == com.apple.usernotifications.service ]]
/usr/bin/codesign --verify --deep --strict "$app"

scratch=$(mktemp -d "${TMPDIR:-/tmp}/iskra-x-nse-lab.XXXXXX")
device=
launcher=
cleanup() {
    if [[ -n "$launcher" ]]; then kill "$launcher" 2>/dev/null || true; fi
    if [[ -f "$scratch/console.log" ]]; then cat "$scratch/console.log"; fi
    if [[ -n "$device" ]]; then
        xcrun simctl shutdown "$device" >/dev/null 2>&1 || true
        xcrun simctl delete "$device"
    fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT

for code in "$app" "$extension"; do
    /usr/bin/codesign --display --xml --entitlements - "$code" >"$scratch/entitlements" 2>"$scratch/signing"
    if grep -Eq 'aps-environment|application-groups|keychain-access-groups' "$scratch/entitlements"; then
        printf 'The notification lab must have no APNs, App Group or shared Keychain entitlement\n' >&2
        exit 1
    fi
    executable=$("$plist" -c 'Print :CFBundleExecutable' "$code/Info.plist")
    for image in "$code/$executable" "$code/$executable.debug.dylib"; do
        [[ -f "$image" ]] || continue
        xcrun otool -L "$image" >"$scratch/imports"
        if grep -Eiq 'Matrix|IskraCore|libiskra' "$scratch/imports"; then
            printf 'The notification lab must have no account SDK dependency\n' >&2
            exit 1
        fi
    done
done

device=$(xcrun simctl create 'Iskra X NSE disposable' "$2" "$3")
xcrun simctl boot "$device"
xcrun simctl bootstatus "$device" -b >/dev/null
xcrun simctl install "$device" "$app"
cat >"$scratch/synthetic.apns" <<'JSON'
{"aps":{"alert":{"title":"Iskra X lab transport","body":"Synthetic alert marker"},"mutable-content":1}}
JSON

for attempt in 1 2 3; do
    perl -e 'alarm shift; exec @ARGV' 40 xcrun simctl launch --terminate-running-process --console "$device" "$bundle" \
        >"$scratch/console.log" 2>&1 &
    launcher=$!
    for ((second = 0; second < 16; second++)); do
        grep -q 'ready for simulated notification' "$scratch/console.log" && break
        kill -0 "$launcher" 2>/dev/null || break
        sleep 1
    done
    if grep -q 'ready for simulated notification' "$scratch/console.log"; then break; fi
    kill "$launcher" 2>/dev/null || true
    wait "$launcher" 2>/dev/null || true
    launcher=
    sleep 3
done
grep -q 'ready for simulated notification' "$scratch/console.log"
xcrun simctl push "$device" "$bundle" "$scratch/synthetic.apns"
wait "$launcher"
launcher=
grep -q 'neutral service callbacks, local deadline and system expiry verified' "$scratch/console.log"
grep -Eq 'simulator delivered (the original alert; extension wake not observed|the neutral extension output)' "$scratch/console.log"
