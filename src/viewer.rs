//! Watching: receive, decrypt, decode. The window lives in `ui`.
//!
//! Network runs on its own tokio runtime, decoding in an ffmpeg child fed from
//! a plain thread (see `decode`). Each stage only keeps the newest data: a
//! decoded frame that hasn't been drawn yet is replaced by the next one, a
//! decoder that falls behind skips to the next keyframe, and when the video
//! keeps arriving late the relay is asked to drop what it holds for us.

use crate::audio::Player;
use crate::capture::{check_ffmpeg, ffmpeg};
use crate::config::Server;
use crate::crypto::{room_key, Sealer};
use crate::decode::{self, Colors, Method};
use crate::diag;
use crate::flv;
use crate::proto::*;
use anyhow::{bail, Result};
use std::collections::VecDeque;
use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Encoded frames waiting for the decoder, at most (1.5 s at 60 fps). Before
/// its first frame it may take ~0.7 s to start, and this holds that.
const DECODE_QUEUE: usize = 90;
/// Once running, a decoder this far behind is skipped ahead to the next
/// keyframe. Less than that, as when a game hogs the GPU for a moment, it
/// catches up by itself in a few frames: a short hitch instead of up to a
/// keyframe interval of lost video.
const DECODER_BEHIND: Duration = Duration::from_millis(500);
/// Still "behind" after this long without being fed: the frames it seems to
/// hold were dropped inside it, so stop waiting for them.
const STALE_IN_FLIGHT: Duration = Duration::from_secs(2);
/// Video arriving this much later than it should (beyond the usual jitter)…
const LATE_MS: u64 = 400;
/// …for this long means data is piling up on the way.
const LATE_FOR: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub struct WatchParams {
    pub server: Server,
    pub nick: String,
    pub viewer_nick: Option<String>,
    pub password: Option<String>,
    /// Decode on the CPU even where the GPU could.
    pub swdec: bool,
    pub audio: bool,
    pub bt601: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Connecting,
    /// Connected, but the host isn't live yet.
    Waiting,
    Live,
    NeedPassword,
    WrongPassword,
    /// Retrying after this error.
    Trouble(String),
}

/// A frame ready to draw: BGRA, `w * h * 4` bytes.
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
    /// The size it was sent at (`w` x `h` may be smaller, see `set_view_size`).
    pub source: (u32, u32),
    pub received_at: Option<Instant>,
}

/// When video records arrive compared to when they were sent.
struct Timing {
    base_at: Instant,
    base_ts: u32,
    /// The smallest (arrival - send) seen: what "on time" looks like.
    min_off: i64,
    last_ts: u32,
    late_since: Option<Instant>,
    /// Asking the relay to start over didn't help this many times in a row
    /// (the delay may be before the relay); each makes the next ask wait longer.
    asked: u32,
    asked_at: Option<Instant>,
}

/// What each stage did during the current second, for the diagnostic log.
#[derive(Default)]
struct ViewDiag {
    /// "watch <nick>", the log lines' tag.
    tag: std::sync::OnceLock<String>,
    stop: std::sync::atomic::AtomicBool,
    recv: AtomicU64,
    recv_bytes: AtomicU64,
    /// Time between video frames arriving.
    arrival: diag::Timer,
    /// The largest gap between the send times of consecutive frames: a gap
    /// already there when the host sent them.
    sent_gap_ms: AtomicU64,
    late_max: AtomicU64,
    last: Mutex<Option<(Instant, u32)>>,
    /// Frames given to the decoder, and how long writing each took.
    fed: AtomicU64,
    feed: diag::Timer,
    /// Frames out of the decoder; from arrival to decoded; converting to BGRA.
    out: AtomicU64,
    decode: diag::Timer,
    convert: diag::Timer,
    /// Frames the window took, and the time between them.
    taken: AtomicU64,
    window_gap: diag::Timer,
    last_taken: Mutex<Option<Instant>>,
    /// Decoded, then replaced by the next before the window took it.
    replaced: AtomicU64,
    /// Lost before decoding: the decoder's queue was full / waiting for a keyframe after that.
    lost_full: AtomicU64,
    lost_wait_key: AtomicU64,
    /// Since when frames are being dropped, and how many so far.
    dropping: Mutex<Option<(Instant, u64)>>,
}

impl ViewDiag {
    fn tag(&self) -> &str {
        self.tag.get().map(String::as_str).unwrap_or("watch")
    }

    /// A video frame arrived; notes a long silence before it.
    fn arrival(&self, now: Instant, ts: u32, len: usize) {
        self.recv.fetch_add(1, Relaxed);
        self.recv_bytes.fetch_add(len as u64, Relaxed);
        let prev = self.last.lock().unwrap().replace((now, ts));
        let Some((at, prev_ts)) = prev else { return };
        let gap = now.duration_since(at);
        let sent_gap = ts.wrapping_sub(prev_ts) as u64;
        // A jump back is the host starting over, not a gap.
        if sent_gap < 60_000 {
            self.sent_gap_ms.fetch_max(sent_gap, Relaxed);
        }
        self.arrival.add(gap);
        if gap >= Duration::from_millis(250) {
            crate::diag!(
                self.tag(),
                "no video for {} ms (the host sent these {} ms apart{})",
                gap.as_millis(),
                sent_gap,
                if sent_gap + 100 < gap.as_millis() as u64 {
                    ", so the delay is on the way: network or server"
                } else if sent_gap > gap.as_millis() as u64 + 100 {
                    ": frames between them were dropped on the way (the server skipped to a keyframe)"
                } else {
                    ", so the host itself paused"
                }
            );
        }
    }

