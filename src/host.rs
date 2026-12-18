//! `shoulder host`: capture, encode, encrypt and send under a nick.

use crate::capture::{self, Opts};
use crate::config::{Config, Server};
use crate::crypto::{random_bytes, room_key, Sealer};
use crate::link::with_port;
use crate::proto::*;
use crate::relay::Relay;
use crate::{audio, flv, tls};
use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use std::io::BufReader;
use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, error::TrySendError};

#[derive(Args, Debug)]
pub struct HostArgs {
    /// Your nick: friends type it to watch you. Default: the last one used, or your user name
    #[arg(long)]
    pub nick: Option<String>,
    /// Password for this stream. With one, the video is end-to-end encrypted: not even
    /// the server can see it. Friends type it once.
    #[arg(long, env = "SHOULDER_ROOM_PASSWORD")]
    pub password: Option<String>,
    /// Server to stream through (address, e.g. play.example.com). Default: the saved one.
    /// Use --local to make this computer the server instead
    #[arg(long)]
    pub server: Option<String>,
    /// Password the server requires to host on it (if its owner set one)
    #[arg(long, env = "SHOULDER_SERVER_PASSWORD")]
    pub server_password: Option<String>,
    /// Be the server yourself (friends connect straight to this computer)
    #[arg(long)]
    pub local: bool,
    /// UDP address to listen on with --local
    #[arg(long, default_value = "0.0.0.0:4433")]
    pub listen: SocketAddr,
    /// With --local: the address friends use to reach you (public IP, domain or Tailscale IP)
    #[arg(long)]
    pub public: Option<String>,
    /// Frames per second
    #[arg(long, default_value_t = 60)]
    pub fps: u32,
    /// Video bitrate, e.g. 6M, 12M or 8000k
    #[arg(long, default_value = "10M")]
    pub bitrate: String,
    /// Downscale to this height, e.g. 720 or 1080. Default: the screen's own resolution
    #[arg(long)]
    pub height: Option<u32>,
    /// Monitor to capture, counting from 0 (Windows)
    #[arg(long, default_value_t = 0)]
    pub monitor: u32,
    /// Video encoder: auto, nvenc, amf, qsv, vaapi or x264
    #[arg(long, default_value = "auto")]
    pub encoder: String,
    /// Linux: how to capture the screen: auto, wayland (portal) or x11
    #[arg(long, default_value = "auto")]
    pub capture: String,
    /// X11 display to capture (Linux). Default: $DISPLAY
    #[arg(long)]
    pub display: Option<String>,
    /// Don't send the computer's sound
    #[arg(long)]
    pub no_audio: bool,
    /// PulseAudio/PipeWire source to send (Linux). Default: what the default output plays
    #[arg(long)]
    pub audio_source: Option<String>,
}

