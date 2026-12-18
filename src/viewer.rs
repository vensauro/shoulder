//! `shoulder watch`: receive, decrypt, decode and show.
//!
//! Network runs on a tokio thread, decoding in an ffmpeg child fed from a
//! plain thread, and the window on the main thread. Each stage only keeps the
//! newest data: a decoded frame that hasn't been drawn yet is replaced by the
//! next one, and a decoder that falls behind skips to the next keyframe.

use crate::audio::Player;
use crate::capture::{check_ffmpeg, ffmpeg_bin};
use crate::crypto::Sealer;
use crate::link::Link;
use crate::proto::*;
use crate::{flv, render, tls};
use anyhow::{bail, Context, Result};
use clap::Args;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Args, Debug)]
pub struct WatchArgs {
    /// The shoulder:// link the host sent you (in quotes)
    pub link: String,
    /// Decode video on the GPU (ffmpeg -hwaccel auto)
    #[arg(long)]
    pub hwdec: bool,
    /// Start in fullscreen (toggle with F11, F or double-click)
    #[arg(long)]
    pub fullscreen: bool,
    /// Don't play the host's sound
    #[arg(long)]
    pub no_audio: bool,
    /// Interpret colors as BT.601 instead of BT.709 (if colors look slightly off)
    #[arg(long)]
    pub bt601: bool,
    /// No window: decode and print statistics (for testing)
    #[arg(long, hide = true)]
    pub headless: bool,
}

pub struct YuvFrame {
    pub w: u32,
    pub h: u32,
    pub full_range: bool,
    /// Y plane, then U, then V (4:2:0).
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Shared {
    frame: Mutex<Option<YuvFrame>>,
    pub status: Mutex<String>,
    /// Set when retrying can't help (wrong room key).
    fatal: Mutex<Option<String>>,
    pub decoded: AtomicU64,
    pub shown: AtomicU64,
    pub bytes: AtomicU64,
    pub skipped: AtomicU64,
}

impl Shared {
    fn put(&self, f: YuvFrame) {
        *self.frame.lock().unwrap() = Some(f);
        self.decoded.fetch_add(1, Relaxed);
    }

    pub fn take(&self) -> Option<YuvFrame> {
        self.frame.lock().unwrap().take()
    }
}

#[derive(Debug)]
pub enum UiEvent {
    Frame,
    Status,
}

type Notify = Arc<dyn Fn(UiEvent) + Send + Sync>;

enum DecMsg {
    Config(Vec<u8>),
    Frame { key: bool, ts: u32, body: Vec<u8> },
}

pub fn run(a: WatchArgs) -> Result<()> {
    let link = Link::parse(&a.link)?;
    let room = link.room.clone().context("the link has no room (did you paste a server link?)")?;
    let key = link.key.context("the link has no room key (k=)")?;
    check_ffmpeg()?;

    let shared = Arc::new(Shared::default());
    let event_loop = if a.headless {
        None
    } else {
        Some(winit::event_loop::EventLoop::<UiEvent>::with_user_event().build()?)
    };
    let notify: Notify = match &event_loop {
        Some(el) => {
            let proxy = Mutex::new(el.create_proxy());
            Arc::new(move |e| {
                let _ = proxy.lock().unwrap().send_event(e);
            })
        }
        None => Arc::new(|_| {}),
    };

    let decoder: Arc<Mutex<Option<Child>>> = Arc::default();
    let (dtx, drx) = sync_channel::<DecMsg>(32);
    {
        let (shared, notify, decoder, hw) = (shared.clone(), notify.clone(), decoder.clone(), a.hwdec);
        std::thread::spawn(move || decode_loop(drx, shared, notify, decoder, hw));
    }

    let player = if a.no_audio {
        None
    } else {
        match Player::start() {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("audio disabled: {e:#}");
                None
            }
        }
    };

    {
        let (shared, notify) = (shared.clone(), notify.clone());
        let sealer = Arc::new(Sealer::new(&key, &room));
        std::thread::spawn(move || {
            let rt = crate::runtime().expect("tokio runtime");
            rt.block_on(net_loop(link, room, sealer, dtx, player, shared, notify));
        });
    }

    match event_loop {
        Some(el) => {
            let mut app = render::App::new(shared, a.fullscreen, a.bt601);
            el.run_app(&mut app)?;
        }
        None => loop {
            std::thread::sleep(Duration::from_secs(2));
            let d = shared.decoded.swap(0, Relaxed);
            let b = shared.bytes.swap(0, Relaxed);
            println!(
                "{} | {:.0} fps decoded, {:.1} Mbps, {} skipped",
                shared.status.lock().unwrap(),
                d as f64 / 2.0,
                b as f64 * 8.0 / 2.0 / 1e6,
                shared.skipped.swap(0, Relaxed)
            );
        },
    }
    if let Some(mut c) = decoder.lock().unwrap().take() {
        let _ = c.kill();
    }
    std::process::exit(0);
}

