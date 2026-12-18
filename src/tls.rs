//! QUIC endpoints with a self-signed certificate pinned by fingerprint.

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

#[allow(deprecated)]
pub fn server_endpoint(id: &Identity, listen: SocketAddr) -> Result<quinn::Endpoint> {
    let mut tls = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![id.cert.clone()], PrivateKeyDer::Pkcs8(id.key.clone_key()))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.transport_config(transport());
    quinn::Endpoint::server(cfg, listen).with_context(|| format!("cannot listen on UDP {listen}"))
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
        .with_context(|| format!("cannot resolve {addr}"))?
        .next()
        .with_context(|| format!("{addr} has no address"))?;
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
        .with_context(|| format!("no answer from {addr} (is the UDP port open?)"))?
        .with_context(|| format!("connecting to {addr}"))?;
    let seen = verifier.seen.lock().unwrap().context("server sent no certificate")?;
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
