# PdaNet+ phone link: protocol notes

Derived from analysing the Android app (v5.32, decompiled) and checked against a real phone
(Huawei, Android 10) over USB. Each item is marked:

* **[device]** observed on a real phone
* **[code]** read from the decompiled app, not yet observed
* **[guess]** inference, needs testing

The phone listens on TCP port 8739 in USB mode. On the PC the link is reached with
`adb forward tcp:LOCAL tcp:8739` (the Windows client does the same through the ADB server).

## Framing

PC -> phone: 32-byte header, eight big-endian i32, then payload **[device]**

| # | field | meaning |
|---|-------|---------|
| 0 | cmd | command number (<= 1024) |
| 1 | arg | command specific (connection id, client version, ...) |
| 2 | - | sequence, unused by the phone |
| 3 | len | payload length (<= 10240) |
| 4 | host | command specific |
| 5 | port | command specific |
| 6 | - | unused |
| 7 | flags | command specific |

Phone -> PC: 32-byte header, eight little-endian i32 **[device]**:
`kind, subtype, conn, seq, length, flags, extra, spare`.
`seq` increases by one per message, starting at 1 **[device]**.
Only kinds **22, 24, 29, 31, 64** are followed by `length` payload bytes. For all other kinds
`length` is a plain number (kind 21: bytes written) and no payload follows **[device]**.

## Handshake **[device]**

Until the first `cmd 15` arrives the phone drops everything it receives.

`cmd 15` HELLO: `arg` = client version (>= 500 selects the newer behaviour), `flags` = 256.
Keep bit 1 of `flags` clear: it makes the phone wait for a `0xEEEEEEEE` acknowledgement before
every message it writes **[code]**.

After HELLO the phone sends: kind 31/sub 9 (user-agent string, empty by default), then after
testing its own Internet access: kind 31/sub 4 (operator name), kind 30/sub 2 (`flags` = app
version code, `extra` = phone's mobile IPv4 as little-endian int). If the phone has no Internet:
kind 29 with an error text **[device/code]**.

Only one USB client exists at a time; a new connection replaces the old one **[code]**.

## Data plane A: one stream per connection ("CMD mode")

Verified end to end with one HTTP request **[device]**; other items **[code]**.

| PC -> phone | meaning |
|---|---|
| 14 | resolve a name: `arg` = request id, payload = UTF-8 name |
| 10 | open TCP: `arg` = connection id, `host` = IPv4 as int (as returned by kind 25), `port` = `htons(port)` |
| 11 | data for connection `arg` (only once connected) |
| 12 | half-close (`shutdownOutput`) **[code]** |
| 22 | flow control: `flags` = cumulative bytes acknowledged / 16384 **[code]** |
| 13 | UDP datagram: `arg` = socket id, `host` = IPv4 int, `port` = port (not swapped) **[code]** |

| phone -> PC | meaning |
|---|---|
| 25 | name resolved: `conn` = request id, `flags` = IPv4 as little-endian int (0 = failure) **[device]** |
| 20 | connect result, sub 0 = connected **[device]** |
| 21 | bytes written to the server (`length`); `flags`/`extra` echo cmd 11's `flags`/`seq` **[device]** |
| 22 | data from the server, <= 4064 bytes **[device]** |
| 23 | connection closed, sub 0 when it was established **[device]**; sub 1 on failure **[guess]** |
| 24 | UDP datagram received **[code]** |

The IPv4 int is the address bytes read little-endian: 216.239.38.120 <-> 2015817688.

## Data plane B: raw IPv4 tunnel ("IP/PPP mode")

Verified for one TCP connection **[device]**; the rest **[code]**.

* `cmd 64` carries one IPv4 packet (several may be concatenated); the first one switches the
  session to this mode. The phone answers with kind 64 messages carrying IPv4 packets.
* The phone runs its own TCP stack: it connects to the destination when it sees a SYN, then answers
  SYN-ACK (MSS 1430, window scale if offered). It reads at most 1024 bytes from the server per
  segment. It sometimes ends a connection with RST **[device]**.
* Accepted packets: IPv4 header of 20 or 24 bytes, source **10.1.19.2**, destination not private
  (10/8, 192.168/16, 169.254/16, 172.17-31), protocol TCP or UDP. Everything else (ICMP, IPv6,
  multicast, NetBIOS ports 137-139) is dropped silently.
* UDP to port 53 (any non-private destination) is answered by the phone itself, using its own
  resolver; only A and PTR queries of class IN get real answers, others get an empty answer
  **[code]**.

## Not implemented / unknown

* Meaning of cmd 302 (PC name, UTF-16LE, cosmetic) and cmd 301 (diagnostics: 301/3 = local speed
  test, observed **[device]**).
* Behaviour on very long idle periods; no keep-alive is known.
* Wi-Fi Direct and Bluetooth transports (other ports/sockets, not needed for USB).
* The User-Agent rewriting the phone can do for port-80 traffic is deliberately not used.
