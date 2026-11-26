#!/usr/bin/python3
"""Device-free peer for the live-view socket protocol used by the Rust tests."""
import os
from pathlib import Path
import socket
import sys
import time

with Path("attempts").open("a") as attempts:
    attempts.write(sys.argv[2] + "\n")
peer = socket.socket(fileno=0)
if Path("exit-before-version").exists():
    sys.exit(0)
if Path("delay-first-version").exists():
    Path("delay-first-version").unlink()
    time.sleep(4.6)


def packet(tag, body):
    peer.sendall(tag + len(body).to_bytes(4, "big") + body)


packet(b"V", b"autoptz-video/2")
with peer.makefile("rb",buffering=0) as stream:
    auth = bytearray()
    while len(auth) < 641:
        part=stream.read(641-len(auth))
        if not part: sys.exit(1)
        auth.extend(part)
if Path("auth-case").exists():
    expected=[b"fixture-user",b"fixture-password",b"RkFLRQ=="]
    fields=[bytes(auth[:256]),bytes(auth[256:512]),bytes(auth[512:])]
    assert [v.rstrip(b"\0") for v in fields]==expected
    assert all(v.decode() not in arg for v in expected[:2] for arg in sys.argv)
    assert all(v.decode() not in value for v in expected[:2] for value in os.environ.values())
    packet(b"C",b"0123456789ab\nRkFLRQ==\nSony user authentication failed")
    sys.exit(0)
packet(b"I", b"0123456789ab")
try:
    while peer.recv(1) == b"F":
        if Path("cut").exists():
            packet(b"E", b"fixture disconnect")
            break
        if Path("stall").exists():
            Path("stalled").write_text(str(os.getpid()))
            time.sleep(60)
        if Path("corrupt").exists():
            Path("corrupt").unlink()
            packet(b"J",b"damaged JPEG")
            Path("skipped").touch()
        else:
            packet(b"J", Path("test.jpg").read_bytes())
except (BrokenPipeError, ConnectionResetError):
    pass
if Path("slow-release").exists():
    time.sleep(1.3)
    Path("released").touch()
