# pdanet-linux

Clean-room Linux client for the **PdaNet+** Android app, USB mode. It creates a TUN interface and
sends IPv4 traffic through the phone (the phone's own TCP/UDP stack does the rest).

The protocol was worked out from the Android app and tested on a real phone; see
[`docs/PROTOCOL.md`](docs/PROTOCOL.md) for what is verified and what is not.

## Build (Debian 13)

```sh
sudo apt install cargo
cargo build --release --locked
cargo test --release
```

## Use

1. Phone: enable USB debugging, connect the cable, open PdaNet+ and tap **Activate USB Mode**.
2. PC, as your normal user: `adb forward tcp:18739 tcp:8739`
3. PC, as root: 

```sh
# try one destination first
sudo ./target/release/pdanet-linux --port 18739 --route 216.239.38.120/32 -v
curl --interface 10.1.19.2 -H 'Host: www.google.com' http://216.239.38.120/generate_204 -i

# everything through the phone (existing Internet connections will break; Ctrl+C restores)
sudo ./target/release/pdanet-linux --port 18739 --default-route --dns 1.1.1.1 -v
```

Stopping the program (Ctrl+C) removes the interface and every route with it.

## Known limits

* IPv4 only; TCP and UDP only (no ping); private destinations are not forwarded.
* DNS: the phone answers UDP/53 itself (A/PTR only). `--dns` needs `systemd-resolved`; otherwise point
  `/etc/resolv.conf` to a public resolver while the tunnel is up. This part is the least tested.
* One session, no automatic reconnect yet.
* Run `tests/e2e_mock_phone.py` (root) to check the plumbing without a phone.
