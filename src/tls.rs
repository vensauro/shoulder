//! QUIC endpoints with a self-signed certificate pinned by fingerprint.
//!
//! The server's UDP port takes two kinds of connection, told apart by ALPN:
//! the app (`shoulder/1`), which pins the server's long-lived certificate, and
//! browsers (`h3`, WebTransport), which only accept a self-signed certificate
//! by its hash when it is valid for 14 days at most. Those get one of
//! [`WebCerts`], which change every few days.

use crate::proto::ALPN;
use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub struct Identity {
    pub cert: CertificateDer<'static>,
    pub key: PrivatePkcs8KeyDer<'static>,
    pub fp: [u8; 32],
}

/// Where certificates and saved rooms live (`SHOULDER_DATA` overrides it).
pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("SHOULDER_DATA") {
        return d.into();
    }
    #[cfg(windows)]
    if let Ok(a) = std::env::var("APPDATA") {
        return Path::new(&a).join("shoulder");
    }
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        return Path::new(&x).join("shoulder");
    }
    if let Ok(h) = std::env::var("HOME") {
        return Path::new(&h).join(".config").join("shoulder");
    }
    "shoulder-data".into()
}

/// Loads the certificate from `dir`, creating it on first use so the link's
/// fingerprint stays the same between runs.
pub fn load_or_create(dir: &Path) -> Result<Identity> {
    let (cp, kp) = (dir.join("cert.der"), dir.join("key.der"));
    if let (Ok(c), Ok(k)) = (std::fs::read(&cp), std::fs::read(&kp)) {
        return Ok(identity(c, k));
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let ck = rcgen::generate_simple_self_signed(vec!["shoulder".to_string()])?;
    let (c, k) = (ck.cert.der().to_vec(), ck.key_pair.serialize_der());
    std::fs::write(&cp, &c)?;
    std::fs::write(&kp, &k)?;
    Ok(identity(c, k))
}

fn identity(c: Vec<u8>, k: Vec<u8>) -> Identity {
    let fp = Sha256::digest(&c).into();
    Identity {
        cert: CertificateDer::from(c),
        key: PrivatePkcs8KeyDer::from(k),
        fp,
    }
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.max_idle_timeout(Some(Duration::from_secs(20).try_into().unwrap()));
    t.keep_alive_interval(Some(Duration::from_secs(4)));
    t.stream_receive_window((16u32 << 20).into());
    t.receive_window((32u32 << 20).into());
    // Small on purpose: data QUIC has buffered but not sent yet is latency. When
    // a link can't keep up, the queues above it fill and drop to the next
    // keyframe instead of piling up seconds of delay here.
    t.send_window(1 << 20);
    t.max_concurrent_uni_streams(16u32.into());
    // Home links lose a packet now and then without being full. Cubic, QUIC's
    // usual congestion control, takes every loss for a full link and slows
    // down: at 50 ms and ~1% loss it can't carry 6 Mbps, so video fell behind
    // and skipped every few seconds. BBR measures the link's bandwidth and
    // round trip instead. SHOULDER_CC=cubic goes back, for comparing.
    if std::env::var("SHOULDER_CC").as_deref() != Ok("cubic") {
        t.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    }
    Arc::new(t)
}

/// The ALPN browsers ask for (HTTP/3, which WebTransport runs on).
pub const ALPN_WEB: &[u8] = b"h3";

/// The certificates browsers meet. Time is cut into periods of [`PERIOD`];
/// each period has its own certificate, valid from just before it starts for
/// [`VALID`] (under the 14 days browsers allow). A share link carries the
/// hashes of this period's and the next one's, so it keeps working for 6 to
/// 12 days. They're kept in `dir`, so a restart doesn't change them.
pub struct WebCerts {
    dir: PathBuf,
    current: std::sync::Mutex<Option<(u64, Arc<rustls::sign::CertifiedKey>)>>,
    /// A real certificate for the server's domain, when there is one: browsers
    /// then trust the server like any website, and links don't expire.
    trusted: Option<AcmeCert>,
}

/// The Let's Encrypt certificate a Traefik (Dokploy's, for one) got for
/// `domain`, read from its `acme.json`. Read again when the file changes,
/// as Traefik renews it.
pub struct AcmeCert {
    path: PathBuf,
    domain: String,
    /// When the file was last looked at, its modification time then, and the
    /// certificate it held.
    state: std::sync::Mutex<AcmeState>,
}

#[derive(Default)]
struct AcmeState {
    checked: Option<std::time::Instant>,
    modified: Option<std::time::SystemTime>,
    cert: Option<Arc<rustls::sign::CertifiedKey>>,
}

impl AcmeCert {
    pub fn new(path: PathBuf, domain: String) -> Self {
        let a = AcmeCert { path, domain: domain.trim().to_ascii_lowercase(), state: Default::default() };
        match a.get() {
            Some(_) => println!("Browsers get the certificate for {} from {}", a.domain, a.path.display()),
            None => eprintln!(
                "warning: no certificate for {} in {} yet: browsers get short-lived ones until there is",
                a.domain,
                a.path.display()
            ),
        }
        a
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// The certificate, looking at the file again at most once a minute.
    fn get(&self) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let mut s = self.state.lock().unwrap();
        if s.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return s.cert.clone();
        }
        s.checked = Some(std::time::Instant::now());
        let modified = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if modified.is_some() && modified == s.modified {
            return s.cert.clone();
        }
        s.modified = modified;
        match std::fs::read(&self.path).map_err(anyhow::Error::from).and_then(|b| acme_cert(&b, &self.domain)) {
            Ok(c) => s.cert = Some(c),
            Err(e) => eprintln!("relay: certificate for {} from {}: {e:#}", self.domain, self.path.display()),
        }
        s.cert.clone()
    }
}

