#!/usr/bin/env python3
"""Drives the REAL pdanet-tui binary in a pseudo-terminal, as an unprivileged user, with a fake
adb, a fake sudo and a fake daemon. Verifies the whole control loop:
connect, live stats, disconnect, supervisor death (daemon must stop by itself), automatic
reconnect after the daemon dies, quit.

Needs root (to switch to user `nobody`) and `pip install pyte`.
Usage: sudo python3 tests/e2e_tui.py target/release/pdanet-tui
"""
import fcntl, os, pty, select, shutil, signal, struct, sys, tempfile, termios, time
import pyte

COLS, ROWS = 100, 30
FAKE_ADB = """#!/bin/sh
D="$FAKE_DIR"
case "$*" in
  "devices -l") echo "List of devices attached"
                echo "FAKESERIAL123       device usb:1-5 product:PPAH-L22 model:PPA_LX2 device:HWPPA-H transport_id:1";;
  *"forward tcp:0 tcp:8739") echo 4242;;
  *"forward --remove"*) echo "$*" >> "$D/removed";;
  *) echo "unexpected adb $*" >> "$D/adb_unexpected"; exit 1;;
esac
"""
FAKE_SUDO = """#!/bin/sh
[ "$1" = "-n" ] && shift
[ "$1" = "-v" ] && exit 0
[ "$1" = "true" ] && exit 0
[ "$1" = "--" ] && shift
exec "$@"
"""
FAKE_DAEMON = """#!/usr/bin/env python3
import os, signal, sys, threading
# In the pty test the UI is the session leader: killing it hangs up the whole terminal group.
# Ignore SIGHUP so the test isolates the mechanism under test: stdin closing stops the daemon.
signal.signal(signal.SIGHUP, signal.SIG_IGN)
d = os.environ["FAKE_DIR"]
def out(line):
    try:
        print(line, flush=True)
    except OSError:          # supervisor gone: like the real daemon, ignore write errors
        pass
open(d + "/pid", "w").write(str(os.getpid()))
open(d + "/args", "a").write(" ".join(sys.argv[1:]) + "\\n")
open(d + "/starts", "a").write("start\\n")
out("connected tun=pdanet0 routes=2")
out("phone kind=31 sub=4 flags=0 extra=0 text=IR-MCI")
out("phone kind=30 sub=2 flags=5320 extra=1482697500 text=")
stop = threading.Event()
def reader():
    for line in sys.stdin:
        if line.strip() == "quit":
            break
    stop.set()
threading.Thread(target=reader, daemon=True).start()
n = 0
while not stop.wait(1.0):
    n += 1
    out(f"stats up_packets={n*10} up_bytes={n*2048} down_packets={n*30} down_bytes={n*1048576} not_sent=local-network:{n}")
out("stopped reason=stopped%20on%20request")
open(d + "/exited", "a").write("exit\\n")
os._exit(0)
"""


class Term:
    def __init__(self, argv, env):
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
            os.setgid(65534)
            os.setuid(65534)  # nobody: the TUI refuses to run as root
            os.execve(argv[0], argv, env)

    def pump(self, seconds=0.2):
        end = time.time() + seconds
        while time.time() < end:
            ready, _, _ = select.select([self.fd], [], [], 0.05)
            if ready:
                try:
                    data = os.read(self.fd, 65536)
                except OSError:
                    return
                if not data:
                    return
                self.stream.feed(data)

    def text(self):
        return "\n".join(self.screen.display)

    def wait_for(self, needle, timeout=12):
        end = time.time() + timeout
        while time.time() < end:
            self.pump(0.2)
            if needle in self.text():
                return
        raise SystemExit(f"FAIL: timed out waiting for {needle!r}. Screen:\n{self.text()}")

    def send(self, keys):
        os.write(self.fd, keys)

    def exit_status(self, timeout=10):
        end = time.time() + timeout
        while time.time() < end:
            done, status = os.waitpid(self.pid, os.WNOHANG)
            if done:
                return os.waitstatus_to_exitcode(status)
            self.pump(0.1)
        raise SystemExit("FAIL: pdanet-tui did not exit")


def wait_file(path, timeout=8):
    end = time.time() + timeout
    while time.time() < end:
        if os.path.exists(path):
            return
        time.sleep(0.1)
    raise SystemExit(f"FAIL: {path} never appeared")


def process_alive(pid):
    try:
        state = [l for l in open(f"/proc/{pid}/status") if l.startswith("State:")][0].split()[1]
    except OSError:
        return False
    return state not in ("Z", "X")


def count_lines(path):
    return len(open(path).read().splitlines()) if os.path.exists(path) else 0


