#!/bin/bash
set -euo pipefail

fail() {
    printf 'Iskra X bundle verification failed — %s\n' "$*" >&2
    exit 1
}

usage() {
    printf 'Usage: %s [--require-apns development|production] <signed IskraX.app>\n' "$0" >&2
    exit 2
}

apns_environment=
if [[ $# -eq 3 && "$1" == --require-apns ]]; then
    case "$2" in development|production) apns_environment="$2" ;; *) usage ;; esac
    shift 2
fi
[[ $# -eq 1 && "$1" != -* ]] || usage

bundle=$(cd -- "$1" && pwd -P) || fail "cannot open bundle at $1"
[[ "$bundle" == *.app ]] || fail "expected an .app bundle at $bundle"

plist=/usr/libexec/PlistBuddy
if [[ -f "$bundle/Contents/Info.plist" ]]; then
    info="$bundle/Contents/Info.plist"
    executable_dir="$bundle/Contents/MacOS"
    frameworks="$bundle/Contents/Frameworks"
    mac_layout=1
else
    info="$bundle/Info.plist"
    executable_dir="$bundle"
    frameworks="$bundle/Frameworks"
    mac_layout=0
fi
expected_id=wtf.iskra.x
[[ -f "$info" ]] || fail "missing app Info.plist"
bundle_id=$("$plist" -c 'Print :CFBundleIdentifier' "$info") || fail "missing bundle identifier"
[[ "$bundle_id" == "$expected_id" ]] || fail "expected $expected_id, found $bundle_id"
platform=$("$plist" -c 'Print :CFBundleSupportedPlatforms:0' "$info") || fail "missing app platform"
case "$platform:$mac_layout" in
    iPhoneOS:0|iPhoneSimulator:0|MacOSX:1) ;;
    *) fail "unexpected platform or bundle layout $platform" ;;
esac
if [[ -n "$apns_environment" && "$platform" != iPhoneOS ]]; then
    fail "APNs preflight requires an iPhoneOS build with its embedded provisioning profile, found $platform"
fi
microphone=$("$plist" -c 'Print :NSMicrophoneUsageDescription' "$info") || fail "missing microphone usage description"
[[ -n "$microphone" ]] || fail "empty microphone usage description"
executable=$("$plist" -c 'Print :CFBundleExecutable' "$info") || fail "missing executable name"
[[ "$executable" =~ ^[a-zA-Z0-9_-]+$ && -f "$executable_dir/$executable" && ! -L "$executable_dir/$executable" ]] ||
    fail "missing app executable"

native="$frameworks/libiskra_x_sdk.dylib"
classic="$frameworks/libiskra_x_classic.dylib"
design="$frameworks/IskraDesign.framework"
if [[ "$mac_layout" -eq 1 ]]; then
    design_binary="$design/Versions/A/IskraDesign"
    design_info="$design/Versions/A/Resources/Info.plist"
    design_install_name='@rpath/IskraDesign.framework/Versions/A/IskraDesign'
else
    design_binary="$design/IskraDesign"
    design_info="$design/Info.plist"
    design_install_name='@rpath/IskraDesign.framework/IskraDesign'
fi
for binary in "$native" "$classic" "$design_binary"; do
    [[ -f "$binary" && ! -L "$binary" ]] || fail "missing embedded $(basename "$binary")"
    [[ "$(file -b "$binary")" == *Mach-O* ]] || fail "$(basename "$binary") is not a Mach-O image"
done
[[ -f "$design_info" ]] || fail "missing design framework Info.plist"
design_id=$("$plist" -c 'Print :CFBundleIdentifier' "$design_info") || fail "missing design framework identifier"
[[ "$design_id" == wtf.iskra.x.design ]] || fail "unexpected design framework identifier $design_id"

legacy_path=$(find "$bundle" \( \
    -iname '*.appex' -o -iname '*.xpc' -o -iname 'IskraCore.framework' -o \
    -iname '*IskraCore*.bundle' -o -iname '*MatrixRustSDK*' -o -iname '*MatrixSDKFFI*' \
    -o -iname 'matrix_sdk*' -o -iname 'libmatrix_sdk*' \
\) -print -quit) || fail "could not inspect bundle layout"
[[ -z "$legacy_path" ]] || fail "unexpected extension or legacy dependency ${legacy_path#"$bundle"/}"

scratch=$(mktemp -d "${TMPDIR:-/tmp}/iskra-x-verify.XXXXXX") || fail "could not create inspection directory"
trap 'rm -rf -- "$scratch"' EXIT

