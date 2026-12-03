//! Line protocol between the daemon (`--managed`) and a supervisor such as `pdanet-tui`.
//!
//! The daemon prints one event per line on stdout: `<name> key=value key=value ...`.
//! Values are percent-encoded, so a line never contains spaces inside a value. Human-readable
//! logs stay on stderr. The supervisor stops the daemon by closing its stdin (or sending `quit`).

use std::{collections::HashMap, io::Write, str::FromStr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    pub up_packets: u64,
    pub up_bytes: u64,
    pub down_packets: u64,
    pub down_bytes: u64,
    /// Packets that were not forwarded, by reason (see `filter::Verdict::label`).
    pub not_sent: Vec<(String, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Connected { tun: String, routes: usize },
    /// A non-IP message from the phone (operator name, internet check result, ...).
    Phone { kind: i32, subtype: i32, flags: i32, extra: i32, text: String },
    Stats(StatsSnapshot),
    Stopped { reason: String },
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"._-:,".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%' && i + 2 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        match escaped {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn field<T: FromStr>(fields: &HashMap<&str, &str>, key: &str) -> Option<T> {
    fields.get(key)?.parse().ok()
}

fn text_field(fields: &HashMap<&str, &str>, key: &str) -> Option<String> {
    fields.get(key).map(|value| decode(value))
}

impl Event {
    pub fn to_line(&self) -> String {
        match self {
            Event::Connected { tun, routes } => format!("connected tun={} routes={routes}", encode(tun)),
            Event::Phone { kind, subtype, flags, extra, text } => {
                format!("phone kind={kind} sub={subtype} flags={flags} extra={extra} text={}", encode(text))
            }
            Event::Stats(s) => {
                let not_sent: Vec<String> = s.not_sent.iter().map(|(label, n)| format!("{label}:{n}")).collect();
                format!(
                    "stats up_packets={} up_bytes={} down_packets={} down_bytes={} not_sent={}",
                    s.up_packets,
                    s.up_bytes,
                    s.down_packets,
                    s.down_bytes,
                    encode(&not_sent.join(","))
                )
            }
            Event::Stopped { reason } => format!("stopped reason={}", encode(reason)),
        }
    }

    /// Returns `None` for lines that are not events (the supervisor shows those as log text).
    pub fn parse(line: &str) -> Option<Event> {
        let mut parts = line.split_whitespace();
        let name = parts.next()?;
        let fields: HashMap<&str, &str> = parts.filter_map(|part| part.split_once('=')).collect();
        match name {
            "connected" => Some(Event::Connected { tun: text_field(&fields, "tun")?, routes: field(&fields, "routes")? }),
            "phone" => Some(Event::Phone {
                kind: field(&fields, "kind")?,
                subtype: field(&fields, "sub")?,
                flags: field(&fields, "flags")?,
                extra: field(&fields, "extra")?,
                text: text_field(&fields, "text")?,
            }),
            "stats" => {
                let not_sent = text_field(&fields, "not_sent")?
                    .split(',')
                    .filter_map(|item| item.rsplit_once(':'))
                    .filter_map(|(label, n)| Some((label.to_owned(), n.parse().ok()?)))
                    .collect();
                Some(Event::Stats(StatsSnapshot {
                    up_packets: field(&fields, "up_packets")?,
                    up_bytes: field(&fields, "up_bytes")?,
                    down_packets: field(&fields, "down_packets")?,
                    down_bytes: field(&fields, "down_bytes")?,
                    not_sent,
                }))
            }
            "stopped" => Some(Event::Stopped { reason: text_field(&fields, "reason")? }),
            _ => None,
        }
    }
}

/// Prints one event on stdout. Errors (for example a vanished supervisor) are ignored on purpose.
pub fn emit(event: &Event) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", event.to_line());
}

/// The phone reports IPv4 addresses as little-endian integers.
pub fn ipv4_from_phone_int(value: i32) -> std::net::Ipv4Addr {
    std::net::Ipv4Addr::from(value.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(event: Event) {
        let line = event.to_line();
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(Event::parse(&line), Some(event), "{line}");
    }

    #[test]
    fn all_events_roundtrip() {
        roundtrip(Event::Connected { tun: "pdanet0".into(), routes: 2 });
        roundtrip(Event::Phone { kind: 31, subtype: 4, flags: 0, extra: 0, text: "IR-MCI".into() });
        roundtrip(Event::Phone { kind: 29, subtype: 0, flags: 101, extra: -1, text: "a b=c\n%d é".into() });
        roundtrip(Event::Stopped { reason: "the phone closed the connection".into() });
        roundtrip(Event::Stats(StatsSnapshot::default()));
        roundtrip(Event::Stats(StatsSnapshot {
            up_packets: 5,
            up_bytes: 600,
            down_packets: 7,
            down_bytes: 8_000_000_000,
            not_sent: vec![("multicast/broadcast".into(), 4), ("local-network".into(), 2)],
        }));
    }

    #[test]
    fn ordinary_lines_are_not_events() {
        assert_eq!(Event::parse(""), None);
        assert_eq!(Event::parse("error: something broke"), None);
        assert_eq!(Event::parse("stats up_packets=oops"), None);
    }

    #[test]
    fn malformed_escapes_are_kept_literally() {
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
        assert_eq!(decode("a%20b"), "a b");
    }

    #[test]
    fn phone_ints_are_little_endian_addresses() {
        // Seen on a real phone: 2015817688 is the reply for www.google.com, 1482697500 its own address.
        assert_eq!(ipv4_from_phone_int(2015817688).to_string(), "216.239.38.120");
        assert_eq!(ipv4_from_phone_int(1482697500).to_string(), "28.43.96.88");
    }
}
