#!/usr/bin/env python3
"""Verify that a local SOCKS refusal never reaches the direct relay socket."""

import os
from pathlib import Path
import selectors
import socket
import subprocess
import sys
import tempfile
import time


def listener():
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    sock.listen()
    return sock


def check(binary_dir, fixture, proxy, relay):
    endpoint = f"ws://127.0.0.1:{relay.getsockname()[1]}"
    socket_path = fixture / "wnd.sock"
    env = {key: value for key, value in os.environ.items() if not key.startswith("WN_")}
    env["WN_ALLOW_LOOPBACK_RELAYS"] = "1"
    env["WN_SOCKS5_PROXY"] = f"127.0.0.1:{proxy.getsockname()[1]}"
    deadline = time.monotonic() + 40
    with subprocess.Popen(
        [
            binary_dir / "wnd", "--data-dir", fixture, "--socket", socket_path,
            "--secret-store", "file", "--discovery-relays", endpoint,
            "--default-account-relays", endpoint,
        ],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as daemon:
        try:
            while not socket_path.exists():
                if daemon.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("wnd did not open its fixture socket")
                time.sleep(0.1)
            with subprocess.Popen(
                [binary_dir / "wn", "--socket", socket_path, "--json", "create-identity"],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            ) as client:
                try:
                    saw_proxy = False
                    with selectors.DefaultSelector() as paths:
                        paths.register(proxy, selectors.EVENT_READ, "proxy")
                        paths.register(relay, selectors.EVENT_READ, "direct")
                        while time.monotonic() < deadline:
                            for event, _ in paths.select(timeout=0.25):
                                with event.fileobj.accept()[0] as connection:
                                    if event.data == "direct":
                                        raise RuntimeError("unexpected direct relay connection")
                                    connection.settimeout(1)
                                    greeting = connection.recv(1)
                                    saw_proxy |= greeting == b"\x05"
                                    # Closing a SOCKS greeting makes this path unavailable.
                            if client.poll() is not None:
                                break
                        else:
                            raise RuntimeError("identity setup did not report the failed route")
                    if not saw_proxy or client.returncode != 1:
                        raise RuntimeError("the SOCKS refusal was not observed as a failure")
                    relay.settimeout(0.35)
                    try:
                        connection, _ = relay.accept()
                    except TimeoutError:
                        pass
                    else:
                        connection.close()
                        raise RuntimeError("a direct connection arrived just after setup failed")
                    print("SOCKS failure propagated, no direct relay connection")
                finally:
                    if client.poll() is None:
                        client.kill()
        finally:
            if daemon.poll() is None:
                daemon.terminate()
                try:
                    daemon.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    daemon.kill()


if __name__ == "__main__":
    binary_dir = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iskra-route-", dir="/private/tmp") as path:
        with listener() as proxy, listener() as relay:
            check(binary_dir, Path(path), proxy, relay)
