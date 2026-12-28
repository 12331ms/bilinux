//! Live danmaku packet codec (pure functions, no IO).
//!
//! Every websocket binary frame carries one or more packets back to back:
//!
//! ```text
//! u32 total_len | u16 header_len | u16 proto_ver | u32 op | u32 seq | body
//! ```
//!
//! big-endian, `total_len` includes the header. `proto_ver` 0/1 bodies are
//! plain, 2 is zlib and 3 is brotli; a compressed body inflates to another
//! run of packets (one level only). Malformed input returns a
//! [`PacketError`] category; nothing here panics or inflates more than
//! [`MAX_DECOMPRESSED`] bytes per frame (summed over all compressed bodies,
//! enforced while streaming, not after).

use std::io::Read;

/// Minimum (and, in practice, only) header length.
pub const HEADER_LEN: usize = 16;

/// Upper bound for the inflated protover 2/3 bodies of one frame, summed
/// over every compressed packet in it (so a frame full of small bombs cannot
/// multiply the work). Real batches are a few KiB; anything near this is a
/// corrupt stream or a decompression bomb.
pub const MAX_DECOMPRESSED: usize = 4 * 1024 * 1024;

/// Packet operations.
pub mod op {
    /// Client heartbeat (empty body), every 30 s.
    pub const HEARTBEAT: u32 = 2;
    /// Heartbeat reply; body starts with a big-endian u32 popularity value.
    pub const HEARTBEAT_REPLY: u32 = 3;
    /// Command JSON (`{"cmd": ...}`).
    pub const MESSAGE: u32 = 5;
    /// Client auth JSON; must be sent within 5 s of connecting.
    pub const AUTH: u32 = 7;
    /// Auth reply JSON (`{"code":0}` on success).
    pub const AUTH_REPLY: u32 = 8;
}

/// Protocol versions seen in `proto_ver`.
pub mod proto {
    /// Plain JSON body.
    pub const JSON: u16 = 0;
    /// Plain body (heartbeat / auth replies, client packets).
    pub const RAW: u16 = 1;
    /// zlib-compressed run of packets.
    pub const ZLIB: u16 = 2;
    /// brotli-compressed run of packets (requested by `protover: 3` in auth).
    pub const BROTLI: u16 = 3;
}

/// Why a frame could not be decoded. Carries no payload bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PacketError {
    #[error("truncated packet header")]
    TruncatedHeader,
    #[error("invalid packet header length")]
    BadHeaderLen,
    #[error("packet length out of range")]
    BadTotalLen,
    #[error("unknown protocol version {0}")]
    UnknownProtoVer(u16),
    #[error("corrupt zlib body")]
    Zlib,
    #[error("corrupt brotli body")]
    Brotli,
    #[error("decompressed body over limit")]
    TooLarge,
    #[error("compressed packet nested inside a compressed body")]
    Nested,
}

impl PacketError {
    /// Stable short name for counters and logs.
    pub fn category(self) -> &'static str {
        match self {
            Self::TruncatedHeader => "truncated_header",
            Self::BadHeaderLen => "bad_header_len",
            Self::BadTotalLen => "bad_total_len",
            Self::UnknownProtoVer(_) => "unknown_proto_ver",
            Self::Zlib => "zlib",
            Self::Brotli => "brotli",
            Self::TooLarge => "too_large",
            Self::Nested => "nested",
        }
    }
}

/// One plain (already inflated) packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    pub op: u32,
    /// `proto_ver` of this packet (0 or 1).
    pub proto_ver: u16,
    pub seq: u32,
    /// Which compressed wrapper it came out of, if any (`proto::ZLIB` /
    /// `proto::BROTLI`).
    pub wrapper: Option<u16>,
    pub body: &'a [u8],
}