    /// A frame was lost before decoding.
    fn lost(&self, why: &str, full: bool) {
        if full {
            self.lost_full.fetch_add(1, Relaxed);
        } else {
            self.lost_wait_key.fetch_add(1, Relaxed);
        }
        let mut d = self.dropping.lock().unwrap();
        match &mut *d {
            Some((_, n)) => *n += 1,
            None => {
                crate::diag!(self.tag(), "dropping frames until the next keyframe: {why}");
                *d = Some((Instant::now(), 1));
            }
        }
    }

    /// Frames go to the decoder again.
    fn resumed(&self) {
        if let Some((since, n)) = self.dropping.lock().unwrap().take() {
            crate::diag!(
                self.tag(),
                "back at a keyframe: {n} frames dropped over {} ms",
                since.elapsed().as_millis()
            );
        }
    }

    /// One line on the last second.
    fn report(&self, shared: &Shared) {
        let recv = self.recv.swap(0, Relaxed);
        let bytes = self.recv_bytes.swap(0, Relaxed);
        let lost_full = self.lost_full.swap(0, Relaxed);
        let lost_wait = self.lost_wait_key.swap(0, Relaxed);
        crate::diag!(
            self.tag(),
            "recv {recv} fr {:.1} Mbps, every {} ms (sent ≤{} ms apart), late {} ms (max {}), rtt {} ms \
             | {}: fed {} (write {} ms), out {}, arrival→decoded {} ms, to BGRA {} ms \
             | window took {} (every {} ms), {} replaced unseen | lost: {} decoder behind, {} waiting keyframe",
            bytes as f64 * 8.0 / 1e6,
            self.arrival.take(),
            self.sent_gap_ms.swap(0, Relaxed),
            shared.jitter_ms.load(Relaxed),
            self.late_max.swap(0, Relaxed),
            shared.rtt_ms.load(Relaxed),
            shared.decoder().unwrap_or_else(|| "no decoder".into()),
            self.fed.swap(0, Relaxed),
            self.feed.take(),
            self.out.swap(0, Relaxed),
            self.decode.take(),
            self.convert.take(),
            self.taken.swap(0, Relaxed),
            self.window_gap.take(),
            self.replaced.swap(0, Relaxed),
            lost_full,
            lost_wait,
        );
    }
}

#[derive(Default)]
pub struct Shared {
    diag: ViewDiag,
    frame: Mutex<Option<Frame>>,
    state: Mutex<Option<State>>,
    in_flight: Mutex<VecDeque<Instant>>,
    timing: Mutex<Option<Timing>>,
    /// Device pixels the picture is shown in, `w << 32 | h`; 0 when unknown.
    view: AtomicU64,
    /// Codec and decoding method, for the statistics.
    decoder: Mutex<Option<String>>,
    /// Why the picture can't be shown, when that's not a network matter.
    problem: Mutex<Option<String>>,
    /// Frames out of the current decoder.
    from_decoder: AtomicU64,
    pub decoded: AtomicU64,
    pub bytes: AtomicU64,
    pub skipped: AtomicU64,
    pub rtt_ms: AtomicU64,
    pub jitter_ms: AtomicU64,
    /// The host's camera: the newest picture, and when the last one came.
    cam: Mutex<Option<Frame>>,
    cam_at: Mutex<Option<Instant>>,
    /// Nobody sees the picture (the window is minimized): no video is decoded,
    /// nor sent by a relay that can pause it.
    paused: watch::Sender<bool>,
    /// Set after a pause, until the keyframe the video starts again at.
    resync: AtomicBool,
    /// The connection now, so stopping can tell the server we left (or it
    /// keeps us as a viewer until the connection times out).
    conn: Mutex<Option<(quinn::Endpoint, quinn::Connection)>>,
}

/// No camera picture for this long: the host turned it off (or paused).
const CAM_GONE: Duration = Duration::from_millis(1500);

impl Shared {
    pub fn take_cam(&self) -> Option<Frame> {
        self.cam.lock().unwrap().take()
    }

    /// Whether the host's camera is showing.
    pub fn cam_live(&self) -> bool {
        self.cam_at.lock().unwrap().is_some_and(|t| t.elapsed() < CAM_GONE)
    }

    pub fn take_frame(&self) -> Option<Frame> {
        let f = self.frame.lock().unwrap().take();
        if f.is_some() {
            let now = Instant::now();
            self.diag.taken.fetch_add(1, Relaxed);
            if let Some(prev) = self.diag.last_taken.lock().unwrap().replace(now) {
                self.diag.window_gap.add(now.duration_since(prev));
            }
        }
        f
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone().unwrap_or(State::Connecting)
    }

    /// The size, in device pixels, the picture is drawn at. Frames much bigger
    /// than that are shrunk before they reach the window.
    pub fn set_view_size(&self, w: u32, h: u32) {
        self.view.store((w as u64) << 32 | h as u64, Relaxed);
    }

    fn view_size(&self) -> (usize, usize) {
        let v = self.view.load(Relaxed);
        ((v >> 32) as usize, (v & 0xffff_ffff) as usize)
    }

