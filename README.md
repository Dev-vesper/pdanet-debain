# pdanet-linux

Clean-room Linux client for the **PdaNet+** Android app, USB mode. It creates a TUN interface and
sends IPv4 traffic through the phone (the phone's own TCP/UDP stack does the rest).

Two programs:

* `pdanet-tui`: interactive terminal UI. Start here.
* `pdanet-linux`: the privileged daemon (TUN + routes). Usable on its own; the UI starts it for you.

The protocol was worked out from the Android app and tested on a real phone; see
[`docs/PROTOCOL.md`](docs/PROTOCOL.md) for what is verified and what is not.

## Build and install (Debian 13)

```sh
sudo apt install cargo adb
cargo build --release --locked
cargo test --release
sudo install -m 755 target/release/pdanet-linux target/release/pdanet-tui /usr/local/bin/
```

Installing both into a root-owned directory matters: the UI starts the daemon with `sudo`, so a
daemon binary in a user-writable folder could be swapped by any program running as you.

## Use the UI

1. Phone: enable USB debugging, plug in the cable, open PdaNet+ and tap **Activate USB Mode**.
2. Run `pdanet-tui` as your **normal user** (it refuses to run as root). It asks for your sudo password
   once, before it takes over the screen.
3. Press `c`. The UI runs `adb forward` as you, starts the daemon through sudo, and shows live speed,
   totals and a log. If the tunnel drops (cable pulled, USB Mode switched off) it waits and reconnects.

| key | action |
|---|---|
| `c` / `d` | start / stop the tunnel |
| `r` | refresh the phone list (also automatic every 5 s while idle) |
| `↑` `↓` | choose the phone when several are connected |
| `t` | route mode: all traffic, or only chosen ranges |
| `o` | edit the ranges for custom mode (comma separated, e.g. `8.8.8.0/24, 203.0.113.5/32`) |
| `n` | DNS server (empty = none; needs systemd-resolved, see below) |
| `m` | MTU |
| `a` | automatic reconnect on/off |
| `p` | refresh sudo credentials (when the footer says sudo needs a password) |
| `q` / Ctrl+C | stop the tunnel and quit |

Settings are saved in `~/.config/pdanet-linux/tui.conf` and apply the next time the tunnel starts.

## Use the daemon directly

```sh
adb forward tcp:18739 tcp:8739
sudo pdanet-linux --port 18739 --default-route --dns 1.1.1.1 -v
# or only some destinations:
sudo pdanet-linux --port 18739 --route 216.239.38.120/32 -v
```

Stopping it (Ctrl+C) removes the interface and every route with it. `pdanet-linux --help` lists all options.

## How the two programs talk

The UI starts `sudo -n -- pdanet-linux --managed ...` with all standard streams piped:

* The daemon prints one event per line on **stdout** (`connected`, `phone`, `stats`, `stopped`;
  format in `src/events.rs`, shared by both programs). Human-readable logs stay on stderr.
* **Closing the daemon's stdin stops it** (so does writing `quit`). If the UI crashes or is killed,
  the daemon shuts down by itself and the TUN device disappears with it.
* `adb` always runs as your user, so it uses the USB-debugging key you accepted on the phone.
* While the UI runs it refreshes the sudo timestamp every minute so a later reconnect does not ask for a
  password again. Quit the UI to stop that.

Environment overrides, mostly for testing: `PDANET_DAEMON` (path of the daemon), `PDANET_SUDO`
(program used instead of `sudo`, called as `PROGRAM -n -- DAEMON ARGS`).

## Known limits

* IPv4 only; TCP and UDP only (no ping); private destinations are not forwarded. IPv6 traffic is not
  tunnelled, so it bypasses the phone if your machine has IPv6 connectivity another way.
* DNS: the phone answers UDP/53 itself (A and PTR queries). `--dns` / `n` uses `resolvectl`, which needs
  `systemd-resolved` (not installed by default on Debian 13). Without it, point `/etc/resolv.conf` at a
  public resolver while the tunnel is up.
* While a tunnel with "all traffic" is up, existing Internet connections of the machine break (their
  source address differs from the tunnel's); LAN connections keep working.
* One session at a time (the phone accepts one USB client).

## Tests

`cargo test --release` runs the unit tests (protocol codec with bytes captured from a real phone, packet
filter, settings, adb output parsing, the UI state machine and screen rendering).

Optional end-to-end scripts in `tests/` (need root; they use a **mock** phone, so they check plumbing,
not the real phone): `e2e_mock_phone.py` (daemon + TUN), `e2e_managed.py` (supervisor contract),
`e2e_tui.py` (the real UI in a pseudo-terminal with fake adb/sudo/daemon; needs `pip install pyte`),
`e2e_full.py` (UI + daemon + TUN together; also needs gcc).