/// Decodes one websocket frame and calls `visit` for every plain packet in
/// order, inflating protover 2/3 bodies. Packets visited before an error
/// stay delivered; the rest of the frame is discarded.
pub fn decode_frame(frame: &[u8], visit: &mut dyn FnMut(Packet<'_>)) -> Result<(), PacketError> {
    let mut budget = MAX_DECOMPRESSED;
    decode_run(frame, None, &mut budget, visit)
}

fn decode_run(
    mut data: &[u8],
    wrapper: Option<u16>,
    budget: &mut usize,
    visit: &mut dyn FnMut(Packet<'_>),
) -> Result<(), PacketError> {
    while !data.is_empty() {
        let (header, body, rest) = split_packet(data)?;
        data = rest;
        match header.proto_ver {
            proto::JSON | proto::RAW => visit(Packet {
                op: header.op,
                proto_ver: header.proto_ver,
                seq: header.seq,
                wrapper,
                body,
            }),
            proto::ZLIB | proto::BROTLI => {
                if wrapper.is_some() {
                    return Err(PacketError::Nested);
                }
                let inflated = if header.proto_ver == proto::ZLIB {
                    let r = flate2::read::ZlibDecoder::new(body);
                    read_limited(r, budget, PacketError::Zlib)?
                } else {
                    let r = brotli::Decompressor::new(body, 4096);
                    read_limited(r, budget, PacketError::Brotli)?
                };
                decode_run(&inflated, Some(header.proto_ver), budget, visit)?;
            }
            other => return Err(PacketError::UnknownProtoVer(other)),
        }
    }
    Ok(())
}

struct Header {
    proto_ver: u16,
    op: u32,
    seq: u32,
}

fn split_packet(data: &[u8]) -> Result<(Header, &[u8], &[u8]), PacketError> {
    let Some(head) = data.get(..HEADER_LEN) else {
        return Err(PacketError::TruncatedHeader);
    };
    let be32 = |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let be16 = |i: usize| u16::from_be_bytes([head[i], head[i + 1]]);
    let total = be32(0) as usize;
    let header_len = usize::from(be16(4));
    if header_len < HEADER_LEN {
        return Err(PacketError::BadHeaderLen);
    }
    if total < header_len {
        return Err(if total < HEADER_LEN {
            PacketError::BadTotalLen
        } else {
            PacketError::BadHeaderLen
        });
    }
    if total > data.len() {
        return Err(PacketError::BadTotalLen);
    }
    let header = Header {
        proto_ver: be16(6),
        op: be32(8),
        seq: be32(12),
    };
    Ok((header, &data[header_len..total], &data[total..]))
}

/// Inflates at most `*budget` bytes (the `take` stops the decoder one byte
/// past the budget, so a bomb never expands further) and charges the budget.
fn read_limited(
    reader: impl Read,
    budget: &mut usize,
    err: PacketError,
) -> Result<Vec<u8>, PacketError> {
    let mut out = Vec::new();
    reader
        .take(*budget as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| err)?;
    if out.len() > *budget {
        return Err(PacketError::TooLarge);
    }
    *budget -= out.len();
    Ok(out)
}

/// Encodes one client packet (`proto_ver` 1, `seq` 1, as the web client does).
pub fn encode_packet(op: u32, body: &[u8]) -> Vec<u8> {
    encode_with(op, proto::RAW, body)
}

/// Encodes a packet with an explicit `proto_ver` (tests and fixtures build
/// compressed server frames with it).
pub fn encode_with(op: u32, proto_ver: u16, body: &[u8]) -> Vec<u8> {
    let total = u32::try_from(HEADER_LEN + body.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&(HEADER_LEN as u16).to_be_bytes());
    out.extend_from_slice(&proto_ver.to_be_bytes());
    out.extend_from_slice(&op.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// Popularity value from a heartbeat reply body.
pub fn heartbeat_popularity(body: &[u8]) -> Option<u32> {
    let b = body.get(..4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    pub(crate) fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).expect("zlib write");
        e.finish().expect("zlib finish")
    }

    pub(crate) fn brotli_compress(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            w.write_all(data).expect("brotli write");
        }
        out
    }

    type Collected = Vec<(u32, u16, Option<u16>, Vec<u8>)>;

    fn collect(frame: &[u8]) -> (Collected, Result<(), PacketError>) {
        let mut out = Vec::new();
        let r = decode_frame(frame, &mut |p| {
            out.push((p.op, p.proto_ver, p.wrapper, p.body.to_vec()));
        });
        (out, r)
    }

    #[test]
    fn header_round_trip() {
        let p = encode_packet(op::AUTH, b"{}");
        assert_eq!(p[..16], [0, 0, 0, 18, 0, 16, 0, 1, 0, 0, 0, 7, 0, 0, 0, 1]);
        let (pkts, r) = collect(&p);
        r.expect("decode");
        assert_eq!(pkts, vec![(op::AUTH, 1, None, b"{}".to_vec())]);
    }

    #[test]
    fn concatenated_packets_in_one_frame() {
        let mut frame = encode_with(op::MESSAGE, proto::JSON, br#"{"cmd":"A"}"#);
        frame.extend(encode_with(
            op::HEARTBEAT_REPLY,
            proto::RAW,
            &7u32.to_be_bytes(),
        ));
        frame.extend(encode_with(op::MESSAGE, proto::JSON, b""));
        let (pkts, r) = collect(&frame);
        r.expect("decode");
        assert_eq!(pkts.len(), 3);
        assert_eq!(pkts[0].3, br#"{"cmd":"A"}"#);
        assert_eq!(heartbeat_popularity(&pkts[1].3), Some(7));
        assert!(pkts[2].3.is_empty());
    }

    #[test]
    fn larger_header_len_is_respected() {
        let mut p = encode_with(op::MESSAGE, proto::JSON, b"XXXXbody");
        // Declare a 20-byte header: the first 4 body bytes become header.
        p[4..6].copy_from_slice(&20u16.to_be_bytes());
        let (pkts, r) = collect(&p);
        r.expect("decode");
        assert_eq!(pkts[0].3, b"body");
    }

    fn inner_run() -> Vec<u8> {
        let mut inner = encode_with(op::MESSAGE, proto::JSON, br#"{"cmd":"X"}"#);
        inner.extend(encode_with(op::MESSAGE, proto::JSON, br#"{"cmd":"Y"}"#));
        inner
    }

    #[test]
    fn zlib_and_brotli_bodies_inflate() {
        for (ver, body) in [
            (proto::ZLIB, zlib(&inner_run())),
            (proto::BROTLI, brotli_compress(&inner_run())),
        ] {
            let mut frame = encode_with(op::MESSAGE, ver, &body);
            // A plain packet after the compressed one in the same frame.
            frame.extend(encode_with(op::MESSAGE, proto::JSON, br#"{"cmd":"Z"}"#));
            let (pkts, r) = collect(&frame);
            r.expect("decode");
            let got: Vec<_> = pkts.iter().map(|p| (p.2, p.3.clone())).collect();
            assert_eq!(
                got,
                vec![
                    (Some(ver), br#"{"cmd":"X"}"#.to_vec()),
                    (Some(ver), br#"{"cmd":"Y"}"#.to_vec()),
                    (None, br#"{"cmd":"Z"}"#.to_vec()),
                ],
                "proto {ver}"
            );
        }
    }

    #[test]
    fn corrupt_compressed_bodies_are_errors() {
        let garbage = b"\x00\x01not compressed at all\xff\xfe".to_vec();
        let (_, r) = collect(&encode_with(op::MESSAGE, proto::ZLIB, &garbage));
        assert_eq!(r, Err(PacketError::Zlib));
        let (_, r) = collect(&encode_with(op::MESSAGE, proto::BROTLI, &garbage));
        assert_eq!(r, Err(PacketError::Brotli));
        // Truncated valid streams.
        let z = zlib(&inner_run());
        let (_, r) = collect(&encode_with(op::MESSAGE, proto::ZLIB, &z[..z.len() / 2]));
        assert!(r.is_err(), "{r:?}");
        let b = brotli_compress(&inner_run());
        let (_, r) = collect(&encode_with(op::MESSAGE, proto::BROTLI, &b[..b.len() / 2]));
        assert!(r.is_err(), "{r:?}");
    }

    #[test]
    fn decompression_bomb_is_capped() {
        let big = vec![0u8; MAX_DECOMPRESSED + 1024];
        for (ver, body) in [
            (proto::ZLIB, zlib(&big)),
            (proto::BROTLI, brotli_compress(&big)),
        ] {
            assert!(
                body.len() < 64 * 1024,
                "bomb should be small: {}",
                body.len()
            );
            let (pkts, r) = collect(&encode_with(op::MESSAGE, ver, &body));
            assert_eq!(r, Err(PacketError::TooLarge), "proto {ver}");
            assert!(pkts.is_empty());
        }
    }

    #[test]
    fn inflate_budget_is_per_frame() {
        // Each body alone is under the cap; together they exceed it.
        let third = vec![0u8; MAX_DECOMPRESSED / 3 + 16];
        let body = zlib(&encode_with(op::MESSAGE, proto::JSON, &third));
        let mut frame = Vec::new();
        for _ in 0..4 {
            frame.extend(encode_with(op::MESSAGE, proto::ZLIB, &body));
        }
        let (pkts, r) = collect(&frame);
        assert_eq!(r, Err(PacketError::TooLarge));
        assert_eq!(pkts.len(), 2);
    }

    #[test]
    fn nested_compression_is_rejected() {
        let inner = encode_with(op::MESSAGE, proto::ZLIB, &zlib(&inner_run()));
        let frame = encode_with(op::MESSAGE, proto::BROTLI, &brotli_compress(&inner));
        let (_, r) = collect(&frame);
        assert_eq!(r, Err(PacketError::Nested));
    }

    #[test]
    fn malformed_headers() {
        let good = encode_with(op::MESSAGE, proto::JSON, b"abc");
        // Short header.
        assert_eq!(collect(&good[..10]).1, Err(PacketError::TruncatedHeader));
        // total_len beyond the frame.
        let mut p = good.clone();
        p[..4].copy_from_slice(&1000u32.to_be_bytes());
        assert_eq!(collect(&p).1, Err(PacketError::BadTotalLen));
        // total_len smaller than a header.
        let mut p = good.clone();
        p[..4].copy_from_slice(&3u32.to_be_bytes());
        assert_eq!(collect(&p).1, Err(PacketError::BadTotalLen));
        // header_len below 16.
        let mut p = good.clone();
        p[4..6].copy_from_slice(&8u16.to_be_bytes());
        assert_eq!(collect(&p).1, Err(PacketError::BadHeaderLen));
        // header_len past total_len.
        let mut p = good.clone();
        p[4..6].copy_from_slice(&40u16.to_be_bytes());
        assert_eq!(collect(&p).1, Err(PacketError::BadHeaderLen));
        // total_len = u32::MAX must not overflow anything.
        let mut p = good.clone();
        p[..4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(collect(&p).1, Err(PacketError::BadTotalLen));
        // Unknown protocol version.
        let p = encode_with(op::MESSAGE, 9, b"x");
        assert_eq!(collect(&p).1, Err(PacketError::UnknownProtoVer(9)));
        // Trailing garbage after a good packet: the good one is delivered.
        let mut p = good.clone();
        p.extend_from_slice(b"\x00\x00");
        let (pkts, r) = collect(&p);
        assert_eq!(r, Err(PacketError::TruncatedHeader));
        assert_eq!(pkts.len(), 1);
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // Deterministic LCG fuzz over short frames and mutated real frames.
        let mut seed: u64 = 0x5eed;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        let base = {
            let mut f = encode_with(op::MESSAGE, proto::BROTLI, &brotli_compress(&inner_run()));
            f.extend(encode_with(op::MESSAGE, proto::ZLIB, &zlib(&inner_run())));
            f
        };
        for _ in 0..3000 {
            let mut f = base.clone();
            for _ in 0..(next() % 6 + 1) {
                let i = next() as usize % f.len();
                f[i] = next() as u8;
            }
            let cut = next() as usize % (f.len() + 1);
            let _ = collect(&f[..cut]); // Only "does not panic" is asserted.
        }
        for len in 0..64 {
            let f: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let _ = collect(&f); // Only "does not panic" is asserted.
        }
    }

    #[test]
    fn popularity() {
        assert_eq!(heartbeat_popularity(&[0, 3, 0x9b, 0x40]), Some(236_352));
        assert_eq!(heartbeat_popularity(&[1, 2]), None);
    }
}