pub async fn run(a: HostArgs) -> Result<()> {
    let bitrate = parse_bitrate(&a.bitrate)?;
    let cfg = Config::load();
    let nick = a
        .nick
        .as_deref()
        .map(normalize_nick)
        .or(cfg.host_nick.clone())
        .or_else(default_nick)
        .context("choose a nick with --nick")?;
    if !valid_nick(&nick) {
        bail!("nicks use 2-32 lowercase letters, digits, - or _ (got {nick:?})");
    }
    let token = cfg.host_tokens.get(&nick).cloned().unwrap_or_else(|| hex::encode(random_bytes::<16>()));
    {
        let (n, t) = (nick.clone(), token.clone());
        Config::update(|c| {
            c.host_nick = Some(n.clone());
            c.host_tokens.insert(n, t);
        })?;
    }
    let encoder = tokio::task::block_in_place(|| capture::pick(&a.encoder))?;
    let password = a.password.clone().filter(|p| !p.is_empty());
    let key = {
        let (n, p) = (nick.clone(), password.clone());
        tokio::task::spawn_blocking(move || room_key(&n, p.as_deref())).await?
    };

    // Stream through a server, or be the server.
    let server_text = if a.local { None } else { a.server.clone().or(cfg.default_server()) };
    let (server, friends_server, _local_ep) = match server_text {
        Some(s) => {
            let srv = Server::parse(&s)?;
            if a.server.is_some() {
                Config::update(|c| c.server = Some(s.clone()))?;
            }
            let shown = srv.display();
            (srv, shown, None)
        }
        None => {
            let id = tls::load_or_create(&tls::data_dir().join("host"))?;
            let ep = tls::server_endpoint(&id, a.listen)?;
            tokio::spawn(Relay::new(None, Some(nick.clone())).run(ep.clone()));
            let port = a.listen.port();
            let public = match &a.public {
                Some(p) => with_port(p, port),
                None => {
                    let ip = tls::lan_ip().map(|i| i.to_string()).unwrap_or("127.0.0.1".into());
                    format!("{ip}:{port}")
                }
            };
            let local = if a.listen.ip().is_unspecified() {
                format!("127.0.0.1:{port}")
            } else {
                a.listen.to_string()
            };
            let shown = Server { addr: public, fp: None }.display();
            (Server { addr: local, fp: Some(id.fp) }, shown, Some(ep))
        }
    };

    let (_ep, conn) = server.connect().await?;
    let (mut csend, mut crecv) = conn.open_bi().await?;
    write_msg(&mut csend, &ClientMsg::Hello {
        v: PROTO_VERSION,
        room: nick.clone(),
        role: Role::Host,
        host_token: Some(token),
        password: a.server_password.clone(),
        protected: password.is_some(),
    })
    .await?;
    match read_msg::<ServerMsg>(&mut crecv).await? {
        Some(ServerMsg::Welcome) => {}
        Some(ServerMsg::Error { msg }) => bail!("the server refused: {msg}"),
        other => bail!("unexpected answer from the server: {other:?}"),
    }

    println!("\n  You're live as \"{nick}\".\n");
    println!("  Friends open shoulder and type:  {nick}");
    println!("  Server (first time only):        {friends_server}");
    if password.is_some() {
        println!("  Password:                        the one you chose (video is end-to-end encrypted)");
    }
    println!("\n  Or from a terminal:  shoulder watch {nick} --server {friends_server}\n");
    if a.local && a.public.is_none() {
        println!(
            "  {friends_server} only works on your local network. For friends elsewhere, forward UDP\n  \
             port {} to this PC and use --public <your public IP>, use Tailscale/ZeroTier and\n  \
             --public <that IP>, or run `shoulder serve` on a VPS.\n",
            a.listen.port()
        );
    }

    let sealer = Arc::new(Sealer::new(&key, &nick));
    let mut vstream = conn.open_uni().await?;
    vstream.write_all(&[KIND_VIDEO]).await?;
    let mut astream = conn.open_uni().await?;
    astream.write_all(&[KIND_AUDIO]).await?;
    let _ = astream.set_priority(10);

    let mut opts = Opts {
        fps: a.fps,
        bitrate,
        height: a.height,
        monitor: a.monitor,
        display: a.display.clone(),
        raw_input: None,
    };
    let (mut child, _portal) = start_capture(encoder, &mut opts, &a.capture).await?;
    println!(
        "  encoder: {}  ·  {} fps  ·  {:.1} Mbps  ·  Ctrl+C to stop\n",
        encoder.name(),
        a.fps,
        bitrate as f64 / 1e6
    );
    let stdout = child.stdout.take().context("ffmpeg stdout")?;
    let (vtx, mut vrx) = mpsc::channel::<Vec<u8>>(16);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<String>();
    {
        let sealer = sealer.clone();
        std::thread::spawn(move || {
            let msg = match video_pump(stdout, &sealer, vtx) {
                Ok(()) => "the screen capture (ffmpeg) stopped".to_string(),
                Err(e) => format!("screen capture failed: {e:#}"),
            };
            let _ = done_tx.send(msg);
        });
    }

    let (atx, mut arx) = mpsc::channel::<audio::Chunk>(64);
    if !a.no_audio {
        match audio::start_capture(a.audio_source.clone(), atx) {
            Ok(name) => println!("  audio: {name}"),
            Err(e) => eprintln!("  audio disabled: {e:#}"),
        }
    } else {
        drop(atx);
    }

    let video = async move {
        while let Some(r) = vrx.recv().await {
            write_record(&mut vstream, &r).await?;
        }
        anyhow::Ok(())
    };
    let audio = {
        let sealer = sealer.clone();
        let start = Instant::now();
        async move {
            while let Some(c) = arx.recv().await {
                let mut pt = Vec::with_capacity(8 + c.pcm.len() * 2);
                pt.extend_from_slice(&(start.elapsed().as_millis() as u32).to_be_bytes());
                pt.extend_from_slice(&c.rate.to_be_bytes());
                for s in &c.pcm {
                    pt.extend_from_slice(&s.to_le_bytes());
                }
                write_record(&mut astream, &sealer.seal(0, &pt)).await?;
            }
            // No audio: never end the session because of it.
            std::future::pending::<()>().await;
            anyhow::Ok(())
        }
    };
    let control = async move {
        while let Some(m) = read_msg::<ServerMsg>(&mut crecv).await? {
            if let ServerMsg::Viewers { n } = m {
                println!("  {n} watching");
            }
        }
        anyhow::Ok(())
    };

    let result = tokio::select! {
        r = video => r.and(Err(anyhow!("video stream closed"))),
        r = audio => r,
        r = control => r.and(Err(anyhow!("the server closed the connection"))),
        m = done_rx => Err(anyhow!(m.unwrap_or_default())),
        _ = conn.closed() => Err(anyhow!("lost the connection to the server")),
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    let _ = child.kill();
    let _ = child.wait();
    conn.close(0u32.into(), b"host stopped");
    tokio::time::sleep(Duration::from_millis(100)).await;
    result
}

/// Starts ffmpeg; on a Linux Wayland session, behind the screen-cast portal.
/// The second value keeps the portal capture alive.
async fn start_capture(
    encoder: capture::Encoder,
    opts: &mut Opts,
    mode: &str,
) -> Result<(std::process::Child, Option<Box<dyn std::any::Any + Send>>)> {
    #[cfg(target_os = "linux")]
    {
        let wayland = match mode {
            "auto" => crate::wayland::is_wayland_session() && opts.display.is_none(),
            "wayland" | "portal" => true,
            "x11" => false,
            other => bail!("--capture must be auto, wayland or x11 (got {other:?})"),
        };
        if wayland {
            let mut cap = crate::wayland::start(opts.fps, opts.height).await?;
            opts.raw_input = Some((cap.width, cap.height));
            let frames = cap.gst.stdout.take().context("gst stdout")?;
            let child = capture::spawn(encoder, opts, Stdio::from(frames))?;
            println!("  capture: Wayland portal, {}x{}", cap.width, cap.height);
            return Ok((child, Some(Box::new(cap))));
        }
    }
    #[cfg(not(target_os = "linux"))]
    if mode != "auto" {
        eprintln!("  (--capture only matters on Linux)");
    }
    Ok((capture::spawn(encoder, opts, Stdio::null())?, None))
}

fn default_nick() -> Option<String> {
    let u = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).ok()?;
    let n: String = normalize_nick(&u)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    valid_nick(&n).then_some(n)
}

