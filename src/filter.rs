//! Decides which packets read from the TUN device are worth sending to the phone.
//!
//! The phone silently drops everything outside this set, so filtering here saves USB
//! bandwidth and lets us count *why* packets were not sent.

use crate::proto::PC_ADDR;
use std::net::Ipv4Addr;

const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Forward,
    NotIpv4,
    Malformed,
    /// The phone's parser only accepts IPv4 headers of 20 or 24 bytes.
    UnsupportedHeader,
    /// The phone only accepts packets whose source is `PC_ADDR`.
    WrongSource,
    Multicast,
    /// Private, loopback or link-local destination: the phone drops these.
    LocalNetwork,
    /// Only TCP and UDP are handled by the phone (no ICMP).
    UnsupportedProtocol,
}

impl Verdict {
    pub const ALL: [Verdict; 8] = [
        Verdict::Forward,
        Verdict::NotIpv4,
        Verdict::Malformed,
        Verdict::UnsupportedHeader,
        Verdict::WrongSource,
        Verdict::Multicast,
        Verdict::LocalNetwork,
        Verdict::UnsupportedProtocol,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Verdict::Forward => "forwarded",
            Verdict::NotIpv4 => "not-ipv4",
            Verdict::Malformed => "malformed",
            Verdict::UnsupportedHeader => "unsupported-ip-header",
            Verdict::WrongSource => "wrong-source",
            Verdict::Multicast => "multicast/broadcast",
            Verdict::LocalNetwork => "local-network",
            Verdict::UnsupportedProtocol => "unsupported-protocol",
        }
    }
}

fn addr_at(packet: &[u8], offset: usize) -> Ipv4Addr {
    Ipv4Addr::new(packet[offset], packet[offset + 1], packet[offset + 2], packet[offset + 3])
}

pub fn classify(packet: &[u8]) -> Verdict {
    let Some(&first) = packet.first() else {
        return Verdict::Malformed;
    };
    if first >> 4 != 4 {
        return Verdict::NotIpv4;
    }
    if !matches!(first, 0x45 | 0x46) {
        return Verdict::UnsupportedHeader;
    }
    let header_len = usize::from(first & 0x0f) * 4;
    if packet.len() < header_len {
        return Verdict::Malformed;
    }
    let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    if total_len < header_len || total_len > packet.len() {
        return Verdict::Malformed;
    }
    if addr_at(packet, 12) != PC_ADDR {
        return Verdict::WrongSource;
    }
    let dst = addr_at(packet, 16);
    if dst.is_multicast() || dst.is_broadcast() {
        return Verdict::Multicast;
    }
    if dst.is_private() || dst.is_loopback() || dst.is_link_local() || dst.is_unspecified() {
        return Verdict::LocalNetwork;
    }
    match packet[9] {
        IPPROTO_TCP | IPPROTO_UDP => Verdict::Forward,
        _ => Verdict::UnsupportedProtocol,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(src: Ipv4Addr, dst: Ipv4Addr, proto: u8) -> Vec<u8> {
        let mut p = vec![0u8; 40];
        p[0] = 0x45;
        p[2..4].copy_from_slice(&40u16.to_be_bytes());
        p[9] = proto;
        p[12..16].copy_from_slice(&src.octets());
        p[16..20].copy_from_slice(&dst.octets());
        p
    }

    const PUBLIC: Ipv4Addr = Ipv4Addr::new(216, 239, 38, 120);

    #[test]
    fn forwards_public_tcp_and_udp() {
        assert_eq!(classify(&packet(PC_ADDR, PUBLIC, 6)), Verdict::Forward);
        assert_eq!(classify(&packet(PC_ADDR, PUBLIC, 17)), Verdict::Forward);
    }

    #[test]
    fn drops_what_the_phone_would_drop() {
        let to = |dst: Ipv4Addr, proto| classify(&packet(PC_ADDR, dst, proto));
        assert_eq!(to(Ipv4Addr::new(224, 0, 0, 252), 17), Verdict::Multicast);
        assert_eq!(to(Ipv4Addr::BROADCAST, 17), Verdict::Multicast);
        assert_eq!(to(Ipv4Addr::new(192, 168, 1, 1), 6), Verdict::LocalNetwork);
        assert_eq!(to(Ipv4Addr::new(10, 0, 0, 1), 6), Verdict::LocalNetwork);
        assert_eq!(to(Ipv4Addr::new(169, 254, 1, 1), 6), Verdict::LocalNetwork);
        assert_eq!(to(PUBLIC, 1), Verdict::UnsupportedProtocol);
        assert_eq!(to(PUBLIC, 2), Verdict::UnsupportedProtocol);
    }

    #[test]
    fn rejects_wrong_source_and_non_ipv4() {
        assert_eq!(classify(&packet(Ipv4Addr::new(1, 2, 3, 4), PUBLIC, 6)), Verdict::WrongSource);
        let mut v6 = vec![0u8; 40];
        v6[0] = 0x60;
        assert_eq!(classify(&v6), Verdict::NotIpv4);
    }

    #[test]
    fn rejects_malformed_packets() {
        assert_eq!(classify(&[]), Verdict::Malformed);
        assert_eq!(classify(&[0x45, 0, 0]), Verdict::Malformed);
        let mut lying = packet(PC_ADDR, PUBLIC, 6);
        lying[2..4].copy_from_slice(&200u16.to_be_bytes());
        assert_eq!(classify(&lying), Verdict::Malformed);
        let mut options = packet(PC_ADDR, PUBLIC, 6);
        options[0] = 0x48;
        assert_eq!(classify(&options), Verdict::UnsupportedHeader);
    }
}