/// Finds `domain`'s certificate in a Traefik `acme.json`: under each resolver,
/// `Certificates` holds `{domain: {main, sans}, certificate, key}`, the last
/// two base64 of PEM.
fn acme_cert(json: &[u8], domain: &str) -> Result<Arc<rustls::sign::CertifiedKey>> {
    use base64::Engine;
    use rustls::pki_types::pem::PemObject;
    let v: serde_json::Value = serde_json::from_slice(json).context("not JSON")?;
    let covers = |name: &str| {
        let name = name.to_ascii_lowercase();
        name == domain || name.strip_prefix("*.").is_some_and(|rest| domain.split_once('.').is_some_and(|(_, d)| d == rest))
    };
    let entry = v
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .filter_map(|r| r.get("Certificates").and_then(|c| c.as_array()))
        .flatten()
        .find(|c| {
            let d = &c["domain"];
            d["main"].as_str().is_some_and(covers)
                || d["sans"].as_array().is_some_and(|s| s.iter().filter_map(|n| n.as_str()).any(covers))
        })
        .with_context(|| format!("no certificate for {domain} in it"))?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let chain = b64.decode(entry["certificate"].as_str().unwrap_or_default()).context("bad certificate")?;
    let key = b64.decode(entry["key"].as_str().unwrap_or_default()).context("bad key")?;
    let chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(&chain).collect::<std::result::Result<_, _>>().context("bad certificate PEM")?;
    if chain.is_empty() {
        anyhow::bail!("empty certificate");
    }
    let key = PrivateKeyDer::from_pem_slice(&key).context("bad key PEM")?;
    let key = rustls::crypto::ring::sign::any_supported_type(&key)?;
    Ok(Arc::new(rustls::sign::CertifiedKey::new(chain, key)))
}