def main(tui_binary):
    root = tempfile.mkdtemp(prefix="pdanet-e2e-")
    os.chmod(root, 0o755)
    bin_dir, fake = f"{root}/bin", f"{root}/fake"
    for d in (bin_dir, fake, f"{root}/cfg"):
        os.makedirs(d)
        os.chmod(d, 0o777)
    shutil.copy(tui_binary, f"{bin_dir}/pdanet-tui")
    for name, body in (("adb", FAKE_ADB), ("sudo", FAKE_SUDO), ("pdanet-linux", FAKE_DAEMON)):
        with open(f"{bin_dir}/{name}", "w") as f:
            f.write(body)
    for name in os.listdir(bin_dir):
        os.chmod(f"{bin_dir}/{name}", 0o755)
    env = {"PATH": f"{bin_dir}:/usr/bin:/bin", "TERM": "xterm-256color", "FAKE_DIR": fake,
           "PDANET_SUDO": f"{bin_dir}/sudo", "PDANET_DAEMON": f"{bin_dir}/pdanet-linux",
           "XDG_CONFIG_HOME": f"{root}/cfg", "HOME": f"{root}/cfg"}
    argv = [f"{bin_dir}/pdanet-tui"]

    # ---- run 1: connect, stats, input editor, disconnect --------------------------------
    t = Term(argv, env)
    t.wait_for("IDLE")
    t.wait_for("PPA_LX2 (FAKESERIAL123)")
    t.send(b"c")
    t.wait_for("CONNECTED")
    t.wait_for("operator IR-MCI")
    t.wait_for("phone address 28.43.96.88")
    t.wait_for("adb forward :4242")
    t.wait_for("1.0 MB/s")                      # rate derived from the fake stats events
    t.wait_for("local-network")                 # "not sent" counters are shown
    args = open(f"{fake}/args").read().split()
    assert args[:4] == ["--port", "4242", "--managed", "--mtu"], args
    assert "--default-route" in args and args[args.index("--dns") + 1] == "1.1.1.1", args
    t.send(b"n"); t.wait_for("DNS server"); t.send(b"\x1b")        # open and cancel the editor
    t.send(b"d")
    t.wait_for("IDLE")
    wait_file(f"{fake}/exited")
    time.sleep(0.5)
    assert "remove tcp:4242" in open(f"{fake}/removed").read(), "adb forward was not removed"
    print("run 1 ok: connect / stats / disconnect")

    # ---- run 1b: the UI dies -> the daemon must stop on its own (stdin closed) ------------
    exits_before = count_lines(f"{fake}/exited")
    t.send(b"c"); t.wait_for("CONNECTED")
    os.kill(t.pid, signal.SIGKILL)
    os.waitpid(t.pid, 0)
    end = time.time() + 8
    while count_lines(f"{fake}/exited") == exits_before and time.time() < end:
        time.sleep(0.1)
    assert count_lines(f"{fake}/exited") == exits_before + 1, "daemon kept running after the UI was killed"
    assert not process_alive(int(open(f"{fake}/pid").read())), "daemon process still alive"
    print("run 1b ok: daemon stops by itself when the UI dies")

    # ---- run 2: daemon dies -> automatic reconnect -> quit ---------------------------------
    t = Term(argv, env)
    t.wait_for("PPA_LX2"); t.send(b"c"); t.wait_for("CONNECTED")
    starts = count_lines(f"{fake}/starts")
    os.kill(int(open(f"{fake}/pid").read()), signal.SIGKILL)       # simulate a crash / unplug
    t.wait_for("WAITING FOR PHONE")
    t.wait_for("CONNECTED", timeout=12)                            # retried after ~3 s
    assert count_lines(f"{fake}/starts") == starts + 1, "expected exactly one restart"
    exits_before = count_lines(f"{fake}/exited")
    t.send(b"q")
    assert t.exit_status() == 0
    assert count_lines(f"{fake}/exited") == exits_before + 1, "daemon was not stopped on quit"
    assert not os.path.exists(f"{fake}/adb_unexpected"), open(f"{fake}/adb_unexpected").read()
    cfg = open(f"{root}/cfg/pdanet-linux/tui.conf").read() if os.path.exists(f"{root}/cfg/pdanet-linux/tui.conf") else ""
    print("run 2 ok: auto-reconnect and clean quit")

    # ---- run 3: refuses to run as root ----------------------------------------------------
    import subprocess
    result = subprocess.run(argv, env=env, capture_output=True, text=True)
    assert result.returncode != 0 and "not root" in result.stderr, result
    print("TUI_E2E_OK")
    shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main(sys.argv[1])
