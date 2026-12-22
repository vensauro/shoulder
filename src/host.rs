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
    /// Video codec: auto, av1, hevc or h264. Auto uses the best one your GPU can
    /// encode and every friend watching can decode, and changes as people join and leave
    #[arg(long, default_value = "auto")]
    pub codec: String,
    /// Linux: how to capture the screen: auto, wayland (portal) or x11
    #[arg(long, default_value = "auto")]
    pub capture: String,
    /// X11 display to capture (Linux). Default: $DISPLAY
    #[arg(long)]
    pub display: Option<String>,
    /// Capture a specific window instead of the whole screen (title, app name, or id)
    #[arg(long)]
    pub window: Option<String>,
    /// Don't send the computer's sound
    #[arg(long)]
    pub no_audio: bool,
    /// PulseAudio/PipeWire source to send (Linux). Default: what the default output plays
    #[arg(long)]
    pub audio_source: Option<String>,
    /// Windows/Linux: send only this app's sound, e.g. --audio-only game.exe (repeat for more apps)
    #[arg(long, value_name = "EXE")]
    pub audio_only: Vec<String>,
    /// Windows/Linux: send everything except this app's sound, e.g. --audio-except Discord.exe (repeat for more apps)
    #[arg(long, value_name = "EXE", conflicts_with = "audio_only")]
    pub audio_except: Vec<String>,
    /// Send this webcam beside the screen (its name, or part of it; `shoulder devices` lists them)
    #[arg(long, value_name = "NAME")]
    pub camera: Option<String>,
    /// Send this device instead of the screen: OBS Virtual Camera, a capture card,
    /// NVIDIA Broadcast… (its name, or part of it; `shoulder devices` lists them)
    #[arg(long, value_name = "NAME", conflicts_with = "window")]
    pub device: Option<String>,
}

impl HostArgs {
    fn app_audio(&self) -> audio::AppAudio {
        match (self.audio_except.is_empty(), self.audio_only.is_empty()) {
            (false, _) => audio::AppAudio::Except(self.audio_except.clone()),
            (true, false) => audio::AppAudio::Only(self.audio_only.clone()),
            (true, true) => audio::AppAudio::All,
        }
    }
}

/// What a host session reports as it goes: printed by the CLI, shown by the app.
#[derive(Debug, Clone)]
pub enum HostEvent {
    /// Connected and accepted by the server.
    Live {
        nick: String,
        /// Address friends type.
        server: String,
        protected: bool,
        /// With --local and no --public: the port to forward for friends elsewhere.
        lan_only_port: Option<u16>,
    },
    /// Capture started, or started again with another codec.
    Capture {
        encoder: &'static str,
        codec: Codec,
        /// The best codec this computer could send; `codec` is lower when a
        /// friend watching can't decode that one.
        best: Codec,
        fps: u32,
        /// The bitrate it encodes at now.
        mbps: f64,
        /// The bitrate chosen. `mbps` is lower while a friend's connection (or
        /// the upload) can't carry it, and `lowered` says why.
        chosen_mbps: f64,
        lowered: Option<String>,
        detail: Option<String>,
    },
    Audio(std::result::Result<String, String>),
    /// The camera sends frames (its name), or why it can't. After an error it
    /// stays off until turned on again.
    Camera(std::result::Result<String, String>),
    Viewers(usize),
    ViewerJoined(String),
    ViewerLeft(String),
    Sending { fps: f64, mbps: f64, skipped: u32 },
    /// The upload can't keep up with the bitrate.
    Slow,
    /// The server had to skip video for this viewer (their nick): their
    /// connection can't carry the bitrate.
    Struggling(String),
    /// The screen capture stopped (why) and was started again.
    Restarted(String),
    /// Links friends can open to watch: `web` in a browser (when the server
    /// takes browsers), `app` straight in the app. Comes after `Live`, and
    /// again when the server's certificates for browsers change.
    Share { web: Option<String>, app: String },
}

pub type Report = Arc<dyn Fn(HostEvent) + Send + Sync>;

/// `shoulder host` from the command line.
pub async fn run(a: HostArgs) -> Result<()> {
    let report: Report = Arc::new(print_event);
    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    session(a, report, stop, Duration::from_secs(10), Arc::default(), CamControl::new()).await
}

/// Turns the camera on and off while live.
pub struct CamControl {
    on: std::sync::atomic::AtomicBool,
    proc: CaptureProc,
}

impl CamControl {
    fn new() -> Arc<Self> {
        Arc::new(CamControl { on: true.into(), proc: CaptureProc::default() })
    }

    fn is_on(&self) -> bool {
        self.on.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn set(&self, on: bool) {
        self.on.store(on, std::sync::atomic::Ordering::SeqCst);
        if !on {
            // Frees the camera (its light goes off) at once.
            self.proc.interrupt();
        }
    }
}

fn print_event(e: HostEvent) {
    match e {
        HostEvent::Live { nick, server, protected, lan_only_port } => {
            println!("\n  You're live as \"{nick}\".\n");
            println!("  Friends open shoulder and type:  {nick}");
            println!("  Server (first time only):        {server}");
            if protected {
                println!("  Password:                        the one you chose (video is end-to-end encrypted)");
            }
            println!("\n  Or from a terminal:  shoulder watch {nick} --server {server}\n");
            if let Some(port) = lan_only_port {
                println!(
                    "  {server} only works on your local network. For friends elsewhere, forward UDP\n  \
                     port {port} to this PC and use --public <your public IP>, use Tailscale/ZeroTier and\n  \
                     --public <that IP>, or run `shoulder serve` on a VPS.\n"
                );
            }
        }
        HostEvent::Capture { encoder, codec, best, fps, mbps, chosen_mbps, lowered, detail } => {
            if let Some(d) = detail {
                println!("  capture: {d}");
            }
            let why = if codec != best {
                format!(" (a friend watching can't play {})", best.label())
            } else {
                String::new()
            };
            let lowered = match lowered {
                Some(w) => format!(" (of {chosen_mbps:.1}: {w})"),
                None => String::new(),
            };
            println!(
                "  encoder: {encoder} {}{why}  ·  {fps} fps  ·  {mbps:.1} Mbps{lowered}  ·  Ctrl+C to stop\n",
                codec.label()
            );
        }
        HostEvent::Audio(Ok(name)) => println!("  audio: {name}"),
        HostEvent::Audio(Err(e)) => eprintln!("  audio disabled: {e}"),
        HostEvent::Camera(Ok(name)) => println!("  camera: {name}"),
        HostEvent::Camera(Err(e)) => eprintln!("  camera off: {e}"),
        HostEvent::Viewers(n) => println!("  {n} watching"),
        HostEvent::ViewerJoined(nick) => println!("  + {nick} joined"),
        HostEvent::ViewerLeft(nick) => println!("  - {nick} left"),
        HostEvent::Sending { fps, mbps, skipped } => println!(
            "  sending {fps:.0} fps, {mbps:.1} Mbps{}",
            if skipped > 0 { format!(", {skipped} frames skipped") } else { String::new() }
        ),
        HostEvent::Slow => eprintln!("  upload can't keep up: skipping to the next keyframe (try a lower --bitrate)"),
        // The bitrate notes already say who; the app shows it by their name.
        HostEvent::Struggling(_) => {}
        HostEvent::Restarted(why) => eprintln!("  screen capture restarted ({why})"),
        HostEvent::Share { web, app } => {
            match web {
                Some(w) => println!("  Link for friends (browser, or the app if they have it):\n  {w}\n"),
                None => println!("  Link for friends with the app:  {app}\n  (this server is too old for browsers)\n"),
            }
        }
    }
}

/// A host session running in the background, for the app. Dropping it stops
/// the capture and leaves the server.
pub struct Hosting {
    rt: Option<tokio::runtime::Runtime>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
    paused: Arc<std::sync::atomic::AtomicBool>,
    camera: Arc<CamControl>,
}

impl Hosting {
    /// `ended` runs once the session is over: `None` when stopped, else why it failed.
    pub fn start(
        a: HostArgs,
        report: Report,
        ended: impl FnOnce(Option<String>) + Send + 'static,
    ) -> Result<Self> {
        let rt = crate::runtime()?;
        let (stx, srx) = tokio::sync::oneshot::channel::<()>();
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let p = paused.clone();
        let camera = CamControl::new();
        let c = camera.clone();
        let task = rt.spawn(async move {
            let stop = async {
                let _ = srx.await;
            };
            let r = session(a, report, stop, Duration::from_secs(1), p, c).await;
            ended(r.err().map(|e| format!("{e:#}")));
        });
        Ok(Hosting { rt: Some(rt), stop: Some(stx), task: Some(task), paused, camera })
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, std::sync::atomic::Ordering::Relaxed);
    }