otool=$(xcrun --find otool) || fail "Xcode's otool is required"
nm=$(xcrun --find nm) || fail "Xcode's nm is required"
lipo=$(xcrun --find lipo) || fail "Xcode's lipo is required"
bad_macho='MatrixRustSDK|MatrixSDKFFI|matrix[-_]sdk|matrix[-_]rust[-_]sdk|IskraCore|OlmKit|libolm\.|vodozemac'

find "$bundle" -type f -print0 >"$scratch/files" || fail "could not list bundle files"
image_count=0
design_link=0
while IFS= read -r -d '' image; do
    format=$(file -b "$image") || fail "could not identify ${image#"$bundle"/}"
    [[ "$format" == *Mach-O* ]] || continue
    image_count=$((image_count + 1))
    relative=${image#"$bundle"/}
    if [[ "$mac_layout" -eq 1 && "$("$lipo" -archs "$image")" != arm64 ]]; then
        fail "unexpected macOS architecture in $relative"
    fi
    "$otool" -arch all -L "$image" > "$scratch/links" || fail "could not read Mach-O imports in $relative"
    if sed -n '/^[[:space:]]/p' "$scratch/links" | grep -Ei "$bad_macho" >"$scratch/matches"; then
        fail "legacy Mach-O import in $relative — $(sed -n '1p' "$scratch/matches")"
    fi
    "$nm" -arch all -j "$image" > "$scratch/symbols" 2>"$scratch/nm.stderr" ||
        fail "could not read Mach-O symbols in $relative — $(sed -n '1p' "$scratch/nm.stderr")"
    if grep -Ei "$bad_macho" "$scratch/symbols" >"$scratch/matches"; then
        fail "legacy Mach-O symbol in $relative — $(sed -n '1p' "$scratch/matches")"
    fi
    if [[ "$image" == "$executable_dir/$executable" || "$image" == "$executable_dir/$executable.debug.dylib" ]] &&
        grep -Fq "$design_install_name" "$scratch/links"; then
        design_link=1
    fi
done <"$scratch/files"
[[ "$design_link" -eq 1 ]] || fail "the app does not import the embedded IskraDesign"

check_sdk() {
    local binary="$1" symbol
    shift
    "$nm" -arch all -j -g -U "$binary" >"$scratch/exports" || fail "cannot inspect SDK exports"
    for symbol in "$@"; do
        grep -Fxq "_$symbol" "$scratch/exports" ||
            fail "$(basename "$binary") lacks $symbol"
    done
}
check_sdk "$native" iskra_x_account_open iskra_x_accounts_open_classic iskra_x_group_workspace_open \
    iskra_x_attachment_open_for_group iskra_x_vault_capture_open
check_sdk "$classic" iskra_x_classic_open_authorized iskra_x_classic_request_authorized iskra_x_classic_free iskra_x_classic_close

codesign=/usr/bin/codesign
"$codesign" --verify --deep --strict --verbose=2 "$bundle" >"$scratch/signature-check" 2>&1 ||
    fail "invalid bundle signature — $(sed -n '1,3p' "$scratch/signature-check" | tr '\n' ' ')"
"$codesign" --display --verbose=4 "$bundle" >"$scratch/signature" 2>&1 ||
    fail "cannot read app signing metadata"
grep -Fxq "Identifier=$expected_id" "$scratch/signature" || fail "signature uses an unexpected app identifier"
team=$(sed -n 's/^TeamIdentifier=//p' "$scratch/signature")
if [[ "$platform" != iPhoneSimulator ]]; then
    [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail "$platform bundle lacks a signing team"
    for code in "$native" "$classic" "$design"; do
        "$codesign" --display --verbose=4 "$code" >"$scratch/embedded-signature" 2>&1 ||
            fail "cannot read signing metadata for $(basename "$code")"
        grep -Fxq "TeamIdentifier=$team" "$scratch/embedded-signature" ||
            fail "$(basename "$code") does not use the app's signing team"
    done
fi

entitlements="$scratch/entitlements.plist"
"$codesign" --display --xml --entitlements - "$bundle" >"$entitlements" 2>"$scratch/entitlement-errors" ||
    fail "cannot read signed entitlements"
if grep -Eiq 'invalid entitlements|malformed entitlements' "$scratch/entitlement-errors"; then
    fail "the app has an unreadable signed entitlement blob"
fi
if [[ -s "$entitlements" ]]; then
    plutil -lint "$entitlements" >/dev/null || fail "invalid signed entitlements plist"
    app_id=$("$plist" -c 'Print :application-identifier' "$entitlements" 2>/dev/null || true)
    if [[ "$mac_layout" -eq 1 ]]; then
        app_id=$("$plist" -c 'Print :com.apple.application-identifier' "$entitlements" 2>/dev/null || true)
        [[ "$app_id" == "$team.$expected_id" ]] || fail "unexpected signed macOS application identifier ${app_id:-<missing>}"
        sandbox=$("$plist" -c 'Print :com.apple.security.app-sandbox' "$entitlements" 2>/dev/null || true)
        [[ "$sandbox" == true ]] || fail "macOS App Sandbox is unavailable"
        audio_input=$("$plist" -c 'Print :com.apple.security.device.audio-input' "$entitlements" 2>/dev/null || true)
        [[ "$audio_input" == true ]] || fail "macOS audio input is unavailable"
    elif [[ "$platform" == iPhoneOS ]]; then
        [[ "$app_id" == "$team.$expected_id" ]] || fail "unexpected signed application-identifier ${app_id:-<missing>}"
    elif [[ -n "$app_id" ]]; then
        [[ "$app_id" == "$expected_id" || "$app_id" =~ ^[A-Z0-9]{10}\.wtf\.iskra\.x$ ]] ||
            fail "unexpected simulator application-identifier $app_id"
    fi

    check_groups() {
        local key="$1" private_group="$2" list value index=0
        if list=$("$plist" -c "Print :$key" "$entitlements" 2>/dev/null); then
            [[ "${list%%$'\n'*}" == 'Array {' ]] || fail "$key must be an array"
            while value=$("$plist" -c "Print :$key:$index" "$entitlements" 2>/dev/null); do
                [[ "$value" == "$private_group" ]] || fail "unexpected $key entry $value"
                index=$((index + 1))
            done
        fi
    }
    check_groups com.apple.security.application-groups group.wtf.iskra.x
    check_groups keychain-access-groups "${app_id:-$expected_id}"
elif [[ "$platform" != iPhoneSimulator ]]; then
    fail "$platform bundle lacks signed application entitlements"
fi

if [[ -n "$apns_environment" ]]; then
    read_profile_cms() {
        local input="$1" output="$2"
        /usr/bin/openssl cms -verify -purpose any -CAfile "$scratch/apple-roots.pem" -CApath "$scratch/empty-trust" \
            -inform DER -in "$input" -out "$output" -signer "$scratch/profile-signer.pem" 2>"$scratch/profile-errors" ||
            fail 'APNs preflight could not verify the provisioning CMS signature against system Apple roots'
        [[ $(grep -c '^-----BEGIN CERTIFICATE-----$' "$scratch/profile-signer.pem") -eq 1 ]] ||
            fail 'APNs preflight expected one provisioning CMS signer'
        # A team code-signing certificate also chains to Apple. Require a provisioning signer.
        /usr/bin/openssl x509 -in "$scratch/profile-signer.pem" -noout -text >"$scratch/profile-signer.txt" ||
            fail 'APNs preflight could not inspect the provisioning signer'
        grep -Eq '^[[:space:]]+1\.2\.840\.113635\.100\.(6\.58|12\.19):' "$scratch/profile-signer.txt" ||
            fail 'APNs preflight did not recognize the Apple provisioning signer certificate'
    }
    profile="$bundle/embedded.mobileprovision"
    [[ -f "$profile" && ! -L "$profile" ]] || fail 'APNs preflight requires embedded.mobileprovision'
    mkdir "$scratch/empty-trust"
    /usr/bin/security find-certificate -a -p -c 'Apple Root CA' /System/Library/Keychains/SystemRootCertificates.keychain \
        >"$scratch/apple-roots.pem" 2>"$scratch/profile-errors" || fail 'APNs preflight could not read the system Apple roots'
    [[ -s "$scratch/apple-roots.pem" ]] || fail 'APNs preflight could not find the system Apple roots'
    read_profile_cms "$profile" "$scratch/profile.plist"
    /usr/bin/plutil -extract DER-Encoded-Profile raw -expect data -o - "$scratch/profile.plist" 2>/dev/null |
        /usr/bin/base64 -D >"$scratch/profile.cms" || fail 'APNs preflight requires the DER provisioning profile'
    [[ -s "$scratch/profile.cms" ]] || fail 'APNs preflight requires the DER provisioning profile'
    read_profile_cms "$scratch/profile.cms" "$scratch/profile.der"
    "$codesign" --display --extract-certificates="$scratch/app-signer" "$bundle" >"$scratch/certificates" 2>&1 ||
        fail 'APNs preflight could not read the signing certificate'
    verifier_dir=$(cd -- "$(dirname -- "$0")" && pwd -P)
    /usr/bin/python3 "$verifier_dir/verify-apns-profile.py" "$team" "$apns_environment" \
        "$entitlements" "$scratch/profile.plist" "$scratch/profile.der" "$scratch/app-signer0"
fi

printf 'Verified %s for %s — %d Mach-O images, both SDKs, IskraDesign and isolated signing\n' \
    "$bundle_id" "$platform" "$image_count"