const PERIOD: u64 = 6 * 86400;
const VALID: u64 = 13 * 86400;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl WebCerts {
    pub fn new(dir: PathBuf, trusted: Option<AcmeCert>) -> Arc<Self> {
        Arc::new(WebCerts { dir, current: Default::default(), trusted })
    }

    /// The domain browsers should use, when the server has a real certificate
    /// for it now.
    pub fn trusted_domain(&self) -> Option<String> {
        self.trusted.as_ref().filter(|t| t.get().is_some()).map(|t| t.domain().to_string())
    }

    /// The certificate and key of period `k`, made the first time it's asked for.
    fn load(&self, k: u64) -> Result<(Vec<u8>, Vec<u8>)> {
        let (cp, kp) = (self.dir.join(format!("web-{k}.der")), self.dir.join(format!("web-{k}.key")));
        if let (Ok(c), Ok(key)) = (std::fs::read(&cp), std::fs::read(&kp)) {
            return Ok((c, key));
        }
        std::fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        let start = (k * PERIOD).saturating_sub(3600) as i64;
        let mut params = rcgen::CertificateParams::new(vec!["shoulder".to_string()])?;
        params.not_before = time::OffsetDateTime::from_unix_timestamp(start)?;
        params.not_after = time::OffsetDateTime::from_unix_timestamp(start + VALID as i64)?;
        // ECDSA P-256: what browsers take for a certificate given by its hash.
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let cert = params.self_signed(&key)?;
        let (c, kd) = (cert.der().to_vec(), key.serialize_der());
        std::fs::write(&cp, &c)?;
        std::fs::write(&kp, &kd)?;
        // Periods before the last one are of no use to anyone now.
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let old = name
                    .strip_prefix("web-")
                    .and_then(|r| r.split('.').next())
                    .and_then(|n| n.parse::<u64>().ok())
                    .is_some_and(|n| n + 1 < k);
                if old {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok((c, kd))
    }

    /// Hashes of this period's certificate and the next one's (base64url, as
    /// share links carry them).
    pub fn hashes(&self) -> Vec<String> {
        use base64::Engine;
        let k = unix_now() / PERIOD;
        (k..=k + 1)
            .filter_map(|k| self.load(k).ok())
            .map(|(c, _)| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(&c)))
            .collect()
    }

    fn certified(&self) -> Option<Arc<rustls::sign::CertifiedKey>> {
        if let Some(c) = self.trusted.as_ref().and_then(|t| t.get()) {
            return Some(c);
        }
        let k = unix_now() / PERIOD;
        let mut cur = self.current.lock().unwrap();
        if let Some((ck, key)) = &*cur {
            if *ck == k {
                return Some(key.clone());
            }
        }
        let (c, kd) = self
            .load(k)
            .map_err(|e| eprintln!("relay: can't make the certificate for browsers: {e:#}"))
            .ok()?;
        let key = rustls::crypto::ring::sign::any_supported_type(&PrivateKeyDer::Pkcs8(kd.into())).ok()?;
        let ck = Arc::new(rustls::sign::CertifiedKey::new(vec![CertificateDer::from(c)], key));
        *cur = Some((k, ck.clone()));
        Some(ck)
    }
}

/// Picks the certificate by what the client asks for: browsers get the web one.
#[derive(Debug)]
struct ByAlpn {
    app: Arc<rustls::sign::CertifiedKey>,
    web: Arc<WebCerts>,
}

impl std::fmt::Debug for WebCerts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebCerts").field("dir", &self.dir).finish()
    }
}

impl rustls::server::ResolvesServerCert for ByAlpn {
    fn resolve(&self, hello: rustls::server::ClientHello<'_>) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let asks: Vec<&[u8]> = hello.alpn().map(|a| a.collect()).unwrap_or_default();
        if asks.contains(&ALPN_WEB) && !asks.contains(&ALPN) { self.web.certified() } else { Some(self.app.clone()) }
    }
}

