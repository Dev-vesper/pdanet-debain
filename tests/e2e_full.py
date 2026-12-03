#!/usr/bin/env python3
"""Full stack, everything real except the phone and adb: pdanet-tui (as user `nobody`, in a pty)
-> setuid stand-in for sudo -> real daemon as root -> real TUN device -> MOCK phone (UDP echo).

Needs root, gcc and `pip install pyte`.
Usage: sudo python3 tests/e2e_full.py target/release/pdanet-tui target/release/pdanet-linux
"""
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from e2e_mock_phone import PC_ADDR, PORT, TARGET, MockPhone, sh
from e2e_tui import Term

FAKE_ADB = f"""#!/bin/sh
case "$*" in
  "devices -l") echo "List of devices attached"
                echo "FAKESERIAL123       device usb:1-5 product:PPAH-L22 model:PPA_LX2 device:HWPPA-H transport_id:1";;
  *"forward tcp:0 tcp:8739") echo {PORT};;
  *) exit 0;;
esac
"""
FAKE_SUDO_C = r"""
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    int i = 1;
    if (i < argc && !strcmp(argv[i], "-n")) i++;
    if (i < argc && (!strcmp(argv[i], "-v") || !strcmp(argv[i], "true"))) return 0;
    if (i < argc && !strcmp(argv[i], "--")) i++;
    if (i >= argc || setgid(0) != 0 || setuid(0) != 0) return 126;
    execv(argv[i], argv + i);
    return 127;
}
"""


def main(tui_binary, daemon_binary):
    root = tempfile.mkdtemp(prefix="pdanet-full-")
    os.chmod(root, 0o755)
    bin_dir = f"{root}/bin"
    for d in (bin_dir, f"{root}/cfg"):
        os.makedirs(d)
        os.chmod(d, 0o755 if d == bin_dir else 0o777)
    shutil.copy(tui_binary, f"{bin_dir}/pdanet-tui")
    shutil.copy(daemon_binary, f"{bin_dir}/pdanet-linux")
    with open(f"{bin_dir}/adb", "w") as f:
        f.write(FAKE_ADB)
    with open(f"{root}/sudo.c", "w") as f:
        f.write(FAKE_SUDO_C)
    subprocess.run(["gcc", "-O2", "-o", f"{bin_dir}/sudo", f"{root}/sudo.c"], check=True)
    os.chmod(f"{bin_dir}/sudo", 0o4755)
    for name in ("adb", "pdanet-tui", "pdanet-linux"):
        os.chmod(f"{bin_dir}/{name}", 0o755)

    phone = MockPhone()
    phone.start()
    env = {"PATH": f"{bin_dir}:/usr/sbin:/usr/bin:/sbin:/bin", "TERM": "xterm-256color",
           "PDANET_SUDO": f"{bin_dir}/sudo", "XDG_CONFIG_HOME": f"{root}/cfg", "HOME": f"{root}/cfg"}
    t = Term([f"{bin_dir}/pdanet-tui"], env)
    try:
        t.wait_for("PPA_LX2 (FAKESERIAL123)")
        # settings through the UI: custom route to the test target, no DNS
        t.send(b"t"); t.wait_for("Ranges to route")
        t.send(f"{TARGET[0]}/32".encode()); t.send(b"\r")
        t.wait_for(f"only {TARGET[0]}/32")
        t.send(b"n"); t.send(b"\x7f" * 7); t.send(b"\r")
        t.wait_for("(not set)")
        config = open(f"{root}/cfg/pdanet-linux/tui.conf").read()
        assert f"route_mode=custom\nroutes={TARGET[0]}/32\ndns=none\n" in config, config

        t.send(b"c")
        t.wait_for("CONNECTED")
        t.wait_for("operator MOCK")
        assert PC_ADDR in sh("ip", "-br", "addr", "show", "pdanet0").stdout, "TUN not configured"

        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.bind((PC_ADDR, 0))
        sock.settimeout(3)
        sock.sendto(b"through-the-full-stack", TARGET)
        data, peer = sock.recvfrom(2048)
        assert data == b"through-the-full-stack" and peer == TARGET, (data, peer)
        t.wait_for("(1 pkts)")  # the traffic panel picked it up from the daemon's stats events
        print("traffic visible in the UI")

        t.send(b"d")
        t.wait_for("IDLE")
        time.sleep(0.5)
        assert sh("ip", "link", "show", "pdanet0").returncode != 0, "TUN device left behind"
        t.send(b"q")
        assert t.exit_status() == 0
        print("FULL_STACK_OK")
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