    /// Turns the camera on or off (when one was chosen).
    pub fn set_camera(&self, on: bool) {
        self.camera.set(on);
    }
}

impl Drop for Hosting {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let (Some(rt), Some(task)) = (self.rt.take(), self.task.take()) {
            // Let it kill ffmpeg and say goodbye to the server.
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), task).await });
            rt.shutdown_background();
        }
    }
}

/// The capture ffmpeg, which may be restarted; killed for good however the session ends.
#[derive(Clone, Default)]
struct CaptureProc(Arc<(std::sync::Mutex<Option<std::process::Child>>, std::sync::atomic::AtomicBool)>);

impl CaptureProc {
    fn set(&self, c: std::process::Child) {
        let old = self.0.0.lock().unwrap().replace(c);
        if let Some(mut old) = old {
            let _ = old.kill();
            let _ = old.wait();
        }
        if self.stopped() {
            self.stop();
        }
    }
    /// Stops the running ffmpeg so the capture thread starts the next one.
    fn interrupt(&self) {
        if let Some(mut c) = self.0.0.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    fn stopped(&self) -> bool {
        self.0.1.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn stop(&self) {
        self.0.1.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(mut c) = self.0.0.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The codec and bitrate the capture should use. Changing either stops the
/// running ffmpeg; the capture thread then starts one with the new settings.
struct CodecChoice {
    want: std::sync::Mutex<Codec>,
    /// Bits per second to encode at now (see [`Adapt`]).
    bitrate: std::sync::atomic::AtomicU64,
    /// Why `bitrate` is below the chosen one, when it is.
    lowered: std::sync::Mutex<Option<String>>,
    /// Set when ffmpeg was stopped on purpose, to change the codec or bitrate.
    switching: std::sync::atomic::AtomicBool,
    /// `--codec`, unless auto.
    forced: Option<Codec>,
    /// What this computer can encode, best first. A codec that passed the
    /// test at start but fails on the real screen is taken out.
    encodable: std::sync::Mutex<Vec<Codec>>,
    /// What every viewer can decode.
    viewers: std::sync::Mutex<Vec<Codec>>,
}

impl CodecChoice {
    /// The codec to send for the viewers there are now.
    fn choose(&self) -> Codec {
        let encodable = self.encodable.lock().unwrap();
        if let Some(c) = self.forced.filter(|c| encodable.contains(c)) {
            return c;
        }
        let viewers = self.viewers.lock().unwrap();
        Codec::ALL
            .into_iter()
            .find(|c| encodable.contains(c) && viewers.contains(c))
            .unwrap_or(Codec::H264)
    }

    fn best(&self) -> Codec {
        let encodable = self.encodable.lock().unwrap();
        self.forced
            .filter(|c| encodable.contains(c))
            .unwrap_or_else(|| encodable.first().copied().unwrap_or(Codec::H264))
    }

    /// `codec` doesn't work here after all (the encoder won't take this screen):
    /// stop offering it, and use the next best.
    fn give_up(&self, codec: Codec) {
        self.encodable.lock().unwrap().retain(|c| *c != codec);
        let next = self.choose();
        *self.want.lock().unwrap() = next;
    }

    fn current(&self) -> Codec {
        *self.want.lock().unwrap()
    }

    /// The codec for the next ffmpeg; clears a pending switch.
    fn take(&self) -> Codec {
        self.switching.store(false, std::sync::atomic::Ordering::SeqCst);
        self.current()
    }

    fn switch_to(&self, c: Codec, proc: &CaptureProc) {
        *self.want.lock().unwrap() = c;
        self.switching.store(true, std::sync::atomic::Ordering::SeqCst);
        proc.interrupt();
    }

    fn bitrate(&self) -> u64 {
        self.bitrate.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn set_bitrate(&self, bps: u64, lowered: Option<String>, proc: &CaptureProc) {
        *self.lowered.lock().unwrap() = lowered;
        self.bitrate.store(bps, std::sync::atomic::Ordering::SeqCst);
        self.switching.store(true, std::sync::atomic::Ordering::SeqCst);
        proc.interrupt();
    }

    /// The settings for the next ffmpeg; clears a pending switch.
    fn apply(&self, opts: &mut Opts) {
        opts.codec = self.take();
        opts.bitrate = self.bitrate();
    }
}

/// Keeps the bitrate within what everyone watching can receive.
///
/// When a viewer's link is narrower than the bitrate, the relay keeps skipping
/// video for them (a few seconds of smooth video, then a jump), and no
/// congestion control can fix that: only sending less can. The relay says
/// when it skips for someone; a couple of such notices step the bitrate down,
/// and a while without any steps it back up toward the chosen one. Each change
/// restarts the encoder, so changes are spaced out, and a step up that brings
/// the trouble straight back makes the next one wait longer.
struct Adapt {
    chosen: u64,
    floor: u64,
    target: u64,
    last_change: Option<Instant>,
    /// Recent notices, since the last change settled.
    notices: Vec<Instant>,
    last_notice: Option<Instant>,
    /// The last step up, while it is still on probation.
    raised_at: Option<Instant>,
    /// How long things must stay fine before a step up.
    up_wait: Duration,
    /// The bitrate that last proved too much, and when: steps up stop short
    /// of it for a while.
    ceiling: Option<(u64, Instant)>,
}

impl Adapt {
    const DOWN: f64 = 0.7;
    const UP: f64 = 1.15;
    /// At least this between two changes.
    const SPACING: Duration = Duration::from_secs(10);
    /// Notices this soon after a change are the restart itself settling.
    const SETTLE: Duration = Duration::from_secs(3);
    /// Notices that count together.
    const WINDOW: Duration = Duration::from_secs(20);
    const UP_WAIT: Duration = Duration::from_secs(20);
    const UP_WAIT_MAX: Duration = Duration::from_secs(160);
    /// A step up followed by trouble within this was one step too far.
    const PROBATION: Duration = Duration::from_secs(30);
    /// A step up that held this long resets the wait.
    const HELD: Duration = Duration::from_secs(60);
    /// How long a bitrate that was too much stays out of reach.
    const CEILING: Duration = Duration::from_secs(300);

    fn new(chosen: u64) -> Self {
        Adapt {
            chosen,
            floor: (chosen / 4).max(250_000).min(chosen),
            target: chosen,
            last_change: None,
            notices: Vec::new(),
            last_notice: None,
            raised_at: None,
            up_wait: Self::UP_WAIT,
            ceiling: None,
        }
    }

    fn spaced(&self, now: Instant) -> bool {
        self.last_change.is_none_or(|t| now.duration_since(t) >= Self::SPACING)
    }

    fn set(&mut self, now: Instant, bps: u64) -> Option<u64> {
        // Round to 100 kbit/s, and stay in range.
        let bps = ((bps + 50_000) / 100_000 * 100_000).clamp(self.floor, self.chosen);
        if bps == self.target {
            return None;
        }
        self.target = bps;
        self.last_change = Some(now);
        self.notices.clear();
        Some(bps)
    }

    /// Video had to be skipped for someone; `kbps` is about what gets through
    /// to them. Returns the new bitrate if it changes.
    fn notice(&mut self, now: Instant, kbps: Option<u32>) -> Option<u64> {
        self.last_notice = Some(now);
        let settled = self.last_change.map(|t| t + Self::SETTLE);
        if settled.is_some_and(|s| now < s) {
            return None;
        }
        if self.raised_at.take().is_some_and(|t| now.duration_since(t) < Self::PROBATION) {
            self.up_wait = (self.up_wait * 2).min(Self::UP_WAIT_MAX);
        }
        self.notices.retain(|t| now.duration_since(*t) < Self::WINDOW && settled.is_none_or(|s| *t >= s));
        self.notices.push(now);
        if self.notices.len() < 2 || !self.spaced(now) || self.target <= self.floor {
            return None;
        }
        let mut down = self.target as f64 * Self::DOWN;
        if let Some(k) = kbps.filter(|k| *k > 0) {
            // Aim under what gets through (sound and overhead ride along too),
            // but no more than halve at once: the measure may be low.
            down = down.min(k as f64 * 1000.0 * 0.85).max(self.target as f64 * 0.5);
        }
        let too_much = self.target;
        let r = self.set(now, down as u64);
        if r.is_some() {
            self.ceiling = Some((too_much, now));
        }
        r
    }

    /// Called every second or so: a step up after a quiet while.
    fn tick(&mut self, now: Instant) -> Option<u64> {
        if self.raised_at.is_some_and(|t| now.duration_since(t) >= Self::HELD) {
            self.raised_at = None;
            self.up_wait = Self::UP_WAIT;
        }
        let quiet = |t: Option<Instant>| t.is_none_or(|t| now.duration_since(t) >= self.up_wait);
        if self.target >= self.chosen || !quiet(self.last_notice) || !quiet(self.last_change) || !self.spaced(now) {
            return None;
        }
        let mut up = (self.target as f64 * Self::UP) as u64;
        if let Some((c, at)) = self.ceiling {
            if now.duration_since(at) < Self::CEILING {
                up = up.min(c * 95 / 100 / 100_000 * 100_000);
            } else {
                self.ceiling = None;
            }
        }
        if up <= self.target {
            return None;
        }
        let r = self.set(now, up);
        if r.is_some() {
            self.raised_at = Some(now);
        }
        r
    }

    /// Nobody is watching: back to the chosen bitrate (no one sees the restart).
    fn nobody(&mut self, now: Instant) -> Option<u64> {
        self.raised_at = None;
        self.up_wait = Self::UP_WAIT;
        self.last_notice = None;
        self.ceiling = None;
        if self.target == self.chosen {
            return None;
        }
        self.target = self.chosen;
        self.last_change = Some(now);
        self.notices.clear();
        Some(self.chosen)
    }
}

/// Something the bitrate should follow.
enum Notice {
    /// The relay skipped video for this viewer.
    Struggling { nick: String, kbps: Option<u32> },
    /// Our own upload can't keep up.
    Upload,
    /// How many are watching.
    Viewers(usize),
}

/// Better codecs come first in [`Codec::ALL`].
fn rank(c: Codec) -> usize {
    Codec::ALL.iter().position(|x| *x == c).unwrap_or(usize::MAX)
}

/// What the viewers in the room can decode, from a `Viewers` message.
fn viewer_codecs(codecs: &Option<Vec<String>>) -> Vec<Codec> {
    match codecs {
        Some(names) => Codec::list(names),
        // An older relay doesn't say: H.264 is the one every viewer has.
        None => vec![Codec::H264],
    }
}

/// Where the frames come from. Starts the capture ffmpeg, and starts it again.
enum Source {
    Direct,
    #[cfg(target_os = "linux")]
    Portal(crate::wayland::PortalCapture),
}

impl Source {
    async fn spawn(&mut self, encoder: capture::Encoder, opts: &Opts) -> Result<std::process::Child> {
        match self {
            Source::Direct => capture::spawn(encoder, opts, Stdio::null()),
            #[cfg(target_os = "linux")]
            Source::Portal(p) => {
                let frames = p.frames().await?;
                capture::spawn(encoder, opts, Stdio::from(frames))
            }
        }
    }
}

/// Stops the capture when the session ends.
struct Reap(CaptureProc);

impl Drop for Reap {
    fn drop(&mut self) {
        self.0.stop();
    }
}

async fn session(
    a: HostArgs,
    report: Report,
    stop: impl std::future::Future<Output = ()>,
    stats_every: Duration,
    paused: Arc<std::sync::atomic::AtomicBool>,
    cam: Arc<CamControl>,
) -> Result<()> {
    // What the bitrate should follow (see `Adapt`).
    let (notice_tx, mut notice_rx) = mpsc::unbounded_channel::<Notice>();
    // Everything but the regular statistics goes to the diagnostic log too.
    let report: Report = {
        let (inner, notice_tx) = (report, notice_tx.clone());
        Arc::new(move |e: HostEvent| {
            if !matches!(e, HostEvent::Sending { .. }) {
                crate::diag!("host", "{e:?}");
            }
            if matches!(e, HostEvent::Slow) {
                let _ = notice_tx.send(Notice::Upload);
            }
            inner(e)
        })
    };
    let bitrate = parse_bitrate(&a.bitrate)?;
    let cfg = Config::load();
    let nick = a
        .nick
        .as_deref()
        .map(normalize_nick)
        .or(cfg.nick())
        .or_else(default_nick)
        .context(tr!("choose a nick with --nick", "escolha um nome com --nick"))?;
    if !valid_nick(&nick) {
        bail!(trf!(
            "nicks use 2-32 lowercase letters, digits, - or _ (got {nick:?})",
            "nomes usam de 2 a 32 letras minúsculas, números, - ou _ (recebido: {nick:?})",
        ));
    }
    let token = cfg.host_tokens.get(&nick).cloned().unwrap_or_else(|| hex::encode(random_bytes::<16>()));
    {
        let (n, t) = (nick.clone(), token.clone());
        Config::update(|c| {
            c.set_nick(Some(n.clone()));
            c.host_tokens.insert(n, t);
        })?;
    }
    let forced = match a.codec.trim() {
        "" | "auto" => None,
        c => Some(Codec::parse(c).with_context(|| format!("--codec must be auto, av1, hevc or h264 (got {c:?})"))?),
    };
    let (encoder, encodable) = tokio::task::block_in_place(|| capture::pick(&a.encoder))?;
    if let Some(c) = forced {
        if !encodable.contains(&c) {
            bail!("the {} encoder can't make {} on this computer (see `shoulder encoders`)", encoder.name(), c.label());
        }
    }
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
            let dir = tls::data_dir().join("host");
            let id = tls::load_or_create(&dir)?;
            let web = tls::WebCerts::new(dir.join("web"), None);
            let ep = tls::server_endpoint(&id, web.clone(), a.listen)?;
            tokio::spawn(Relay::new(None, Some(nick.clone()), Some(web)).run(ep.clone()));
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
        password: a.server_password.clone().filter(|p| !p.is_empty()),
        protected: password.is_some(),
        viewer_nick: None,
        codecs: None,
        adapts: true,
        cam: false,
        share: true,
    })
    .await?;
    match read_msg::<ServerMsg, _>(&mut crecv).await? {
        Some(ServerMsg::Welcome { .. }) => {}
        Some(ServerMsg::Error { msg }) => {
            let msg = crate::lang::refusal(msg);
            bail!(trf!("the server refused: {msg}", "o servidor recusou: {msg}"));
        }
        other => bail!(trf!("unexpected answer from the server: {other:?}", "resposta inesperada do servidor: {other:?}")),
    }
    // The server says right away who is watching and what they can decode, so
    // the first codec already suits them. An older server says nothing of codecs.
    // A newer one first says how browsers reach it, for the share link.
    let mut early: Option<ServerMsg> = None;
    let mut viewers_can = vec![Codec::H264];
    let mut share: Option<(Vec<String>, Option<String>, Option<String>)> = None;
    for _ in 0..2 {
        let Ok(m) = tokio::time::timeout(Duration::from_secs(1), read_msg::<ServerMsg, _>(&mut crecv)).await else {
            break;
        };
        match m? {
            Some(ServerMsg::Share { web, domain, page }) => share = Some((web, domain, page)),
            Some(m @ ServerMsg::Viewers { .. }) => {
                if let ServerMsg::Viewers { codecs, .. } = &m {
                    viewers_can = viewer_codecs(codecs);
                }
                early = Some(m);
                break;
            }
            _ => break,
        }
    }
    // The link carries the server's certificate, as this computer met it.
    let server_fp = server.fp.or_else(|| {
        Config::load()
            .known_servers
            .get(&server.addr)
            .and_then(|h| hex::decode(h).ok())
            .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
    });
    // With a domain the server has a real certificate for, links name the
    // domain (on the server's port) and its page; otherwise the address
    // friends type, with the hashes of the server's short-lived certificates.
    let share_event = {
        let (nick, addr) = (nick.clone(), with_port(&friends_server, crate::link::DEFAULT_PORT));
        move |(web, domain, page): (Vec<String>, Option<String>, Option<String>)| {
            server_fp.map(|fp| {
                let port = addr.rsplit_once(':').and_then(|(_, p)| p.parse().ok()).unwrap_or(crate::link::DEFAULT_PORT);
                let l = crate::link::WatchLink {
                    addr: domain.as_deref().map(|d| with_port(d, port)).unwrap_or_else(|| addr.clone()),
                    fp,
                    nick: nick.clone(),
                    web,
                    trusted: domain.is_some(),
                };
                HostEvent::Share { web: l.web(&crate::link::web_base(page.as_deref())), app: l.app() }
            })
        }
    };
    let choice = Arc::new(CodecChoice {
        want: std::sync::Mutex::new(Codec::H264),
        bitrate: bitrate.into(),
        lowered: Default::default(),
        switching: Default::default(),
        forced,
        encodable: std::sync::Mutex::new(encodable),
        viewers: std::sync::Mutex::new(viewers_can.clone()),
    });
    *choice.want.lock().unwrap() = choice.choose();
    report(HostEvent::Live {
        nick: nick.clone(),
        server: friends_server,
        protected: password.is_some(),
        lan_only_port: (a.local && a.public.is_none()).then_some(a.listen.port()),
    });
    if let Some(e) = share_event(share.unwrap_or_default()) {
        report(e);
    }

    let sealer = Arc::new(Sealer::new(&key, &nick));
    let mut vstream = conn.open_uni().await?;
    vstream.write_all(&[KIND_VIDEO]).await?;
    let mut astream = conn.open_uni().await?;
    astream.write_all(&[KIND_AUDIO]).await?;
    let _ = astream.set_priority(10);

    let window = match &a.window {
        Some(q) => Some(capture::resolve_window(q)?),
        None => None,
    };
    let device = match a.device.as_deref().filter(|q| !q.trim().is_empty()) {
        None => None,
        Some(q) => {
            let fps = a.fps;
            let found = tokio::task::block_in_place(|| -> Result<_> {
                let c = capture::resolve_camera(q)?;
                let mode = capture::device_mode(&c.id, fps).with_context(|| format!("{}", c.name))?;
                Ok((c, mode))
            })?;
            if let Some(cam) = a.camera.as_deref().filter(|c| !c.trim().is_empty()) {
                if tokio::task::block_in_place(|| capture::resolve_camera(cam)).is_ok_and(|c| c.id == found.0.id) {
                    bail!(trf!(
                        "{} can't be both the main picture and the camera",
                        "{} não pode ser a imagem principal e a câmera ao mesmo tempo",
                        found.0.name
                    ));
                }
            }
            Some(found)
        }
    };
    let mut opts = Opts {
        codec: choice.current(),
        fps: a.fps,
        bitrate,
        height: a.height,
        monitor: a.monitor,
        window: window.as_ref().map(|w| w.id.clone()),
        display: a.display.clone(),
        raw_input: None,
        device: device.as_ref().map(|(c, mode)| (c.id.clone(), *mode)),
    };
    let (mut source, mut detail) = open_source(&mut opts, &a.capture).await?;
    if detail.is_none() {
        detail = window.map(|w| trf!("window: {}", "janela: {}", w.title));
    }
    if let Some((c, _)) = &device {
        detail = Some(trf!("device: {}", "dispositivo: {}", c.name));
    }
    choice.apply(&mut opts);
    let mut child = source.spawn(encoder, &opts).await?;
    let stdout = child.stdout.take().context("ffmpeg stdout")?;
    let proc = CaptureProc::default();
    proc.set(child);
    let _reap = Reap(proc.clone());
    let capture_event = {
        let (choice, detail) = (choice.clone(), detail.clone());
        let fps = a.fps;
        move |o: &Opts| HostEvent::Capture {
            encoder: encoder.name(),
            codec: o.codec,
            best: choice.best(),
            fps,
            mbps: o.bitrate as f64 / 1e6,
            chosen_mbps: bitrate as f64 / 1e6,
            lowered: (o.bitrate < bitrate).then(|| choice.lowered.lock().unwrap().clone()).flatten(),
            detail: detail.clone(),
        }
    };
    report(capture_event(&opts));
    let (vtx, mut vrx) = mpsc::channel::<Vec<u8>>(SEND_QUEUE);
    // How long each network write of a video frame takes (for the log).
    let writes = Arc::new(crate::diag::Timer::default());
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<String>();
    {
        let (sealer, report, paused) = (sealer.clone(), report.clone(), paused.clone());
        let (choice, proc, writes) = (choice.clone(), proc.clone(), writes.clone());
        let rt = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let mut stdout = stdout;
            // Timestamps go on from capture to capture, in step with the clock:
            // (offset for this capture, last timestamp sent, when the session began)
            let mut clock = Clock { offset: None, last: 0, epoch: Instant::now() };
            let mut recent: Vec<Instant> = Vec::new();
            let msg = loop {
                let r = video_pump(stdout, &sealer, &vtx, &report, stats_every, &mut clock, &paused, &writes);
                let sent_any = clock.offset.is_some();
                clock.offset = None;
                if proc.stopped() || vtx.is_closed() {
                    break String::new();
                }
                if choice.switching.load(std::sync::atomic::Ordering::SeqCst) {
                    // Stopped on purpose: start again right away with the new codec or bitrate.
                    choice.apply(&mut opts);
                    match rt.block_on(source.spawn(encoder, &opts)) {
                        Ok(mut c) => {
                            stdout = c.stdout.take().expect("piped");
                            proc.set(c);
                            if choice.switching.load(std::sync::atomic::Ordering::SeqCst) {
                                // Changed again while this one started.
                                proc.interrupt();
                            }
                            report(capture_event(&opts));
                            continue;
                        }
                        Err(e) => break trf!(
                            "could not change the video codec or bitrate: {e:#}",
                            "não foi possível mudar o codec ou o bitrate do vídeo: {e:#}"),
                    }
                }
                let why = match r {
                    Ok(()) => {
                        std::thread::sleep(Duration::from_millis(200)); // let its last words arrive
                        match capture::LAST_ERROR.lock().unwrap().clone() {
                            e if e.is_empty() => tr!("ffmpeg stopped", "o ffmpeg parou").to_string(),
                            e => e,
                        }
                    }
                    Err(e) => format!("{e:#}"),
                };
                // Windows drops a desktop capture when the screen changes under it:
                // a game going fullscreen, a resolution change, a UAC prompt. Start again.
                recent.retain(|t| t.elapsed() < Duration::from_secs(60));
                if recent.len() >= 5 {
                    break trf!("the screen capture stopped: {why}", "a captura da tela parou: {why}");
                }
                recent.push(Instant::now());
                let encoder_failed = capture::ENCODER_FAILED.load(std::sync::atomic::Ordering::SeqCst);
                if !sent_any && encoder_failed && opts.codec != Codec::H264 {
                    // Not one frame: this encoder can't make this codec from this
                    // screen (it passed the test at start on other frames).
                    choice.give_up(opts.codec);
                    report(HostEvent::Restarted(trf!(
                        "{} doesn't work with this screen here ({why}); using {} instead",
                        "{} não funciona com esta tela aqui ({why}); usando {}",
                        opts.codec.label(),
                        choice.current().label()
                    )));
                } else {
                    report(HostEvent::Restarted(why));
                }
                std::thread::sleep(Duration::from_millis(500));
                choice.apply(&mut opts);
                match rt.block_on(source.spawn(encoder, &opts)) {
                    Ok(mut c) => {
                        stdout = c.stdout.take().expect("piped");
                        proc.set(c);
                        report(capture_event(&opts));
                    }
                    Err(e) => break trf!(
                        "could not restart the screen capture: {e:#}",
                        "não foi possível reiniciar a captura da tela: {e:#}"),
                }
            };
            drop(source); // ends the Wayland screen-cast, if any
            let _ = done_tx.send(msg);
        });
    }

    // Follows what the viewers can decode. A friend who can't play the current
    // codec gets a lower one at once; the better one comes back once things
    // have stayed the same for a few seconds, so people coming and going
    // don't restart the encoder over and over.
    let (codecs_tx, mut codecs_rx) = tokio::sync::watch::channel(viewers_can);
    let switcher = {
        let (choice, proc) = (choice.clone(), proc.clone());
        async move {
            loop {
                *choice.viewers.lock().unwrap() = codecs_rx.borrow_and_update().clone();
                let best = choice.choose();
                let current = choice.current();
                if best != current {
                    if rank(best) < rank(current) {
                        match tokio::time::timeout(Duration::from_secs(5), codecs_rx.changed()).await {
                            Ok(Ok(())) => continue, // changed meanwhile: decide again
                            Ok(Err(_)) => break,
                            Err(_) => choice.switch_to(best, &proc),
                        }
                    } else {
                        choice.switch_to(best, &proc);
                    }
                }
                if codecs_rx.changed().await.is_err() {
                    break;
                }
            }
            std::future::pending::<()>().await;
            anyhow::Ok(())
        }
    };

    let (atx, mut arx) = mpsc::channel::<audio::Chunk>(64);
    if !a.no_audio {
        report(HostEvent::Audio(
            audio::start_capture(a.audio_source.clone(), &a.app_audio(), atx).map_err(|e| format!("{e:#}")),
        ));
    } else {
        drop(atx);
    }

    let video = async move {
        while let Some(r) = vrx.recv().await {
            let t = Instant::now();
            write_record(&mut vstream, &r).await?;
            writes.add(t.elapsed());
        }
        anyhow::Ok(())
    };
    let audio = {
        let sealer = sealer.clone();
        let paused = paused.clone();
        let start = Instant::now();
        async move {
            let mut enc = audio::OpusEncoder::new()?;
            while let Some(c) = arx.recv().await {
                if paused.load(std::sync::atomic::Ordering::Relaxed) {
                    enc.reset();
                    continue;
                }
                let ts = start.elapsed().as_millis() as u32;
                let mut records = Vec::new();
                enc.push(c.rate, &c.pcm, |pkt| {
                    let mut pt = Vec::with_capacity(4 + pkt.len());
                    pt.extend_from_slice(&ts.to_be_bytes());
                    pt.extend_from_slice(pkt);
                    records.push(sealer.seal(F_OPUS, &pt));
                })?;
                for rec in records {
                    write_record(&mut astream, &rec).await?;
                }
            }
            // No audio: never end the session because of it.
            std::future::pending::<()>().await;
            anyhow::Ok(())
        }
    };
    let control = {
        let report = report.clone();
        async move {
            let on_msg = |m: ServerMsg| {
                if let ServerMsg::Share { web, domain, page } = m {
                    if let Some(e) = share_event((web, domain, page)) {
                        report(e);
                    }
                } else if let ServerMsg::Struggling { nick, kbps } = m {
                    report(HostEvent::Struggling(nick.clone()));
                    let _ = notice_tx.send(Notice::Struggling { nick, kbps });
                } else if let ServerMsg::Viewers { n, joined, left, codecs } = m {
                    let _ = notice_tx.send(Notice::Viewers(n));
                    report(HostEvent::Viewers(n));
                    if let Some(nick) = joined {
                        report(HostEvent::ViewerJoined(nick));
                    }
                    if let Some(nick) = left {
                        report(HostEvent::ViewerLeft(nick));
                    }
                    codecs_tx.send_if_modified(|c| {
                        let new = viewer_codecs(&codecs);
                        let changed = *c != new;
                        *c = new;
                        changed
                    });
                }
            };
            if let Some(m) = early {
                on_msg(m);
            }
            while let Some(m) = read_msg::<ServerMsg, _>(&mut crecv).await? {
                on_msg(m);
            }
            anyhow::Ok(())
        }
    };

    // Lowers the bitrate while someone can't receive it, and raises it again.
    let adapter = {
        let (choice, proc) = (choice.clone(), proc.clone());
        async move {
            let mut adapt = Adapt::new(bitrate);
            let mut why: Option<String> = None;
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                let now = Instant::now();
                let change = tokio::select! {
                    n = notice_rx.recv() => match n {
                        None => break,
                        Some(Notice::Struggling { nick, kbps }) => {
                            crate::diag!(
                                "host",
                                "the server had to skip video for {nick}{}",
                                kbps.map(|k| format!(" (about {k} kbit/s get through)")).unwrap_or_default()
                            );
                            let r = adapt.notice(now, kbps);
                            if r.is_some() {
                                why = Some(if nick == "(preview)" {
                                    tr!("the preview's connection is slow", "a conexão da prévia está lenta").into()
                                } else {
                                    trf!("{nick}'s connection is slow", "a conexão de {nick} está lenta")
                                });
                            }
                            r
                        }
                        Some(Notice::Upload) => {
                            let r = adapt.notice(now, None);
                            if r.is_some() {
                                why = Some(tr!("your upload is too slow", "seu upload está lento demais").into());
                            }
                            r
                        }
                        Some(Notice::Viewers(0)) => adapt.nobody(now),
                        Some(Notice::Viewers(_)) => None,
                    },
                    _ = tick.tick() => adapt.tick(now),
                };
                if let Some(bps) = change {
                    let old = choice.bitrate();
                    let lowered = (bps < bitrate).then(|| why.clone()).flatten();
                    crate::diag!(
                        "host",
                        "bitrate {:.1} -> {:.1} Mbps (chosen {:.1}){}",
                        old as f64 / 1e6,
                        bps as f64 / 1e6,
                        bitrate as f64 / 1e6,
                        lowered.as_ref().map(|w| format!(": {w}")).unwrap_or_default()
                    );
                    choice.set_bitrate(bps, lowered, &proc);
                }
            }
            std::future::pending::<()>().await;
            anyhow::Ok(())
        }
    };

