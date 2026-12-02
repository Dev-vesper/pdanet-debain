#!/usr/bin/env python3
"""End-to-end plumbing test: real binary + real TUN device + a MOCK phone (UDP echo).

It checks routing, filtering and both pumps. It does NOT prove anything about a real phone.
Needs root and the `ip` tool.  Usage:  sudo python3 tests/e2e_mock_phone.py target/release/pdanet-linux
"""
import signal
import socket
import struct
import subprocess
import sys
import threading
import time

PORT = 18950
TARGET = ("203.0.113.5", 40000)       # routed through the tunnel
PRIVATE = ("192.168.77.9", 9)         # routed through the tunnel but must be filtered
PC_ADDR = "10.1.19.2"


def checksum(data):
    total = sum(struct.unpack(f">{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def le_message(kind, sub=0, payload=b"", seq=0):
    return struct.pack("<8i", kind, sub, 0, seq, len(payload), 0, 0, 0) + payload


def echo_udp(packet):
    ihl = (packet[0] & 15) * 4
    src, dst = packet[12:16], packet[16:20]
    sport, dport = struct.unpack(">HH", packet[ihl:ihl + 4])
    body = packet[ihl + 8:]
    udp = struct.pack(">HHHH", dport, sport, 8 + len(body), 0) + body   # checksum 0 = none
    header = struct.pack(">BBHHHBBH4s4s", 0x45, 0, 20 + len(udp), 0, 0, 64, 17, 0, dst, src)
    header = header[:10] + struct.pack(">H", checksum(header)) + header[12:]
    return header + udp


class MockPhone(threading.Thread):
    def __init__(self):
        super().__init__(daemon=True)
        self.server = socket.socket()
        self.server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.server.bind(("127.0.0.1", PORT))
        self.server.listen(1)
        self.hello = None
        self.packets = []

    def read_exact(self, conn, n):
        buf = b""
        while len(buf) < n:
            chunk = conn.recv(n - len(buf))
            if not chunk:
                raise EOFError
            buf += chunk
        return buf

    def run(self):
        conn, _ = self.server.accept()
        try:
            self.hello = struct.unpack(">8i", self.read_exact(conn, 32))
            conn.sendall(le_message(31, 9) + le_message(31, 4, b"MOCK") + le_message(30, 2))
            while True:
                header = struct.unpack(">8i", self.read_exact(conn, 32))
                payload = self.read_exact(conn, header[3]) if header[3] else b""
                if header[0] == 64:
                    self.packets.append(payload)
                    if payload[9] == 17:
                        conn.sendall(le_message(64, payload=echo_udp(payload)))
        except (EOFError, OSError):
            pass


def sh(*cmd):
    return subprocess.run(cmd, capture_output=True, text=True)


def wait_until(predicate, what, timeout=6.0):
    end = time.time() + timeout
    while time.time() < end:
        if predicate():
            return
        time.sleep(0.1)
    raise SystemExit(f"FAIL: timed out waiting for {what}")


def main(binary):
    phone = MockPhone()
    phone.start()
    daemon = subprocess.Popen(
        [binary, "--port", str(PORT), "--route", f"{TARGET[0]}/32", "--route", "192.168.77.0/24", "-v"],
        stderr=subprocess.PIPE, text=True)
    try:
        wait_until(lambda: PC_ADDR in sh("ip", "-br", "addr", "show", "pdanet0").stdout, "TUN address")
        wait_until(lambda: "pdanet0" in sh("ip", "route", "show", f"{TARGET[0]}/32").stdout, "route")
        wait_until(lambda: phone.hello is not None, "HELLO at the mock phone")
        assert phone.hello[0] == 15 and phone.hello[1] == 523 and phone.hello[7] == 256, phone.hello

        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.bind((PC_ADDR, 0))
        sock.settimeout(3)
        sock.sendto(b"hello-through-tunnel", TARGET)
        data, peer = sock.recvfrom(2048)
        assert data == b"hello-through-tunnel" and peer == TARGET, (data, peer)
        sock.sendto(b"must-be-filtered", PRIVATE)
        time.sleep(0.5)
        assert len(phone.packets) == 1, f"mock phone saw {len(phone.packets)} packets, expected 1"
    finally:
        daemon.send_signal(signal.SIGINT)
        stderr = daemon.communicate(timeout=10)[1]
    print(stderr.strip())
    assert daemon.returncode == 0, daemon.returncode
    assert "to phone: 1 packets" in stderr and "from phone: 1 packets" in stderr, "counters"
    assert "local-network=1" in stderr, "private destination was not counted as filtered"
    assert "type=31 sub=4" in stderr and "MOCK" in stderr, "verbose phone messages missing"
    assert sh("ip", "link", "show", "pdanet0").returncode != 0, "TUN device was not removed"
    print("E2E_OK")


if __name__ == "__main__":
    main(sys.argv[1])
