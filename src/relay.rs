//! The relay: receives one encrypted copy from the host and fans it out.
//!
//! Each viewer has small bounded queues. When a viewer can't keep up, its
//! video queue fills (or what is queued gets too old) and the relay drops that
//! viewer's frames until the next keyframe: the other viewers and the host
//! never slow down, and nobody accumulates seconds of delay. A viewer that
//! still sees its video arrive late (data waiting in network buffers on the
//! way) says so, and the relay throws its stream away and starts a fresh one.

use crate::conn::{Conn, RecvStream, SendStream};
use crate::proto::*;
use crate::tls;
use anyhow::{bail, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use clap::Args;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};

type Rec = Arc<Vec<u8>>;

const VIDEO_QUEUE: usize = 24;
const AUDIO_QUEUE: usize = 64;
/// Camera frames (30 fps): half a second.
const CAM_QUEUE: usize = 16;
/// A video frame that waited this long for a slow viewer is dropped, with the
/// frames after it up to the next keyframe.
const MAX_AGE: Duration = Duration::from_millis(300);
/// A viewer can ask for a fresh stream at most this often.
const BEHIND_EVERY: Duration = Duration::from_secs(3);
/// The host hears that a viewer struggles at most this often per viewer.
const TELL_HOST_EVERY: Duration = Duration::from_secs(2);

#[derive(Args, Debug)]
pub struct ServeArgs {
    /// UDP address to listen on
    #[arg(long, env = "SHOULDER_LISTEN", default_value = "0.0.0.0:4433")]
    pub listen: SocketAddr,
    /// Address people use to reach this server (domain or IP, optional :port), for the printed link
    #[arg(long, env = "SHOULDER_PUBLIC")]
    pub public: Option<String>,
    /// Password hosts need to create rooms (strongly recommended on a public server)
    #[arg(long, env = "SHOULDER_PASSWORD")]
    pub password: Option<String>,
    /// Folder for the server certificate (keeps the link fingerprint stable)
    #[arg(long)]
    pub data: Option<PathBuf>,
    /// The domain browsers reach this server by, with a real certificate for
    /// it in --acme-json. Share links then point there and don't expire.
    #[arg(long, env = "SHOULDER_DOMAIN")]
    pub domain: Option<String>,
    /// A Traefik acme.json holding a Let's Encrypt certificate for --domain
    /// (on Dokploy, its Traefik's, mounted read-only)
    #[arg(long, env = "SHOULDER_ACME_JSON")]
    pub acme_json: Option<PathBuf>,
    /// Where the browser viewer page is, for share links. Default with
    /// --domain: https://<domain>/
    #[arg(long, env = "SHOULDER_PAGE")]
    pub page: Option<String>,
}

