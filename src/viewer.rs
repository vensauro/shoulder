//! Watching: receive, decrypt, decode. The window lives in `ui`.
//!
//! Network runs on its own tokio runtime, decoding in an ffmpeg child fed from
//! a plain thread. Each stage only keeps the newest data: a decoded frame that
//! hasn't been drawn yet is replaced by the next one, and a decoder that falls
//! behind skips to the next keyframe.

use crate::audio::Player;
use crate::capture::{check_ffmpeg, ffmpeg_bin};
use crate::config::Server;
use crate::crypto::{room_key, Sealer};
use crate::flv;
use crate::proto::*;
use anyhow::{bail, Result};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

#[derive(Clone, Debug)]
pub struct WatchParams {
    pub server: Server,
    pub nick: String,
    pub viewer_nick: Option<String>,
    pub password: Option<String>,
    pub hwdec: bool,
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
    pub received_at: Option<Instant>,
}

#[derive(Default)]
pub struct Shared {
    frame: Mutex<Option<Frame>>,
    state: Mutex<Option<State>>,
    in_flight: Mutex<VecDeque<Instant>>,
    pub decoded: AtomicU64,
    pub bytes: AtomicU64,
    pub skipped: AtomicU64,
    pub rtt_ms: AtomicU64,
    pub jitter_ms: AtomicU64,
}

impl Shared {
    pub fn take_frame(&self) -> Option<Frame> {
        self.frame.lock().unwrap().take()
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone().unwrap_or(State::Connecting)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Frame,
    State,
}

pub type Notify = Arc<dyn Fn(Event) + Send + Sync>;

/// A running watch session. Dropping it stops everything.
pub struct Watch {
    pub shared: Arc<Shared>,
    rt: Option<tokio::runtime::Runtime>,
    decoder: Arc<Mutex<Option<Child>>>,
    player: Option<Arc<Player>>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
        if let Some(mut c) = self.decoder.lock().unwrap().take() {
            let _ = c.kill();
        }
    }
}

enum DecMsg {
    Config(Vec<u8>),
    Frame { key: bool, ts: u32, body: Vec<u8>, received_at: Instant },
}

