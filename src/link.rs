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
            bail!(tr!("the link has no server address", "o link não tem o endereço do servidor"));
        }
        let fp = frag
            .split('&')
            .find_map(|kv| kv.strip_prefix("fp="))
            .ok_or_else(|| anyhow!(tr!(
                "the link has no server fingerprint (fp=)",
                "o link não tem a impressão digital do servidor (fp=)",
            )))?;
        let fp = hex::decode(fp).context(tr!("bad server fingerprint in the link", "impressão digital do servidor inválida no link"))?;
        Ok(Link {
            addr: with_port(addr, DEFAULT_PORT),
            fp: <[u8; 32]>::try_from(fp.as_slice())
                .map_err(|_| anyhow!(tr!("the fingerprint must be 32 bytes", "a impressão digital precisa ter 32 bytes")))?,
        })
    }

    pub fn server(addr: &str, fp: &[u8; 32]) -> String {
        format!("{SCHEME}{addr}/#fp={}", hex::encode(fp))
    }
}

/// Where the browser viewer lives. A share link is this page with the stream
/// in its `#` part, which browsers never send to the page's server.
/// `SHOULDER_WEB_URL` points links at another copy of it; else the one the
/// server names (`server_page`), else the project's.
pub fn web_base(server_page: Option<&str>) -> String {
    std::env::var("SHOULDER_WEB_URL")
        .ok()
        .or(server_page.map(String::from))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://vensauro.github.io/shoulder/".into())
}

/// A link to watch someone: their nick, and the server they're on (with its
/// certificate, so nobody has to set it up first).
///
/// - In the browser: `https://…/shoulder/#n=<nick>&s=<server>&fp=<hex>&wt=<hash>,<hash>`.
///   `wt` are the hashes of the certificates browsers meet on the server (see
///   `tls::WebCerts`). A server with a real certificate for its domain gets
///   `tls=ca` instead, and `s` is that domain. With neither, the page can
///   only offer the app.
/// - For the app: `shoulder://<server>/<nick>#fp=<hex>`, which the system
///   hands to the app once it is installed (and the page opens).
///
/// The app takes either.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchLink {
    /// With its port.
    pub addr: String,
    pub fp: [u8; 32],
    pub nick: String,
    pub web: Vec<String>,
    /// The server has a certificate browsers trust by themselves.
    pub trusted: bool,
}

impl WatchLink {
    /// The address as short as it goes: without the usual port.
    fn short_addr(&self) -> &str {
        self.addr.strip_suffix(&format!(":{DEFAULT_PORT}")).unwrap_or(&self.addr)
    }

    pub fn app(&self) -> String {
        format!("{SCHEME}{}/{}#fp={}", self.short_addr(), self.nick, hex::encode(self.fp))
    }

    /// The browser link, when the server can take browsers.
    pub fn web(&self, base: &str) -> Option<String> {
        let (nick, s, fp) = (&self.nick, self.short_addr(), hex::encode(self.fp));
        if self.trusted {
            Some(format!("{base}#n={nick}&s={s}&fp={fp}&tls=ca"))
        } else {
            (!self.web.is_empty()).then(|| format!("{base}#n={nick}&s={s}&fp={fp}&wt={}", self.web.join(",")))
        }
    }

    /// Reads either kind of link; `None` when `s` isn't a watch link at all.
    pub fn parse(s: &str) -> Option<Result<WatchLink>> {
        let s = s.trim().trim_matches('"');
        if let Some(rest) = s.strip_prefix(SCHEME) {
            let (main, frag) = rest.split_once('#').unwrap_or((rest, ""));
            let (addr, nick) = main.split_once('/').unwrap_or((main, ""));
            let nick = nick.trim_matches('/');
            if nick.is_empty() {
                return None; // a server link
            }
            return Some(Self::from_parts(addr, nick, frag.split('&').find_map(|kv| kv.strip_prefix("fp=")), None, false));
        }
        if !(s.starts_with("https://") || s.starts_with("http://")) {
            return None;
        }
        let (_, frag) = s.split_once('#')?;
        let get = |k: &str| frag.split('&').find_map(|kv| kv.strip_prefix(k).and_then(|v| v.strip_prefix('=')));
        let nick = get("n")?;
        Some(Self::from_parts(get("s").unwrap_or(""), nick, get("fp"), get("wt"), get("tls") == Some("ca")))
    }

    fn from_parts(addr: &str, nick: &str, fp: Option<&str>, wt: Option<&str>, trusted: bool) -> Result<WatchLink> {
        if addr.is_empty() {
            bail!(tr!("the link has no server address", "o link não tem o endereço do servidor"));
        }
        let nick = crate::proto::normalize_nick(nick);
        if !crate::proto::valid_nick(&nick) {
            bail!(trf!("the link's nick ({nick:?}) isn't valid", "o nome no link ({nick:?}) não é válido"));
        }
        let fp = fp.ok_or_else(|| anyhow!(tr!(
            "the link has no server fingerprint (fp=)",
            "o link não tem a impressão digital do servidor (fp=)",
        )))?;
        let fp = hex::decode(fp).context(tr!("bad server fingerprint in the link", "impressão digital do servidor inválida no link"))?;
        Ok(WatchLink {
            addr: with_port(addr, DEFAULT_PORT),
            fp: <[u8; 32]>::try_from(fp.as_slice()).map_err(|_| anyhow!(tr!("the fingerprint must be 32 bytes", "a impressão digital precisa ter 32 bytes")))?,
            nick,
            web: wt.map(|w| w.split(',').filter(|h| !h.is_empty()).map(String::from).collect()).unwrap_or_default(),
            trusted,
        })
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

    #[test]
    fn watch_links() {
        let l = WatchLink { addr: "play.example.com:4433".into(), fp: [7; 32], nick: "ivens".into(), web: vec!["aa".into(), "bb".into()], trusted: false };
        let app = l.app();
        assert_eq!(app, format!("shoulder://play.example.com/ivens#fp={}", hex::encode([7u8; 32])));
        let back = WatchLink::parse(&app).unwrap().unwrap();
        assert_eq!((back.addr.as_str(), back.nick.as_str(), back.fp), ("play.example.com:4433", "ivens", [7; 32]));
        let web = l.web("https://x.test/shoulder/").unwrap();
        assert!(web.starts_with("https://x.test/shoulder/#n=ivens&s=play.example.com&fp="));
        assert_eq!(WatchLink::parse(&web).unwrap().unwrap(), l);
        // A server link, a nick and a page without a stream aren't watch links.
        assert!(WatchLink::parse(&Link::server("a.b", &[1; 32])).is_none());
        assert!(WatchLink::parse("ivens").is_none());
        assert!(WatchLink::parse("https://x.test/shoulder/").is_none());
        assert!(WatchLink::parse("shoulder://a.b/ivens").unwrap().is_err());
        // A server with a real certificate: no hashes, no expiry.
        let ca = WatchLink { web: vec![], trusted: true, ..l.clone() };
        let w = ca.web("https://play.example.com/").unwrap();
        assert!(w.ends_with("&tls=ca"), "{w}");
        assert_eq!(WatchLink::parse(&w).unwrap().unwrap(), ca);
        // An old server: no browser link, the app link still works.
        assert!(WatchLink { web: vec![], ..l }.web("https://x.test/").is_none());
    }
}