#[allow(deprecated)]
pub fn server_endpoint(id: &Identity, web: Arc<WebCerts>, listen: SocketAddr) -> Result<quinn::Endpoint> {
    let key = rustls::crypto::ring::sign::any_supported_type(&PrivateKeyDer::Pkcs8(id.key.clone_key()))?;
    let app = Arc::new(rustls::sign::CertifiedKey::new(vec![id.cert.clone()], key));
    let mut tls = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(ByAlpn { app, web }));
    tls.alpn_protocols = vec![ALPN.to_vec(), ALPN_WEB.to_vec()];
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.transport_config(transport());
    quinn::Endpoint::server(cfg, listen).with_context(|| trf!("cannot listen on UDP {listen}", "não foi possível abrir a porta UDP {listen}"))
}

/// Connects and checks the server certificate against the pinned fingerprint.
/// The endpoint is returned too: keep it alive as long as the connection.
#[allow(deprecated)]
/// With `fp` the certificate must match it; without, any certificate is accepted
/// and its fingerprint is returned so the caller can remember it.
pub async fn connect(
    addr: &str,
    fp: Option<[u8; 32]>,
) -> Result<(quinn::Endpoint, quinn::Connection, [u8; 32])> {
    let target = tokio::net::lookup_host(addr)
        .await
        .with_context(|| trf!("cannot resolve {addr}", "não foi possível encontrar {addr}"))?
        .next()
        .with_context(|| trf!("{addr} has no address", "{addr} não tem endereço"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(Pinned { fp, provider: provider.clone(), seen: Default::default() });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport());
    let bind: SocketAddr = if target.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" }.parse()?;
    let mut ep = quinn::Endpoint::client(bind)?;
    ep.set_default_client_config(cfg);
    let conn = tokio::time::timeout(Duration::from_secs(10), ep.connect(target, "shoulder")?)
        .await
        .with_context(|| trf!(
            "no answer from {addr} (is the UDP port open?)",
            "sem resposta de {addr} (a porta UDP está aberta?)"))?
        .with_context(|| trf!("connecting to {addr}", "conectando a {addr}"))?;
    let seen = verifier.seen.lock().unwrap().context(tr!("server sent no certificate", "o servidor não enviou certificado"))?;
    Ok((ep, conn, seen))
}

#[derive(Debug)]
struct Pinned {
    fp: Option<[u8; 32]>,
    provider: Arc<CryptoProvider>,
    seen: std::sync::Mutex<Option<[u8; 32]>>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        *self.seen.lock().unwrap() = Some(got);
        if self.fp.is_none_or(|fp| fp == got) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the server certificate does not match".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The LAN address other machines would use to reach this one.
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?; // no packet is sent; this only picks a route
    Some(s.local_addr().ok()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Traefik acme.json holding one certificate for `names`, as Traefik writes it.
    pub fn fake_acme_json(names: &[&str]) -> String {
        use base64::Engine;
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(names.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD;
        let pem = |label: &str, der: &[u8]| format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", b64.encode(der));
        serde_json::json!({
            "letsencrypt": {
                "Account": { "Email": "", "Registration": null, "PrivateKey": "", "KeyType": "4096" },
                "Certificates": [{
                    "domain": { "main": names[0], "sans": &names[1..] },
                    "certificate": b64.encode(pem("CERTIFICATE", cert.der())),
                    "key": b64.encode(pem("PRIVATE KEY", &key.serialize_der())),
                    "Store": "default"
                }]
            }
        })
        .to_string()
    }

    #[test]
    fn reads_traefik_acme_json() {
        let json = fake_acme_json(&["watch.example.com", "www.example.com"]);
        assert!(acme_cert(json.as_bytes(), "watch.example.com").is_ok());
        assert!(acme_cert(json.as_bytes(), "www.example.com").is_ok());
        assert!(acme_cert(json.as_bytes(), "other.example.com").is_err());
        let wild = fake_acme_json(&["*.example.com"]);
        assert!(acme_cert(wild.as_bytes(), "play.example.com").is_ok());
        assert!(acme_cert(wild.as_bytes(), "a.b.example.com").is_err());
        // A resolver with no certificates yet (null) is fine.
        assert!(acme_cert(br#"{"letsencrypt":{"Certificates":null}}"#, "x.com").is_err());
    }
}
