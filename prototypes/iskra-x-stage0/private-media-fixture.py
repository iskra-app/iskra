#!/usr/bin/env python3
"""Run the MDK Blossom probe against an isolated TLS resolver and SOCKS5 relay."""

from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import ipaddress
import os
import select
import socket
import socketserver
import ssl
import struct
import subprocess
import sys
import tempfile
import threading


MEDIA_HOST = "media.example.com"
PRIVATE_HOST = "private.example.com"
RESOLVER_HOST = "resolver.example.com"
# The production vetter rejects documentation addresses. Use a routable class
# for the synthetic answer. Only the test SOCKS5 server can receive a dial.
PUBLIC_V4 = "93.184.216.34"
PUBLIC_V6 = "2001:4860::1234"
DNS_MEDIA_TYPE = "application/dns-message"


def make_certificate(directory):
    extension = directory / "server.ext"
    extension.write_text(
        f"subjectAltName=DNS:{RESOLVER_HOST},DNS:{MEDIA_HOST}\n"
        "basicConstraints=critical,CA:FALSE\n"
        "keyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth\n"
    )

    def generate(*args):
        subprocess.run(["openssl", *args], cwd=directory, check=True, capture_output=True)

    generate("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
             "-subj", "/CN=Iskra Stage 0 fixture CA", "-keyout", "ca.key", "-out", "ca.pem")
    generate("req", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={RESOLVER_HOST}",
             "-keyout", "server.key", "-out", "server.csr")
    generate("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
             "-CAcreateserial", "-days", "1", "-extfile", extension.name, "-out", "server.pem")
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(directory / "server.pem", directory / "server.key")
    return tls


def dns_answer(query):
    # The fixture recognizes exactly one uncompressed A or AAAA question.
    query_id, _, count, _, _, _ = struct.unpack_from("!6H", query)
    assert query_id == 0 and count == 1
    index = 12
    labels = []
    while length := query[index]:
        assert length <= 63
        labels.append(query[index + 1:index + 1 + length].decode("ascii"))
        index += 1 + length
    name = ".".join(labels)
    kind, record_class = struct.unpack_from("!2H", query, index + 1)
    assert name in (MEDIA_HOST, PRIVATE_HOST) and kind in (1, 28) and record_class == 1
    address = PUBLIC_V4 if kind == 1 else PUBLIC_V6 if name == MEDIA_HOST else "::1"
    address_bytes = ipaddress.ip_address(address).packed
    answer = struct.pack("!6H", query_id, 0x8180, 1, 1, 0, 0)
    answer += query[12:index + 5]
    answer += b"\xc0\x0c" + struct.pack("!HHIH", kind, 1, 30, len(address_bytes)) + address_bytes
    return name, kind, answer


class HttpsFixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        assert self.path == "/dns-query"
        assert self.headers["Host"].split(":")[0] == RESOLVER_HOST
        assert self.headers["Content-Type"] == DNS_MEDIA_TYPE
        name, kind, answer = dns_answer(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.observed.append((name, kind))
        self.send_response(200)
        self.send_header("Content-Type", DNS_MEDIA_TYPE)
        self.send_header("Content-Length", str(len(answer)))
        self.end_headers()
        self.wfile.write(answer)

    def do_GET(self):
        assert self.headers["Host"] == MEDIA_HOST
        assert self.path in ("/ok", "/redirect")
        self.server.observed.append((MEDIA_HOST, self.path))
        if self.path == "/redirect":
            self.send_response(302)
            self.send_header("Location", f"https://{PRIVATE_HOST}/ok")
            self.end_headers()
        else:
            self.send_response(200)
            self.send_header("Content-Length", "7")
            self.end_headers()
            self.wfile.write(b"fixture")


class SocksFixture(socketserver.StreamRequestHandler):
    def handle(self):
        self.request.settimeout(8)
        self.server.observed.append("connected")
        version, length = self.rfile.read(2)
        assert version == 5 and 0 in self.rfile.read(length)
        if self.server.refuse:
            self.wfile.write(b"\x05\xff")
            return
        self.wfile.write(b"\x05\x00")
        version, command, _, kind = self.rfile.read(4)
        assert (version, command) == (5, 1) and kind in (1, 4), "SOCKS must dial a numeric address"
        address = str(ipaddress.ip_address(self.rfile.read(4 if kind == 1 else 16)))
        port, = struct.unpack("!H", self.rfile.read(2))
        target = (address, port)
        self.server.observed.append(target)
        assert target in self.server.routes, f"unexpected or unsafe dial {target}"

        with socket.create_connection(self.server.routes[target], timeout=8) as upstream:
            self.wfile.write(b"\x05\x00\x00\x01" + b"\x00" * 6)
            sockets = {self.request: upstream, upstream: self.request}
            while readable := select.select(list(sockets), [], [], 8)[0]:
                for source in readable:
                    payload = source.recv(65536)
                    if not payload:
                        return
                    sockets[source].sendall(payload)


def run_test(binary, directory, direct_listener, https, proxy, mode):
    https.observed.clear()
    proxy.observed.clear()
    proxy.refuse = mode == "refused"
    env = {name: value for name, value in os.environ.items()
           if not name.startswith(("WN_", "ISKRA_STAGE0_"))}
    env.update(WN_SOCKS5_PROXY=f"127.0.0.1:{proxy.server_address[1]}", ISKRA_STAGE0_TEST_MODE=mode)
    if mode != "missing-config":
        env.update(ISKRA_STAGE0_DOH_URL=f"https://{RESOLVER_HOST}:{direct_listener.getsockname()[1]}/dns-query",
                   ISKRA_STAGE0_DOH_IP="127.0.0.1")
    if mode != "invalid-tls":
        env["ISKRA_STAGE0_TEST_CA"] = str(directory / "ca.pem")
    subprocess.run([binary, "--exact", "media::iskra_doh::tests::stage0_private_route_probe",
                    "--ignored"], env=env, check=True, timeout=30)
    if select.select([direct_listener], [], [], 0.1)[0]:
        raise AssertionError("the bootstrap endpoint received a direct connection")
    if mode == "valid":
        assert Counter(https.observed) == Counter({
            (MEDIA_HOST, 1): 2, (MEDIA_HOST, 28): 2,
            (PRIVATE_HOST, 1): 1, (PRIVATE_HOST, 28): 1,
            (MEDIA_HOST, "/ok"): 1, (MEDIA_HOST, "/redirect"): 1,
        }), https.observed
        assert any(target in proxy.observed for target in ((PUBLIC_V4, 443), (PUBLIC_V6, 443)))
    else:
        assert not https.observed, (mode, https.observed)
        if mode == "missing-config":
            assert not proxy.observed
        else:
            assert "connected" in proxy.observed
            if mode == "invalid-tls":
                assert ("127.0.0.1", direct_listener.getsockname()[1]) in proxy.observed
    print(f"{mode}: verified", flush=True)


def main(binary):
    with tempfile.TemporaryDirectory(prefix="iskra-doh-", dir="/private/tmp") as path:
        directory = Path(path)
        with (socket.socket() as direct_listener,
              ThreadingHTTPServer(("127.0.0.1", 0), HttpsFixture) as https,
              socketserver.ThreadingTCPServer(("127.0.0.1", 0), SocksFixture) as proxy):
            # This address is a canary. The proxy maps it to the real test TLS server.
            direct_listener.bind(("127.0.0.1", 0))
            direct_listener.listen()
            https.socket = make_certificate(directory).wrap_socket(https.socket, server_side=True)
            https.observed = []
            proxy.observed = []
            proxy.daemon_threads = True
            proxy.routes = {
                ("127.0.0.1", direct_listener.getsockname()[1]): https.server_address,
                (PUBLIC_V4, 443): https.server_address,
                (PUBLIC_V6, 443): https.server_address,
            }
            for server in (https, proxy):
                threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                for mode in ("valid", "refused", "invalid-tls", "missing-config"):
                    run_test(binary, directory, direct_listener, https, proxy, mode)
            finally:
                proxy.shutdown()
                https.shutdown()


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