impl Watch {
    pub fn start(p: WatchParams, notify: Notify) -> Result<Watch> {
        check_ffmpeg()?;
        let shared = Arc::new(Shared::default());
        let decoder: Arc<Mutex<Option<Child>>> = Arc::default();
        let (dtx, drx) = sync_channel::<DecMsg>(32);
        {
            let (shared, notify, decoder) = (shared.clone(), notify.clone(), decoder.clone());
            let (hw, bt601) = (p.hwdec, p.bt601);
            std::thread::spawn(move || decode_loop(drx, shared, notify, decoder, hw, bt601));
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
        rt.spawn(net_loop(p, dtx, player.clone(), shared.clone(), notify));
        Ok(Watch { shared, rt: Some(rt), decoder, player })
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
        *g = Some(s);
        drop(g);
        notify(Event::State);
    }
}

/// Holds the room key once we know whether the host uses a password.
type KeyCell = watch::Sender<Option<Arc<Sealer>>>;

async fn net_loop(
    p: WatchParams,
    dtx: SyncSender<DecMsg>,
    player: Option<Arc<Player>>,
    shared: Arc<Shared>,
    notify: Notify,
) {
    let (keys, _) = watch::channel::<Option<Arc<Sealer>>>(None);
    loop {
        set_state(&shared, &notify, State::Connecting);
        let r = session(&p, &keys, &dtx, &player, &shared, &notify).await;
        if matches!(shared.state(), State::NeedPassword | State::WrongPassword) {
            return; // retrying can't help; the UI asks for the password
        }
        let msg = match r {
            Ok(()) => "disconnected".to_string(),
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
    player: &Option<Arc<Player>>,
    shared: &Arc<Shared>,
    notify: &Notify,
) -> Result<()> {
    let (_ep, conn) = p.server.connect().await?;
    let (mut s, mut r) = conn.open_bi().await?;
    write_msg(&mut s, &ClientMsg::Hello {
        v: PROTO_VERSION,
        room: p.nick.clone(),
        role: Role::Viewer,
        host_token: None,
        password: None,
        protected: false,
        viewer_nick: p.viewer_nick.clone(),
    })
    .await?;
    match read_msg::<ServerMsg>(&mut r).await? {
        Some(ServerMsg::Welcome) => {}
        Some(ServerMsg::Error { msg }) => bail!("{msg}"),
        other => bail!("unexpected answer: {other:?}"),
    }
    let control = async {
        while let Some(m) = read_msg::<ServerMsg>(&mut r).await? {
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
                KIND_VIDEO => {
                    let dtx = dtx.clone();
                    tokio::spawn(async move {
                        if let Err(e) = video_reader(u, keys, dtx, &shared).await {
                            if format!("{e:#}").contains("password") {
                                set_state(&shared, &notify, State::WrongPassword);
                            }
                        }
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

async fn video_reader(
    mut u: quinn::RecvStream,
    mut keys: watch::Receiver<Option<Arc<Sealer>>>,
    dtx: SyncSender<DecMsg>,
    shared: &Shared,
) -> Result<()> {
    let mut need_key = false;
    let mut timing: Option<(Instant, u32, i64, u32)> = None;
    while let Some(rec) = read_record(&mut u).await? {
        let now = Instant::now();
        shared.bytes.fetch_add(rec.len() as u64, Relaxed);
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
        match &mut timing {
            Some((base_at, base_ts, min_off, last_ts)) if ts.saturating_add(1000) >= *last_ts => {
                *last_ts = ts;
                let off = now.duration_since(*base_at).as_millis() as i64 - (ts as i64 - *base_ts as i64);
                if off < *min_off {
                    *min_off = off;
                }
                shared.jitter_ms.store((off - *min_off).max(0) as u64, Relaxed);
            }
            _ => {
                timing = Some((now, ts, 0, ts));
                shared.jitter_ms.store(0, Relaxed);
            }
        }
        let key = flags & F_KEY != 0;
        if need_key && !key {
            shared.skipped.fetch_add(1, Relaxed);
            continue;
        }
        match dtx.try_send(DecMsg::Frame { key, ts, body, received_at: now }) {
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

/// Feeds the decoder; (re)starts it when the stream configuration changes.
fn decode_loop(
    rx: Receiver<DecMsg>,
    shared: Arc<Shared>,
    notify: Notify,
    holder: Arc<Mutex<Option<Child>>>,
    hwdec: bool,
    bt601: bool,
) {
    let mut config: Option<Vec<u8>> = None;
    let mut stdin: Option<ChildStdin> = None;
    let mut waiting_key = true;
    let restart = |cfg: &[u8], stdin: &mut Option<ChildStdin>| {
        *stdin = None;
        shared.in_flight.lock().unwrap().clear();
        if let Some(mut c) = holder.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        match start_decoder(hwdec, bt601, shared.clone(), notify.clone()) {
            Ok((child, mut si)) => {
                let ok = si.write_all(flv::HEADER_VIDEO_ONLY).is_ok()
                    && flv::write_tag(&mut si, flv::TAG_VIDEO, 0, cfg).is_ok();
                *holder.lock().unwrap() = Some(child);
                if ok {
                    *stdin = Some(si);
                }
            }
            Err(e) => set_state(&shared, &notify, State::Trouble(format!("decoder: {e:#}"))),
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
            DecMsg::Frame { key, ts, body, received_at } => {
                if waiting_key && !key {
                    continue;
                }
                if stdin.is_none() {
                    match &config {
                        Some(c) if key => restart(c, &mut stdin),
                        _ => continue,
                    }
                }
                let Some(si) = stdin.as_mut() else { continue };
                waiting_key = false;
                {
                    let mut q = shared.in_flight.lock().unwrap();
                    if q.len() >= 32 {
                        q.pop_front();
                    }
                    q.push_back(received_at);
                }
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

fn start_decoder(
    hwdec: bool,
    bt601: bool,
    shared: Arc<Shared>,
    notify: Notify,
) -> Result<(Child, ChildStdin)> {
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
    let mut cmd = Command::new(ffmpeg_bin());
    cmd.args(&a).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashing up
    }
    let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("starting ffmpeg: {e}"))?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        if let Err(e) = read_y4m(stdout, bt601, &shared, &notify) {
            eprintln!("decoder output: {e:#}");
        }
    });
    Ok((child, stdin))
}

fn read_y4m(out: impl Read, bt601: bool, shared: &Shared, notify: &Notify) -> Result<()> {
    let mut r = BufReader::with_capacity(4 << 20, out);
    let mut line = Vec::new();
    if r.read_until(b'\n', &mut line)? == 0 {
        return Ok(());
    }
    let hdr = String::from_utf8_lossy(&line).to_string();
    if !hdr.starts_with("YUV4MPEG2") {
        bail!("decoder sent an unexpected header");
    }
    let (mut w, mut h, mut full) = (0usize, 0usize, false);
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
    let (cw, ch) = ((w + 1) / 2, (h + 1) / 2);
    let mut yuv = vec![0u8; w * h + 2 * cw * ch];
    let m = Matrix::new(full, bt601);
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if !line.starts_with(b"FRAME") {
            bail!("decoder output out of sync");
        }
        match r.read_exact(&mut yuv) {
            Ok(()) => {}
            // The decoder was stopped (restart or exit) in the middle of a frame.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        let mut bgra = vec![0u8; w * h * 4];
        yuv420_to_bgra(&yuv, w, h, &m, &mut bgra);
        let received_at = shared.in_flight.lock().unwrap().pop_front();
        if shared
            .frame
            .lock()
            .unwrap()
            .replace(Frame { w: w as u32, h: h as u32, bgra, received_at })
            .is_some()
        {
            shared.skipped.fetch_add(1, Relaxed);
        }
        shared.decoded.fetch_add(1, Relaxed);
        notify(Event::Frame);
    }
}

/// YUV to RGB coefficients in 10-bit fixed point.
struct Matrix {
    y_off: i32,
    cy: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Matrix {
    fn new(full: bool, bt601: bool) -> Self {
        let (rv, gu, gv, bu) = if bt601 {
            (1.402, 0.344136, 0.714136, 1.772)
        } else {
            (1.5748, 0.187324, 0.468124, 1.8556)
        };
        let (ys, cs) = if full { (1.0, 1.0) } else { (255.0 / 219.0, 255.0 / 224.0) };
        let q = |x: f64| (x * 1024.0).round() as i32;
        Matrix {
            y_off: if full { 0 } else { 16 },
            cy: q(ys),
            rv: q(rv * cs),
            gu: q(gu * cs),
            gv: q(gv * cs),
            bu: q(bu * cs),
        }
    }
}

/// Converts on all cores; about a millisecond for 1080p.
fn yuv420_to_bgra(yuv: &[u8], w: usize, h: usize, m: &Matrix, out: &mut [u8]) {
    let (cw, ch) = ((w + 1) / 2, (h + 1) / 2);
    let (yp, rest) = yuv.split_at(w * h);
    let (up, vp) = rest.split_at(cw * ch);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    // Chunks of an even number of rows so chroma rows aren't split.
    let rows_per = ((h + threads - 1) / threads + 1) & !1;
    std::thread::scope(|s| {
        for (i, chunk) in out.chunks_mut(rows_per * w * 4).enumerate() {
            s.spawn(move || {
                let y0 = i * rows_per;
                for (dy, row) in chunk.chunks_mut(w * 4).enumerate() {
                    let y = y0 + dy;
                    let yr = &yp[y * w..y * w + w];
                    let ur = &up[(y / 2) * cw..(y / 2) * cw + cw];
                    let vr = &vp[(y / 2) * cw..(y / 2) * cw + cw];
                    for x in 0..w {
                        let c = (yr[x] as i32 - m.y_off) * m.cy;
                        let u = ur[x / 2] as i32 - 128;
                        let v = vr[x / 2] as i32 - 128;
                        let px = &mut row[x * 4..x * 4 + 4];
                        px[0] = ((c + m.bu * u + 512) >> 10).clamp(0, 255) as u8;
                        px[1] = ((c - m.gu * u - m.gv * v + 512) >> 10).clamp(0, 255) as u8;
                        px[2] = ((c + m.rv * v + 512) >> 10).clamp(0, 255) as u8;
                        px[3] = 255;
                    }
                }
            });
        }
    });
}

/// `shoulder watch --headless`: no window, prints statistics (for testing).
pub fn run_headless(p: WatchParams) -> Result<()> {
    let w = Watch::start(p, Arc::new(|_| {}))?;
    loop {
        std::thread::sleep(Duration::from_secs(2));
        if let Some(_f) = w.shared.take_frame() {}
        let d = w.shared.decoded.swap(0, Relaxed);
        let b = w.shared.bytes.swap(0, Relaxed);
        println!(
            "{:?} | {:.0} fps decoded, {:.1} Mbps, {} skipped",
            w.shared.state(),
            d as f64 / 2.0,
            b as f64 * 8.0 / 2.0 / 1e6,
            w.shared.skipped.swap(0, Relaxed)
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
    fn colors() {
        // 2x2 limited-range BT.709 pure red: Y=63, U=102, V=240.
        let yuv = [63, 63, 63, 63, 102, 240];
        let mut out = [0u8; 16];
        yuv420_to_bgra(&yuv, 2, 2, &Matrix::new(false, false), &mut out);
        let (b, g, r) = (out[0], out[1], out[2]);
        assert!(r > 250 && g < 5 && b < 5, "got r{r} g{g} b{b}");
    }
}
