//! `shoulder://host:port/room#k=<room key>&fp=<server cert sha256>` links.
//!
//! Everything secret sits after `#`. `fp` pins the server's self-signed
//! certificate, so no certificate authority or domain is needed.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};

pub const SCHEME: &str = "shoulder://";
pub const DEFAULT_PORT: u16 = 4433;

#[derive(Debug, Clone)]
pub struct Link {
    pub addr: String,
    pub room: Option<String>,
    pub key: Option<[u8; 32]>,
    pub fp: [u8; 32],
}

impl Link {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim().trim_matches('"');
        let rest = s
            .strip_prefix(SCHEME)
            .ok_or_else(|| anyhow!("the link must start with {SCHEME}"))?;
        let (main, frag) = rest.split_once('#').unwrap_or((rest, ""));
        let (addr, room) = main.split_once('/').unwrap_or((main, ""));
        if addr.is_empty() {
            bail!("the link has no server address");
        }
        let addr = with_port(addr, DEFAULT_PORT);
        let room = room.trim_end_matches('/');
        let room = (!room.is_empty()).then(|| room.to_string());
        let (mut key, mut fp) = (None, None);
        for kv in frag.split('&').filter(|x| !x.is_empty()) {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            match k {
                "k" => {
                    let b = B64.decode(v).context("bad room key in the link")?;
                    key = Some(
                        <[u8; 32]>::try_from(b.as_slice())
                            .map_err(|_| anyhow!("the room key must be 32 bytes"))?,
                    );
                }
                "fp" => {
                    let b = hex::decode(v).context("bad server fingerprint in the link")?;
                    fp = Some(
                        <[u8; 32]>::try_from(b.as_slice())
                            .map_err(|_| anyhow!("the fingerprint must be 32 bytes"))?,
                    );
                }
                _ => {}
            }
        }
        Ok(Link {
            addr,
            room,
            key,
            fp: fp.ok_or_else(|| anyhow!("the link has no server fingerprint (fp=)"))?,
        })
    }

    pub fn server(addr: &str, fp: &[u8; 32]) -> String {
        format!("{SCHEME}{addr}/#fp={}", hex::encode(fp))
    }

    pub fn viewer(addr: &str, room: &str, key: &[u8; 32], fp: &[u8; 32]) -> String {
        format!(
            "{SCHEME}{addr}/{room}#k={}&fp={}",
            B64.encode(key),
            hex::encode(fp)
        )
    }
}

/// Appends `:port` unless the address already has one (IPv6 needs `[..]`).
pub fn with_port(addr: &str, port: u16) -> String {
    let has_port = if addr.starts_with('[') {
        addr.contains("]:")
    } else {
        matches!(addr.rsplit_once(':'), Some((h, p)) if !h.contains(':') && p.parse::<u16>().is_ok())
    };
    if has_port {
        addr.to_string()
    } else if addr.contains(':') && !addr.starts_with('[') {
        format!("[{addr}]:{port}")
    } else {
        format!("{addr}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let key = [7u8; 32];
        let fp = [9u8; 32];
        let s = Link::viewer("1.2.3.4:5000", "abc", &key, &fp);
        let l = Link::parse(&s).unwrap();
        assert_eq!(l.addr, "1.2.3.4:5000");
        assert_eq!(l.room.as_deref(), Some("abc"));
        assert_eq!(l.key, Some(key));
        assert_eq!(l.fp, fp);
        let srv = Link::parse(&Link::server("example.com", &fp)).unwrap();
        assert_eq!(srv.addr, "example.com:4433");
        assert!(srv.room.is_none());
        assert_eq!(with_port("::1", 1), "[::1]:1");
    }
}
