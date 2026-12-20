//! One connection type for the relay: the app's QUIC connections and browsers'
//! WebTransport sessions carry the same streams and messages, so the relay
//! serves both with the same code.

use anyhow::Result;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Clone)]
pub enum Conn {
    App(quinn::Connection),
    Web(web_transport_quinn::Session),
}

pub enum SendStream {
    App(quinn::SendStream),
    Web(web_transport_quinn::SendStream),
}

pub enum RecvStream {
    App(quinn::RecvStream),
    Web(web_transport_quinn::RecvStream),
}

impl Conn {
    /// The QUIC connection underneath, for its statistics.
    pub fn quic(&self) -> &quinn::Connection {
        match self {
            Conn::App(c) => c,
            Conn::Web(s) => s,
        }
    }

    pub fn is_web(&self) -> bool {
        matches!(self, Conn::Web(_))
    }

    pub async fn open_uni(&self) -> Result<SendStream> {
        Ok(match self {
            Conn::App(c) => SendStream::App(c.open_uni().await?),
            Conn::Web(s) => SendStream::Web(s.open_uni().await?),
        })
    }

    pub async fn accept_uni(&self) -> Result<RecvStream> {
        Ok(match self {
            Conn::App(c) => RecvStream::App(c.accept_uni().await?),
            Conn::Web(s) => RecvStream::Web(s.accept_uni().await?),
        })
    }

    pub async fn accept_bi(&self) -> Result<(SendStream, RecvStream)> {
        Ok(match self {
            Conn::App(c) => {
                let (s, r) = c.accept_bi().await?;
                (SendStream::App(s), RecvStream::App(r))
            }
            Conn::Web(w) => {
                let (s, r) = w.accept_bi().await?;
                (SendStream::Web(s), RecvStream::Web(r))
            }
        })
    }

    pub async fn closed(&self) {
        match self {
            Conn::App(c) => {
                c.closed().await;
            }
            Conn::Web(s) => {
                s.closed().await;
            }
        }
    }

    pub fn close(&self, code: u32, reason: &[u8]) {
        match self {
            Conn::App(c) => c.close(code.into(), reason),
            Conn::Web(s) => s.close(code, reason),
        }
    }
}

impl SendStream {
    pub fn set_priority(&self, p: i32) {
        let _ = match self {
            SendStream::App(s) => s.set_priority(p).is_ok(),
            SendStream::Web(s) => s.set_priority(p).is_ok(),
        };
    }

    /// Throws away what is still queued, and ends the stream.
    pub fn reset(&mut self) {
        let _ = match self {
            SendStream::App(s) => s.reset(0u32.into()).is_ok(),
            SendStream::Web(s) => s.reset(0).is_ok(),
        };
    }

    pub fn finish(&mut self) {
        let _ = match self {
            SendStream::App(s) => s.finish().is_ok(),
            SendStream::Web(s) => s.finish().is_ok(),
        };
    }
}

impl AsyncWrite for SendStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            SendStream::App(s) => AsyncWrite::poll_write(Pin::new(s), cx, buf),
            SendStream::Web(s) => AsyncWrite::poll_write(Pin::new(s), cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            SendStream::App(s) => AsyncWrite::poll_flush(Pin::new(s), cx),
            SendStream::Web(s) => AsyncWrite::poll_flush(Pin::new(s), cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            SendStream::App(s) => AsyncWrite::poll_shutdown(Pin::new(s), cx),
            SendStream::Web(s) => AsyncWrite::poll_shutdown(Pin::new(s), cx),
        }
    }
}

impl AsyncRead for RecvStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            RecvStream::App(s) => AsyncRead::poll_read(Pin::new(s), cx, buf),
            RecvStream::Web(s) => AsyncRead::poll_read(Pin::new(s), cx, buf),
        }
    }
}

/// Waits for a connection and tells the app's connections from browsers'.
/// A browser must ask for `path`; its WebTransport session is accepted here.
pub async fn accept(inc: quinn::Incoming) -> Result<Conn> {
    let conn = inc.await?;
    let alpn = conn
        .handshake_data()
        .and_then(|h| h.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .and_then(|h| h.protocol);
    if alpn.as_deref() != Some(crate::tls::ALPN_WEB) {
        return Ok(Conn::App(conn));
    }
    let req = tokio::time::timeout(std::time::Duration::from_secs(10), web_transport_quinn::Request::accept(conn))
        .await
        .map_err(|_| anyhow::anyhow!("browser sent no WebTransport request"))??;
    if req.url.path() != WEB_PATH {
        let path = req.url.path().to_string();
        let _ = req.reject(web_transport_quinn::http::StatusCode::NOT_FOUND).await;
        anyhow::bail!("browser asked for {path}");
    }
    Ok(Conn::Web(req.ok().await?))
}

/// The path browsers connect to: `https://<server>/shoulder`.
pub const WEB_PATH: &str = "/shoulder";
