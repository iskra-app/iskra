"""Exercise provisioning metadata policy with synthetic, unsigned inputs."""

import copy
import datetime as dt
import hashlib
from pathlib import Path
import runpy
import unittest


verifier = runpy.run_path(str(Path(__file__).resolve().parents[1] / "verify-apns-profile.py"))
verify = verifier["verify"]
ProfileError = verifier["ProfileError"]

TEAM = "ABCDEFGHIJ"
APP = f"{TEAM}.wtf.iskra.x"
TEAM_KEY = "com.apple.developer.team-identifier"
CERT = b"synthetic app certificate"
EXPIRY = dt.datetime(2048, 1, 1, tzinfo=dt.timezone.utc)
NOW = EXPIRY - dt.timedelta(days=1)


def item(tag, content):
    size = len(content)
    if size < 128:
        length = bytes([size])
    else:
        encoded = size.to_bytes((size.bit_length() + 7) // 8, "big")
        length = bytes([0x80 | len(encoded)]) + encoded
    return bytes([tag]) + length + content


def string(value):
    return item(0x0C, value.encode())


def entries(fields):
    return b"".join(sorted(item(0x30, string(key) + value) for key, value in fields))


class ProfileTests(unittest.TestCase):
    def setUp(self):
        self.signed = {"application-identifier": APP, TEAM_KEY: TEAM, "aps-environment": "development"}
        self.profile = {
            "Entitlements": copy.copy(self.signed),
            "TeamIdentifier": [TEAM],
            "Platform": ["iOS"],
            "DeveloperCertificates": [CERT],
            "ExpirationDate": EXPIRY,
        }
        self.encoded_claims = copy.copy(self.signed)

    def der(self, duplicate=False):
        claims = [(key, string(value)) for key, value in self.encoded_claims.items()]
        if duplicate:
            claims.append((TEAM_KEY, string(TEAM)))
        encoded_claims = item(0x70, item(0x02, b"\x01") + item(0xB0, entries(claims)))
        return item(0x31, entries([
            ("Entitlements", encoded_claims),
            ("TeamIdentifier", item(0x30, string(TEAM))),
            ("ExpirationDate", item(0x17, b"480101000000Z")),
            ("DeveloperCertificates", item(0x30, item(0x04, hashlib.sha256(CERT).digest()))),
        ]))

    def check(self, *, expected="development", der=None, certificate=CERT, now=NOW):
        return verify(TEAM, expected, self.signed, self.profile,
                      self.der() if der is None else der, certificate, now)

    def test_exact_signed_metadata(self):
        self.assertEqual(self.check(), EXPIRY)
        for values in (self.signed, self.profile["Entitlements"], self.encoded_claims):
            values["aps-environment"] = "production"
        self.assertEqual(self.check(expected="production"), EXPIRY)

    def test_absence_and_wildcard_are_reported(self):
        for values in (self.signed, self.profile["Entitlements"], self.encoded_claims):
            del values["aps-environment"]
        for values in (self.profile["Entitlements"], self.encoded_claims):
            values["application-identifier"] = f"{TEAM}.*"
        with self.assertRaisesRegex(ProfileError, "signed=missing, profile=missing, DER profile=missing; exact App ID in profile=no"):
            self.check()

    def test_der_must_authorize_expected_environment(self):
        self.encoded_claims["aps-environment"] = "production"
        with self.assertRaisesRegex(ProfileError, "DER profile=production"):
            self.check()

    def test_wildcard_is_rejected_even_with_aps(self):
        for values in (self.profile["Entitlements"], self.encoded_claims):
            values["application-identifier"] = f"{TEAM}.*"
        with self.assertRaisesRegex(ProfileError, "App ID must exactly match"):
            self.check()

    def test_team_certificate_and_expiration_are_checked(self):
        self.signed[TEAM_KEY] = "ZZZZZZZZZZ"
        with self.assertRaisesRegex(ProfileError, "team identifiers disagree"):
            self.check()
        self.signed[TEAM_KEY] = TEAM
        self.profile["DeveloperCertificates"].append(b"wrong certificate")
        with self.assertRaisesRegex(ProfileError, "signing certificate is not allowed"):
            self.check(certificate=b"wrong certificate")
        with self.assertRaisesRegex(ProfileError, "has expired"):
            self.check(now=EXPIRY)

    def test_duplicate_truncated_and_indefinite_der_rejected(self):
        for encoded, reason in ((self.der(duplicate=True), "duplicate key"),
                                (self.der()[:-1], "truncated DER"),
                                (b"\x31\x80", "invalid DER length")):
            with self.subTest(reason=reason), self.assertRaisesRegex(ProfileError, reason):
                self.check(der=encoded)


if __name__ == "__main__":
    unittest.main()
