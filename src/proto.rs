//! Wire protocol.
//!
//! Every QUIC connection opens one bidirectional *control* stream carrying
//! length-prefixed JSON messages. Media travels on unidirectional streams whose
//! first byte says what they carry (video, audio or camera), followed by length-prefixed
//! records: `[flags u8][nonce 24][ciphertext]`. The relay only sees `flags`
//! (keyframe / codec config), which it needs to let late or slow viewers resync.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const ALPN: &[u8] = b"shoulder/1";
pub const PROTO_VERSION: u32 = 2;

pub const KIND_VIDEO: u8 = 1;
pub const KIND_AUDIO: u8 = 2;
/// The host's webcam: a small H.264 video of its own, beside the screen.
/// Only sent to viewers that said they show it (`cam` in their hello).
pub const KIND_CAM: u8 = 3;

/// Record is a keyframe: a viewer can start decoding here.
pub const F_KEY: u8 = 1;
/// Record is the decoder configuration (H.264/HEVC parameter sets, AV1 sequence header).
pub const F_CONFIG: u8 = 2;
/// Audio record is Opus-compressed (48 kHz stereo); unset means legacy raw PCM.
pub const F_OPUS: u8 = 4;

const MAX_RECORD: usize = 16 << 20;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Host,
    Viewer,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        v: u32,
        room: String,
        role: Role,
        #[serde(default)]
        host_token: Option<String>,
        #[serde(default)]
        password: Option<String>,
        /// Host only: the room has a password, so viewers need it to decrypt.
        #[serde(default)]
        protected: bool,
        /// Viewer only: optional nick shown to the host on join/leave.
        #[serde(default)]
        viewer_nick: Option<String>,
        /// Viewer only: the codecs it can decode ([`Codec::name`]). Older viewers
        /// leave it out; they only know H.264.
        #[serde(default)]
        codecs: Option<Vec<String>>,
        /// Host only: it understands [`ServerMsg::Struggling`] and lowers its
        /// bitrate. Older hosts leave it out, and are never sent one.
        #[serde(default)]
        adapts: bool,
        /// Viewer only: it shows the host's camera ([`KIND_CAM`]). Older
        /// viewers leave it out and are never sent one.
        #[serde(default)]
        cam: bool,
        /// Host only: it makes share links, so send it [`ServerMsg::Share`].
        /// Older hosts leave it out and are never sent one.
        #[serde(default)]
        share: bool,
    },
    /// Viewer: the video arrives late because data is piling up on the way.
    /// The relay throws away what it has queued for this viewer and starts
    /// again at the next keyframe.
    Behind,
    /// Viewer: stop sending the video and camera (`on: false`, nobody sees
    /// them), or start again at the next keyframe. Sound goes on. Only for a
    /// relay whose welcome says it `pauses`: an older one stops listening to
    /// this viewer at a message it doesn't know.
    Video { on: bool },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome {
        /// This relay understands [`ClientMsg::Video`]. Older ones leave it out.
        #[serde(default)]
        pauses: bool,
    },
    Error { msg: String },
    HostOnline { protected: bool },
    HostOffline,
    Viewers {
        n: usize,
        #[serde(default)]
        joined: Option<String>,
        #[serde(default)]
        left: Option<String>,
        /// The codecs every viewer in the room can decode. Older relays leave it
        /// out, and then only H.264 is safe.
        #[serde(default)]
        codecs: Option<Vec<String>>,
    },
    /// To a host that said it `adapts`: the relay had to skip video for a
    /// viewer whose connection can't carry the bitrate. At most every few
    /// seconds per viewer.
    Struggling {
        nick: String,
        /// About what got through to them lately, in kbit/s (video, sound and
        /// overhead together), when the relay knows.
        #[serde(default)]
        kbps: Option<u32>,
    },
    /// To a host that said it makes share links: what a browser needs to reach
    /// this relay. Sent after [`ServerMsg::Welcome`], and again when it changes.
    Share {
        /// SHA-256 of the certificates browsers may meet here (WebTransport's
        /// `serverCertificateHashes`), base64url: the one in use now, then the next.
        /// Empty when `domain` is set.
        web: Vec<String>,
        /// The server has a real certificate for this domain: browsers reach
        /// it there and trust it like any website, so links don't expire.
        #[serde(default)]
        domain: Option<String>,
        /// Where the browser viewer page is, when the server says
        /// (else the app's default).
        #[serde(default)]
        page: Option<String>,
    },
}

/// Video codecs, best first: at the same bitrate AV1 looks better than HEVC,
/// which looks better than H.264. H.264 is the one every computer can decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    Av1,
    Hevc,
    H264,
}

impl Codec {
    pub const ALL: [Codec; 3] = [Codec::Av1, Codec::Hevc, Codec::H264];

    /// The name on the wire and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Codec::Av1 => "av1",
            Codec::Hevc => "hevc",
            Codec::H264 => "h264",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Codec::Av1 => "AV1",
            Codec::Hevc => "HEVC",
            Codec::H264 => "H.264",
        }
    }

    pub fn parse(s: &str) -> Option<Codec> {
        match s.trim().to_ascii_lowercase().as_str() {
            "av1" => Some(Codec::Av1),
            "hevc" | "h265" => Some(Codec::Hevc),
            "h264" | "avc" => Some(Codec::H264),
            _ => None,
        }
    }

    /// The codecs named in `names`, best first; names it doesn't know are skipped.
    pub fn list(names: &[String]) -> Vec<Codec> {
        Codec::ALL.into_iter().filter(|c| names.iter().any(|n| n == c.name())).collect()
    }

    pub fn names(codecs: &[Codec]) -> Vec<String> {
        codecs.iter().map(|c| c.name().to_string()).collect()
    }
}

pub async fn write_record<W: AsyncWrite + Unpin>(s: &mut W, body: &[u8]) -> Result<()> {
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_be_bytes());
    buf.extend_from_slice(body);
    s.write_all(&buf).await?;
    Ok(())
}

/// Reads one record; `None` when the peer finished the stream cleanly.
pub async fn read_record<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    if r.read(&mut len[..1]).await? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut len[1..]).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_RECORD {
        bail!("record too large ({len} bytes)");
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(Some(body))
}

pub async fn write_msg<T: Serialize, W: AsyncWrite + Unpin>(s: &mut W, m: &T) -> Result<()> {
    write_record(s, &serde_json::to_vec(m)?).await
}

pub async fn read_msg<T: for<'de> Deserialize<'de>, R: AsyncRead + Unpin>(
    r: &mut R,
) -> Result<Option<T>> {
    match read_record(r).await? {
        Some(b) => Ok(Some(serde_json::from_slice(&b)?)),
        None => Ok(None),
    }
}

/// Nicks double as room names: 2 to 32 lowercase letters, digits, - or _.
pub fn valid_nick(r: &str) -> bool {
    (2..=32).contains(&r.len())
        && r
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Lowercases and trims what someone typed as a nick.
pub fn normalize_nick(s: &str) -> String {
    s.trim().trim_start_matches('@').to_lowercase()
}