    // The webcam, on its own stream (opened at its first frame).
    let _cam_reap = Reap(cam.proc.clone());
    let camera = {
        let (conn, query) = (conn.clone(), a.camera.clone());
        let (sealer, report, paused) = (sealer.clone(), report.clone(), paused.clone());
        async move {
            if let Some(q) = query.filter(|q| !q.trim().is_empty()) {
                match tokio::task::block_in_place(|| capture::resolve_camera(&q)) {
                    Err(e) => report(HostEvent::Camera(Err(format!("{e:#}")))),
                    Ok(c) => {
                        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(8);
                        std::thread::spawn(move || camera_thread(c, sealer, tx, report, paused, cam));
                        let mut s: Option<quinn::SendStream> = None;
                        while let Some(rec) = rx.recv().await {
                            if s.is_none() {
                                let Ok(mut new) = conn.open_uni().await else { break };
                                if new.write_all(&[KIND_CAM]).await.is_err() {
                                    break;
                                }
                                // When the upload is short, the camera gives way to the screen.
                                let _ = new.set_priority(-1);
                                s = Some(new);
                            }
                            if write_record(s.as_mut().unwrap(), &rec).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
            // The camera never ends the session.
            std::future::pending::<()>().await;
        }
    };

    // Our side of the link to the server, every 2 s.
    let net = {
        let conn = conn.clone();
        async move {
            let mut n = crate::diag::Net::default();
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                crate::diag!("host", "to the server: {}", n.line(&conn));
            }
        }
    };
    let result = tokio::select! {
        r = video => r.and(Err(anyhow!(tr!("video stream closed", "o envio do vídeo foi encerrado")))),
        _ = net => Ok(()),
        _ = camera => Ok(()),
        r = audio => r,
        r = switcher => r,
        r = adapter => r,
        r = control => r.and(Err(anyhow!(tr!("the server closed the connection", "o servidor encerrou a conexão")))),
        m = done_rx => Err(anyhow!(m.unwrap_or_default())),
        _ = conn.closed() => Err(anyhow!(tr!("lost the connection to the server", "a conexão com o servidor caiu"))),
        _ = stop => Ok(()),
    };
    drop(_reap);
    drop(_cam_reap);
    audio::stop_capture();
    conn.close(0u32.into(), b"host stopped");
    tokio::time::sleep(Duration::from_millis(100)).await;
    result
}

/// Picks where frames come from: on a Linux Wayland session, the screen-cast
/// portal (which may ask the user what to share); elsewhere ffmpeg captures
/// directly. Also returns a description of the capture, if worth showing.
async fn open_source(opts: &mut Opts, mode: &str) -> Result<(Source, Option<String>)> {
    #[cfg(target_os = "linux")]
    {
        let wayland = match mode {
            "auto" => crate::wayland::is_wayland_session() && opts.display.is_none(),
            "wayland" | "portal" => true,
            "x11" => false,
            other => bail!("--capture must be auto, wayland or x11 (got {other:?})"),
        };
        if wayland && opts.device.is_none() {
            let cap = crate::wayland::start(opts.fps, opts.height).await?;
            opts.raw_input = Some((cap.width, cap.height));
            let detail = trf!("Wayland portal, {}x{}", "portal do Wayland, {}x{}", cap.width, cap.height);
            return Ok((Source::Portal(cap), Some(detail)));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = &opts;
        if mode != "auto" {
            eprintln!("  (--capture only matters on Linux)");
        }
    }
    Ok((Source::Direct, None))
}

pub fn default_nick() -> Option<String> {
    let u = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).ok()?;
    let n: String = normalize_nick(&u)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    valid_nick(&n).then_some(n)
}

/// Turns each capture's timestamps (which start at 0) into the stream's.
struct Clock {
    /// For the current capture; set at its first frame.
    offset: Option<u32>,
    last: u32,
    epoch: Instant,
}

impl Clock {
    fn stamp(&mut self, ts: u32) -> u32 {
        // A new capture starts where the clock is now, so a pause while it
        // started (a codec change, a restart) doesn't look to viewers like
        // video arriving late. Never backwards.
        let offset = *self.offset.get_or_insert_with(|| {
            let now = self.epoch.elapsed().as_millis() as u32;
            now.saturating_sub(ts).max(self.last.saturating_add(1).saturating_sub(ts))
        });
        self.last = offset.wrapping_add(ts);
        self.last
    }
}

/// Reads ffmpeg's FLV output, seals each frame and queues it for sending.
/// If the network falls behind, frames are dropped up to the next keyframe
/// rather than letting delay build up.
fn video_pump(
    stdout: std::process::ChildStdout,
    sealer: &Sealer,
    tx: &mpsc::Sender<Vec<u8>>,
    report: &Report,
    stats_every: Duration,
    clock: &mut Clock,
    paused: &std::sync::atomic::AtomicBool,
    writes: &crate::diag::Timer,
) -> Result<()> {
    // Ended before its header: ffmpeg stopped at once, and the caller reports why.
    let Some(mut rd) = flv::Reader::new(BufReader::with_capacity(1 << 20, stdout))? else { return Ok(()) };
    let mut need_key = false;
    let (mut t0, mut frames, mut bytes, mut drops) = (Instant::now(), 0u32, 0usize, 0u32);
    let mut last_warn = Instant::now() - Duration::from_secs(60);
    let mut d = PumpDiag::new();
    while let Some(tag) = rd.next_tag()? {
        if tag.kind != flv::TAG_VIDEO || tag.body.len() < 2 {
            continue;
        }
        d.from_encoder(tag.body.len(), tag.ts);
        let Some((_, packet)) = flv::video_packet(&tag.body) else {
            bail!(tr!(
                "ffmpeg produced a codec this app doesn't know",
                "o ffmpeg produziu um codec que este app não conhece",
            ));
        };
        let (flags, key) = match packet {
            flv::Packet::Config => (F_CONFIG, false),
            flv::Packet::Frame { key: true } => (F_KEY, true),
            flv::Packet::Frame { key: false } => (0, false),
            flv::Packet::Other => continue,
        };
        let mut pt = Vec::with_capacity(4 + tag.body.len());
        // Continuous across capture restarts, which start again from 0.
        let ts = clock.stamp(tag.ts);
        pt.extend_from_slice(&ts.to_be_bytes());
        pt.extend_from_slice(&tag.body);
        if flags & F_CONFIG != 0 {
            let rec = sealer.seal(flags, &pt);
            tx.blocking_send(rec).map_err(|_| anyhow!(tr!("network closed", "a rede foi encerrada")))?;
            continue;
        }
        if paused.load(std::sync::atomic::Ordering::Relaxed) {
            need_key = true;
            let dt = t0.elapsed();
            if dt >= stats_every {
                report(HostEvent::Sending { fps: 0.0, mbps: 0.0, skipped: drops });
                (t0, frames, bytes, drops) = (Instant::now(), 0, 0, 0);
            }
            continue;
        }
        let rec = sealer.seal(flags, &pt);
        if key {
            d.keys += 1;
        }
        d.queue_max = d.queue_max.max(tx.max_capacity() - tx.capacity());
        d.maybe_report(writes);
        if need_key && !key {
            drops += 1;
            d.lost += 1;
            continue;
        }
        let len = rec.len();
        match tx.try_send(rec) {
            Ok(()) => {
                if let Some((since, n)) = d.dropping.take() {
                    crate::diag!("host", "back at a keyframe: {n} frames not sent over {} ms", since.elapsed().as_millis());
                }
                need_key = false;
                frames += 1;
                bytes += len;
                d.sent += 1;
            }
            Err(TrySendError::Full(_)) => {
                need_key = true;
                drops += 1;
                d.lost += 1;
                d.dropping.get_or_insert_with(|| {
                    crate::diag!(
                        "host",
                        "the network can't keep up ({SEND_QUEUE} frames waiting to go out): skipping to the next keyframe"
                    );
                    (Instant::now(), 0)
                });
                if let Some((_, n)) = &mut d.dropping {
                    *n += 1;
                }
                if last_warn.elapsed() > Duration::from_secs(5) {
                    last_warn = Instant::now();
                    report(HostEvent::Slow);
                }
            }
            Err(TrySendError::Closed(_)) => bail!(tr!("network closed", "a rede foi encerrada")),
        }
        let dt = t0.elapsed();
        if dt >= stats_every {
            let s = dt.as_secs_f64();
            report(HostEvent::Sending {
                fps: frames as f64 / s,
                mbps: bytes as f64 * 8.0 / s / 1e6,
                skipped: drops,
            });
            (t0, frames, bytes, drops) = (Instant::now(), 0, 0, 0);
        }
    }
    Ok(())
}

/// Runs the camera's ffmpeg while the camera is on, and starts it again when
/// it stops. A camera that won't open is tried at smaller sizes, then at
/// whatever it offers; one that keeps failing is turned off (and reported).
fn camera_thread(
    cam: capture::Camera,
    sealer: Arc<Sealer>,
    tx: mpsc::Sender<Vec<u8>>,
    report: Report,
    paused: Arc<std::sync::atomic::AtomicBool>,
    ctl: Arc<CamControl>,
) {
    let mut mode = 0;
    let mut failures = 0;
    let mut clock = Clock { offset: None, last: 0, epoch: Instant::now() };
    loop {
        if ctl.proc.stopped() || tx.is_closed() {
            return;
        }
        if !ctl.is_on() {
            failures = 0;
            std::thread::sleep(Duration::from_millis(150));
            continue;
        }
        let (mut child, last) = match capture::spawn_camera(&cam.id, mode) {
            Ok(c) => c,
            Err(e) => {
                report(HostEvent::Camera(Err(format!("{e:#}"))));
                ctl.set(false);
                continue;
            }
        };
        let stdout = child.stdout.take().expect("piped");
        ctl.proc.set(child);
        let name = cam.name.clone();
        let sent = camera_pump(stdout, &sealer, &tx, &paused, &ctl, &mut clock, || {
            report(HostEvent::Camera(Ok(name.clone())))
        });
        clock.offset = None;
        ctl.proc.interrupt();
        if ctl.proc.stopped() || tx.is_closed() {
            return;
        }
        if !ctl.is_on() {
            continue; // turned off
        }
        std::thread::sleep(Duration::from_millis(200)); // let its last words arrive
        let why = match last.lock().unwrap().clone() {
            w if w.is_empty() => tr!("ffmpeg stopped", "o ffmpeg parou").to_string(),
            w => w,
        };
        crate::diag!("camera", "stopped after {sent} frames (size {mode}): {why}");
        if sent == 0 && mode + 1 < capture::CAM_MODES {
            mode += 1;
            continue;
        }
        failures = if sent > 0 { 1 } else { failures + 1 };
        if failures >= 3 {
            report(HostEvent::Camera(Err(why)));
            ctl.set(false);
            continue;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Reads the camera's FLV, seals each frame and queues it. Frames that don't
/// fit in the queue are dropped up to the next keyframe. Returns how many
/// frames went out; calls `first` when the first one does.
fn camera_pump(
    stdout: std::process::ChildStdout,
    sealer: &Sealer,
    tx: &mpsc::Sender<Vec<u8>>,
    paused: &std::sync::atomic::AtomicBool,
    ctl: &CamControl,
    clock: &mut Clock,
    first: impl Fn(),
) -> u32 {
    let Ok(Some(mut rd)) = flv::Reader::new(BufReader::with_capacity(1 << 18, stdout)) else { return 0 };
    let mut need_key = true;
    let mut sent = 0u32;
    while let Ok(Some(tag)) = rd.next_tag() {
        if !ctl.is_on() {
            break;
        }
        if tag.kind != flv::TAG_VIDEO || tag.body.len() < 2 {
            continue;
        }
        let Some((_, packet)) = flv::video_packet(&tag.body) else { continue };
        let (flags, key) = match packet {
            flv::Packet::Config => (F_CONFIG, false),
            flv::Packet::Frame { key: true } => (F_KEY, true),
            flv::Packet::Frame { key: false } => (0, false),
            flv::Packet::Other => continue,
        };
        let mut pt = Vec::with_capacity(4 + tag.body.len());
        pt.extend_from_slice(&clock.stamp(tag.ts).to_be_bytes());
        pt.extend_from_slice(&tag.body);
        if flags & F_CONFIG != 0 {
            if tx.blocking_send(sealer.seal(flags, &pt)).is_err() {
                break;
            }
            continue;
        }
        if paused.load(std::sync::atomic::Ordering::Relaxed) || (need_key && !key) {
            need_key = true;
            continue;
        }
        match tx.try_send(sealer.seal(flags, &pt)) {
            Ok(()) => {
                need_key = false;
                sent += 1;
                if sent == 1 {
                    first();
                }
            }
            Err(TrySendError::Full(_)) => need_key = true,
            Err(TrySendError::Closed(_)) => break,
        }
    }
    sent
}

/// Encoded frames waiting to go out; more and the network is too slow.
const SEND_QUEUE: usize = 16;

/// The capture side of the diagnostic log: what came out of the encoder and
/// what made it into the send queue, a line a second.
struct PumpDiag {
    at: Instant,
    last_out: Option<Instant>,
    last_ts: Option<u32>,
    out: u32,
    gap: crate::diag::Timer,
    out_bytes: usize,
    max_frame: usize,
    keys: u32,
    sent: u32,
    lost: u32,
    queue_max: usize,
    dropping: Option<(Instant, u32)>,
}

impl PumpDiag {
    fn new() -> Self {
        PumpDiag {
            at: Instant::now(),
            last_out: None,
            last_ts: None,
            out: 0,
            gap: Default::default(),
            out_bytes: 0,
            max_frame: 0,
            keys: 0,
            sent: 0,
            lost: 0,
            queue_max: 0,
            dropping: None,
        }
    }

    /// A tag came out of ffmpeg; notes a long wait before it.
    fn from_encoder(&mut self, len: usize, ts: u32) {
        let now = Instant::now();
        self.out += 1;
        self.out_bytes += len;
        self.max_frame = self.max_frame.max(len);
        if let Some(prev) = self.last_out.replace(now) {
            let gap = now.duration_since(prev);
            self.gap.add(gap);
            if gap >= Duration::from_millis(250) {
                let ts_gap = self.last_ts.map(|p| ts.wrapping_sub(p)).unwrap_or(0);
                crate::diag!(
                    "host",
                    "nothing from the capture/encoder for {} ms (frame times {ts_gap} ms apart){}",
                    gap.as_millis(),
                    if ts_gap as u128 + 100 >= gap.as_millis() {
                        ": the screen didn't change, or capture paused"
                    } else {
                        ": ffmpeg was slow to hand them over (GPU or CPU busy?)"
                    }
                );
            }
        }
        self.last_ts = Some(ts);
    }

    fn maybe_report(&mut self, writes: &crate::diag::Timer) {
        let dt = self.at.elapsed();
        if dt < Duration::from_secs(1) {
            return;
        }
        crate::diag!(
            "host",
            "encoder out {} fr {:.1} Mbps, every {} ms, biggest {} KB, {} keyframes | sent {}, lost {} | send queue ≤{}, network write {} ms",
            self.out,
            self.out_bytes as f64 * 8.0 / dt.as_secs_f64() / 1e6,
            self.gap.take(),
            self.max_frame / 1024,
            self.keys,
            self.sent,
            self.lost,
            self.queue_max,
            writes.take(),
        );
        let (last_out, last_ts, dropping) = (self.last_out, self.last_ts, self.dropping.take());
        *self = PumpDiag::new();
        (self.last_out, self.last_ts, self.dropping) = (last_out, last_ts, dropping);
    }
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

    #[test]
    fn adapt_steps_down_then_back_up() {
        use super::Adapt;
        use std::time::{Duration, Instant};
        let s = |n: u64| Duration::from_secs(n);
        let t0 = Instant::now();
        let mut a = Adapt::new(6_000_000);
        // One skip alone changes nothing; a second soon after steps down,
        // aiming under what gets through.
        assert_eq!(a.notice(t0, Some(4000)), None);
        assert_eq!(a.notice(t0 + s(4), Some(4000)), Some(3_400_000));
        // Skips while the restart settles, or too soon after, don't count yet.
        assert_eq!(a.notice(t0 + s(5), None), None);
        assert_eq!(a.notice(t0 + s(8), None), None);
        assert_eq!(a.notice(t0 + s(10), None), None);
        assert_eq!(a.notice(t0 + s(15), None), Some(2_400_000));
        // Never below a quarter of the chosen bitrate.
        let mut t = t0 + s(15);
        for _ in 0..10 {
            t += s(11);
            a.notice(t, None);
            t += s(1);
            a.notice(t, None);
        }
        assert_eq!(a.target, 1_500_000);
        // Quiet for 20 s: up, but short of 1.7, which was too much just now.
        assert_eq!(a.tick(t + s(10)), None);
        t += s(20);
        assert_eq!(a.tick(t), Some(1_600_000));
        // Trouble right after a step up: the next one waits twice as long.
        t += s(5);
        a.notice(t, None);
        assert_eq!(a.tick(t + s(21)), None);
        // And none goes past the ceiling until it is forgotten.
        assert_eq!(a.tick(t + s(40)), None);
        let (_, set_at) = a.ceiling.unwrap();
        t = set_at + Adapt::CEILING;
        assert_eq!(a.tick(t), Some(1_800_000));
        // Up to the chosen bitrate and no further.
        for _ in 0..20 {
            t += s(200);
            a.tick(t);
        }
        assert_eq!(a.target, 6_000_000);
        assert_eq!(a.tick(t + s(500)), None);
    }

    #[test]
    fn adapt_resets_when_nobody_watches() {
        use super::Adapt;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut a = Adapt::new(8_000_000);
        a.notice(t0, None);
        assert_eq!(a.notice(t0 + Duration::from_secs(2), None), Some(5_600_000));
        assert_eq!(a.nobody(t0 + Duration::from_secs(3)), Some(8_000_000));
        assert_eq!(a.nobody(t0 + Duration::from_secs(4)), None);
    }
}