    /// E.g. "AV1 · GPU (D3D11)".
    pub fn decoder(&self) -> Option<String> {
        self.decoder.lock().unwrap().clone()
    }

    pub fn problem(&self) -> Option<String> {
        self.problem.lock().unwrap().clone()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Frame,
    /// A camera picture (see [`Shared::take_cam`]).
    Cam,
    State,
}

pub type Notify = Arc<dyn Fn(Event) + Send + Sync>;

/// A running watch session. Dropping it stops everything.
pub struct Watch {
    pub shared: Arc<Shared>,
    rt: Option<tokio::runtime::Runtime>,
    decoder: Arc<Mutex<Option<Child>>>,
    cam_decoder: Arc<Mutex<Option<Child>>>,
    player: Option<Arc<Player>>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            // Say goodbye, and give the close a moment to go out: otherwise the
            // server counts us as watching (and struggling) until it times out.
            if let Some((ep, conn)) = self.shared.conn.lock().unwrap().take() {
                conn.close(0u32.into(), b"viewer left");
                rt.block_on(async {
                    let _ = tokio::time::timeout(Duration::from_millis(150), ep.wait_idle()).await;
                });
            }
            rt.shutdown_background();
        }
        for d in [&self.decoder, &self.cam_decoder] {
            if let Some(mut c) = d.lock().unwrap().take() {
                let _ = c.kill();
            }
        }
        self.shared.diag.stop.store(true, Relaxed);
    }
}

enum DecMsg {
    Config(Vec<u8>),
    Frame { key: bool, ts: u32, body: Vec<u8>, received_at: Instant },
}

impl Watch {
    pub fn start(p: WatchParams, notify: Notify) -> Result<Watch> {
        check_ffmpeg()?;
        decode::warm_up();
        let shared = Arc::new(Shared::default());
        let _ = shared.diag.tag.set(format!("watch {}", p.nick));
        crate::diag!(shared.diag.tag(), "start (decoding on the {})", if p.swdec { "CPU" } else { "GPU if it can" });
        {
            // A line a second while live.
            let shared = shared.clone();
            std::thread::spawn(move || {
                while !shared.diag.stop.load(Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                    if shared.state() == State::Live && !shared.diag.stop.load(Relaxed) {
                        shared.diag.report(&shared);
                    }
                }
            });
        }
        let decoder: Arc<Mutex<Option<Child>>> = Arc::default();
        let (dtx, drx) = sync_channel::<DecMsg>(DECODE_QUEUE);
        {
            let (shared, notify, decoder) = (shared.clone(), notify.clone(), decoder.clone());
            let (gpu, bt601) = (!p.swdec, p.bt601);
            std::thread::spawn(move || decode_loop(drx, shared, notify, decoder, gpu, bt601));
        }
        let cam_decoder: Arc<Mutex<Option<Child>>> = Arc::default();
        let (ctx, crx) = sync_channel::<DecMsg>(CAM_QUEUE);
        {
            let (shared, notify, holder) = (shared.clone(), notify.clone(), cam_decoder.clone());
            std::thread::spawn(move || cam_decode_loop(crx, shared, notify, holder));
        }
        let player = if p.audio {
            match Player::start() {
                Ok(pl) => Some(pl),
                Err(e) => {
                    eprintln!("audio disabled: {e:#}");
                    None
                }
            }
        } else {
            None
        };
        let rt = crate::runtime()?;
        rt.spawn(net_loop(p, dtx, ctx, player.clone(), shared.clone(), notify));
        Ok(Watch { shared, rt: Some(rt), decoder, cam_decoder, player })
    }

    /// Stops the video and the camera while nobody sees them; the sound goes
    /// on. Afterwards the picture comes back at the next keyframe, within
    /// about a second.
    pub fn pause_video(&self, paused: bool) {
        let s = &self.shared;
        if *s.paused.borrow() == paused {
            return;
        }
        crate::diag!(s.diag.tag(), "video {}", if paused { "paused: the window is hidden" } else { "on again" });
        if !paused {
            s.resync.store(true, Relaxed);
            // The silence was on purpose: not a gap to report, nor lateness.
            *s.diag.last.lock().unwrap() = None;
            *s.diag.last_taken.lock().unwrap() = None;
            // Measured anew: the host may have started over meanwhile.
            *s.timing.lock().unwrap() = None;
        }
        s.paused.send_replace(paused);
    }

    pub fn video_paused(&self) -> bool {
        *self.shared.paused.borrow()
    }

    /// Sound volume from 0 (muted) to 1. Does nothing when there is no sound.
    pub fn set_volume(&self, v: f32) {
        if let Some(p) = &self.player {
            p.set_gain(v);
        }
    }

    pub fn has_sound(&self) -> bool {
        self.player.is_some()
    }
}

fn set_state(shared: &Shared, notify: &Notify, s: State) {
    let mut g = shared.state.lock().unwrap();
    if g.as_ref() != Some(&s) {
        crate::diag!(shared.diag.tag(), "{s:?}");
        *g = Some(s);
        drop(g);
        notify(Event::State);
    }
}

fn set_problem(shared: &Shared, notify: &Notify, p: Option<String>) {
    let mut g = shared.problem.lock().unwrap();
    if *g != p {
        if let Some(p) = &p {
            crate::diag!(shared.diag.tag(), "problem: {p}");
        }
        *g = p;
        drop(g);
        notify(Event::State);
    }
}

