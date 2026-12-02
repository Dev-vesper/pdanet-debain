//! Wire format of the PdaNet+ phone link (USB, through `adb forward` to the phone's port 8739).
//!
//! Everything here was derived from the Android app and confirmed against a real phone
//! (app version 5.32) unless a comment says otherwise.
//!
//! * PC -> phone: 32-byte header of eight **big-endian** i32, then the payload.
//!   Fields: `cmd, arg, 0, payload_len, 0, 0, 0, flags`.
//! * Phone -> PC: 32-byte header of eight **little-endian** i32, then (for some types only)
//!   a payload. Fields: `kind, subtype, conn, seq, length, flags, extra, spare`.

use std::{io, net::Ipv4Addr};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const HEADER_LEN: usize = 32;
/// The phone closes the link when a payload is larger than this ("Corrupted data flow").
pub const MAX_PAYLOAD: usize = 10_240;

/// The phone only accepts IP packets whose source is this address (`y.c.h` in the app).
pub const PC_ADDR: Ipv4Addr = Ipv4Addr::new(10, 1, 19, 2);

pub const CMD_HELLO: i32 = 15;
/// Carries one raw IPv4 packet. The first one switches the session to "IP tunnel" mode.
pub const CMD_IP_PACKET: i32 = 64;
/// HELLO flag selecting connection type 1. Bit 1 must stay clear: it makes the phone wait
/// for an acknowledgement (`0xEEEEEEEE`) before every message it writes.
pub const HELLO_FLAG_TYPE_1: i32 = 256;

pub const MSG_IP_PACKET: i32 = 64;

/// Only these phone->PC types are followed by `length` payload bytes. For the others the
/// length field is a plain number (for example bytes written, in type 21).
pub fn carries_payload(kind: i32) -> bool {
    matches!(kind, 22 | 24 | 29 | 31 | 64)
}

/// Appends one PC->phone message (header + payload) to `out`.
pub fn encode_command(cmd: i32, arg: i32, flags: i32, payload: &[u8], out: &mut Vec<u8>) {
    debug_assert!(payload.len() <= MAX_PAYLOAD);
    let len = payload.len() as i32;
    for field in [cmd, arg, 0, len, 0, 0, 0, flags] {
        out.extend_from_slice(&field.to_be_bytes());
    }
    out.extend_from_slice(payload);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneHeader {
    pub kind: i32,
    pub subtype: i32,
    pub conn: i32,
    pub seq: i32,
    pub length: i32,
    pub flags: i32,
    pub extra: i32,
    pub spare: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneMessage {
    pub header: PhoneHeader,
    pub payload: Vec<u8>,
}

fn le_field(raw: &[u8; HEADER_LEN], index: usize) -> i32 {
    let at = index * 4;
    i32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]])
}

pub fn decode_header(raw: &[u8; HEADER_LEN]) -> PhoneHeader {
    PhoneHeader {
        kind: le_field(raw, 0),
        subtype: le_field(raw, 1),
        conn: le_field(raw, 2),
        seq: le_field(raw, 3),
        length: le_field(raw, 4),
        flags: le_field(raw, 5),
        extra: le_field(raw, 6),
        spare: le_field(raw, 7),
    }
}

/// Reads one complete message from the phone.
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<PhoneMessage> {
    let mut raw = [0u8; HEADER_LEN];
    reader.read_exact(&mut raw).await?;
    let header = decode_header(&raw);
    let payload = if carries_payload(header.kind) {
        let len = usize::try_from(header.length)
            .ok()
            .filter(|len| *len <= MAX_PAYLOAD)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("implausible payload length {} in {header:?}", header.length),
                )
            })?;
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload).await?;
        payload
    } else {
        Vec::new()
    };
    Ok(PhoneMessage { header, payload })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Header captured from a real phone: type 22 (data), connection 1, seq 4, 127 bytes.
    const REAL_TYPE_22: [u8; HEADER_LEN] = [
        0x16, 0, 0, 0, 0, 0, 0, 0, 0x01, 0, 0, 0, 0x04, 0, 0, 0, 0x7f, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0,
    ];

    fn le_header(fields: [i32; 8]) -> Vec<u8> {
        fields.iter().flat_map(|f| f.to_le_bytes()).collect()
    }

    #[test]
    fn decodes_real_captured_header() {
        let header = decode_header(&REAL_TYPE_22);
        assert_eq!((header.kind, header.subtype, header.conn), (22, 0, 1));
        assert_eq!((header.seq, header.length), (4, 127));
    }

    #[test]
    fn encodes_hello_big_endian() {
        let mut out = Vec::new();
        encode_command(CMD_HELLO, 523, HELLO_FLAG_TYPE_1, &[], &mut out);
        assert_eq!(out.len(), HEADER_LEN);
        assert_eq!(&out[0..4], &[0, 0, 0, 15]);
        assert_eq!(&out[4..8], &523i32.to_be_bytes());
        assert_eq!(&out[28..32], &[0, 0, 1, 0]);
    }

    #[test]
    fn encodes_payload_length_and_body() {
        let mut out = Vec::new();
        encode_command(CMD_IP_PACKET, 0, 0, &[1, 2, 3], &mut out);
        assert_eq!(out.len(), HEADER_LEN + 3);
        assert_eq!(&out[12..16], &3i32.to_be_bytes());
        assert_eq!(&out[HEADER_LEN..], &[1, 2, 3]);
    }

    #[tokio::test]
    async fn ack_message_has_no_payload_even_with_nonzero_length() {
        // Real behaviour: type 21 reports "71 bytes written" in the length field.
        let mut wire = le_header([21, 0, 1, 3, 71, 71, 1, 0]);
        wire.extend(le_header([22, 0, 1, 4, 2, 0, 0, 0]));
        wire.extend([0xAA, 0xBB]);
        let mut reader = wire.as_slice();
        let ack = read_message(&mut reader).await.unwrap();
        assert_eq!(ack.header.length, 71);
        assert!(ack.payload.is_empty());
        let data = read_message(&mut reader).await.unwrap();
        assert_eq!(data.payload, vec![0xAA, 0xBB]);
    }

    #[tokio::test]
    async fn rejects_oversized_payload() {
        let wire = le_header([64, 0, 0, 1, (MAX_PAYLOAD + 1) as i32, 0, 0, 0]);
        let err = read_message(&mut wire.as_slice()).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn truncated_message_is_an_error() {
        let mut wire = le_header([64, 0, 0, 1, 10, 0, 0, 0]);
        wire.extend([1, 2, 3]);
        let err = read_message(&mut wire.as_slice()).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn payload_types_match_observed_phone_behaviour() {
        for kind in [22, 24, 29, 31, 64] {
            assert!(carries_payload(kind));
        }
        for kind in [20, 21, 23, 25, 30] {
            assert!(!carries_payload(kind));
        }
    }
}