pub async fn serve(mut a: ServeArgs) -> Result<()> {
    // An empty SHOULDER_PASSWORD (a blank env var) means no password, not the password "".
    a.password = a.password.filter(|p| !p.trim().is_empty());
    let dir = a.data.unwrap_or_else(|| tls::data_dir().join("server"));
    let id = tls::load_or_create(&dir)?;
    a.domain = a.domain.filter(|d| !d.trim().is_empty());
    let trusted = match (&a.domain, a.acme_json.clone().filter(|p| !p.as_os_str().is_empty())) {
        (Some(d), Some(p)) => Some(tls::AcmeCert::new(p, d.clone())),
        (Some(d), None) => {
            eprintln!("warning: --domain {d} without --acme-json: browsers get short-lived certificates");
            None
        }
        (None, _) => None,
    };
    let web = tls::WebCerts::new(dir.join("web"), trusted);
    let ep = tls::server_endpoint(&id, web.clone(), a.listen)?;
    let page = a
        .page
        .filter(|p| !p.trim().is_empty())
        .or_else(|| a.domain.as_ref().map(|d| format!("https://{d}/")));
    let port = a.listen.port();
    let public = a
        .public
        .map(|p| crate::link::with_port(&p, port))
        .unwrap_or_else(|| {
            let ip = tls::lan_ip().map(|i| i.to_string()).unwrap_or("YOUR-SERVER".into());
            format!("{ip}:{port}")
        });
    let server_link = crate::link::Link::server(&public, &id.fp);
    println!("shoulder relay listening on UDP {}", a.listen);
    println!(
        "\nServer address (type it once in the shoulder app): {public}\n\nHost with:\n\n  shoulder host --nick <your-nick> --server \"{server_link}\"{}\n",
        if a.password.is_some() { " --server-password <password>" } else { "" }
    );
    if a.password.is_none() {
        eprintln!("warning: no --password, so anyone who can reach this server can create rooms");
    }
    println!("Browsers can watch too, from share links (WebTransport on the same UDP port).\n");
    let relay = Relay::new(a.password, None, Some(web));
    *relay.page.lock().unwrap() = page;
    tokio::select! {
        _ = relay.run(ep) => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}

pub struct Relay {
    rooms: Mutex<HashMap<String, Arc<Mutex<Room>>>>,
    password: Option<String>,
    /// Set when the relay runs inside `shoulder host`: only that room exists.
    only_room: Option<String>,
    next_id: AtomicU64,
    /// The certificates browsers meet, for hosts' share links.
    web: Option<Arc<tls::WebCerts>>,
    /// Where the browser viewer page is, when this server says.
    page: Mutex<Option<String>>,
}

#[derive(Default)]
struct Room {
    token_hash: Option<[u8; 32]>,
    host: Option<HostSlot>,
    viewers: HashMap<u64, ViewerSlot>,
    /// Latest codec config, sent to each viewer before its first keyframe.
    config: Option<Rec>,
    /// The same for the camera.
    cam_config: Option<Rec>,
    protected: bool,
}

struct HostSlot {
    id: u64,
    ctrl: mpsc::UnboundedSender<ServerMsg>,
    conn: Conn,
    /// Understands [`ServerMsg::Struggling`].
    adapts: bool,
}

struct ViewerSlot {
    nick: String,
    /// What it can decode (codec names).
    codecs: Vec<String>,
    /// Video records with the time they arrived here.
    video: mpsc::Sender<(Instant, Rec)>,
    audio: mpsc::Sender<Rec>,
    /// Camera records, for viewers that show it.
    cam: Option<mpsc::Sender<(Instant, Rec)>>,
    cam_need_key: bool,
    ctrl: mpsc::UnboundedSender<ServerMsg>,
    need_key: bool,
    /// It asked for no video or camera for now ([`ClientMsg::Video`]).
    paused: Arc<AtomicBool>,
    /// What got through to it lately, kbit/s (0: not known yet).
    kbps: Arc<AtomicU64>,
    /// When the host was last told this viewer is struggling.
    told_host: Option<Instant>,
}

impl Room {
    fn broadcast(&self, m: ServerMsg) {
        for v in self.viewers.values() {
            let _ = v.ctrl.send(m.clone());
        }
    }

    fn tell_host_viewers(&self, joined: Option<String>, left: Option<String>) {
        if let Some(h) = &self.host {
            let _ = h.ctrl.send(ServerMsg::Viewers {
                n: self.viewers.len(),
                joined,
                left,
                codecs: Some(self.common_codecs()),
            });
        }
    }

    /// The relay is skipping video for viewer `id`: tells the host, so it can
    /// lower the bitrate (if it knows how, and not too often).
    fn struggling(&mut self, id: u64) {
        let Some(h) = self.host.as_ref().filter(|h| h.adapts) else { return };
        let Some(v) = self.viewers.get_mut(&id) else { return };
        if v.told_host.is_some_and(|t| t.elapsed() < TELL_HOST_EVERY) {
            return;
        }
        v.told_host = Some(Instant::now());
        let kbps = v.kbps.load(Ordering::Relaxed);
        crate::diag!(
            "relay",
            "telling the host {} struggles ({})",
            v.nick,
            if kbps > 0 { format!("about {kbps} kbit/s get through") } else { "rate not known yet".into() }
        );
        let _ = h.ctrl.send(ServerMsg::Struggling {
            nick: v.nick.clone(),
            kbps: (kbps > 0).then_some(kbps.min(u32::MAX as u64) as u32),
        });
    }

    /// Stops viewer `id`'s video and camera, or starts them at the next keyframe.
    fn set_video(&mut self, id: u64, on: bool) {
        let Some(v) = self.viewers.get_mut(&id) else { return };
        if v.paused.swap(!on, Ordering::Relaxed) == on {
            v.need_key = true;
            v.cam_need_key = true;
            crate::diag!("relay", "{}: video {}", v.nick, if on { "on again" } else { "paused (their window is hidden)" });
        }
    }

    /// The codecs every viewer can decode, best first (all of them when nobody watches).
    fn common_codecs(&self) -> Vec<String> {
        let all = Codec::ALL.map(|c| c.name().to_string());
        all.into_iter().filter(|c| self.viewers.values().all(|v| v.codecs.contains(c))).collect()
    }

    /// Forwards one record from the host. Returns false if `host_id` is no longer the host.
    fn dispatch(&mut self, host_id: u64, kind: u8, rec: Rec) -> bool {
        if self.host.as_ref().map(|h| h.id) != Some(host_id) {
            return false;
        }
        let flags = rec[0];
        let now = Instant::now();
        match kind {
            KIND_VIDEO => {
                if flags & F_CONFIG != 0 {
                    self.config = Some(rec);
                    for v in self.viewers.values_mut() {
                        v.need_key = true;
                    }
                    return true;
                }
                let key = flags & F_KEY != 0;
                let mut full = Vec::new();
                for (id, v) in self.viewers.iter_mut().filter(|(_, v)| !v.paused.load(Ordering::Relaxed)) {
                    if v.need_key {
                        if !key {
                            continue;
                        }
                        if let Some(c) = &self.config {
                            if v.video.try_send((now, c.clone())).is_err() {
                                continue;
                            }
                        }
                        v.need_key = false;
                    }
                    if v.video.try_send((now, rec.clone())).is_err() {
                        v.need_key = true;
                        crate::diag!("relay", "{}: queue full (network too slow for them): skipping to the next keyframe", v.nick);
                        full.push(*id);
                    }
                }
                for id in full {
                    self.struggling(id);
                }
            }
            KIND_AUDIO => {
                for v in self.viewers.values() {
                    let _ = v.audio.try_send(rec.clone());
                }
            }
            KIND_CAM => {
                if flags & F_CONFIG != 0 {
                    self.cam_config = Some(rec);
                    for v in self.viewers.values_mut() {
                        v.cam_need_key = true;
                    }
                    return true;
                }
                // The camera is extra: a viewer that can't keep up loses it
                // to the next keyframe, and nobody tells the host.
                let key = flags & F_KEY != 0;
                for v in self.viewers.values_mut().filter(|v| !v.paused.load(Ordering::Relaxed)) {
                    let Some(cam) = &v.cam else { continue };
                    if v.cam_need_key {
                        if !key {
                            continue;
                        }
                        if let Some(c) = &self.cam_config {
                            if cam.try_send((now, c.clone())).is_err() {
                                continue;
                            }
                        }
                        v.cam_need_key = false;
                    }
                    if cam.try_send((now, rec.clone())).is_err() {
                        v.cam_need_key = true;
                    }
                }
            }
            _ => {}
        }
        true
    }
}

impl Relay {
    pub fn new(password: Option<String>, only_room: Option<String>, web: Option<Arc<tls::WebCerts>>) -> Arc<Self> {
        Arc::new(Self {
            rooms: Mutex::default(),
            password,
            only_room,
            next_id: AtomicU64::new(1),
            web,
            page: Mutex::default(),
        })
    }

    pub async fn run(self: Arc<Self>, ep: quinn::Endpoint) {
        while let Some(inc) = ep.accept().await {
            let me = self.clone();
            tokio::spawn(async move {
                let remote = inc.remote_address();
                if let Err(e) = me.handle(inc).await {
                    let msg = format!("{e:#}");
                    if !msg.contains("closed") && !msg.contains("timed out") {
                        eprintln!("relay: connection from {remote}: {msg}");
                    }
                }
            });
        }
    }

    /// How browsers reach this server, for hosts' share links.
    fn share_msg(&self) -> Option<ServerMsg> {
        let web = self.web.as_ref()?;
        Some(match web.trusted_domain() {
            Some(domain) => ServerMsg::Share { web: Vec::new(), domain: Some(domain), page: self.page.lock().unwrap().clone() },
            None => ServerMsg::Share { web: web.hashes(), domain: None, page: self.page.lock().unwrap().clone() },
        })
    }

    fn room(&self, name: &str) -> Arc<Mutex<Room>> {
        self.rooms
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_default()
            .clone()
    }

    fn gc(&self, name: &str) {
        let mut rooms = self.rooms.lock().unwrap();
        let empty = rooms
            .get(name)
            .map(|r| {
                let r = r.lock().unwrap();
                r.host.is_none() && r.viewers.is_empty()
            })
            .unwrap_or(false);
        if empty {
            rooms.remove(name);
        }
    }

    async fn handle(self: Arc<Self>, inc: quinn::Incoming) -> Result<()> {
        let conn = crate::conn::accept(inc).await?;
        let (mut send, mut recv) = conn.accept_bi().await?;
        let Some(ClientMsg::Hello { v, room, role, host_token, password, protected, viewer_nick, codecs, adapts, cam, share }) =
            read_msg::<ClientMsg, _>(&mut recv).await?
        else {
            bail!("no hello");
        };
        let refuse = if v != PROTO_VERSION {
            Some(format!("version mismatch: server speaks v{PROTO_VERSION}, you speak v{v}; update shoulder"))
        } else if !valid_nick(&room) {
            Some("invalid nick".to_string())
        } else if self.only_room.as_ref().is_some_and(|o| *o != room) {
            Some(format!("nobody called {room} is hosting here"))
        } else if role == Role::Host && conn.is_web() {
            Some("browsers can only watch: host from the shoulder app".to_string())
        } else {
            None
        };
        if let Some(msg) = refuse {
            return reject(&conn, &mut send, msg).await;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (ctx, mut crx) = mpsc::unbounded_channel::<ServerMsg>();
        let room_arc = self.room(&room);

        // Viewer-only state, set up before registering.
        let mut viewer_rx = None;

        let registered: Result<(), String> = {
            let mut r = room_arc.lock().unwrap();
            match role {
                Role::Host => {
                    let token = host_token.unwrap_or_default();
                    let th: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                    let current = r.token_hash;
                    match current {
                        Some(h) if h != th => Err(format!("someone else is already live as {room}")),
                        Some(_) => Ok(()),
                        None if self.password.is_some() && password != self.password => {
                            Err("wrong server password".into())
                        }
                        None => {
                            r.token_hash = Some(th);
                            Ok(())
                        }
                    }
                    .map(|()| {
                        if let Some(old) = r.host.take() {
                            old.conn.close(1, b"another host connection replaced this one");
                        }
                        let _ = ctx.send(ServerMsg::Welcome { pauses: true });
                        if share {
                            if let Some(m) = self.share_msg() {
                                let _ = ctx.send(m);
                            }
                        }
                        r.protected = protected;
                        r.host = Some(HostSlot { id, ctrl: ctx.clone(), conn: conn.clone(), adapts });
                        r.broadcast(ServerMsg::HostOnline { protected });
                        r.tell_host_viewers(None, None);
                    })
                }
                Role::Viewer => {
                    let vnick = viewer_nick
                        .map(|s| s.trim().chars().take(32).collect::<String>())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "a friend".into());
                    let (vtx, vrx) = mpsc::channel::<(Instant, Rec)>(VIDEO_QUEUE);
                    let (atx, arx) = mpsc::channel::<Rec>(AUDIO_QUEUE);
                    let (ctx_cam, crx_cam) = match cam {
                        true => {
                            let (t, r) = mpsc::channel::<(Instant, Rec)>(CAM_QUEUE);
                            (Some(t), Some(r))
                        }
                        false => (None, None),
                    };
                    let kbps = Arc::new(AtomicU64::new(0));
                    let paused = Arc::new(AtomicBool::new(false));
                    viewer_rx = Some((vrx, arx, crx_cam, vnick.clone(), kbps.clone(), paused.clone()));
                    let _ = ctx.send(ServerMsg::Welcome { pauses: true });
                    let _ = ctx.send(if r.host.is_some() {
                        ServerMsg::HostOnline { protected: r.protected }
                    } else {
                        ServerMsg::HostOffline
                    });
                    r.viewers.insert(
                        id,
                        ViewerSlot {
                            nick: vnick.clone(),
                            // Viewers from before codecs were negotiated only know H.264.
                            codecs: codecs.unwrap_or_else(|| vec![Codec::H264.name().to_string()]),
                            video: vtx,
                            audio: atx,
                            cam: ctx_cam,
                            cam_need_key: true,
                            ctrl: ctx.clone(),
                            need_key: true,
                            paused,
                            kbps,
                            told_host: None,
                        },
                    );
                    r.tell_host_viewers(Some(vnick), None);
                    Ok(())
                }
            }
        };
        if let Err(msg) = registered {
            self.gc(&room);
            return reject(&conn, &mut send, msg).await;
        }

        tokio::spawn(async move {
            while let Some(m) = crx.recv().await {
                if write_msg(&mut send, &m).await.is_err() {
                    break;
                }
            }
        });

        match viewer_rx {
            None => {
                let media = {
                    let (conn, room_arc) = (conn.clone(), room_arc.clone());
                    async move {
                        loop {
                            let mut r = conn.accept_uni().await?;
                            let mut k = [0u8; 1];
                            r.read_exact(&mut k).await?;
                            tokio::spawn(host_media(room_arc.clone(), id, k[0], r));
                        }
                        #[allow(unreachable_code)]
                        anyhow::Ok(())
                    }
                };
                // The certificates browsers meet change every few days: links
                // made from then on need the new hashes.
                let reshare = {
                    let (me, ctx) = (self.clone(), ctx.clone());
                    async move {
                        if !share {
                            return std::future::pending().await;
                        }
                        let mut last = format!("{:?}", me.share_msg());
                        loop {
                            tokio::time::sleep(Duration::from_secs(600)).await;
                            let m = me.share_msg();
                            let now = format!("{m:?}");
                            if now != last {
                                if let Some(m) = m {
                                    let _ = ctx.send(m);
                                }
                                last = now;
                            }
                        }
                    }
                };
                tokio::select! {
                    _ = media => {}
                    _ = reshare => {}
                    _ = conn.closed() => {}
                }
                let mut r = room_arc.lock().unwrap();
                if r.host.as_ref().map(|h| h.id) == Some(id) {
                    r.host = None;
                    r.broadcast(ServerMsg::HostOffline);
                }
            }
            Some((mut vrx, mut arx, crx_cam, vnick, kbps, paused)) => {
                let struggling = || room_arc.lock().unwrap().struggling(id);
                let behind = Notify::new();
                // The viewer's side of the control stream: it may say it's
                // behind, or that nobody sees the video for now.
                let listen = async {
                    let mut last: Option<Instant> = None;
                    while let Ok(Some(m)) = read_msg::<ClientMsg, _>(&mut recv).await {
                        match m {
                            ClientMsg::Behind if last.is_none_or(|t| t.elapsed() >= BEHIND_EVERY) => {
                                last = Some(Instant::now());
                                behind.notify_one();
                            }
                            ClientMsg::Video { on } => room_arc.lock().unwrap().set_video(id, on),
                            _ => {}
                        }
                    }
                    // An older viewer never writes again; that's fine.
                    std::future::pending::<()>().await;
                };
                let fwd = async {
                    let mut vs = open_video(&conn).await?;
                    let mut aus = conn.open_uni().await?;
                    aus.write_all(&[KIND_AUDIO]).await?;
                    aus.set_priority(10);
                    let video = async {
                        // After a drop: wait for a keyframe, then send the config before it.
                        let mut skipping = false;
                        // Frames dropped for being old: since when, how many.
                        let mut old: Option<(Instant, u32)> = None;
                        loop {
                            tokio::select! {
                                biased;
                                _ = behind.notified() => {
                                    crate::diag!("relay", "{vnick} is behind: dropping what we hold for them, starting at the next keyframe");
                                    // Whatever QUIC still holds for the old stream is
                                    // thrown away with it.
                                    vs.reset();
                                    while vrx.try_recv().is_ok() {}
                                    vs = open_video(&conn).await?;
                                    skipping = true;
                                    struggling();
                                }
                                r = vrx.recv() => {
                                    let Some((at, rec)) = r else { break };
                                    let flags = rec[0];
                                    if flags & F_CONFIG != 0 {
                                        write_record(&mut vs, &rec).await?;
                                        continue;
                                    }
                                    if at.elapsed() > MAX_AGE || (skipping && flags & F_KEY == 0) {
                                        if at.elapsed() > MAX_AGE && old.is_none() {
                                            crate::diag!(
                                                "relay",
                                                "{vnick}: frames waited {} ms here (sending to them is too slow): skipping to the next keyframe",
                                                at.elapsed().as_millis()
                                            );
                                            old = Some((Instant::now(), 0));
                                            struggling();
                                        }
                                        if let Some((_, n)) = &mut old {
                                            *n += 1;
                                        }
                                        skipping = true;
                                        continue;
                                    }
                                    if let Some((since, n)) = old.take() {
                                        crate::diag!("relay", "{vnick}: back at a keyframe, {n} frames dropped over {} ms", since.elapsed().as_millis());
                                    }
                                    if skipping {
                                        let config = room_arc.lock().unwrap().config.clone();
                                        if let Some(c) = config {
                                            write_record(&mut vs, &c).await?;
                                        }
                                        skipping = false;
                                    }
                                    write_record(&mut vs, &rec).await?;
                                }
                            }
                        }
                        anyhow::Ok(())
                    };
                    let audio = async {
                        while let Some(r) = arx.recv().await {
                            // A viewer that refuses sound still gets the video.
                            if write_record(&mut aus, &r).await.is_err() {
                                break;
                            }
                        }
                        anyhow::Ok(())
                    };
                    let cam = async {
                        if let Some(rx) = crx_cam {
                            forward_cam(&conn, rx, &room_arc).await;
                        }
                        // The camera stopping never ends the viewer's session.
                        std::future::pending::<()>().await;
                        anyhow::Ok(())
                    };
                    tokio::try_join!(video, audio, cam)?;
                    anyhow::Ok(())
                };
                // How sending to this viewer goes: in the log every 5 s, and
                // what gets through each second, for the host to aim under.
                let net = async {
                    let mut n = crate::diag::Net::default();
                    let mut rate = Throughput::default();
                    for i in 1u64.. {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        if paused.load(Ordering::Relaxed) {
                            // Only sound goes out: that says nothing about the
                            // link, so keep what was known before.
                            rate.last = None;
                        } else {
                            kbps.store(rate.sample(conn.quic()), Ordering::Relaxed);
                        }
                        if i % 5 == 0 {
                            crate::diag!("relay", "to {vnick}: {}", n.line(conn.quic()));
                        }
                    }
                };
                tokio::select! {
                    _ = fwd => {}
                    _ = listen => {}
                    _ = net => {}
                    _ = conn.closed() => {}
                }
                let mut r = room_arc.lock().unwrap();
                let left = r.viewers.remove(&id).map(|v| v.nick);
                r.tell_host_viewers(None, left);
            }
        }
        drop(recv);
        self.gc(&room);
        Ok(())
    }
}

/// What gets through to a viewer: bytes sent minus bytes lost, a sample a
/// second. The best second of the last five, since while the relay skips
/// video it sends less than the link could carry.
#[derive(Default)]
struct Throughput {
    last: Option<u64>,
    secs: std::collections::VecDeque<u64>,
}

impl Throughput {
    /// Call once a second; returns kbit/s (0 until there are two samples).
    fn sample(&mut self, conn: &quinn::Connection) -> u64 {
        let s = conn.stats();
        let delivered = s.udp_tx.bytes.saturating_sub(s.path.lost_bytes);
        if let Some(prev) = self.last.replace(delivered) {
            self.secs.push_back(delivered.saturating_sub(prev) * 8 / 1000);
            if self.secs.len() > 5 {
                self.secs.pop_front();
            }
        }
        self.secs.iter().copied().max().unwrap_or(0)
    }
}

async fn open_video(conn: &Conn) -> Result<SendStream> {
    let mut s = conn.open_uni().await?;
    s.write_all(&[KIND_VIDEO]).await?;
    Ok(s)
}

/// Sends the camera to one viewer, on a stream opened at its first record.
/// Frames that waited too long here are dropped up to the next keyframe.
async fn forward_cam(conn: &Conn, mut rx: mpsc::Receiver<(Instant, Rec)>, room: &Mutex<Room>) {
    let mut s: Option<SendStream> = None;
    let mut skipping = false;
    while let Some((at, rec)) = rx.recv().await {
        let flags = rec[0];
        let mut out = vec![rec];
        if flags & F_CONFIG == 0 {
            if at.elapsed() > MAX_AGE || (skipping && flags & F_KEY == 0) {
                skipping = true;
                continue;
            }
            if skipping {
                if let Some(c) = room.lock().unwrap().cam_config.clone() {
                    out.insert(0, c);
                }
                skipping = false;
            }
        }
        if s.is_none() {
            let Ok(mut new) = conn.open_uni().await else { return };
            if new.write_all(&[KIND_CAM]).await.is_err() {
                return;
            }
            // Below the screen: when the link is short, the camera gives way.
            new.set_priority(-1);
            s = Some(new);
        }
        for r in out {
            if write_record(s.as_mut().unwrap(), &r).await.is_err() {
                return;
            }
        }
    }
}

async fn host_media(room: Arc<Mutex<Room>>, host_id: u64, kind: u8, mut r: RecvStream) {
    let mut last: Option<Instant> = None;
    while let Ok(Some(rec)) = read_record(&mut r).await {
        if rec.is_empty() {
            continue;
        }
        if kind == KIND_VIDEO {
            let now = Instant::now();
            if let Some(gap) = last.replace(now).map(|t| now.duration_since(t)) {
                if gap >= Duration::from_millis(250) {
                    crate::diag!("relay", "no video from the host for {} ms", gap.as_millis());
                }
            }
        }
        if !room.lock().unwrap().dispatch(host_id, kind, Arc::new(rec)) {
            break;
        }
    }
}

async fn reject(conn: &Conn, send: &mut SendStream, msg: String) -> Result<()> {
    write_msg(send, &ServerMsg::Error { msg: msg.clone() }).await?;
    send.finish();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    conn.close(2, msg.as_bytes());
    Ok(())
}