/// Holds the room key once we know whether the host uses a password.
type KeyCell = watch::Sender<Option<Arc<Sealer>>>;

async fn net_loop(
    p: WatchParams,
    dtx: SyncSender<DecMsg>,
    cam_tx: SyncSender<DecMsg>,
    player: Option<Arc<Player>>,
    shared: Arc<Shared>,
    notify: Notify,
) {
    let (keys, _) = watch::channel::<Option<Arc<Sealer>>>(None);
    loop {
        set_state(&shared, &notify, State::Connecting);
        let r = session(&p, &keys, &dtx, &cam_tx, &player, &shared, &notify).await;
        if matches!(shared.state(), State::NeedPassword | State::WrongPassword) {
            return; // retrying can't help; the UI asks for the password
        }
        let msg = match r {
            Ok(()) => tr!("disconnected", "desconectado").to_string(),
            Err(e) => format!("{e:#}"),
        };
        set_state(&shared, &notify, State::Trouble(msg));
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn session(
    p: &WatchParams,
    keys: &KeyCell,
    dtx: &SyncSender<DecMsg>,
    cam_tx: &SyncSender<DecMsg>,
    player: &Option<Arc<Player>>,
    shared: &Arc<Shared>,
    notify: &Notify,
) -> Result<()> {
    let gpu = !p.swdec;
    let codecs = tokio::task::spawn_blocking(move || decode::caps().offer(gpu)).await?;
    let (ep, conn) = p.server.connect().await?;
    *shared.conn.lock().unwrap() = Some((ep, conn.clone()));
    let (mut s, mut r) = conn.open_bi().await?;
    write_msg(&mut s, &ClientMsg::Hello {
        v: PROTO_VERSION,
        room: p.nick.clone(),
        role: Role::Viewer,
        host_token: None,
        password: None,
        protected: false,
        viewer_nick: p.viewer_nick.clone(),
        codecs: Some(Codec::names(&codecs)),
        adapts: false,
        share: false,
        cam: true,
    })
    .await?;
    let pauses = match read_msg::<ServerMsg, _>(&mut r).await? {
        Some(ServerMsg::Welcome { pauses }) => pauses,
        Some(ServerMsg::Error { msg }) => bail!(crate::lang::refusal(msg)),
        other => bail!(trf!("unexpected answer: {other:?}", "resposta inesperada: {other:?}")),
    };
    let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel::<ClientMsg>();
    let control_out = async {
        let mut paused = shared.paused.subscribe();
        // Reconnected while the window is hidden: say so again.
        if *paused.borrow_and_update() {
            paused.mark_changed();
        }
        loop {
            let m = tokio::select! {
                Some(m) = ctl_rx.recv() => m,
                Ok(()) = paused.changed(), if pauses => ClientMsg::Video { on: !*paused.borrow_and_update() },
                else => break,
            };
            write_msg(&mut s, &m).await?;
        }
        std::future::pending::<()>().await;
        anyhow::Ok(())
    };
    let control = async {
        while let Some(m) = read_msg::<ServerMsg, _>(&mut r).await? {
            match m {
                ServerMsg::HostOnline { protected } => {
                    let pw = if protected { p.password.clone().filter(|s| !s.is_empty()) } else { None };
                    if protected && pw.is_none() {
                        set_state(shared, notify, State::NeedPassword);
                        return Ok(());
                    }
                    let nick = p.nick.clone();
                    let key = tokio::task::spawn_blocking(move || room_key(&nick, pw.as_deref())).await?;
                    keys.send_replace(Some(Arc::new(Sealer::new(&key, &p.nick))));
                    set_state(shared, notify, State::Live);
                }
                ServerMsg::HostOffline => set_state(shared, notify, State::Waiting),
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
            let (shared, notify, keys) = (shared.clone(), notify.clone(), keys.subscribe());
            match k[0] {
                // A new video stream also comes when the relay starts us over.
                KIND_VIDEO => {
                    let (dtx, ctl) = (dtx.clone(), ctl_tx.clone());
                    tokio::spawn(async move {
                        if let Err(e) = video_reader(u, keys, dtx, ctl, &shared).await {
                            if format!("{e:#}").contains("password") {
                                set_state(&shared, &notify, State::WrongPassword);
                            }
                        }
                    });
                }
                KIND_CAM => {
                    let ctx = cam_tx.clone();
                    tokio::spawn(async move {
                        let _ = cam_reader(u, keys, ctx, &shared).await;
                    });
                }
                KIND_AUDIO => {
                    if let Some(pl) = player.clone() {
                        tokio::spawn(audio_reader(u, keys, pl, shared));
                    } else {
                        // Sound off: still drain the stream, or the server sees it refused.
                        tokio::spawn(async move {
                            let mut u = u;
                            while let Ok(Some(_)) = read_record(&mut u).await {}
                        });
                    }
                }
                _ => {}
            }
        }
        #[allow(unreachable_code)]
        anyhow::Ok(())
    };
    let rtt_tick = async {
        loop {
            shared.rtt_ms.store(conn.rtt().as_millis() as u64, Relaxed);
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    tokio::select! {
        r = control => r,
        r = control_out => r,
        r = media => r,
        _ = rtt_tick => Ok(()),
        _ = wait_fatal(shared) => Ok(()),
    }
}

async fn wait_fatal(shared: &Shared) {
    loop {
        if matches!(shared.state(), State::NeedPassword | State::WrongPassword) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The current key, waiting for it if the host's status hasn't arrived yet.
async fn current_key(keys: &mut watch::Receiver<Option<Arc<Sealer>>>) -> Result<Arc<Sealer>> {
    let k = keys.wait_for(|k| k.is_some()).await?;
    Ok(k.clone().unwrap())
}

/// Tracks how late a record arrived. Returns true when the video has been
/// arriving late for a while and it's time to ask the relay to start over.
fn arrived(shared: &Shared, ts: u32, now: Instant) -> bool {
    let mut g = shared.timing.lock().unwrap();
    let t = match &mut *g {
        // A jump back means the host started over: start measuring again.
        Some(t) if ts.saturating_add(1000) >= t.last_ts => t,
        _ => {
            *g = Some(Timing {
                base_at: now,
                base_ts: ts,
                min_off: 0,
                last_ts: ts,
                late_since: None,
                asked: 0,
                asked_at: None,
            });
            shared.jitter_ms.store(0, Relaxed);
            return false;
        }
    };
    t.last_ts = ts;
    let off = now.duration_since(t.base_at).as_millis() as i64 - (ts as i64 - t.base_ts as i64);
    t.min_off = t.min_off.min(off);
    let late = (off - t.min_off).max(0) as u64;
    shared.jitter_ms.store(late, Relaxed);
    if late < LATE_MS {
        t.late_since = None;
        t.asked = 0;
        return false;
    }
    let since = *t.late_since.get_or_insert(now);
    // 3 s, then 6, 12… up to a minute when asking doesn't help.
    let wait = Duration::from_secs(3 << t.asked.saturating_sub(1).min(5));
    if now.duration_since(since) >= LATE_FOR && t.asked_at.is_none_or(|a| now.duration_since(a) >= wait) {
        t.asked_at = Some(now);
        t.asked += 1;
        t.late_since = None;
        return true;
    }
    false
}

/// How far behind a running decoder is, when that's more than `DECODER_BEHIND`:
/// the age of the oldest frame it was given and hasn't returned.
fn decoder_behind(shared: &Shared, now: Instant) -> Option<Duration> {
    if shared.from_decoder.load(Relaxed) == 0 {
        return None; // starting: only the queue's size limits it
    }
    let oldest = *shared.in_flight.lock().unwrap().front()?;
    Some(now.duration_since(oldest)).filter(|d| *d > DECODER_BEHIND)
}

async fn video_reader(
    mut u: quinn::RecvStream,
    mut keys: watch::Receiver<Option<Arc<Sealer>>>,
    dtx: SyncSender<DecMsg>,
    ctl: mpsc::UnboundedSender<ClientMsg>,
    shared: &Shared,
) -> Result<()> {
    let mut need_key = false;
    // Since when the decoder has been too far behind to give it more.
    let mut behind_since: Option<Instant> = None;
    while let Some(rec) = read_record(&mut u).await? {
        let now = Instant::now();
        shared.bytes.fetch_add(rec.len() as u64, Relaxed);
        // Nobody sees it. An older relay keeps sending; the setup is still needed.
        if *shared.paused.borrow() && rec.first().is_some_and(|f| f & F_CONFIG == 0) {
            continue;
        }
        let (flags, pt) = current_key(&mut keys).await?.open(&rec)?;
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
        if shared.resync.load(Relaxed) {
            if flags & F_KEY == 0 {
                continue;
            }
            shared.resync.store(false, Relaxed);
            need_key = false;
            behind_since = None;
            // A frame the decoder kept from before the pause isn't it being slow.
            shared.in_flight.lock().unwrap().iter_mut().for_each(|t| *t = now);
        }
        shared.diag.arrival(now, ts, rec.len());
        if arrived(shared, ts, now) {
            crate::diag!(
                shared.diag.tag(),
                "video {} ms late for over a second: asking the server to drop what it holds for us",
                shared.jitter_ms.load(Relaxed)
            );
            let _ = ctl.send(ClientMsg::Behind);
        }
        shared.diag.late_max.fetch_max(shared.jitter_ms.load(Relaxed), Relaxed);
        let key = flags & F_KEY != 0;
        if need_key && !key {
            shared.skipped.fetch_add(1, Relaxed);
            shared.diag.lost("", false);
            continue;
        }
        if let Some(behind) = decoder_behind(shared, now) {
            let since = *behind_since.get_or_insert(now);
            if now.duration_since(since) < STALE_IN_FLIGHT {
                shared.diag.lost(&format!("the decoder is {} ms behind", behind.as_millis()), true);
                need_key = true;
                shared.skipped.fetch_add(1, Relaxed);
                continue;
            }
            // Behind for this long with nothing new given to it: what we think
            // it holds are frames it threw away (bad data), not real work.
            crate::diag!(shared.diag.tag(), "forgetting frames the decoder never returned");
            shared.in_flight.lock().unwrap().clear();
            if !key {
                need_key = true;
                continue;
            }
        }
        behind_since = None;
        match dtx.try_send(DecMsg::Frame { key, ts, body, received_at: now }) {
            Ok(()) => {
                if need_key {
                    shared.diag.resumed();
                }
                need_key = false
            }
            Err(TrySendError::Full(_)) => {
                need_key = true;
                shared.skipped.fetch_add(1, Relaxed);
                shared.diag.lost(
                    &format!("the decoder is behind ({DECODE_QUEUE} frames waiting for it)"),
                    true,
                );
            }
            Err(TrySendError::Disconnected(_)) => bail!("decoder stopped"),
        }
    }
    Ok(())
}

async fn audio_reader(
    mut u: quinn::RecvStream,
    mut keys: watch::Receiver<Option<Arc<Sealer>>>,
    player: Arc<Player>,
    shared: Arc<Shared>,
) {
    let Ok(mut dec) = crate::audio::OpusDecoder::new() else { return };
    while let Ok(Some(rec)) = read_record(&mut u).await {
        shared.bytes.fetch_add(rec.len() as u64, Relaxed);
        let Ok(k) = current_key(&mut keys).await else { break };
        let Ok((flags, pt)) = k.open(&rec) else { continue };
        if flags & F_OPUS != 0 {
            if pt.len() < 5 {
                continue;
            }
            if let Ok(pcm) = dec.decode(&pt[4..]) {
                player.push(crate::audio::OPUS_RATE, pcm);
            }
            continue;
        }
        if pt.len() < 8 {
            continue;
        }
        let rate = u32::from_be_bytes(pt[4..8].try_into().unwrap());
        let pcm: Vec<i16> = pt[8..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        player.push(rate, &pcm);
    }
}

/// Camera frames waiting for its decoder (a second at 30 fps).
const CAM_QUEUE: usize = 30;

/// Reads the host's camera stream and hands it to the camera's decoder. A
/// frame that doesn't fit is dropped with the rest up to the next keyframe.
async fn cam_reader(
    mut u: quinn::RecvStream,
    mut keys: watch::Receiver<Option<Arc<Sealer>>>,
    tx: SyncSender<DecMsg>,
    shared: &Shared,
) -> Result<()> {
    let mut need_key = false;
    while let Some(rec) = read_record(&mut u).await? {
        shared.bytes.fetch_add(rec.len() as u64, Relaxed);
        if *shared.paused.borrow() && rec.first().is_some_and(|f| f & F_CONFIG == 0) {
            need_key = true;
            continue;
        }
        let Ok((flags, pt)) = current_key(&mut keys).await?.open(&rec) else { continue };
        if pt.len() < 4 {
            continue;
        }
        let ts = u32::from_be_bytes(pt[..4].try_into().unwrap());
        let body = pt[4..].to_vec();
        if flags & F_CONFIG != 0 {
            tokio::task::block_in_place(|| tx.send(DecMsg::Config(body)))?;
            continue;
        }
        let key = flags & F_KEY != 0;
        if need_key && !key {
            continue;
        }
        match tx.try_send(DecMsg::Frame { key, ts, body, received_at: Instant::now() }) {
            Ok(()) => need_key = false,
            Err(TrySendError::Full(_)) => need_key = true,
            Err(TrySendError::Disconnected(_)) => bail!("camera decoder stopped"),
        }
    }
    Ok(())
}

/// Decodes the camera on the CPU (the picture is small) in its own ffmpeg.
fn cam_decode_loop(rx: Receiver<DecMsg>, shared: Arc<Shared>, notify: Notify, holder: Arc<Mutex<Option<Child>>>) {
    let mut config: Option<Vec<u8>> = None;
    let mut stdin: Option<ChildStdin> = None;
    let mut waiting_key = true;
    // Starts in a row that died before a picture: then stop trying.
    let mut dead_starts = 0;
    let stop = |stdin: &mut Option<ChildStdin>| {
        *stdin = None;
        if let Some(mut c) = holder.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    };
    for msg in rx {
        match msg {
            DecMsg::Config(c) => {
                if config.as_ref() != Some(&c) {
                    stop(&mut stdin);
                    config = Some(c);
                    waiting_key = true;
                    dead_starts = 0;
                }
            }
            DecMsg::Frame { key, ts, body, .. } => {
                if waiting_key && !key {
                    continue;
                }
                if stdin.is_none() {
                    let Some(c) = config.as_ref().filter(|_| key && dead_starts < 5) else { continue };
                    let Some((codec, _)) = flv::video_packet(c) else { continue };
                    match start_cam_decoder(codec, shared.clone(), notify.clone()) {
                        Ok((child, mut si)) => {
                            let ok = si.write_all(flv::HEADER_VIDEO_ONLY).is_ok()
                                && flv::write_tag(&mut si, flv::TAG_VIDEO, 0, c).is_ok();
                            *holder.lock().unwrap() = Some(child);
                            if ok {
                                stdin = Some(si);
                            }
                            crate::diag!(shared.diag.tag(), "camera decoder started: {}", codec.label());
                        }
                        Err(e) => {
                            crate::diag!(shared.diag.tag(), "camera decoder: {e:#}");
                            dead_starts += 1;
                            continue;
                        }
                    }
                }
                let Some(si) = stdin.as_mut() else { continue };
                waiting_key = false;
                if flv::write_tag(si, flv::TAG_VIDEO, ts, &body).and_then(|_| si.flush()).is_err() {
                    crate::diag!(shared.diag.tag(), "camera decoder stopped");
                    if !shared.cam_live() {
                        dead_starts += 1;
                    }
                    stop(&mut stdin);
                    waiting_key = true;
                }
            }
        }
    }
    stop(&mut stdin);
}

fn start_cam_decoder(codec: Codec, shared: Arc<Shared>, notify: Notify) -> Result<(Child, ChildStdin)> {
    let mut args = decode::decoder_args(codec, Method::Cpu);
    // One thread, one frame in and one out: no frames held back.
    if let Some(i) = args.iter().position(|a| a == "-threads") {
        args[i + 1] = "1".into();
        args.splice(i..i, ["-flags".to_string(), "low_delay".to_string()]);
    }
    let mut child = ffmpeg()
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!(trf!("starting ffmpeg: {e}", "iniciando o ffmpeg: {e}")))?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let mut r = BufReader::with_capacity(1 << 20, stdout);
        let Ok(Some((w, h, full))) = decode::read_y4m_header(&mut r) else { return };
        let mut yuv = vec![0u8; w * h + 2 * w.div_ceil(2) * h.div_ceil(2)];
        let colors = Colors::new(full, false);
        while let Ok(true) = decode::read_y4m_frame(&mut r, &mut yuv) {
            let (ow, oh, bgra) = decode::to_bgra(&yuv, w, h, 1, colors);
            let frame = Frame { w: ow as u32, h: oh as u32, bgra, source: (w as u32, h as u32), received_at: None };
            *shared.cam.lock().unwrap() = Some(frame);
            *shared.cam_at.lock().unwrap() = Some(Instant::now());
            notify(Event::Cam);
        }
    });
    Ok((child, stdin))
}

/// The decoder for the stream's current codec, and the ways left to try.
struct Decoding {
    codec: Codec,
    /// Best first; the first is in use. A way that fails twice without a
    /// single frame is dropped for the next (in the end, the CPU).
    methods: Vec<Method>,
    failures: u32,
}

/// Feeds the decoder; (re)starts it when the stream configuration changes.
fn decode_loop(
    rx: Receiver<DecMsg>,
    shared: Arc<Shared>,
    notify: Notify,
    holder: Arc<Mutex<Option<Child>>>,
    gpu: bool,
    bt601: bool,
) {
    let mut config: Option<Vec<u8>> = None;
    let mut decoding: Option<Decoding> = None;
    let mut stdin: Option<ChildStdin> = None;
    let mut waiting_key = true;
    let restart = |cfg: &[u8], d: &Option<Decoding>, stdin: &mut Option<ChildStdin>| {
        *stdin = None;
        shared.in_flight.lock().unwrap().clear();
        if let Some(mut c) = holder.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let Some(d) = d else { return };
        let Some(&method) = d.methods.first() else {
            *shared.decoder.lock().unwrap() = None;
            set_problem(
                &shared,
                &notify,
                Some(trf!(
                    "This stream is {}, which this computer can't decode. Updating ffmpeg may help.",
                    "Esta transmissão é {}, que este computador não consegue decodificar. Atualizar o ffmpeg pode \
                     ajudar.",
                    d.codec.label()
                )),
            );
            return;
        };
        shared.from_decoder.store(0, Relaxed);
        match start_decoder(d.codec, method, bt601, shared.clone(), notify.clone()) {
            Ok((child, mut si)) => {
                let ok = si.write_all(flv::HEADER_VIDEO_ONLY).is_ok()
                    && flv::write_tag(&mut si, flv::TAG_VIDEO, 0, cfg).is_ok();
                *holder.lock().unwrap() = Some(child);
                if ok {
                    *stdin = Some(si);
                }
                *shared.decoder.lock().unwrap() = Some(format!("{} · {}", d.codec.label(), method.label()));
                crate::diag!(shared.diag.tag(), "decoder started: {} · {}", d.codec.label(), method.label());
                set_problem(&shared, &notify, None);
            }
            Err(e) => set_problem(&shared, &notify, Some(trf!("decoder: {e:#}", "decodificador: {e:#}"))),
        }
    };
    for msg in rx {
        match msg {
            DecMsg::Config(c) => {
                if config.as_ref() != Some(&c) || stdin.is_none() {
                    let codec = flv::video_packet(&c).map(|(codec, _)| codec);
                    if codec != decoding.as_ref().map(|d| d.codec) {
                        decoding = codec.map(|codec| Decoding {
                            codec,
                            methods: decode::caps().methods(codec, gpu),
                            failures: 0,
                        });
                    }
                    restart(&c, &decoding, &mut stdin);
                    config = Some(c);
                    waiting_key = true;
                }
            }
            DecMsg::Frame { key, ts, body, received_at } => {
                if waiting_key && !key {
                    shared.diag.lost("the decoder (re)started and needs one", false);
                    continue;
                }
                if waiting_key {
                    shared.diag.resumed();
                }
                if stdin.is_none() {
                    match &config {
                        Some(c) if key => restart(c, &decoding, &mut stdin),
                        _ => continue,
                    }
                }
                let Some(si) = stdin.as_mut() else { continue };
                waiting_key = false;
                {
                    let mut q = shared.in_flight.lock().unwrap();
                    if q.len() >= DECODE_QUEUE + 8 {
                        q.pop_front();
                    }
                    q.push_back(received_at);
                }
                let t = Instant::now();
                let wrote = flv::write_tag(si, flv::TAG_VIDEO, ts, &body).and_then(|_| si.flush());
                shared.diag.fed.fetch_add(1, Relaxed);
                shared.diag.feed.add(t.elapsed());
                if wrote.is_err() {
                    crate::diag!(
                        shared.diag.tag(),
                        "decoder stopped ({} frames out of it)",
                        shared.from_decoder.load(Relaxed)
                    );
                    // The decoder stopped. If it never gave a frame, this way
                    // of decoding doesn't work here: after twice, use the next.
                    stdin = None;
                    waiting_key = true;
                    if let Some(d) = &mut decoding {
                        if shared.from_decoder.load(Relaxed) == 0 {
                            d.failures += 1;
                            if d.failures >= 2 && d.methods.len() > 1 {
                                eprintln!("decoding on the {} failed; trying the next way", d.methods[0].label());
                                d.methods.remove(0);
                                d.failures = 0;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn start_decoder(
    codec: Codec,
    method: Method,
    bt601: bool,
    shared: Arc<Shared>,
    notify: Notify,
) -> Result<(Child, ChildStdin)> {
    let args = decode::decoder_args(codec, method);
    if std::env::var_os("SHOULDER_DEBUG").is_some() {
        eprintln!("ffmpeg {}", args.join(" "));
    }
    let mut child = ffmpeg()
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| anyhow::anyhow!(trf!("starting ffmpeg: {e}", "iniciando o ffmpeg: {e}")))?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        if let Err(e) = read_frames(stdout, bt601, &shared, &notify) {
            eprintln!("decoder output: {e:#}");
        }
    });
    Ok((child, stdin))
}

/// Turns the decoder's frames into pictures for the window.
fn read_frames(out: impl std::io::Read, bt601: bool, shared: &Shared, notify: &Notify) -> Result<()> {
    let mut r = BufReader::with_capacity(4 << 20, out);
    let Some((w, h, full)) = decode::read_y4m_header(&mut r)? else {
        return Ok(());
    };
    let mut yuv = vec![0u8; w * h + 2 * w.div_ceil(2) * h.div_ceil(2)];
    let colors = Colors::new(full, bt601);
    while decode::read_y4m_frame(&mut r, &mut yuv)? {
        shared.from_decoder.fetch_add(1, Relaxed);
        let (vw, vh) = shared.view_size();
        let k = decode::shrink_factor(w, h, vw, vh);
        let received_at = shared.in_flight.lock().unwrap().pop_front();
        if let Some(t) = received_at {
            shared.diag.decode.add(t.elapsed());
        }
        shared.diag.out.fetch_add(1, Relaxed);
        let t = Instant::now();
        let (ow, oh, bgra) = decode::to_bgra(&yuv, w, h, k, colors);
        shared.diag.convert.add(t.elapsed());
        let frame = Frame {
            w: ow as u32,
            h: oh as u32,
            bgra,
            source: (w as u32, h as u32),
            received_at,
        };
        if shared.frame.lock().unwrap().replace(frame).is_some() {
            shared.skipped.fetch_add(1, Relaxed);
            shared.diag.replaced.fetch_add(1, Relaxed);
        }
        shared.decoded.fetch_add(1, Relaxed);
        notify(Event::Frame);
    }
    Ok(())
}

/// `shoulder watch --headless`: no window, prints statistics (for testing).
pub fn run_headless(p: WatchParams) -> Result<()> {
    let w = Watch::start(p, Arc::new(|_| {}))?;
    loop {
        std::thread::sleep(Duration::from_secs(2));
        if let Some(_f) = w.shared.take_frame() {}
        let cam = w.shared.take_cam().map(|f| format!(" | camera {}x{}", f.w, f.h)).filter(|_| w.shared.cam_live());
        let d = w.shared.decoded.swap(0, Relaxed);
        let b = w.shared.bytes.swap(0, Relaxed);
        println!(
            "{:?} | {} | {:.0} fps decoded, {:.1} Mbps, {} skipped, {} ms late{}{}",
            w.shared.state(),
            w.shared.decoder().unwrap_or_else(|| "no decoder yet".into()),
            d as f64 / 2.0,
            b as f64 * 8.0 / 2.0 / 1e6,
            w.shared.skipped.swap(0, Relaxed),
            w.shared.jitter_ms.load(Relaxed),
            w.shared.problem().map(|p| format!(" | {p}")).unwrap_or_default(),
            cam.unwrap_or_default(),
        );
        if matches!(w.shared.state(), State::NeedPassword | State::WrongPassword) {
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lateness_triggers_once_then_backs_off() {
        let shared = Shared::default();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert!(!arrived(&shared, 0, at(0)));
        // On time for a second.
        for i in 1..60 {
            assert!(!arrived(&shared, i * 16, at(i as u64 * 16)));
        }
        // Then everything comes 600 ms late.
        let mut asks = Vec::new();
        for i in 60..900u32 {
            if arrived(&shared, i * 16, at(i as u64 * 16 + 600)) {
                asks.push(i as u64 * 16);
            }
        }
        // Once after a second of lateness, again 3 s later, then after 6 s.
        assert_eq!(asks.len(), 3, "{asks:?}");
        assert!(asks[1] - asks[0] >= 3000 && asks[2] - asks[1] >= 6000, "{asks:?}");
        assert!(shared.jitter_ms.load(Relaxed) >= 590);
    }
}