/// Reads ffmpeg's FLV output, seals each frame and queues it for sending.
/// If the network falls behind, frames are dropped up to the next keyframe
/// rather than letting delay build up.
fn video_pump(
    stdout: std::process::ChildStdout,
    sealer: &Sealer,
    tx: mpsc::Sender<Vec<u8>>,
) -> Result<()> {
    let mut rd = flv::Reader::new(BufReader::with_capacity(1 << 20, stdout))?;
    let mut need_key = false;
    let (mut t0, mut frames, mut bytes, mut drops) = (Instant::now(), 0u32, 0usize, 0u32);
    let mut last_warn = Instant::now() - Duration::from_secs(60);
    while let Some(tag) = rd.next_tag()? {
        if tag.kind != flv::TAG_VIDEO || tag.body.len() < 2 {
            continue;
        }
        if tag.body[0] & 0x0f != 7 {
            bail!("ffmpeg produced a codec other than H.264");
        }
        let key = tag.body[0] >> 4 == 1;
        let flags = match tag.body[1] {
            0 => F_CONFIG,
            1 if key => F_KEY,
            1 => 0,
            _ => continue,
        };
        let mut pt = Vec::with_capacity(4 + tag.body.len());
        pt.extend_from_slice(&tag.ts.to_be_bytes());
        pt.extend_from_slice(&tag.body);
        let rec = sealer.seal(flags, &pt);
        if flags & F_CONFIG != 0 {
            tx.blocking_send(rec).map_err(|_| anyhow!("network closed"))?;
            continue;
        }
        if need_key && !key {
            drops += 1;
            continue;
        }
        let len = rec.len();
        match tx.try_send(rec) {
            Ok(()) => {
                need_key = false;
                frames += 1;
                bytes += len;
            }
            Err(TrySendError::Full(_)) => {
                need_key = true;
                drops += 1;
                if last_warn.elapsed() > Duration::from_secs(5) {
                    last_warn = Instant::now();
                    eprintln!("  upload can't keep up: skipping to the next keyframe (try a lower --bitrate)");
                }
            }
            Err(TrySendError::Closed(_)) => bail!("network closed"),
        }
        let dt = t0.elapsed();
        if dt >= Duration::from_secs(10) {
            let s = dt.as_secs_f64();
            println!(
                "  sending {:.0} fps, {:.1} Mbps{}",
                frames as f64 / s,
                bytes as f64 * 8.0 / s / 1e6,
                if drops > 0 { format!(", {drops} frames skipped") } else { String::new() }
            );
            (t0, frames, bytes, drops) = (Instant::now(), 0, 0, 0);
        }
    }
    Ok(())
}

fn parse_bitrate(s: &str) -> Result<u64> {
    let s = s.trim();
    let (num, mul) = match s.chars().last() {
        Some('M' | 'm') => (&s[..s.len() - 1], 1e6),
        Some('K' | 'k') => (&s[..s.len() - 1], 1e3),
        _ => (s, 1.0),
    };
    let v: f64 = num.parse().with_context(|| format!("bad bitrate {s:?} (use e.g. 8M)"))?;
    // A bare small number is surely meant as Mbps.
    let bps = if mul == 1.0 && v < 1000.0 { v * 1e6 } else { v * mul };
    if !(250e3..=200e6).contains(&bps) {
        bail!("bitrate {s} is out of range (250k to 200M)");
    }
    Ok(bps as u64)
}

#[cfg(test)]
mod tests {
    #[test]
    fn bitrate() {
        assert_eq!(super::parse_bitrate("8M").unwrap(), 8_000_000);
        assert_eq!(super::parse_bitrate("6000k").unwrap(), 6_000_000);
        assert_eq!(super::parse_bitrate("12").unwrap(), 12_000_000);
        assert!(super::parse_bitrate("1").is_ok());
        assert!(super::parse_bitrate("0").is_err());
    }
}
