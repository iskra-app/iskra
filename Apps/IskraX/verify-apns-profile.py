"""Check already decoded provisioning metadata after the signed bundle check."""

import datetime as dt
import hashlib
import plistlib
import sys
from pathlib import Path


class ProfileError(ValueError):
    pass


def nodes(data):
    """Read the definite-length DER elements in one bounded container."""
    offset = 0
    while offset < len(data):
        if offset + 2 > len(data):
            raise ProfileError("truncated DER element")
        tag, size = data[offset:offset + 2]
        offset += 2
        if tag & 31 == 31:
            raise ProfileError("unsupported DER tag")
        if size >= 128:
            count = size & 127
            if not 1 <= count <= 4 or offset + count > len(data) or data[offset] == 0:
                raise ProfileError("invalid DER length")
            size = int.from_bytes(data[offset:offset + count], "big")
            offset += count
            if size < 128:
                raise ProfileError("noncanonical DER length")
        if size > len(data) - offset:
            raise ProfileError("truncated DER value")
        yield tag, data[offset:offset + size]
        offset += size


def value(element, tag):
    actual, content = element
    if actual != tag:
        raise ProfileError("unexpected DER provisioning type")
    return content


def text(element):
    return value(element, 0x0C).decode("utf-8")


def dictionary(data):
    result = {}
    for pair in nodes(data):
        name, entry = nodes(value(pair, 0x30))
        key = text(name)
        if key in result:
            raise ProfileError("duplicate key in DER provisioning profile")
        result[key] = entry
    return result


def der_metadata(data):
    profile, = nodes(data)
    fields = dictionary(value(profile, 0x31))
    version, contents = nodes(value(fields["Entitlements"], 0x70))
    if value(version, 0x02) != b"\x01":
        raise ProfileError("unsupported DER entitlements version")
    entitlements = dictionary(value(contents, 0xB0))
    team = [text(item) for item in nodes(value(fields["TeamIdentifier"], 0x30))]
    certificates = [value(item, 0x04) for item in nodes(value(fields["DeveloperCertificates"], 0x30))]
    tag, encoded_date = fields["ExpirationDate"]
    raw = encoded_date.decode("ascii")
    if tag == 0x17:
        raw = ("19" if int(raw[:2]) >= 50 else "20") + raw
    elif tag != 0x18:
        raise ProfileError("unknown DER expiry date type")
    expires = dt.datetime.strptime(raw, "%Y%m%d%H%M%SZ").replace(tzinfo=dt.timezone.utc)
    return entitlements, team, certificates, expires


def aps_value(item):
    if item is None:
        return "missing"
    return item if item in ("development", "production") else "invalid"


def verify(team, expected, signed, profile, der, certificate, now):
    entitlement_der, der_team, cert_hashes, der_expiry = der_metadata(der)
    app_id = f"{team}.wtf.iskra.x"
    claims = profile["Entitlements"]
    exact_profile_app = claims.get("application-identifier") == text(entitlement_der["application-identifier"]) == app_id

    aps_key = "aps-environment"
    signed_aps = aps_value(signed.get(aps_key))
    profile_aps = aps_value(claims.get(aps_key))
    der_aps = aps_value(text(entitlement_der[aps_key]) if aps_key in entitlement_der else None)
    if any(item != expected for item in (signed_aps, profile_aps, der_aps)):
        exact = "yes" if exact_profile_app else "no"
        raise ProfileError(f"expected aps-environment={expected}; signed={signed_aps}, profile={profile_aps}, "
                           f"DER profile={der_aps}; exact App ID in profile={exact}")
    if signed.get("application-identifier") != app_id or not exact_profile_app:
        raise ProfileError("the signed and provisioned App ID must exactly match wtf.iskra.x")

    team_key = "com.apple.developer.team-identifier"
    if signed.get(team_key) != team or claims.get(team_key) != team or text(entitlement_der[team_key]) != team:
        raise ProfileError("the signed and provisioned team identifiers disagree")
    if profile.get("TeamIdentifier") != [team] or der_team != [team] or "iOS" not in profile.get("Platform", []):
        raise ProfileError("the embedded profile is for a different signing team or platform")

    expiry = profile["ExpirationDate"].replace(tzinfo=dt.timezone.utc)
    if expiry != der_expiry or expiry <= now:
        raise ProfileError("the provisioning profile has expired or its expiry fields disagree")
    if not certificate or certificate not in profile["DeveloperCertificates"] or hashlib.sha256(certificate).digest() not in cert_hashes:
        raise ProfileError("the app's signing certificate is not allowed by the embedded provisioning profile")

    return expiry


def read_bounded(path):
    with Path(path).open("rb") as source:
        data = source.read(1024 * 1024 + 1)
    if not data or len(data) > 1024 * 1024:
        raise ProfileError("missing or oversized provisioning metadata")
    return data


def main(args):
    team, expected, signed, profile, der_profile, certificate = args
    try:
        expires = verify(team, expected, plistlib.loads(read_bounded(signed)), plistlib.loads(read_bounded(profile)),
                         read_bounded(der_profile), read_bounded(certificate), dt.datetime.now(dt.timezone.utc))
    except ProfileError as error:
        raise SystemExit(f"Iskra X APNs preflight failed — {error}") from None
    except (OSError, KeyError, ValueError, TypeError, AttributeError, plistlib.InvalidFileException):
        raise SystemExit("Iskra X APNs preflight failed — malformed or unsupported provisioning metadata") from None
    print(f"Verified APNs signing preflight for wtf.iskra.x ({expected}), profile expires {expires.date()}")


if __name__ == "__main__":
    main(sys.argv[1:])
