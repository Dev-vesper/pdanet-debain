#!/usr/bin/env python3
"""Checks the supervisor contract of the real daemon (--managed) against a MOCK phone:
events on stdout, `quit` on stdin stops it cleanly, closing stdin stops it too.
Needs root and the `ip` tool.  Usage:  sudo python3 tests/e2e_managed.py target/release/pdanet-linux
"""
import socket
import struct
import subprocess
import sys
import threading
import time

PORT = 18951


def le_message(kind, sub=0, payload=b"", flags=0, extra=0):
    return struct.pack("<8i", kind, sub, 0, 1, len(payload), flags, extra, 0) + payload


def mock_phone(ready):
    server = socket.socket()
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", PORT))
    server.listen(1)
    ready.set()
    conn, _ = server.accept()
    conn.recv(32)
    conn.sendall(le_message(31, 4, b"IR-MCI") + le_message(30, 2, flags=5320, extra=16782022))
    try:
        while conn.recv(4096):
            pass
    except OSError:
        pass


def run_case(binary, stop):
    ready = threading.Event()
    threading.Thread(target=mock_phone, args=(ready,), daemon=True).start()
    ready.wait()
    daemon = subprocess.Popen([binary, "--port", str(PORT), "--route", "203.0.113.5/32", "--managed"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    lines = []
    threading.Thread(target=lambda: lines.extend(iter(daemon.stdout.readline, "")), daemon=True).start()
    deadline = time.time() + 8
    while time.time() < deadline and not any(l.startswith("stats ") for l in lines):
        time.sleep(0.1)
    snapshot = list(lines)
    stop(daemon)
    code = daemon.wait(timeout=10)
    time.sleep(0.2)
    return snapshot, lines, code


def main(binary):
    # 1) graceful `quit`
    seen, all_lines, code = run_case(binary, lambda d: (d.stdin.write("quit\n"), d.stdin.flush()))
    print("\n".join(all_lines))
    assert code == 0, code
    assert any(l.startswith("connected tun=pdanet0 routes=1") for l in seen), seen
    assert any(l.startswith("phone kind=31 sub=4") and "text=IR-MCI" in l for l in seen), seen
    assert any(l.startswith("stats ") for l in seen), seen
    assert any(l.startswith("stopped reason=") for l in all_lines), all_lines
    # 2) the supervisor dying (stdin closed) must also stop the daemon
    _, _, code = run_case(binary, lambda d: d.stdin.close())
    assert code == 0, code
    link = subprocess.run(["ip", "link", "show", "pdanet0"], capture_output=True)
    assert link.returncode != 0, "TUN device left behind"
    print("MANAGED_OK")


if __name__ == "__main__":
    main(sys.argv[1])
