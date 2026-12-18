//! Server addresses and `shoulder://host:port/#fp=<cert sha256>` server links.
//!
//! A link pins the server's self-signed certificate up front. A plain address
//! works too: the certificate is then trusted the first time and remembered.

use anyhow::{Context, Result, anyhow, bail};

pub const SCHEME: &str = "shoulder://";
pub const DEFAULT_PORT: u16 = 4433;

#[derive(Debug, Clone)]
pub struct Link {
    pub addr: String,
    pub fp: [u8; 32],
}

impl Link {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim().trim_matches('"');
        let rest = s
            .strip_prefix(SCHEME)
            .ok_or_else(|| anyhow!("a server link starts with {SCHEME}"))?;
        let (main, frag) = rest.split_once('#').unwrap_or((rest, ""));
        let addr = main.split('/').next().unwrap_or("");
        if addr.is_empty() {
            bail!("the link has no server address");
        }
        let fp = frag
            .split('&')
            .find_map(|kv| kv.strip_prefix("fp="))
            .ok_or_else(|| anyhow!("the link has no server fingerprint (fp=)"))?;
        let fp = hex::decode(fp).context("bad server fingerprint in the link")?;
        Ok(Link {
            addr: with_port(addr, DEFAULT_PORT),
            fp: <[u8; 32]>::try_from(fp.as_slice())
                .map_err(|_| anyhow!("the fingerprint must be 32 bytes"))?,
        })
    }

    pub fn server(addr: &str, fp: &[u8; 32]) -> String {
        format!("{SCHEME}{addr}/#fp={}", hex::encode(fp))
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
        let fp = [9u8; 32];
        let srv = Link::parse(&Link::server("example.com", &fp)).unwrap();
        assert_eq!(srv.addr, "example.com:4433");
        assert_eq!(srv.fp, fp);
        assert_eq!(with_port("1.2.3.4:5000", 1), "1.2.3.4:5000");
        assert_eq!(with_port("::1", 1), "[::1]:1");
    }
}
