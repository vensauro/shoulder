//! Minimal FLV reader/writer.
//!
//! ffmpeg writes FLV because every tag carries its own size: each encoded
//! frame can be sent the moment it is written, with no need to wait for the
//! start of the next one (which a raw H.264 stream would require).

use crate::proto::Codec;
use anyhow::{bail, Result};
use std::io::{self, Read, Write};

pub const TAG_VIDEO: u8 = 9;

pub struct Tag {
    pub kind: u8,
    pub ts: u32,
    pub body: Vec<u8>,
}

pub struct Reader<R> {
    r: R,
}

impl<R: Read> Reader<R> {
    /// `None` when the stream ends before the header: ffmpeg stopped before
    /// it wrote anything (its own message says why).
    pub fn new(mut r: R) -> Result<Option<Self>> {
        let mut h = [0u8; 9];
        match r.read_exact(&mut h) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        if &h[0..3] != b"FLV" {
            bail!("ffmpeg did not produce FLV output");
        }
        let skip = u32::from_be_bytes([h[5], h[6], h[7], h[8]]) as u64 - 9 + 4;
        io::copy(&mut (&mut r).take(skip), &mut io::sink())?;
        Ok(Some(Self { r }))
    }

    pub fn next_tag(&mut self) -> Result<Option<Tag>> {
        let mut h = [0u8; 11];
        match self.r.read_exact(&mut h) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let size = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
        let ts = u32::from_be_bytes([h[7], h[4], h[5], h[6]]);
        let mut body = vec![0u8; size];
        self.r.read_exact(&mut body)?;
        let mut prev = [0u8; 4];
        self.r.read_exact(&mut prev)?;
        Ok(Some(Tag {
            kind: h[0] & 0x1f,
            ts,
            body,
        }))
    }
}

/// What a video tag holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packet {
    /// Decoder configuration (sequence header).
    Config,
    /// A coded frame; `key` when decoding can start there.
    Frame { key: bool },
    /// Anything else (end of sequence, metadata): not needed to decode.
    Other,
}

/// Reads the header of a video tag body: its codec and what it carries.
///
/// H.264 uses the classic FLV layout (codec id 7). HEVC and AV1 use
/// "Enhanced RTMP" FLV, which ffmpeg 6.1+ writes: the top bit of the first byte
/// is set and a FourCC names the codec.
pub fn video_packet(body: &[u8]) -> Option<(Codec, Packet)> {
    let b0 = *body.first()?;
    let frame_type = (b0 >> 4) & 0x07;
    if b0 & 0x80 != 0 {
        let codec = match body.get(1..5)? {
            b"av01" => Codec::Av1,
            b"hvc1" => Codec::Hevc,
            b"avc1" => Codec::H264,
            _ => return None,
        };
        let packet = match b0 & 0x0f {
            0 => Packet::Config,
            // CodedFrames (with composition time) and CodedFramesX (without).
            1 | 3 => Packet::Frame { key: frame_type == 1 },
            _ => Packet::Other,
        };
        return Some((codec, packet));
    }
    let codec = match b0 & 0x0f {
        7 => Codec::H264,
        12 => Codec::Hevc, // the pre-standard HEVC id some muxers used
        _ => return None,
    };
    let packet = match body.get(1)? {
        0 => Packet::Config,
        1 => Packet::Frame { key: frame_type == 1 },
        _ => Packet::Other,
    };
    Some((codec, packet))
}

/// FLV file header for a video-only stream, including PreviousTagSize0.
pub const HEADER_VIDEO_ONLY: &[u8] = b"FLV\x01\x01\x00\x00\x00\x09\x00\x00\x00\x00";

pub fn write_tag(w: &mut impl Write, kind: u8, ts: u32, body: &[u8]) -> io::Result<()> {
    let size = (body.len() as u32).to_be_bytes();
    let t = ts.to_be_bytes();
    let h = [
        kind, size[1], size[2], size[3], t[1], t[2], t[3], t[0], 0, 0, 0,
    ];
    w.write_all(&h)?;
    w.write_all(body)?;
    w.write_all(&((11 + body.len()) as u32).to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut buf = HEADER_VIDEO_ONLY.to_vec();
        write_tag(&mut buf, TAG_VIDEO, 0x0102_0304, b"abc").unwrap();
        let mut r = Reader::new(&buf[..]).unwrap().unwrap();
        let t = r.next_tag().unwrap().unwrap();
        assert_eq!((t.kind, t.ts, &t.body[..]), (TAG_VIDEO, 0x0102_0304, &b"abc"[..]));
        assert!(r.next_tag().unwrap().is_none());
    }

    #[test]
    fn video_packets() {
        // Tag starts as ffmpeg writes them (see the test clips in assets/probe).
        let p = |b: &[u8]| video_packet(b).unwrap();
        assert_eq!(p(&[0x17, 0, 0, 0, 0]), (Codec::H264, Packet::Config));
        assert_eq!(p(&[0x17, 1, 0, 0, 0]), (Codec::H264, Packet::Frame { key: true }));
        assert_eq!(p(&[0x27, 1, 0, 0, 0]), (Codec::H264, Packet::Frame { key: false }));
        assert_eq!(p(&[0x17, 2, 0, 0, 0]), (Codec::H264, Packet::Other));
        assert_eq!(p(b"\x90av01\x81"), (Codec::Av1, Packet::Config));
        assert_eq!(p(b"\x91av01\x12"), (Codec::Av1, Packet::Frame { key: true }));
        assert_eq!(p(b"\xa1av01\x12"), (Codec::Av1, Packet::Frame { key: false }));
        assert_eq!(p(b"\xd4av01\x02"), (Codec::Av1, Packet::Other));
        assert_eq!(p(b"\x90hvc1\x01"), (Codec::Hevc, Packet::Config));
        assert_eq!(p(b"\x93hvc1\x00"), (Codec::Hevc, Packet::Frame { key: true }));
        assert_eq!(p(b"\xa3hvc1\x00"), (Codec::Hevc, Packet::Frame { key: false }));
        assert!(video_packet(b"\x90vp09").is_none());
    }
}
