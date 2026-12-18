//! Minimal FLV reader/writer.
//!
//! ffmpeg writes FLV because every tag carries its own size: each encoded
//! frame can be sent the moment it is written, with no need to wait for the
//! start of the next one (which a raw H.264 stream would require).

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
    pub fn new(mut r: R) -> Result<Self> {
        let mut h = [0u8; 9];
        r.read_exact(&mut h)?;
        if &h[0..3] != b"FLV" {
            bail!("ffmpeg did not produce FLV output");
        }
        let skip = u32::from_be_bytes([h[5], h[6], h[7], h[8]]) as u64 - 9 + 4;
        io::copy(&mut (&mut r).take(skip), &mut io::sink())?;
        Ok(Self { r })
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
        let mut r = Reader::new(&buf[..]).unwrap();
        let t = r.next_tag().unwrap().unwrap();
        assert_eq!((t.kind, t.ts, &t.body[..]), (TAG_VIDEO, 0x0102_0304, &b"abc"[..]));
        assert!(r.next_tag().unwrap().is_none());
    }
}