fn set_status(shared: &Shared, notify: &Notify, s: impl Into<String>) {
    *shared.status.lock().unwrap() = s.into();
    notify(UiEvent::Status);
}

async fn net_loop(
    link: Link,
    room: String,
    sealer: Arc<Sealer>,
    dtx: SyncSender<DecMsg>,
    player: Option<Arc<Player>>,
    shared: Arc<Shared>,
    notify: Notify,
) {
    loop {
        set_status(&shared, &notify, format!("connecting to {}…", link.addr));
        let r = session(&link, &room, &sealer, &dtx, &player, &shared, &notify).await;
        if let Some(f) = shared.fatal.lock().unwrap().clone() {
            set_status(&shared, &notify, f);
            return;
        }
        let msg = match r {
            Ok(()) => "disconnected".to_string(),
            Err(e) => format!("{e:#}"),
        };
        set_status(&shared, &notify, format!("{msg} — retrying"));
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn session(
    link: &Link,
    room: &str,
    sealer: &Arc<Sealer>,
    dtx: &SyncSender<DecMsg>,
    player: &Option<Arc<Player>>,
    shared: &Arc<Shared>,
    notify: &Notify,
) -> Result<()> {
    let (_ep, conn) = tls::connect(&link.addr, link.fp).await?;
    let (mut s, mut r) = conn.open_bi().await?;
    write_msg(&mut s, &ClientMsg::Hello {
        v: PROTO_VERSION,
        room: room.to_string(),
        role: Role::Viewer,
        host_token: None,
        password: None,
    })
    .await?;
    match read_msg::<ServerMsg>(&mut r).await? {
        Some(ServerMsg::Welcome) => {}
        Some(ServerMsg::Error { msg }) => bail!("server: {msg}"),
        other => bail!("unexpected answer: {other:?}"),
    }
    let control = async {
        while let Some(m) = read_msg::<ServerMsg>(&mut r).await? {
            match m {
                ServerMsg::HostOnline => set_status(shared, notify, "live"),
                ServerMsg::HostOffline => set_status(shared, notify, "waiting for the host to start"),
                _ => {}
            }
        }
        anyhow::Ok(())
    };
    let media = async {
        loop {
            let mut u = conn.accept_uni().await?;
            let mut k = [0u8; 1];
            u.read_exact(&mut k).await?;
            let (sealer, shared) = (sealer.clone(), shared.clone());
            match k[0] {
                KIND_VIDEO => {
                    let dtx = dtx.clone();
                    tokio::spawn(async move {
                        if let Err(e) = video_reader(u, &sealer, dtx, &shared).await {
                            let msg = format!("{e:#}");
                            if msg.contains("room key") {
                                eprintln!("{msg}");
                                *shared.fatal.lock().unwrap() = Some(msg);
                            }
                        }
                    });
                }
                KIND_AUDIO => {
                    if let Some(p) = player.clone() {
                        tokio::spawn(async move {
                            while let Ok(Some(rec)) = read_record(&mut u).await {
                                shared.bytes.fetch_add(rec.len() as u64, Relaxed);
                                let Ok((_, pt)) = sealer.open(&rec) else { break };
                                if pt.len() < 8 {
                                    continue;
                                }
                                let rate = u32::from_be_bytes(pt[4..8].try_into().unwrap());
                                let pcm: Vec<i16> = pt[8..]
                                    .chunks_exact(2)
                                    .map(|b| i16::from_le_bytes([b[0], b[1]]))
                                    .collect();
                                p.push(rate, &pcm);
                            }
                        });
                    }
                }
                _ => {}
            }
        }
        #[allow(unreachable_code)]
        anyhow::Ok(())
    };
    tokio::select! {
        r = control => r,
        r = media => r,
    }
}

async fn video_reader(
    mut u: quinn::RecvStream,
    sealer: &Sealer,
    dtx: SyncSender<DecMsg>,
    shared: &Shared,
) -> Result<()> {
    let mut need_key = false;
    while let Some(rec) = read_record(&mut u).await? {
        shared.bytes.fetch_add(rec.len() as u64, Relaxed);
        let (flags, pt) = sealer.open(&rec)?;
        if pt.len() < 4 {
            continue;
        }
        let ts = u32::from_be_bytes(pt[..4].try_into().unwrap());
        let body = pt[4..].to_vec();
        if flags & F_CONFIG != 0 {
            let m = DecMsg::Config(body);
            tokio::task::block_in_place(|| dtx.send(m))?;
            continue;
        }
        let key = flags & F_KEY != 0;
        if need_key && !key {
            shared.skipped.fetch_add(1, Relaxed);
            continue;
        }
        match dtx.try_send(DecMsg::Frame { key, ts, body }) {
            Ok(()) => need_key = false,
            Err(TrySendError::Full(_)) => {
                need_key = true;
                shared.skipped.fetch_add(1, Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => bail!("decoder stopped"),
        }
    }
    Ok(())
}

/// Feeds the decoder; (re)starts it when the stream configuration changes.
fn decode_loop(
    rx: Receiver<DecMsg>,
    shared: Arc<Shared>,
    notify: Notify,
    holder: Arc<Mutex<Option<Child>>>,
    hwdec: bool,
) {
    let mut config: Option<Vec<u8>> = None;
    let mut stdin: Option<ChildStdin> = None;
    let mut waiting_key = true;
    let restart = |cfg: &[u8], stdin: &mut Option<ChildStdin>| {
        *stdin = None;
        if let Some(mut c) = holder.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        match start_decoder(hwdec, shared.clone(), notify.clone()) {
            Ok((child, mut si)) => {
                let ok = si.write_all(flv::HEADER_VIDEO_ONLY).is_ok()
                    && flv::write_tag(&mut si, flv::TAG_VIDEO, 0, cfg).is_ok();
                *holder.lock().unwrap() = Some(child);
                if ok {
                    *stdin = Some(si);
                }
            }
            Err(e) => set_status(&shared, &notify, format!("cannot start the decoder: {e:#}")),
        }
    };
    for msg in rx {
        match msg {
            DecMsg::Config(c) => {
                if config.as_ref() != Some(&c) || stdin.is_none() {
                    restart(&c, &mut stdin);
                    config = Some(c);
                    waiting_key = true;
                }
            }
            DecMsg::Frame { key, ts, body } => {
                if waiting_key && !key {
                    continue;
                }
                if stdin.is_none() {
                    // The decoder died; bring it back at a keyframe.
                    match &config {
                        Some(c) if key => restart(c, &mut stdin),
                        _ => continue,
                    }
                }
                let Some(si) = stdin.as_mut() else { continue };
                waiting_key = false;
                if flv::write_tag(si, flv::TAG_VIDEO, ts, &body)
                    .and_then(|_| si.flush())
                    .is_err()
                {
                    stdin = None;
                    waiting_key = true;
                }
            }
        }
    }
}

fn start_decoder(hwdec: bool, shared: Arc<Shared>, notify: Notify) -> Result<(Child, ChildStdin)> {
    let mut a: Vec<&str> = vec!["-hide_banner", "-loglevel", "error"];
    if hwdec {
        a.extend(["-hwaccel", "auto"]);
    }
    a.extend([
        "-probesize", "32", "-analyzeduration", "0", "-fflags", "nobuffer", "-flags", "low_delay",
        "-f", "flv", "-i", "pipe:0",
        "-map", "0:v:0", "-fps_mode", "passthrough", "-pix_fmt", "yuv420p",
        "-f", "yuv4mpegpipe", "-flush_packets", "1", "pipe:1",
    ]);
    let mut child = Command::new(ffmpeg_bin())
        .args(&a)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("starting ffmpeg")?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        if let Err(e) = read_y4m(stdout, &shared, &notify) {
            eprintln!("decoder output: {e:#}");
        }
    });
    Ok((child, stdin))
}

fn read_y4m(out: impl Read, shared: &Shared, notify: &Notify) -> Result<()> {
    let mut r = BufReader::with_capacity(4 << 20, out);
    let mut line = Vec::new();
    if r.read_until(b'\n', &mut line)? == 0 {
        return Ok(());
    }
    let hdr = String::from_utf8_lossy(&line).to_string();
    if !hdr.starts_with("YUV4MPEG2") {
        bail!("decoder sent an unexpected header");
    }
    let (mut w, mut h, mut full) = (0u32, 0u32, false);
    for tok in hdr.split_whitespace().skip(1) {
        match tok.as_bytes()[0] {
            b'W' => w = tok[1..].parse()?,
            b'H' => h = tok[1..].parse()?,
            b'C' if !tok.starts_with("C420") => bail!("unsupported pixel layout {tok}"),
            b'X' if tok.eq_ignore_ascii_case("XCOLORRANGE=FULL") => full = true,
            _ => {}
        }
    }
    if w == 0 || h == 0 {
        bail!("decoder sent no frame size");
    }
    let (cw, ch) = ((w as usize + 1) / 2, (h as usize + 1) / 2);
    let size = w as usize * h as usize + 2 * cw * ch;
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if !line.starts_with(b"FRAME") {
            bail!("decoder output out of sync");
        }
        let mut data = vec![0u8; size];
        match r.read_exact(&mut data) {
            Ok(()) => {}
            // The decoder was stopped (restart or exit) in the middle of a frame.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        shared.put(YuvFrame { w, h, full_range: full, data });
        notify(UiEvent::Frame);
    }
}
