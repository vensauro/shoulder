//! `shoulder host`: capture, encode, encrypt and send.

use crate::capture::{self, Opts};
use crate::crypto::{random_bytes, Sealer};
use crate::link::{with_port, Link};
use crate::proto::*;
use crate::relay::Relay;
use crate::{audio, flv, tls};
use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use rand::Rng;
use std::io::BufReader;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, error::TrySendError};

#[derive(Args, Debug)]
pub struct HostArgs {
    /// Relay server link printed by `shoulder serve`. Without it, this computer is the server.
    #[arg(long)]
    pub server: Option<String>,
    /// Password of the relay server, if it has one
    #[arg(long, env = "SHOULDER_PASSWORD")]
    pub password: Option<String>,
    /// UDP address to listen on when this computer is the server
    #[arg(long, default_value = "0.0.0.0:4433")]
    pub listen: SocketAddr,
    /// Address friends use to reach you (public IP, domain or Tailscale IP). Default: your LAN IP
    #[arg(long)]
    pub public: Option<String>,
    /// Room name. Reusing a name keeps the same link between sessions. Default: random
    #[arg(long)]
    pub room: Option<String>,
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
    let encoder = tokio::task::block_in_place(|| capture::pick(&a.encoder))?;
    let (room, key, token) = room_secrets(a.room.as_deref())?;

    // Either connect to a relay somewhere else, or run one in this process.
    let (connect_addr, public_addr, fp, _local_relay) = match &a.server {
        Some(s) => {
            let l = Link::parse(s).context("--server must be the link printed by `shoulder serve`")?;
            (l.addr.clone(), l.addr.clone(), l.fp, None)
        }
        None => {
            let id = tls::load_or_create(&tls::data_dir().join("host"))?;
            let ep = tls::server_endpoint(&id, a.listen)?;
            tokio::spawn(Relay::new(None, Some(room.clone())).run(ep.clone()));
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
            (local, public, id.fp, Some(ep))
        }
    };

    let (_ep, conn) = tls::connect(&connect_addr, fp).await?;
    let (mut csend, mut crecv) = conn.open_bi().await?;
    write_msg(&mut csend, &ClientMsg::Hello {
        v: PROTO_VERSION,
        room: room.clone(),
        role: Role::Host,
        host_token: Some(token),
        password: a.password.clone(),
    })
    .await?;
    match read_msg::<ServerMsg>(&mut crecv).await? {
        Some(ServerMsg::Welcome) => {}
        Some(ServerMsg::Error { msg }) => bail!("the server refused: {msg}"),
        other => bail!("unexpected answer from the server: {other:?}"),
    }

    let link = Link::viewer(&public_addr, &room, &key, &fp);
    println!("\n  Live. Send this link to your friends:\n\n    {link}\n");
    println!("  They watch with:  shoulder watch \"{link}\"\n");
    if a.server.is_none() && a.public.is_none() {
        println!(
            "  This link works on your local network. For friends elsewhere, forward UDP port {}\n  \
             to this PC and run with --public <your public IP>, or use Tailscale/ZeroTier and\n  \
             --public <that IP>, or run `shoulder serve` on a VPS and use --server.\n",
            a.listen.port()
        );
    }
    println!("  encoder: {}  ·  {} fps  ·  {:.1} Mbps  ·  Ctrl+C to stop\n",
        encoder.name(), a.fps, bitrate as f64 / 1e6);

    let sealer = Arc::new(Sealer::new(&key, &room));
    let mut vstream = conn.open_uni().await?;
    vstream.write_all(&[KIND_VIDEO]).await?;
    let mut astream = conn.open_uni().await?;
    astream.write_all(&[KIND_AUDIO]).await?;
    let _ = astream.set_priority(10);

    let opts = Opts {
        fps: a.fps,
        bitrate,
        height: a.height,
        monitor: a.monitor,
        display: a.display.clone(),
    };
    let mut child = capture::spawn(encoder, &opts)?;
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

/// Room name, room key and host token. A named room keeps its secrets on disk
/// so its link stays the same.
fn room_secrets(room: Option<&str>) -> Result<(String, [u8; 32], String)> {
    let fresh = || (random_bytes::<32>(), hex::encode(random_bytes::<16>()));
    let Some(room) = room else {
        let mut rng = rand::thread_rng();
        const ABC: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
        let name: String = (0..10).map(|_| ABC[rng.gen_range(0..ABC.len())] as char).collect();
        let (k, t) = fresh();
        return Ok((name, k, t));
    };
    if !valid_room(room) {
        bail!("room names may only use letters, digits, - and _ (up to 64)");
    }
    let path = tls::data_dir().join("rooms").join(format!("{room}.txt"));
    if let Ok(s) = std::fs::read_to_string(&path) {
        let mut it = s.split_whitespace();
        if let (Some(k), Some(t)) = (it.next(), it.next()) {
            if let Ok(k) = hex::decode(k) {
                if let Ok(k) = <[u8; 32]>::try_from(k.as_slice()) {
                    return Ok((room.to_string(), k, t.to_string()));
                }
            }
        }
    }
    let (k, t) = fresh();
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, format!("{} {}\n", hex::encode(k), t))?;
    Ok((room.to_string(), k, t))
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
