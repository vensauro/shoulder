//! The shoulder app (GPUI): watch a friend by typing their nick, or go live.

/// The platform's main shortcut modifier.
#[cfg(target_os = "macos")]
macro_rules! MOD {
    () => {
        "cmd"
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! MOD {
    () => {
        "ctrl"
    };
}

#[cfg(feature = "devtools")]
mod devtools;
mod text_input;

use crate::audio::SoundApp;
use crate::capture::{Camera, Screen, WindowTarget};
use crate::config::{Config, Quality, Server, SoundChoice, SoundMode};
use crate::host::{HostArgs, HostEvent, Hosting};
use crate::proto::{normalize_nick, valid_nick};
#[cfg(windows)]
use crate::tray::{Tray, TrayEvent, TrayState};
use crate::viewer::{Event, Shared, State, Watch, WatchParams};
use anyhow::Result;
use gpui::{
    actions, canvas, div, img, prelude::*, px, relative, rgb, rgba, size, svg, AnyElement, App, AssetSource, Bounds,
    Context, CursorStyle,
    Decorations, DispatchPhase, Div, Entity, FocusHandle, Focusable, HitboxBehavior, KeyBinding,
    MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, RenderImage, ResizeEdge, ScrollEvent,
    SharedString, Stateful, Task, Tiling, TitlebarOptions, Window, WindowBounds, WindowControlArea,
    WindowDecorations, WindowOptions,
};
use gpui_platform::application;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};
use text_input::TextInput;

actions!(
    shoulder,
    [
        Submit, Back, ToggleFullscreen, FocusNext, Quit, ToggleMute, VolumeUp, VolumeDown, TogglePause, ToggleStats,
        ToggleCamera, FocusPrev, ShowWatch, ShowHost, ShowSettings, GoLive, ZoomIn, ZoomOut, ZoomReset
    ]
);

const BG: u32 = 0x141418;
const TEXT: u32 = 0xf2f2f2;
const MUTED: u32 = 0x9a9aa6;
const FAINT: u32 = 0x6c6c78;
const ACCENT: u32 = 0x6c5cff;
const ACCENT_HOVER: u32 = 0x7f71ff;
const LIVE: u32 = 0xe5484d;
const LIVE_HOVER: u32 = 0xf05a5f;
const PANEL: u32 = 0x1c1c22;
const ERROR: u32 = 0xff7a7a;
/// A card on a page (Settings' sections, the Watch tab's help).
const CARD: u32 = 0x18181d;
const CARD_BORDER: u32 = 0x26262e;
/// How wide the Watch, Host and Settings pages get: two columns side by side.
const PAGE_W: f32 = 960.;
/// Below this a column doesn't fit beside another, and they stack.
const COLUMN_MIN_W: f32 = 340.;

/// Labels an element for the devtools control port (see `devtools`): its
/// kind (button, chip, text…), an id to click it by, and what it says.
/// Does nothing in a normal build.
trait Tagged: ParentElement + Sized {
    fn tag(self, kind: &'static str, id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        #[cfg(feature = "devtools")]
        return self.child(devtools::marker(kind, id.into(), label.into()));
        #[cfg(not(feature = "devtools"))]
        {
            let _ = (kind, id, label);
            self
        }
    }
}

impl<T: ParentElement + Sized> Tagged for T {}

/// The app's icon, small, for the title bar.
const LOGO_PNG: &[u8] = include_bytes!("../../assets/icon/shoulder-32.png");
fn logo() -> Arc<gpui::Image> {
    static LOGO: std::sync::OnceLock<Arc<gpui::Image>> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, LOGO_PNG.to_vec())))
        .clone()
}

/// An arrow into a tray: a new version can be installed.
const UPDATE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.2v7.6"/><path d="M4.6 6.6 8 10l3.4-3.4"/><path d="M2.6 11.2v1.4c0 .7.5 1.2 1.2 1.2h8.4c.7 0 1.2-.5 1.2-1.2v-1.4"/></svg>"##;

/// A chevron down, beside minimize's line: the window goes to the tray.
const ICON_TRAY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 6 8 10.5 12.5 6"/></svg>"##;

/// The watching bar's icons, 16×16, drawn with strokes (`svg()` uses them as a mask).
const ICON_BACK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M13 8H3"/><path d="M7 4 3 8l4 4"/></svg>"##;
const ICON_SOUND: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 6v4H5l3.5 3V3L5 6z"/><path d="M11 5.6a3.4 3.4 0 0 1 0 4.8"/><path d="M12.9 3.7a6 6 0 0 1 0 8.6"/></svg>"##;
const ICON_MUTED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 6v4H5l3.5 3V3L5 6z"/><path d="M11 6l3.5 4"/><path d="M14.5 6 11 10"/></svg>"##;
const ICON_STATS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round"><path d="M3.5 13V8.5"/><path d="M8 13V3"/><path d="M12.5 13V6"/></svg>"##;
const ICON_FULLSCREEN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 6V2.5H6"/><path d="M10 2.5h3.5V6"/><path d="M13.5 10v3.5H10"/><path d="M6 13.5H2.5V10"/></svg>"##;
const ICON_ZOOM: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><circle cx="7" cy="7" r="4.5"/><path d="M10.4 10.4 14 14"/><path d="M7 5.2v3.6"/><path d="M5.2 7h3.6"/></svg>"##;
const ICON_WINDOWED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M6 2.5V6H2.5"/><path d="M13.5 6H10V2.5"/><path d="M10 13.5V10h3.5"/><path d="M2.5 10H6v3.5"/></svg>"##;
const ICON_CAMERA: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="1.8" y="4.2" width="9" height="7.6" rx="1.6"/><path d="M10.8 7 14.2 5v6l-3.4-2"/></svg>"##;
const ICON_CAMERA_OFF: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="1.8" y="4.2" width="9" height="7.6" rx="1.6"/><path d="M10.8 7 14.2 5v6l-3.4-2"/><path d="M1.5 1.5l13 13"/></svg>"##;
const ICON_CHECK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 8.5l3 3 6-6.5"/></svg>"##;

const ICON_PAUSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="#000"><rect x="3.5" y="2.8" width="3.2" height="10.4" rx="1"/><rect x="9.3" y="2.8" width="3.2" height="10.4" rx="1"/></svg>"##;
const ICON_PLAY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="#000"><path d="M4.5 2.6v10.8c0 .6.6.9 1.1.6l8.3-5.4c.5-.3.5-1 0-1.3L5.6 2c-.5-.3-1.1 0-1.1.6z"/></svg>"##;
const ICON_STOP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="#000"><rect x="3" y="3" width="10" height="10" rx="1.6"/></svg>"##;
const ICON_LINK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M6.8 9.2a3 3 0 0 0 4.2 0l2.2-2.2a3 3 0 0 0-4.2-4.2l-.9.9"/><path d="M9.2 6.8a3 3 0 0 0-4.2 0L2.8 9a3 3 0 0 0 4.2 4.2l.9-.9"/></svg>"##;

/// Icons drawn by `svg()`, built into the program.
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        Ok(match path {
            "icons/update.svg" => Some(UPDATE_SVG.as_bytes().into()),
            "icons/tray.svg" => Some(ICON_TRAY.as_bytes().into()),
            "icons/back.svg" => Some(ICON_BACK.as_bytes().into()),
            "icons/sound.svg" => Some(ICON_SOUND.as_bytes().into()),
            "icons/muted.svg" => Some(ICON_MUTED.as_bytes().into()),
            "icons/stats.svg" => Some(ICON_STATS.as_bytes().into()),
            "icons/fullscreen.svg" => Some(ICON_FULLSCREEN.as_bytes().into()),
            "icons/zoom.svg" => Some(ICON_ZOOM.as_bytes().into()),
            "icons/windowed.svg" => Some(ICON_WINDOWED.as_bytes().into()),
            "icons/camera.svg" => Some(ICON_CAMERA.as_bytes().into()),
            "icons/camera-off.svg" => Some(ICON_CAMERA_OFF.as_bytes().into()),
            "icons/check.svg" => Some(ICON_CHECK.as_bytes().into()),
            "icons/pause.svg" => Some(ICON_PAUSE.as_bytes().into()),
            "icons/play.svg" => Some(ICON_PLAY.as_bytes().into()),
            "icons/stop.svg" => Some(ICON_STOP.as_bytes().into()),
            "icons/link.svg" => Some(ICON_LINK.as_bytes().into()),
            _ => None,
        })
    }

    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// How often a running app looks for a newer version again.
const UPDATE_EVERY: Duration = Duration::from_secs(6 * 3600);

/// A newer version of the app, and where installing it stands.
enum Update {
    /// Nothing newer (or not known yet).
    None,
    Available(String),
    /// Bytes downloaded so far.
    Installing(String, Arc<AtomicU64>),
    Failed(String, String),
}

/// Host quality presets, in the "Quality & options" drawer (see `preset_label`).
const QUALITY_PRESETS: [(&str, Quality); 3] = [
    ("smooth", Quality { height: Some(720), fps: 60, mbps: 6 }),
    ("balanced", Quality { height: Some(1080), fps: 60, mbps: 10 }),
    ("sharp", Quality { height: None, fps: 60, mbps: 15 }),
];

fn preset_label(id: &str) -> &'static str {
    match id {
        "smooth" => tr!("Smooth · 720p 60 fps · 6 Mbps", "Fluida · 720p 60 fps · 6 Mbps"),
        "balanced" => tr!("Balanced · 1080p 60 fps · 10 Mbps", "Equilibrada · 1080p 60 fps · 10 Mbps"),
        _ => tr!("Sharp · native 60 fps · 15 Mbps", "Nítida · nativa 60 fps · 15 Mbps"),
    }
}

/// How long the controls stay up after the mouse moves or the volume changes.
/// How many upload-rate samples the live screen's graph keeps.
const MBPS_HISTORY: usize = 48;
const CONTROLS_SHOWN: Duration = Duration::from_millis(3000);
/// How long the title bar stays after the mouse leaves the top.
const BAR_LINGER: Duration = Duration::from_millis(1200);
/// How close to the bottom (px) the mouse brings the controls up while watching.
const BOTTOM_ZONE: f32 = 110.;

/// What the app starts with.
pub struct Launch {
    pub watch: Option<WatchParams>,
    pub fullscreen: bool,
    /// Decode on the CPU even where the GPU could.
    pub swdec: bool,
    pub audio: bool,
    pub bt601: bool,
}

pub fn run(launch: Launch) -> Result<()> {
    // Finding out what this computer decodes takes a moment: start now, so
    // watching starts at once.
    crate::decode::warm_up();
    crate::lang::init(Config::load().language.as_deref());
    crate::update::clean_up();
    crate::handler::register();
    #[cfg(target_os = "linux")]
    crate::desktop::install();
    application().with_assets(Assets).run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("enter", Submit, Some("Home")),
            KeyBinding::new("tab", FocusNext, Some("Home")),
            KeyBinding::new("shift-tab", FocusPrev, Some("Home")),
            KeyBinding::new(concat!(MOD!(), "-1"), ShowWatch, Some("Home")),
            KeyBinding::new(concat!(MOD!(), "-2"), ShowHost, Some("Home")),
            KeyBinding::new(concat!(MOD!(), "-3"), ShowSettings, Some("Home")),
            KeyBinding::new(concat!(MOD!(), "-enter"), GoLive, Some("Home")),
            KeyBinding::new("escape", Back, Some("Watching")),
            KeyBinding::new("escape", Back, Some("Home")),
            KeyBinding::new("f11", ToggleFullscreen, None),
            KeyBinding::new("f", ToggleFullscreen, Some("Watching")),
            KeyBinding::new("m", ToggleMute, Some("Watching")),
            KeyBinding::new("up", VolumeUp, Some("Watching")),
            KeyBinding::new("down", VolumeDown, Some("Watching")),
            KeyBinding::new("i", ToggleStats, Some("Watching")),
            KeyBinding::new("+", ZoomIn, Some("Watching")),
            KeyBinding::new("shift-=", ZoomIn, Some("Watching")),
            KeyBinding::new("=", ZoomIn, Some("Watching")),
            KeyBinding::new("-", ZoomOut, Some("Watching")),
            KeyBinding::new("0", ZoomReset, Some("Watching")),
            KeyBinding::new("p", TogglePause, Some("Live")),
            KeyBinding::new("c", ToggleCamera, Some("Live")),
            KeyBinding::new("c", ToggleCamera, Some("Watching")),
            KeyBinding::new(concat!(MOD!(), "-q"), Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        let bounds = Bounds::centered(None, size(px(1280.), px(760.)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // Below this the forms can't fit their labels and buttons.
                window_min_size: Some(size(px(520.), px(420.))),
                // The app draws its own title bar everywhere (see `titlebar`).
                titlebar: Some(TitlebarOptions {
                    title: Some("Shoulder".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(gpui::point(px(12.), px(11.))),
                }),
                window_decorations: Some(WindowDecorations::Client),
                // Windows takes the icon from the program file (build.rs);
                // Linux from here (X11) or the desktop entry (Wayland).
                #[cfg(target_os = "linux")]
                app_id: Some(crate::desktop::APP_ID.into()),
                #[cfg(target_os = "linux")]
                icon: crate::desktop::window_icon(),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| Shell::new(launch, window, cx)),
        );
        cx.spawn(async move |cx| {
            let w = opening.await?;
            w.update(cx, |shell, window, cx| shell.after_open(window, cx))?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        // No `cx.activate(true)`: forcing the window to the front pushes a
        // fullscreen game back, and some games crash on that. The system
        // already brings forward an app the user starts.
    });
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    /// First run: the server address (and its password) before anything else.
    Setup,
    Watch,
    Host,
    /// Server address and password, set once.
    Settings,
}

/// The newest picture of a video. A minimized window gets frames but isn't
/// drawn, so only pictures that were drawn wait for the next render to be freed
/// from the GPU atlas; the others are freed as soon as they're replaced.
#[derive(Default)]
struct Picture {
    image: Option<Arc<RenderImage>>,
    /// `image` was in a render, so the GPU atlas may hold it.
    drawn: bool,
    /// Drawn and since replaced.
    stale: Vec<Arc<RenderImage>>,
}

impl Picture {
    fn set(&mut self, image: Arc<RenderImage>) {
        let old = self.image.replace(image);
        if std::mem::take(&mut self.drawn) {
            self.stale.extend(old);
        }
    }

    /// Call on every render that may show the picture.
    fn on_render(&mut self, window: &mut Window) {
        for old in self.start_draw() {
            let _ = window.drop_image(old);
        }
    }

    /// Marks the picture drawn; returns the ones to free from the GPU atlas.
    fn start_draw(&mut self) -> Vec<Arc<RenderImage>> {
        self.drawn = self.image.is_some();
        std::mem::take(&mut self.stale)
    }
}

/// Hidden (minimized) for this long, the window stops the video it shows: a
/// quick look elsewhere doesn't.
const PAUSE_HIDDEN_AFTER: Duration = Duration::from_secs(2);
/// "Resuming" stays at least this long, to be readable…
const RESUMING_MIN: Duration = Duration::from_millis(1200);
/// …and at most this long: then something else holds the picture (the host paused).
const RESUMING_MAX: Duration = Duration::from_secs(5);
fn resuming_text() -> &'static str {
    tr!("Video was paused while minimized. Resuming…", "O vídeo pausou com a janela minimizada. Retomando…")
}

/// The window is back, and the video starts again at the next keyframe.
struct Resuming {
    since: Instant,
    /// The first new picture came.
    live: bool,
}

impl Resuming {
    fn start() -> Self {
        Self { since: Instant::now(), live: false }
    }

    fn got_frame(&mut self, received_at: Option<Instant>) {
        self.live |= received_at.is_none_or(|t| t >= self.since);
    }

    fn showing(&self) -> bool {
        self.since.elapsed() < if self.live { RESUMING_MIN } else { RESUMING_MAX }
    }
}

/// The largest zoom while watching.
const ZOOM_MAX: f32 = 8.;
/// One press of + or -.
const ZOOM_STEP: f32 = 1.25;

/// Which part of the picture shows while watching. At zoom 1 the picture fits
/// the window; its box is the whole window, black edges included.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Zoom {
    level: f32,
    /// The point of the box (0..=1 each way) in the middle of the window.
    x: f32,
    y: f32,
}

impl Default for Zoom {
    fn default() -> Self {
        Self { level: 1., x: 0.5, y: 0.5 }
    }
}

impl Zoom {
    fn zoomed(&self) -> bool {
        self.level > 1.
    }

    /// Zooms by `factor`, keeping what's at `at` (0..=1 of the window) in place.
    /// `fit` is the share of the window the picture takes at zoom 1.
    fn by(&mut self, factor: f32, at: (f32, f32), fit: (f32, f32)) {
        let old = self.level;
        self.level = (old * factor).clamp(1., ZOOM_MAX);
        // Steps back out land on the whole picture, not on 100.01%.
        if self.level < 1.01 {
            self.level = 1.;
        }
        let k = 1. / old - 1. / self.level;
        self.x += (at.0 - 0.5) * k;
        self.y += (at.1 - 0.5) * k;
        self.keep_inside(fit);
    }

    /// Moves the picture by a share of the window.
    fn pan(&mut self, dx: f32, dy: f32, fit: (f32, f32)) {
        self.x -= dx / self.level;
        self.y -= dy / self.level;
        self.keep_inside(fit);
    }

    /// No black past the picture's edges, except where it's smaller than the
    /// window: there it stays centred.
    fn keep_inside(&mut self, fit: (f32, f32)) {
        let room = |fit: f32| ((fit - 1. / self.level) / 2.).max(0.);
        let (rx, ry) = (room(fit.0), room(fit.1));
        self.x = self.x.clamp(0.5 - rx, 0.5 + rx);
        self.y = self.y.clamp(0.5 - ry, 0.5 + ry);
    }
}

/// The share of a `win` sized window (0..=1 each way) that a `pic` sized picture takes.
fn fit_share(pic: (f32, f32), win: (f32, f32)) -> (f32, f32) {
    let s = (win.0 / pic.0).min(win.1 / pic.1);
    let share = (pic.0 * s / win.0, pic.1 * s / win.1);
    if share.0.is_finite() && share.1.is_finite() { share } else { (1., 1.) }
}

struct Watching {
    watch: Watch,
    nick: String,
    picture: Picture,
    stats_at: Instant,
    shown: u64,
    fps: f64,
    mbps: f64,
    res: Option<(u32, u32)>,
    decode_ms: u64,
    rtt_ms: u64,
    jitter_ms: u64,
    dropped: u64,
    dropped_s: u64,
    cam: CamImage,
    resuming: Option<Resuming>,
    zoom: Zoom,
    /// Dragging the zoomed picture: where the mouse was last.
    pan_from: Option<gpui::Point<Pixels>>,
    _events: Task<()>,
}

impl Watching {
    fn fit_share(&self, window: &Window) -> (f32, f32) {
        let win = window.viewport_size();
        let Some((w, h)) = self.res else { return (1., 1.) };
        fit_share((w as f32, h as f32), (f32::from(win.width), f32::from(win.height)))
    }
}

/// The host's camera picture, while watching.
#[derive(Default)]
struct CamImage {
    picture: Picture,
    /// Its width / height.
    aspect: f32,
}

impl CamImage {
    /// Takes the newest camera picture, if there is one.
    fn update(&mut self, shared: &Shared) -> bool {
        let Some(f) = shared.take_cam() else { return false };
        let Some(buf) = image::RgbaImage::from_raw(f.w, f.h, f.bgra) else { return false };
        self.aspect = f.w as f32 / f.h.max(1) as f32;
        self.picture.set(Arc::new(RenderImage::new([image::Frame::new(buf)])));
        true
    }

    /// The picture while the host's camera is on.
    fn showing(&self, shared: &Shared) -> Option<(Arc<RenderImage>, f32)> {
        self.picture.image.clone().filter(|_| shared.cam_live()).map(|i| (i, self.aspect))
    }
}

/// Your own stream, watched back through the server.
struct Preview {
    watch: Watch,
    picture: Picture,
    cam: CamImage,
    resuming: Option<Resuming>,
    _events: Task<()>,
}

enum HostMsg {
    Event(HostEvent),
    Ended(Option<String>),
    #[cfg(windows)]
    TogglePause,
}

/// A live session started from the Host tab.
struct Live {
    hosting: Hosting,
    paused: bool,
    nick: String,
    /// Set once the server accepted us.
    server: Option<String>,
    protected: bool,
    lan_only_port: Option<u16>,
    /// Links to watch this stream: in a browser (when the server takes
    /// browsers) and in the app.
    share_web: Option<String>,
    share_app: Option<String>,
    /// When "Copy link" was last pressed.
    copied_at: Option<Instant>,
    encoder: Option<String>,
    /// Why the codec is not the best this PC could send, when it isn't.
    codec_note: Option<String>,
    /// Why the bitrate is below the chosen one, when it is.
    bitrate_note: Option<String>,
    audio: Option<Result<String, String>>,
    /// A camera was chosen; whether it's on; it sends (its name) or why not.
    has_cam: bool,
    cam_on: bool,
    cam_status: Option<Result<String, String>>,
    viewers: usize,
    fps: f64,
    mbps: f64,
    slow_at: Option<Instant>,
    viewer_notice: Option<(Instant, String)>,
    /// Who's watching (their nicks, in the order they came; the preview left out).
    watchers: Vec<(String, Instant)>,
    /// Friends whose connection couldn't carry the stream lately, and when.
    lagging: HashMap<String, Instant>,
    /// When the capture last had to be restarted, and why.
    restarted: Option<(Instant, String)>,
    started: Instant,
    /// When the server first accepted us: the clock on the status bar.
    live_since: Option<Instant>,
    /// What is shared, in words ("Screen 1", "Firefox", "a device").
    sharing: String,
    /// The last minute or so of upload rates (Mbps), oldest first.
    mbps_history: Vec<f32>,
    /// How to watch this stream, for the preview.
    preview_params: WatchParams,
    preview: Option<Preview>,
    #[cfg(windows)]
    _hotkey: Option<crate::win::GlobalHotkey>,
    _events: Task<()>,
    /// Redraws now and then, so the status text and warnings stay current.
    _tick: Task<()>,
}

/// The window is hidden, and this is what's left of it.
#[cfg(windows)]
struct InTray {
    tray: Tray,
    _events: Task<()>,
}

/// What the tray icon says while live.
#[cfg(windows)]
fn tray_state(l: &Live) -> TrayState {
    let what = if l.paused {
        tr!("paused", "pausado")
    } else if l.live_since.is_some() {
        tr!("live", "ao vivo")
    } else {
        tr!("connecting…", "conectando…")
    };
    let friends = l.viewers.saturating_sub(l.preview.is_some() as usize);
    TrayState { tip: trf!("Shoulder: {what} · {friends} watching", "Shoulder: {what} · {friends} assistindo"), paused: Some(l.paused) }
}

/// Whether ffmpeg is there: nothing can be watched or hosted without it.
enum Ffmpeg {
    Checking,
    Found,
    Missing,
    /// Bytes downloaded so far.
    #[cfg_attr(not(windows), allow(dead_code))]
    Downloading(Arc<AtomicU64>),
    #[cfg_attr(not(windows), allow(dead_code))]
    Failed(String),
}

struct Shell {
    focus: FocusHandle,
    tab: Tab,
    ffmpeg: Ffmpeg,
    /// The ffmpeg found is too old to capture windows well.
    old_ffmpeg: bool,
    _ffmpeg_task: Option<Task<()>>,
    update: Update,
    /// Settings: what the last check found, when the user asked for one.
    update_note: Option<SharedString>,
    _update_check: Option<Task<()>>,
    _update_task: Option<Task<()>>,
    /// Settings: "Remove Shoulder…" was pressed, showing what would go.
    remove_confirm: bool,
    remove_error: Option<SharedString>,
    // Watch tab
    nick: Entity<TextInput>,
    password: Entity<TextInput>,
    error: Option<SharedString>,
    watching: Option<Watching>,
    /// Hosts watched lately, newest first (`Config::recent`).
    recent: Vec<String>,
    // Shared: the one nick (Settings and the Host tab), and the server (Settings)
    my_nick: Entity<TextInput>,
    server: Entity<TextInput>,
    // Host tab
    h_password: Entity<TextInput>,
    // Settings
    server_password: Entity<TextInput>,
    /// Where Settings goes back to.
    back_to: Tab,
    /// Settings' fields as they were on opening it (nick, server, server
    /// password): leaving without saving puts them back.
    settings_before: Option<(String, String, String)>,
    /// Why deleting the downloaded ffmpeg failed.
    #[cfg_attr(not(windows), allow(dead_code))]
    f_error: Option<SharedString>,
    quality: Quality,
    sound: SoundChoice,
    /// Screens to pick from (Windows), and the one picked.
    screens: Vec<Screen>,
    monitor: u32,
    windows: Vec<WindowTarget>,
    pick_window: bool,
    /// "Window": every open window is listed, not only the first few.
    show_all_windows: bool,
    window_id: Option<String>,
    /// Apps with sound, for "All except…" and "Only…".
    apps: Vec<SoundApp>,
    /// Which screen each open window's app is on (exe, `Screen::index`), for
    /// "only the apps on this screen". Windows only; empty elsewhere.
    window_screens: Vec<(String, u32)>,
    /// Sound: "Choose apps…" is open (or the saved choice is none of the suggestions).
    sound_custom: bool,
    /// Sound: "only this window's app" / "only the apps on this screen" was
    /// picked, so it follows when another window or screen is shared.
    sound_follows: bool,
    /// Sound was never chosen (nothing saved, nothing clicked yet): it takes
    /// the suggested choice, and keeps up as what's shared changes.
    sound_auto: bool,
    /// "Everything except voice chat": known voice chats let through anyway,
    /// other apps counted as voice chat, and the apps recording the mic now.
    voice_kept: Vec<String>,
    voice_added: Vec<String>,
    mic: Vec<String>,
    /// Cameras to pick from (None until looked for), and the one picked (by name).
    cameras: Option<Vec<Camera>>,
    camera: Option<String>,
    _cameras_task: Option<Task<()>>,
    /// Host: the camera list is open (closed, it's one line saying which).
    camera_open: bool,
    /// Host: small pictures of the screens (`screen-N`) and windows (their id),
    /// taken again every few seconds while the tab is open (Windows only).
    thumbs: HashMap<String, Arc<RenderImage>>,
    /// `thumbs` were in a render (see `Picture`).
    thumbs_drawn: bool,
    thumbs_stale: Vec<Arc<RenderImage>>,
    _thumbs_task: Option<Task<()>>,
    /// Stops the video once the window has been hidden for a moment, or takes
    /// "Resuming" away.
    _hidden_task: Option<Task<()>>,
    _visibility: gpui::Subscription,
    /// "Device…": send a camera-like device (OBS, a capture card) instead of the screen.
    pick_device: bool,
    device: Option<String>,
    /// Watching: the host's camera is hidden; its corner (see `Config::watch_cam_corner`).
    cam_hidden: bool,
    cam_corner: u8,
    pause_hotkey: bool,
    show_quality: bool,
    /// Quality: the separate resolution/fps/Mbps choices show (picked "Custom",
    /// or the saved quality is no preset).
    custom_quality: bool,
    h_error: Option<SharedString>,
    live: Option<Live>,
    /// While the window is hidden (see `hide_to_tray`).
    #[cfg(windows)]
    tray: Option<InTray>,
    // Watching: sound volume (0..=1) and mute; the controls show after a mouse move.
    volume: f32,
    muted: bool,
    show_stats: bool,
    controls_shown: Option<Instant>,
    /// The mouse is over the controls: keep them up.
    controls_hovered: bool,
    _controls_hide: Option<Task<()>>,
    /// Watching: the title bar is up (the mouse went near the top), and whether it's hovered.
    top_shown: Option<Instant>,
    top_hovered: bool,
    _top_hide: Option<Task<()>>,
    /// Watching: the title bar and the controls stay up (see `Config::watch_bars_pinned`).
    bars_pinned: bool,
    /// Watching: there's a message instead of a picture, so both bars stay up.
    watch_status: bool,
    launch: Launch,
    start_fullscreen: bool,
}

impl Shell {
    fn new(mut launch: Launch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = Config::load();
        // One that can't be read stays as typed, and says so (`check_server`).
        let saved_server = cfg
            .default_server()
            .map(|s| Server::parse(&s).map(|p| p.display()).unwrap_or(s))
            .unwrap_or_default();
        let server = launch.watch.as_ref().map(|w| w.server.display()).unwrap_or(saved_server.clone());
        let nick = cfg.last_watched.clone().unwrap_or_default();
        let my_nick = cfg.nick().or_else(crate::host::default_nick).unwrap_or_default();
        let h_password = cfg.host_password.clone().unwrap_or_default();
        let server_password = cfg.server_passwords.get(&server).cloned().unwrap_or_default();
        let start_fullscreen = launch.fullscreen;
        launch.fullscreen = false;
        cx.on_app_quit(|this: &mut Shell, _| {
            this.live = None; // stops ffmpeg and leaves the server
            #[cfg(windows)]
            {
                this.tray = None;
            }
            if this.watching.take().is_some() {
                this.save_volume();
            }
            async {}
        })
        .detach();
        // Nothing works without a server, and nobody looks in Settings first:
        // ask for it up front, once. A share link brings its own server.
        let first_run = server.trim().is_empty() && !cfg.setup_done && launch.watch.is_none();
        let hints = placeholders();
        Shell {
            focus: cx.focus_handle(),
            tab: if first_run { Tab::Setup } else { Tab::Watch },
            ffmpeg: Ffmpeg::Checking,
            old_ffmpeg: false,
            _ffmpeg_task: None,
            update: Update::None,
            update_note: None,
            _update_check: None,
            _update_task: None,
            remove_confirm: false,
            remove_error: None,
            nick: cx.new(|cx| TextInput::new(cx, hints[0], &nick, false).named("nick")),
            password: cx.new(|cx| TextInput::new(cx, hints[1], "", true).named("password")),
            my_nick: cx.new(|cx| TextInput::new(cx, hints[2], &my_nick, false).named("my_nick")),
            server: cx.new(|cx| TextInput::new(cx, hints[3], &server, false).named("server")),
            error: None,
            watching: None,
            recent: cfg.recent(),
            h_password: cx.new(|cx| TextInput::new(cx, hints[4], &h_password, true).named("h_password")),
            server_password: cx.new(|cx| {
                TextInput::new(cx, hints[5], &server_password, true).named("server_password")
            }),
            back_to: Tab::Watch,
            settings_before: None,
            f_error: None,
            quality: cfg.host_quality.unwrap_or_default(),
            sound: cfg.host_sound.clone().unwrap_or_default(),
            screens: Vec::new(),
            monitor: cfg.host_monitor.unwrap_or(0),
            windows: Vec::new(),
            pick_window: false,
            show_all_windows: false,
            window_id: None,
            apps: Vec::new(),
            window_screens: Vec::new(),
            sound_custom: false,
            sound_follows: false,
            sound_auto: cfg.host_sound.is_none(),
            voice_kept: cfg.host_voice_kept.clone(),
            voice_added: cfg.host_voice_added.clone(),
            mic: Vec::new(),
            cameras: None,
            camera: cfg.host_camera.clone(),
            _cameras_task: None,
            camera_open: false,
            thumbs: HashMap::new(),
            thumbs_drawn: false,
            thumbs_stale: Vec::new(),
            _thumbs_task: None,
            _hidden_task: None,
            _visibility: cx.observe_window_visibility(window, Self::on_visibility),
            pick_device: false,
            device: cfg.host_device.clone(),
            cam_hidden: cfg.watch_cam_hidden,
            cam_corner: cfg.watch_cam_corner % 4,
            pause_hotkey: cfg.host_pause_hotkey,
            show_quality: false,
            custom_quality: !QUALITY_PRESETS.iter().any(|(_, p)| *p == cfg.host_quality.unwrap_or_default()),
            h_error: None,
            live: None,
            #[cfg(windows)]
            tray: None,
            volume: cfg.watch_volume.unwrap_or(1.0).clamp(0.0, 1.0),
            muted: cfg.watch_muted,
            show_stats: false,
            controls_shown: None,
            controls_hovered: false,
            _controls_hide: None,
            top_shown: None,
            top_hovered: false,
            _top_hide: None,
            bars_pinned: cfg.watch_bars_pinned,
            watch_status: false,
            launch,
            start_fullscreen,
        }
    }

    fn after_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.launch.watch.take() {
            self.start_watch(p, window, cx);
            if self.start_fullscreen {
                window.toggle_fullscreen();
            }
        } else {
            self.focus_first(window, cx);
        }
        window.set_window_title("shoulder");
        self.check_server(cx);
        self.check_ffmpeg(cx);
        self.watch_for_updates(cx);
        #[cfg(feature = "devtools")]
        devtools::serve(cx.entity().downgrade(), window.window_handle(), cx);
    }

    /// Asks GitHub for a newer version now, then every few hours.
    fn watch_for_updates(&mut self, cx: &mut Context<Self>) {
        self._update_check = Some(cx.spawn(async move |this, cx| loop {
            let found = cx.background_executor().spawn(async { crate::update::check() }).await;
            let alive = this.update(cx, |s, cx| {
                if let Ok(Some(tag)) = found {
                    if matches!(s.update, Update::None) {
                        s.update = Update::Available(tag);
                        cx.notify();
                    }
                }
            });
            if alive.is_err() {
                return;
            }
            cx.background_executor().timer(UPDATE_EVERY).await;
        }));
    }

    /// Settings' "Check for updates".
    fn check_update_now(&mut self, cx: &mut Context<Self>) {
        self.update_note = Some(tr!("Checking…", "Verificando…").into());
        cx.notify();
        self._update_task = Some(cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async { crate::update::check() }).await;
            let _ = this.update(cx, |s, cx| {
                s.update_note = match found {
                    Ok(Some(tag)) => {
                        s.update = Update::Available(tag);
                        None
                    }
                    Ok(None) => Some(tr!("You have the latest version.", "Você já tem a versão mais recente.").into()),
                    Err(e) => Some(trf!("Couldn't check: {e:#}", "Não foi possível verificar: {e:#}").into()),
                };
                cx.notify();
            });
        }));
    }

    /// Streaming (hosting or watching): updating would cut it.
    fn busy(&self) -> bool {
        self.live.is_some() || self.watching.is_some()
    }

    /// Downloads the new version, puts it in place and restarts into it. A
    /// build that can't replace itself opens the release page instead.
    fn install_update(&mut self, cx: &mut Context<Self>) {
        let tag = match &self.update {
            Update::Available(t) | Update::Failed(t, _) => t.clone(),
            _ => return,
        };
        if self.busy() {
            return;
        }
        if !crate::update::can_install() {
            cx.open_url(&crate::update::page(Some(&tag)));
            return;
        }
        let got = Arc::new(AtomicU64::new(0));
        self.update = Update::Installing(tag.clone(), got.clone());
        cx.notify();
        let (tx, rx) = async_channel::bounded(1);
        let t = tag.clone();
        std::thread::spawn(move || {
            let r = crate::update::install(&t, |b| got.store(b, Relaxed))
                .and_then(|exe| crate::update::relaunch(&exe));
            let _ = tx.send_blocking(r.map_err(|e| format!("{e:#}")));
        });
        self._update_task = Some(cx.spawn(async move |this, cx| {
            let result = loop {
                match rx.try_recv() {
                    Ok(r) => break r,
                    Err(async_channel::TryRecvError::Closed) => break Err(tr!("the update stopped", "a atualização parou").into()),
                    Err(async_channel::TryRecvError::Empty) => {}
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            };
            let _ = this.update(cx, |s, cx| match result {
                // The new version is starting: make room for it.
                Ok(()) => cx.quit(),
                Err(e) => {
                    s.update = Update::Failed(tag, e);
                    cx.notify();
                }
            });
        }));
    }

    /// The title bar's "new version" button; none while streaming.
    fn update_badge(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.busy() {
            return None;
        }
        let (label, color, clickable) = match &self.update {
            Update::None => return None,
            Update::Available(t) => (trf!("Update to {t}", "Atualizar para {t}"), ACCENT, true),
            Update::Installing(_, got) => {
                (trf!("Updating… {} MB", "Atualizando… {} MB", got.load(Relaxed) / 1_000_000), ACCENT, false)
            }
            Update::Failed(..) => (tr!("Update failed · retry", "Falha ao atualizar · tentar de novo").to_string(), ERROR, true),
        };
        let badge = div()
            .id("update")
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(24.))
            .px(px(9.))
            .mr(px(6.))
            .rounded(px(6.))
            .bg(rgba((ACCENT << 8) | 0x26))
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            .child(svg().path("icons/update.svg").size(px(14.)).flex_none().text_color(rgb(color)))
            .child(label.clone())
            .tag("button", "update", label);
        Some(if clickable {
            badge
                .cursor_pointer()
                .hover(|s| s.bg(rgba((ACCENT << 8) | 0x44)))
                .on_click(cx.listener(|this, _, _, cx| this.install_update(cx)))
                .into_any_element()
        } else {
            badge.into_any_element()
        })
    }

    /// Next to minimize while live: hides the window to the tray.
    #[cfg(windows)]
    fn tray_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.live.as_ref()?;
        let tip = tr!("Hide to the tray (the stream goes on)", "Esconder na bandeja (a transmissão continua)");
        let b = div()
            .id("win-tray")
            .flex()
            .items_center()
            .justify_center()
            .w(px(46.))
            .h_full()
            .hover(|s| s.bg(rgb(PANEL)))
            .child(svg().path("icons/tray.svg").size(px(15.)).flex_none().text_color(rgb(MUTED)))
            .tooltip(tooltip(tip))
            .on_click(cx.listener(|this, _, window, cx| this.hide_to_tray(window, cx)))
            .tag("button", "win-tray", tip);
        Some(b.into_any_element())
    }

    /// Only Windows: a Wayland window can't hide itself, and GNOME shows no
    /// tray icons.
    #[cfg(not(windows))]
    fn tray_button(&self, _: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// Settings: deletes what the app keeps on this computer, and the app,
    /// after showing exactly what that is.
    fn render_remove_settings(&self, cx: &mut Context<Self>) -> Div {
        let section = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Remove from this computer", "Remover deste computador")));
        if !self.remove_confirm {
            return section
                .child(hint(trf!(
                    "Shoulder is one program, but it keeps settings, logs and downloads in {}{}. \
                     This deletes all of it, and the program.",
                    "O Shoulder é um programa só, mas guarda configurações, logs e downloads em {}{}. Isto apaga \
                     tudo, inclusive o programa.",
                    crate::tls::data_dir().display(),
                    if cfg!(target_os = "linux") { tr!(" and an app menu entry", " e uma entrada no menu de aplicativos") } else { "" },
                )))
                .child(
                    div().flex().child(
                        chip("remove-ask".into(), tr!("Remove Shoulder…", "Remover o Shoulder…"), false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.remove_confirm = true;
                                this.remove_error = None;
                                cx.notify();
                            },
                        )),
                    ),
                );
        }
        let rows = crate::remove::items().into_iter().map(|i| {
            div()
                .flex()
                .flex_col()
                .child(div().text_size(px(13.)).text_color(rgb(TEXT)).child(i.what))
                .child(hint(i.path.display().to_string()))
        });
        section
            .child(hint(tr!("This deletes, and can't be undone:", "Isto apaga, e não pode ser desfeito:")))
            .child(div().flex().flex_col().gap(px(6.)).pl(px(10.)).children(rows))
            .children(self.remove_error.clone().map(error_line))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        big_button("remove-do", tr!("Remove everything and quit", "Remover tudo e sair"), LIVE, LIVE_HOVER).px(px(18.)).on_click(
                            cx.listener(|this, _, _, cx| match crate::remove::remove_all() {
                                Ok(()) => cx.quit(),
                                Err(e) => {
                                    this.remove_error = Some(format!("{e:#}").into());
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                    .child(
                        div().mt(px(4.)).flex().items_center().child(
                            chip("remove-cancel".into(), tr!("Cancel", "Cancelar"), false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.remove_confirm = false;
                                    cx.notify();
                                },
                            )),
                        ),
                    ),
            )
    }

    /// Settings: the app's language, changed at once.
    fn render_language_settings(&self, cx: &mut Context<Self>) -> Div {
        use crate::lang::{BRAZILIAN, ENGLISH};
        let chosen = Config::load().language;
        let chips = [
            ("lang-auto", tr!("Same as the system", "Igual ao sistema"), None),
            ("lang-en", "English", Some(ENGLISH)),
            ("lang-pt-br", "Português (Brasil)", Some(BRAZILIAN)),
        ]
        .map(|(id, label, lang)| {
            chip(id.into(), label, chosen.as_deref() == lang)
                .on_click(cx.listener(move |this, _, _, cx| this.set_language(lang, cx)))
        });
        group_list(tr!("Language", "Idioma"), chips.into())
    }

    fn set_language(&mut self, lang: Option<&'static str>, cx: &mut Context<Self>) {
        let _ = Config::update(|c| c.language = lang.map(String::from));
        crate::lang::init(lang);
        let fields =
            [&self.nick, &self.password, &self.my_nick, &self.server, &self.h_password, &self.server_password];
        for (field, hint) in fields.into_iter().zip(placeholders()) {
            field.update(cx, |f, cx| f.set_placeholder(hint, cx));
        }
        // Written in the other language.
        self.update_note = None;
        cx.notify();
    }

    /// Settings: this version, and a newer one when there is.
    fn render_update_settings(&self, cx: &mut Context<Self>) -> Div {
        let (text, error, button): (String, Option<String>, Option<(String, bool)>) = match &self.update {
            Update::None => (format!("Shoulder {}.", crate::update::VERSION), None, None),
            Update::Available(t) => (
                trf!("Shoulder {}. Version {} is out.", "Shoulder {}. A versão {} já saiu.", crate::update::VERSION, t.trim_start_matches('v')),
                None,
                Some((trf!("Update to {t}", "Atualizar para {t}"), true)),
            ),
            Update::Installing(t, got) => (
                trf!(
                    "Downloading {t}… {} MB. The app restarts when it's done.",
                    "Baixando {t}… {} MB. O app reinicia quando terminar.", got.load(Relaxed) / 1_000_000),
                None,
                None,
            ),
            Update::Failed(t, e) => (
                trf!(
                    "Shoulder {}. Updating to {t} didn't work.",
                    "Shoulder {}. A atualização para {t} não funcionou.", crate::update::VERSION),
                Some(e.clone()),
                Some((tr!("Try again", "Tentar de novo").to_string(), true)),
            ),
        };
        let busy = self.busy();
        let mut buttons = div().flex().flex_wrap().gap(px(8.));
        match button {
            Some((label, _)) if !busy => {
                buttons = buttons.child(
                    chip("do-update".into(), label, true)
                        .on_click(cx.listener(|this, _, _, cx| this.install_update(cx))),
                );
            }
            _ => {}
        }
        if matches!(self.update, Update::None) {
            buttons = buttons.child(
                chip("check-update".into(), tr!("Check for updates", "Procurar atualizações"), false)
                    .on_click(cx.listener(|this, _, _, cx| this.check_update_now(cx))),
            );
        }
        let tag = match &self.update {
            Update::Available(t) | Update::Failed(t, _) | Update::Installing(t, _) => Some(t.clone()),
            Update::None => None,
        };
        buttons = buttons.child(
            chip("release-page".into(), tr!("Open download page", "Abrir página de download"), false)
                .on_click(move |_, _, cx| cx.open_url(&crate::update::page(tag.as_deref()))),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Version", "Versão")))
            .child(hint(text))
            .children(error.map(|e| error_line(e.into())))
            .children(self.update_note.clone().map(hint))
            .when(busy && !matches!(self.update, Update::None), |d| {
                d.child(hint(tr!(
                    "Updating waits until the stream ends: it restarts the app.",
                    "A atualização espera a transmissão terminar, porque reinicia o app.",
                )))
            })
            .child(buttons)
    }

    fn check_ffmpeg(&mut self, cx: &mut Context<Self>) {
        self.ffmpeg = Ffmpeg::Checking;
        self._ffmpeg_task = Some(cx.spawn(async move |this, cx| {
            let (ok, old) = cx
                .background_executor()
                .spawn(async {
                    let ok = crate::capture::check_ffmpeg().is_ok();
                    (ok, ok && crate::capture::old_window_capture())
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.old_ffmpeg = old;
                s.ffmpeg = if ok { Ffmpeg::Found } else { Ffmpeg::Missing };
                cx.notify();
            });
        }));
    }

    #[cfg(windows)]
    fn download_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let got = Arc::new(AtomicU64::new(0));
        self.ffmpeg = Ffmpeg::Downloading(got.clone());
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let r = crate::getffmpeg::download(|b| got.store(b, Relaxed));
            let r = r.map(|_| crate::capture::old_window_capture());
            let _ = tx.send_blocking(r.map_err(|e| format!("{e:#}")));
        });
        self._ffmpeg_task = Some(cx.spawn(async move |this, cx| {
            let result = loop {
                match rx.try_recv() {
                    Ok(r) => break r,
                    Err(async_channel::TryRecvError::Closed) => break Err(tr!("the download stopped", "o download parou").into()),
                    Err(async_channel::TryRecvError::Empty) => {}
                }
                cx.background_executor().timer(Duration::from_millis(250)).await;
                // Redraw, for the progress.
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            };
            let _ = this.update(cx, |s, cx| {
                s.ffmpeg = match result {
                    Ok(old) => {
                        s.old_ffmpeg = old;
                        // What this PC decodes couldn't be found out without ffmpeg.
                        crate::decode::warm_up();
                        Ffmpeg::Found
                    }
                    Err(e) => Ffmpeg::Failed(e),
                };
                cx.notify();
            });
        }));
    }

    /// Where a window is picked: says when ffmpeg is too old to capture it
    /// whole, and offers a newer one.
    #[cfg(windows)]
    fn render_old_ffmpeg(&self, cx: &mut Context<Self>) -> Option<Div> {
        // While downloading, or if that failed, the panel at the top says so.
        if !self.old_ffmpeg || !matches!(self.ffmpeg, Ffmpeg::Found) {
            return None;
        }
        let warning = banner(
            tr!(
                "Your ffmpeg is too old to capture windows well: parts of the window may be missing or frozen, \
                 like videos and web pages inside it. Version 9 or newer fixes it.",
                "Seu ffmpeg é antigo demais para capturar janelas direito: partes da janela podem sumir ou congelar, \
                 como vídeos e páginas dentro dela. A versão 9 ou mais nova resolve.",
            )
            .into(),
            true,
        );
        let fix = if crate::capture::download_would_be_used() {
            let label = trf!("Download a newer ffmpeg (about {} MB)", "Baixar um ffmpeg mais novo (cerca de {} MB)", crate::getffmpeg::SIZE_MB);
            div().flex().child(chip("update-ffmpeg".into(), label, true).on_click(cx.listener(|this, _, _, cx| {
                this.download_ffmpeg(cx);
                cx.notify();
            })))
        } else {
            // One the app can't replace: SHOULDER_FFMPEG, or next to the program.
            hint(trf!("Replace this one:  {}", "Troque este:  {}", crate::capture::ffmpeg_bin()))
        };
        Some(div().flex().flex_col().gap(px(8.)).child(warning).child(fix))
    }

    #[cfg(not(windows))]
    fn render_old_ffmpeg(&self, _: &mut Context<Self>) -> Option<Div> {
        None
    }

    /// Says when ffmpeg is missing, and offers to get it.
    fn render_ffmpeg(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (text, error) = match &self.ffmpeg {
            Ffmpeg::Checking | Ffmpeg::Found => return None,
            Ffmpeg::Missing => (tr!(
                "ffmpeg isn't on this computer. The app needs it to watch and to stream.",
                "O ffmpeg não está neste computador. O app precisa dele para assistir e para transmitir.",
            ).to_string(), None),
            Ffmpeg::Downloading(_got) => {
                #[cfg(windows)]
                let t = trf!("Downloading ffmpeg… {} of about {} MB", "Baixando o ffmpeg… {} de cerca de {} MB",
                    _got.load(Relaxed) / 1_000_000,
                    crate::getffmpeg::SIZE_MB
                );
                #[cfg(not(windows))]
                let t = String::new();
                (t, None)
            }
            Ffmpeg::Failed(e) => (tr!("Couldn't download ffmpeg.", "Não foi possível baixar o ffmpeg.").to_string(), Some(SharedString::from(e.clone()))),
        };
        let panel = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(14.))
            .rounded(px(10.))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(ACCENT))
            .child(div().text_size(px(14.)).child(text))
            .children(error.map(error_line));
        #[cfg(windows)]
        let panel = if matches!(self.ffmpeg, Ffmpeg::Downloading(_)) {
            panel
        } else {
            let label = match self.ffmpeg {
                Ffmpeg::Failed(_) => tr!("Try again", "Tentar de novo").to_string(),
                _ => trf!("Download ffmpeg (about {} MB)", "Baixar o ffmpeg (cerca de {} MB)", crate::getffmpeg::SIZE_MB),
            };
            panel
                .child(
                    div().flex().child(
                        chip("get-ffmpeg".into(), label, true)
                            .on_click(cx.listener(|this, _, _, cx| this.download_ffmpeg(cx))),
                    ),
                )
                .child(hint(tr!(
                    "Or install it yourself:  winget install Gyan.FFmpeg",
                    "Ou instale você mesmo:  winget install Gyan.FFmpeg",
                )))
        };
        #[cfg(not(windows))]
        let panel = panel
            .child(hint(
                tr!(
                    "Install it with your package manager, e.g.  sudo apt install ffmpeg  \
                 (Fedora: sudo dnf install ffmpeg, Arch: sudo pacman -S ffmpeg)",
                    "Instale pelo gerenciador de pacotes, ex.:  sudo apt install ffmpeg  (Fedora: sudo dnf install \
                     ffmpeg, Arch: sudo pacman -S ffmpeg)",
                ),
            ))
            .child(
                div().flex().child(
                    chip("check-ffmpeg".into(), tr!("Check again", "Verificar de novo"), false)
                        .on_click(cx.listener(|this, _, _, cx| this.check_ffmpeg(cx))),
                ),
            );
        Some(panel)
    }

    fn fields(&self) -> Vec<&Entity<TextInput>> {
        match self.tab {
            Tab::Setup => vec![&self.server, &self.server_password],
            Tab::Watch => vec![&self.nick, &self.password],
            Tab::Host => vec![&self.my_nick, &self.h_password],
            Tab::Settings => vec![&self.my_nick, &self.server, &self.server_password],
        }
    }

    fn focus_first(&self, window: &mut Window, cx: &mut Context<Self>) {
        let target = match self.tab {
            Tab::Setup => &self.server,
            Tab::Watch => &self.nick,
            Tab::Host if self.my_nick.read(cx).text().is_empty() => &self.my_nick,
            Tab::Host => &self.h_password,
            Tab::Settings => &self.my_nick,
        };
        window.focus(&target.focus_handle(cx), cx);
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != tab {
            if self.tab == Tab::Settings {
                // Left without saving: Watch and Host keep using what was saved.
                if let Some((nick, server, password)) = self.settings_before.take() {
                    self.my_nick.update(cx, |f, cx| f.set_text(&nick, cx));
                    self.server.update(cx, |f, cx| f.set_text(&server, cx));
                    self.server_password.update(cx, |f, cx| f.set_text(&password, cx));
                }
                // An address that still can't be read keeps saying so.
                self.my_nick.update(cx, |f, cx| f.clear_error(cx));
                self.server.update(cx, |f, cx| f.clear_error(cx));
                self.check_server(cx);
            }
            if tab == Tab::Settings {
                self.back_to = self.tab;
                self.settings_before = Some((
                    self.my_nick.read(cx).text(),
                    self.server.read(cx).text(),
                    self.server_password.read(cx).text(),
                ));
            }
            self.tab = tab;
            if tab == Tab::Host {
                self.refresh_devices();
                self.refresh_cameras(cx);
                self.watch_thumbs(cx);
            } else {
                self._thumbs_task = None;
            }
            self.focus_first(window, cx);
            cx.notify();
        }
    }

    /// Takes pictures of the screens and windows now, then every few seconds
    /// while the Host tab shows (and nothing is live or watched).
    fn watch_thumbs(&mut self, cx: &mut Context<Self>) {
        if !cfg!(windows) {
            return;
        }
        self._thumbs_task = Some(cx.spawn(async move |this, cx| {
            loop {
                // Another tab: stop. Live or watching: the Host tab isn't showing, wait.
                let Ok(Some(what)) = this.update(cx, |this, _| {
                    (this.tab == Tab::Host).then(|| {
                        (this.live.is_none() && this.watching.is_none()).then(|| {
                            (
                                this.screens.iter().map(|s| s.index).collect::<Vec<_>>(),
                                this.windows.iter().map(|w| w.id.clone()).collect::<Vec<_>>(),
                            )
                        })
                    })
                }) else {
                    break;
                };
                let Some((screens, windows)) = what else {
                    cx.background_executor().timer(Duration::from_secs(4)).await;
                    continue;
                };
                let shots = cx.background_spawn(async move { take_thumbs(&screens, &windows) }).await;
                let Ok(()) = this.update(cx, |this, cx| {
                    let mut fresh = HashMap::new();
                    for (key, t) in shots {
                        let Some(buf) = image::RgbaImage::from_raw(t.w, t.h, t.bgra) else { continue };
                        fresh.insert(key, Arc::new(RenderImage::new([image::Frame::new(buf)])));
                    }
                    let old = std::mem::replace(&mut this.thumbs, fresh);
                    if std::mem::take(&mut this.thumbs_drawn) {
                        this.thumbs_stale.extend(old.into_values());
                    }
                    cx.notify();
                }) else {
                    break;
                };
                cx.background_executor().timer(Duration::from_secs(4)).await;
            }
        }));
    }

    /// Looks again at the screens and the apps playing sound.
    fn refresh_devices(&mut self) {
        self.screens = crate::capture::screens();
        if !self.screens.is_empty() && !self.screens.iter().any(|s| s.index == self.monitor) {
            self.monitor = self.screens.iter().find(|s| s.primary).map_or(0, |s| s.index);
        }
        self.apps = crate::audio::sound_apps();
        self.mic = crate::audio::mic_apps();
        self.refresh_windows();
    }

    /// Whether `exe` counts as voice chat: a known one the host didn't let
    /// through, or one the host added.
    fn is_voice(&self, exe: &str) -> bool {
        let has = |list: &[String]| list.iter().any(|e| e.eq_ignore_ascii_case(exe));
        (is_voice_app(exe) && !has(&self.voice_kept)) || has(&self.voice_added)
    }

    /// The running apps that may be voice chat: known ones, ones the host
    /// added, and any recording the mic now. With whether each is on the mic.
    fn voice_candidates(&self) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        let running = self
            .apps
            .iter()
            .map(|a| a.exe.as_str())
            .chain(self.windows.iter().map(|w| w.app.as_str()))
            .chain(self.mic.iter().map(|e| e.as_str()));
        for exe in running {
            let on_mic = self.mic.iter().any(|m| m.eq_ignore_ascii_case(exe));
            let known = is_voice_app(exe) || self.voice_added.iter().any(|e| e.eq_ignore_ascii_case(exe));
            if !exe.is_empty()
                && (known || on_mic)
                && !is_shell_app(exe)
                && !out.iter().any(|(e, _)| e.eq_ignore_ascii_case(exe))
            {
                out.push((exe.to_string(), on_mic));
            }
        }
        out
    }

    /// Looks again at the open windows (not this app's own), and which screen each is on.
    fn refresh_windows(&mut self) {
        let me = own_exe();
        self.windows = crate::capture::windows()
            .into_iter()
            .filter(|w| me.as_deref().is_none_or(|me| !w.app.eq_ignore_ascii_case(me)))
            .collect();
        #[cfg(windows)]
        {
            let monitors = crate::win::monitors();
            self.window_screens = self
                .windows
                .iter()
                .filter(|w| !w.app.is_empty())
                .filter_map(|w| crate::win::window_monitor(&w.id, &monitors).map(|m| (w.app.clone(), m)))
                .collect();
        }
        self.auto_sound();
    }

    /// While the sound was never chosen, it is the suggested choice.
    fn auto_sound(&mut self) {
        if self.sound_auto {
            if let Some(o) = self.sound_options().into_iter().find(|o| o.suggested) {
                self.sound = o.choice;
            }
        }
    }

    /// Which of `options` the sound choice is, if one (not while "Choose apps…" is open).
    fn picked_sound(&self, options: &[SoundOption]) -> Option<usize> {
        if self.sound_custom {
            return None;
        }
        let same = |a: &[String], b: &[String]| {
            a.len() == b.len() && a.iter().all(|x| b.iter().any(|y| y.eq_ignore_ascii_case(x)))
        };
        options.iter().position(|o| {
            o.choice.mode == self.sound.mode
                && match self.sound.mode {
                    SoundMode::Except => same(&o.choice.except, &self.sound.except),
                    SoundMode::Only => same(&o.choice.only, &self.sound.only),
                    _ => true,
                }
        })
    }

    /// Changes what's shared. When the sound was "this window's app" or "the
    /// apps on this screen", it follows to the new window or screen.
    fn change_capture(&mut self, change: impl FnOnce(&mut Self)) {
        change(self);
        self.h_error = None;
        if self.sound_follows && !self.sound_custom {
            if let Some(o) = self.sound_options().into_iter().find(|o| o.id == "window" || o.id == "screen") {
                self.sound = o.choice;
            }
        }
        self.auto_sound();
    }

    /// The few sound choices that fit what's being shared, most fitting first.
    fn sound_options(&self) -> Vec<SoundOption> {
        let mut out = Vec::new();
        if crate::audio::apps_supported() {
            // Sharing one window: its app's sound.
            let shared_app = self
                .pick_window
                .then(|| self.window_id.as_ref())
                .flatten()
                .and_then(|id| self.windows.iter().find(|w| &w.id == id))
                .map(|w| w.app.clone())
                .filter(|a| !a.is_empty());
            if let Some(app) = shared_app {
                out.push(SoundOption {
                    id: "window",
                    title: trf!("Only {}", "Só {}", app_name(&app)),
                    detail: tr!("Just the sound of the window you share.", "Só o som da janela que você compartilha.").into(),
                    choice: SoundChoice { mode: SoundMode::Only, only: vec![app], except: self.sound.except.clone() },
                    suggested: true,
                });
            }
            // Sharing one of several screens: the apps with a window on it.
            if !self.pick_window && !self.pick_device && self.screens.len() > 1 {
                let mut on_screen: Vec<String> = Vec::new();
                for (exe, m) in &self.window_screens {
                    // Only apps that make sound: a launcher or a tool window says nothing friends want.
                    if *m == self.monitor
                        && self.apps.iter().any(|a| a.exe.eq_ignore_ascii_case(exe))
                        && !self.is_voice(exe)
                        && !is_shell_app(exe)
                        && !on_screen.iter().any(|e| e.eq_ignore_ascii_case(exe))
                    {
                        on_screen.push(exe.clone());
                    }
                }
                if !on_screen.is_empty() {
                    out.push(SoundOption {
                        id: "screen",
                        title: trf!("Only apps on Screen {}", "Só os apps da Tela {}", self.monitor + 1),
                        detail: name_list(&on_screen),
                        choice: SoundChoice {
                            mode: SoundMode::Only,
                            only: on_screen,
                            except: self.sound.except.clone(),
                        },
                        suggested: true,
                    });
                }
            }
            // A voice chat is running (or something records the mic): everything but it.
            let candidates = self.voice_candidates();
            let voice: Vec<String> =
                candidates.iter().filter(|(e, _)| self.is_voice(e)).map(|(e, _)| e.clone()).collect();
            if !candidates.is_empty() {
                let suggested = out.is_empty() && !voice.is_empty();
                out.push(SoundOption {
                    id: "no-voice",
                    title: tr!("Everything except voice chat", "Tudo, menos o chat de voz").into(),
                    detail: if voice.is_empty() {
                        tr!(
                            "Nothing left out yet: pick the voice chats below.",
                            "Nada ficou de fora ainda: escolha os chats de voz abaixo.",
                        ).into()
                    } else {
                        trf!(
                            "Left out: {}. Friends won't hear themselves.",
                            "De fora: {}. Os amigos não vão ouvir a própria voz.", name_list(&voice))
                    },
                    choice: SoundChoice { mode: SoundMode::Except, except: voice, only: self.sound.only.clone() },
                    suggested,
                });
            }
        }
        let voice_running: Vec<String> = self
            .voice_candidates()
            .into_iter()
            .filter(|(e, _)| self.is_voice(e) && self.apps.iter().any(|a| a.exe.eq_ignore_ascii_case(e)))
            .map(|(e, _)| e)
            .collect();
        out.push(SoundOption {
            id: "all",
            title: tr!("Everything", "Tudo").into(),
            detail: if voice_running.is_empty() {
                tr!("All the sound this PC plays.", "Todo o som deste PC.").into()
            } else {
                trf!("Includes {}: friends will hear themselves.", "Inclui {}: os amigos vão ouvir a própria voz.", name_list(&voice_running))
            },
            choice: SoundChoice { mode: SoundMode::All, ..self.sound.clone() },
            suggested: false,
        });
        out.push(SoundOption {
            id: "off",
            title: tr!("No sound", "Sem som").into(),
            detail: tr!("Picture only.", "Só a imagem.").into(),
            choice: SoundChoice { mode: SoundMode::Off, ..self.sound.clone() },
            suggested: false,
        });
        out
    }

    /// Looks for cameras in the background (on Windows that asks ffmpeg, which takes a moment).
    fn refresh_cameras(&mut self, cx: &mut Context<Self>) {
        let found = cx.background_executor().spawn(async { crate::capture::cameras() });
        self._cameras_task = Some(cx.spawn(async move |this, cx| {
            let cams = found.await;
            let _ = this.update(cx, |s, cx| {
                s.cameras = Some(cams);
                cx.notify();
            });
        }));
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        let fields = self.fields();
        let Some(at) = fields.iter().position(|f| f.focus_handle(cx).is_focused(window)) else {
            // A chip or button has the keyboard: Enter presses it (gpui clicks it).
            cx.propagate();
            return;
        };
        match self.tab {
            Tab::Setup => self.finish_setup(window, cx),
            Tab::Watch => self.submit_watch(window, cx),
            // Going live shows the screen to others: Enter only moves to the
            // next field, and Ctrl+Enter or the button goes live.
            Tab::Host => {
                let next = fields[(at + 1) % fields.len()].focus_handle(cx);
                window.focus(&next, cx);
            }
            Tab::Settings => self.save_settings(window, cx),
        }
    }

    /// Marks the server address when it can't be read (e.g. a saved one that
    /// was edited by hand), instead of acting as if there were none.
    fn check_server(&mut self, cx: &mut Context<Self>) {
        let text = self.server.read(cx).text();
        if text.trim().is_empty() {
            return;
        }
        if let Err(e) = Server::parse(text.trim()) {
            self.server.update(cx, |f, cx| f.set_error(trf!("This address can't be read: {e}", "Não dá para ler este endereço: {e}"), cx));
        }
    }

    /// Sends the user to Settings with a reason about the server address, e.g. none yet.
    fn need_settings(&mut self, why: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Settings, window, cx);
        self.server.update(cx, |f, cx| f.set_error(why, cx));
        window.focus(&self.server.focus_handle(cx), cx);
        cx.notify();
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let my_nick = normalize_nick(&self.my_nick.read(cx).text());
        let server = self.server.read(cx).text().trim().to_string();
        let password = self.server_password.read(cx).text();
        if !my_nick.is_empty() && !valid_nick(&my_nick) {
            self.my_nick.update(cx, |f, cx| f.set_error(tr!("Use 2-32 letters, digits, - or _.", "Use de 2 a 32 letras (sem acento), números, - ou _."), cx));
            window.focus(&self.my_nick.focus_handle(cx), cx);
            return;
        }
        if !server.is_empty() {
            if let Err(e) = Server::parse(&server) {
                self.server.update(cx, |f, cx| f.set_error(format!("{e}"), cx));
                window.focus(&self.server.focus_handle(cx), cx);
                return;
            }
        }
        let _ = Config::update(|c| {
            if !my_nick.is_empty() {
                c.set_nick(Some(my_nick));
            }
            if crate::config::BUILT_IN_SERVER != Some(server.as_str()) {
                c.server = (!server.is_empty()).then(|| server.clone());
            }
            if !server.is_empty() {
                if password.is_empty() {
                    c.server_passwords.remove(&server);
                } else {
                    c.server_passwords.insert(server, password);
                }
            }
        });
        self.settings_before = None; // saved: keep what was typed
        let back = self.back_to;
        self.set_tab(back, window, cx);
    }

    /// The first-run screen's Continue: a server is needed; its password isn't.
    fn finish_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.server.read(cx).text().trim().to_string();
        let password = self.server_password.read(cx).text();
        if server.is_empty() {
            self.server.update(cx, |f, cx| f.set_error(tr!(
                "Type the server address, or skip for now.",
                "Digite o endereço do servidor, ou pule por enquanto.",
            ), cx));
            window.focus(&self.server.focus_handle(cx), cx);
            return;
        }
        if let Err(e) = Server::parse(&server) {
            self.server.update(cx, |f, cx| f.set_error(format!("{e}"), cx));
            window.focus(&self.server.focus_handle(cx), cx);
            return;
        }
        let _ = Config::update(|c| {
            c.setup_done = true;
            if crate::config::BUILT_IN_SERVER != Some(server.as_str()) {
                c.server = Some(server.clone());
            }
            if !password.is_empty() {
                c.server_passwords.insert(server, password);
            }
        });
        self.set_tab(Tab::Watch, window, cx);
    }

    /// The first-run screen's "Skip for now": no server (stream on this
    /// network only, or watch from a link); Settings still has the fields.
    fn skip_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = Config::update(|c| c.setup_done = true);
        self.server.update(cx, |f, cx| f.clear_error(cx));
        self.set_tab(Tab::Watch, window, cx);
    }

    /// Esc on the home screen: Settings closes without saving.
    fn home_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == Tab::Settings {
            let back = self.back_to;
            self.set_tab(back, window, cx);
        }
    }

    // ---- Watching ----

    fn submit_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A share link pasted where the nick goes: its nick, on its server.
        if let Some(link) = crate::link::WatchLink::parse(&self.nick.read(cx).text()) {
            match link {
                Ok(l) => {
                    let nick = l.nick.clone();
                    self.nick.update(cx, |f, cx| f.set_text(&nick, cx));
                    self.watch_link(l, window, cx);
                }
                Err(e) => {
                    self.nick.update(cx, |f, cx| f.set_error(trf!("This link can't be read: {e}", "Não dá para ler este link: {e}"), cx));
                    cx.notify();
                }
            }
            return;
        }
        let nick = normalize_nick(&self.nick.read(cx).text());
        let password = self.password.read(cx).text();
        let server_text = self.server.read(cx).text();
        if !valid_nick(&nick) {
            self.nick.update(cx, |f, cx| f.set_error(tr!(
                "Type your friend's name: 2-32 letters, digits, - or _.",
                "Digite o nome do seu amigo: de 2 a 32 letras (sem acento), números, - ou _.",
            ), cx));
            window.focus(&self.nick.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        if server_text.trim().is_empty() {
            self.need_settings(tr!("First, the server your friends use.", "Primeiro, o servidor que seus amigos usam.").into(), window, cx);
            return;
        }
        let server = match Server::parse(&server_text) {
            Ok(s) => s,
            Err(e) => {
                self.need_settings(format!("{e}"), window, cx);
                return;
            }
        };
        let my_nick = normalize_nick(&self.my_nick.read(cx).text());
        let mut recent = Vec::new();
        if Config::update(|c| {
            c.watched(&nick);
            recent = c.recent();
        })
        .is_ok()
        {
            self.recent = recent;
        }
        let p = WatchParams {
            server,
            nick,
            viewer_nick: (!my_nick.is_empty()).then_some(my_nick),
            password: (!password.is_empty()).then_some(password),
            swdec: self.launch.swdec,
            audio: self.launch.audio,
            bt601: self.launch.bt601,
        };
        self.start_watch(p, window, cx);
    }

    /// Watches the host a share link names, on its server.
    fn watch_link(&mut self, l: crate::link::WatchLink, window: &mut Window, cx: &mut Context<Self>) {
        let server = Server::from_link(&l);
        // The link's server may have just become this computer's.
        if self.server.read(cx).text().trim().is_empty() {
            if let Some(s) = Config::load().server {
                self.server.update(cx, |f, cx| f.set_text(&s, cx));
            }
        }
        let my_nick = normalize_nick(&self.my_nick.read(cx).text());
        let mut recent = Vec::new();
        if Config::update(|c| {
            c.watched(&l.nick);
            recent = c.recent();
        })
        .is_ok()
        {
            self.recent = recent;
        }
        let password = self.password.read(cx).text();
        let p = WatchParams {
            server,
            nick: l.nick,
            viewer_nick: (!my_nick.is_empty()).then_some(my_nick),
            password: (!password.is_empty()).then_some(password),
            swdec: self.launch.swdec,
            audio: self.launch.audio,
            bt601: self.launch.bt601,
        };
        self.start_watch(p, window, cx);
    }

    fn start_watch(&mut self, p: WatchParams, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::bounded::<Event>(8);
        let nick = p.nick.clone();
        let notify = Arc::new(move |e: Event| {
            let _ = tx.try_send(e);
        });
        let watch = match Watch::start(p, notify) {
            Ok(w) => w,
            Err(e) => {
                self.error = Some(format!("{e:#}").into());
                cx.notify();
                return;
            }
        };
        let events = cx.spawn(async move |this, cx| {
            while let Ok(ev) = rx.recv().await {
                if this.update(cx, |s, cx| s.on_watch_event(ev, cx)).is_err() {
                    break;
                }
            }
        });
        self.error = None;
        watch.set_volume(if self.muted { 0.0 } else { self.volume });
        self.watching = Some(Watching {
            watch,
            nick,
            picture: Picture::default(),
            stats_at: Instant::now(),
            shown: 0,
            fps: 0.0,
            mbps: 0.0,
            res: None,
            decode_ms: 0,
            rtt_ms: 0,
            jitter_ms: 0,
            dropped: 0,
            dropped_s: 0,
            cam: CamImage::default(),
            resuming: None,
            zoom: Zoom::default(),
            pan_from: None,
            _events: events,
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Minimized (or on another virtual desktop), nobody sees the video: it
    /// stops until the window is back. The sound goes on.
    fn on_visibility(&mut self, v: gpui::WindowVisibility, window: &mut Window, cx: &mut Context<Self>) {
        if !v.is_visible() {
            self._hidden_task = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(PAUSE_HIDDEN_AFTER).await;
                let _ = this.update_in(cx, |s, window, _| {
                    if let Some(w) = &s.watching {
                        w.watch.pause_video(true);
                        // The taskbar still shows the title.
                        window.set_window_title(&trf!("{} · video paused — shoulder", "{} · vídeo pausado — shoulder", w.nick));
                    }
                    if let Some(p) = s.live.as_ref().and_then(|l| l.preview.as_ref()) {
                        p.watch.pause_video(true);
                    }
                });
            }));
            return;
        }
        self._hidden_task = None;
        let mut resumed = false;
        if let Some(w) = self.watching.as_mut().filter(|w| w.watch.video_paused()) {
            w.watch.pause_video(false);
            w.resuming = Some(Resuming::start());
            // Count from now, not across the pause.
            w.watch.shared.bytes.store(0, Relaxed);
            (w.shown, w.fps, w.mbps, w.stats_at) = (0, 0.0, 0.0, Instant::now());
            resumed = true;
        }
        if let Some(p) = self.live.as_mut().and_then(|l| l.preview.as_mut()).filter(|p| p.watch.video_paused()) {
            p.watch.pause_video(false);
            p.resuming = Some(Resuming::start());
            resumed = true;
        }
        if resumed {
            self._hidden_task = Some(cx.spawn(async move |this, cx| {
                // With no new pictures, nothing else redraws the window.
                cx.background_executor().timer(RESUMING_MAX).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
            cx.notify();
        }
    }

    fn on_watch_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        let Some(w) = self.watching.as_mut() else { return };
        match ev {
            Event::Frame => {
                if let Some(f) = w.watch.shared.take_frame() {
                    w.res = Some(f.source);
                    if let Some(r) = &mut w.resuming {
                        r.got_frame(f.received_at);
                    }
                    if let Some(t) = f.received_at {
                        w.decode_ms = t.elapsed().as_millis() as u64;
                    }
                    let Some(buf) = image::RgbaImage::from_raw(f.w, f.h, f.bgra) else { return };
                    let img = Arc::new(RenderImage::new([image::Frame::new(buf)]));
                    w.picture.set(img);
                    w.shown += 1;
                    cx.notify();
                }
            }
            Event::Cam => {
                if w.cam.update(&w.watch.shared) && !self.cam_hidden {
                    cx.notify();
                }
            }
            Event::State => {
                match w.watch.shared.state() {
                    State::NeedPassword => {
                        self.stop_watch("");
                        self.password.update(cx, |f, cx| f.set_error(tr!("This stream has a password: type it here.", "Esta transmissão tem senha: digite aqui."), cx));
                    }
                    State::WrongPassword => {
                        self.stop_watch("");
                        self.password.update(cx, |f, cx| f.set_error(tr!("Wrong password.", "Senha incorreta."), cx));
                    }
                    _ => {}
                }
                cx.notify();
            }
        }
    }

    fn save_volume(&self) {
        let (v, m) = (self.volume, self.muted);
        let _ = Config::update(|c| {
            c.watch_volume = Some(v);
            c.watch_muted = m;
        });
    }

    /// Watching: C hides or shows the host's camera. Live: C turns yours off or on.
    fn toggle_camera(&mut self, _: &ToggleCamera, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(l) = self.live.as_mut() {
            if l.has_cam {
                l.cam_on = !l.cam_on;
                l.cam_status = None;
                l.hosting.set_camera(l.cam_on);
                cx.notify();
            }
            return;
        }
        self.cam_hidden = !self.cam_hidden;
        let hidden = self.cam_hidden;
        let _ = Config::update(|c| c.watch_cam_hidden = hidden);
        self.show_controls(cx);
    }

    /// Moves the host's camera to the next corner.
    fn move_camera(&mut self, cx: &mut Context<Self>) {
        self.cam_corner = (self.cam_corner + 1) % 4;
        let corner = self.cam_corner;
        let _ = Config::update(|c| c.watch_cam_corner = corner);
        cx.notify();
    }

    fn apply_volume(&mut self, cx: &mut Context<Self>) {
        let v = if self.muted { 0.0 } else { self.volume };
        if let Some(w) = &self.watching {
            w.watch.set_volume(v);
        }
        self.show_controls(cx);
    }

    /// Zooms the picture around `at`, a point in the window (default: the middle).
    fn zoom_by(&mut self, factor: f32, at: Option<gpui::Point<Pixels>>, window: &Window, cx: &mut Context<Self>) {
        let Some(w) = self.watching.as_mut().filter(|w| w.picture.image.is_some()) else { return };
        let win = window.viewport_size();
        let at = at.map_or((0.5, 0.5), |p| (p.x / win.width, p.y / win.height));
        w.zoom.by(factor, at, w.fit_share(window));
        self.show_controls(cx);
    }

    fn zoom_in(&mut self, _: &ZoomIn, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by(ZOOM_STEP, None, window, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by(1. / ZOOM_STEP, None, window, cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(w) = self.watching.as_mut() {
            w.zoom = Zoom::default();
            self.show_controls(cx);
        }
    }

    /// Shows the controls for a few seconds.
    fn show_controls(&mut self, cx: &mut Context<Self>) {
        self.controls_shown = Some(Instant::now());
        self._controls_hide = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTROLS_SHOWN + Duration::from_millis(50)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
        cx.notify();
    }

    /// Shows the title bar for a few seconds, while watching.
    fn show_top(&mut self, cx: &mut Context<Self>) {
        self.top_shown = Some(Instant::now());
        self._top_hide = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BAR_LINGER + Duration::from_millis(50)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
        cx.notify();
    }

    fn toggle_bars_pinned(&mut self, cx: &mut Context<Self>) {
        self.bars_pinned = !self.bars_pinned;
        let pinned = self.bars_pinned;
        let _ = Config::update(|c| c.watch_bars_pinned = pinned);
        self.show_controls(cx);
    }

    /// While watching, the bars come up when the mouse goes near their edge.
    fn watch_mouse_moved(&mut self, e: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        if let Some(w) = self.watching.as_mut() {
            if e.pressed_button != Some(MouseButton::Left) {
                w.pan_from = None;
            } else if let Some(from) = w.pan_from.replace(e.position) {
                let win = window.viewport_size();
                let by = e.position - from;
                w.zoom.pan(by.x / win.width, by.y / win.height, w.fit_share(window));
                cx.notify();
            }
        }
        let y = f32::from(e.position.y);
        let h = f32::from(window.viewport_size().height);
        let fresh = |t: Option<Instant>| t.is_none_or(|t| t.elapsed() > Duration::from_millis(300));
        if y < TITLEBAR + 16. && fresh(self.top_shown) {
            self.show_top(cx);
        }
        if y > h - BOTTOM_ZONE && fresh(self.controls_shown) {
            self.show_controls(cx);
        }
    }

    fn toggle_mute(&mut self, _: &ToggleMute, _: &mut Window, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        if !self.muted && self.volume < 0.05 {
            self.volume = 0.5;
        }
        self.apply_volume(cx);
    }

    fn toggle_stats(&mut self, _: &ToggleStats, _: &mut Window, cx: &mut Context<Self>) {
        self.show_stats = !self.show_stats;
        self.show_controls(cx);
    }

    fn change_volume(&mut self, by: f32, cx: &mut Context<Self>) {
        self.volume = ((self.volume + by) * 20.0).round().clamp(0.0, 20.0) / 20.0;
        self.muted = self.volume == 0.0;
        self.apply_volume(cx);
    }

    fn volume_up(&mut self, _: &VolumeUp, _: &mut Window, cx: &mut Context<Self>) {
        self.change_volume(0.1, cx);
    }

    fn volume_down(&mut self, _: &VolumeDown, _: &mut Window, cx: &mut Context<Self>) {
        self.change_volume(-0.1, cx);
    }

    fn stop_watch(&mut self, error: &str) {
        if self.watching.is_some() {
            self.save_volume();
        }
        self.watching = None; // drops the Watch: network, decoder and audio stop
        self.error = (!error.is_empty()).then(|| SharedString::from(error.to_string()));
    }

    fn back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_fullscreen() {
            window.toggle_fullscreen();
            return;
        }
        let password_error = self.password.read(cx).error().is_some();
        self.stop_watch("");
        let target = if password_error { &self.password } else { &self.nick };
        window.focus(&target.focus_handle(cx), cx);
        window.set_window_title("shoulder");
        cx.notify();
    }

    // ---- Hosting ----

    fn go_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.is_some() {
            return;
        }
        let nick = normalize_nick(&self.my_nick.read(cx).text());
        let password = self.h_password.read(cx).text();
        let server_text = self.server.read(cx).text().trim().to_string();
        let server_password = self.server_password.read(cx).text();
        if !valid_nick(&nick) {
            self.my_nick.update(cx, |f, cx| f.set_error(tr!(
                "Pick a name: 2-32 letters, digits, - or _.",
                "Escolha um nome: de 2 a 32 letras (sem acento), números, - ou _.",
            ), cx));
            window.focus(&self.my_nick.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        if !server_text.is_empty() {
            if let Err(e) = Server::parse(&server_text) {
                self.need_settings(format!("{e}"), window, cx);
                return;
            }
        }
        let preview_params = WatchParams {
            server: Server::parse(if server_text.is_empty() { "127.0.0.1:4433" } else { &server_text })
                .expect("checked above"),
            nick: nick.clone(),
            viewer_nick: Some("(preview)".into()),
            password: (!password.is_empty()).then(|| password.clone()),
            swdec: false,
            audio: false,
            bt601: false,
        };
        let app_audio = match self.sound.mode {
            SoundMode::Off | SoundMode::All => crate::audio::AppAudio::All,
            SoundMode::Except if self.sound.except.is_empty() => {
                self.h_error = Some(tr!(
                    "Pick the apps friends shouldn't hear (e.g. Discord).",
                    "Escolha os apps que os amigos não devem ouvir (ex.: Discord).",
                ).into());
                cx.notify();
                return;
            }
            SoundMode::Except => crate::audio::AppAudio::Except(self.sound.except.clone()),
            SoundMode::Only if self.sound.only.is_empty() => {
                self.h_error = Some(tr!(
                    "Pick the apps friends should hear (e.g. your game).",
                    "Escolha os apps que os amigos devem ouvir (ex.: seu jogo).",
                ).into());
                cx.notify();
                return;
            }
            SoundMode::Only => crate::audio::AppAudio::Only(self.sound.only.clone()),
        };
        let device = if self.pick_device {
            let Some(d) = self.device.clone() else {
                self.h_error = Some(tr!(
                    "Pick the device to send, or switch back to the screen.",
                    "Escolha o dispositivo a enviar, ou volte para a tela.",
                ).into());
                cx.notify();
                return;
            };
            if self.camera.as_ref() == Some(&d) {
                self.h_error = Some(tr!(
                    "That device is also picked as the camera: pick another, or turn the camera off.",
                    "Esse dispositivo também está escolhido como câmera: escolha outro, ou desligue a câmera.",
                ).into());
                cx.notify();
                return;
            }
            Some(d)
        } else {
            None
        };
        let window_target = if self.pick_window {
            let Some(id) = self.window_id.clone() else {
                self.h_error = Some(tr!(
                    "Pick a window to share, or switch back to Screen.",
                    "Escolha uma janela para compartilhar, ou volte para Tela.",
                ).into());
                cx.notify();
                return;
            };
            Some(id)
        } else {
            None
        };
        let q = self.quality;
        let pause_hotkey = self.pause_hotkey;
        let camera = self.camera.clone();
        {
            let (pw, sound, monitor, camera) = (password.clone(), self.sound.clone(), self.monitor, camera.clone());
            let dev = self.device.clone();
            let (kept, added) = (self.voice_kept.clone(), self.voice_added.clone());
            let _ = Config::update(|c| {
                c.host_camera = camera;
                c.host_device = dev;
                c.host_password = (!pw.is_empty()).then_some(pw);
                c.host_quality = Some(q);
                c.host_sound = Some(sound);
                c.host_voice_kept = kept;
                c.host_voice_added = added;
                c.host_monitor = Some(monitor);
                c.host_pause_hotkey = pause_hotkey;
            });
        }
        let args = HostArgs {
            nick: Some(nick.clone()),
            password: (!password.is_empty()).then_some(password),
            local: server_text.is_empty(),
            server: (!server_text.is_empty()).then_some(server_text),
            server_password: (!server_password.is_empty()).then_some(server_password),
            listen: "0.0.0.0:4433".parse().unwrap(),
            public: None,
            fps: q.fps,
            bitrate: format!("{}M", q.mbps),
            height: q.height,
            monitor: self.monitor,
            encoder: "auto".into(),
            codec: "auto".into(),
            capture: "auto".into(),
            display: None,
            window: window_target,
            no_audio: self.sound.mode == SoundMode::Off,
            audio_source: None,
            audio_only: match &app_audio {
                crate::audio::AppAudio::Only(v) => v.clone(),
                _ => Vec::new(),
            },
            audio_except: match &app_audio {
                crate::audio::AppAudio::Except(v) => v.clone(),
                _ => Vec::new(),
            },
            camera: camera.clone(),
            device,
        };
        let (tx, rx) = async_channel::unbounded::<HostMsg>();
        #[cfg(windows)]
        let hotkey = if pause_hotkey {
            let tx = tx.clone();
            crate::win::register_pause_hotkey(move || {
                let _ = tx.try_send(HostMsg::TogglePause);
            })
        } else {
            None
        };
        let report = {
            let tx = tx.clone();
            Arc::new(move |e: HostEvent| {
                let _ = tx.try_send(HostMsg::Event(e));
            })
        };
        let ended = move |r: Option<String>| {
            let _ = tx.try_send(HostMsg::Ended(r));
        };
        let hosting = match Hosting::start(args, report, ended) {
            Ok(h) => h,
            Err(e) => {
                self.h_error = Some(format!("{e:#}").into());
                cx.notify();
                return;
            }
        };
        let events = cx.spawn(async move |this, cx| {
            while let Ok(m) = rx.recv().await {
                if this.update(cx, |s, cx| s.on_host_msg(m, cx)).is_err() {
                    break;
                }
            }
        });
        self.h_error = None;
        self.live = Some(Live {
            hosting,
            paused: false,
            nick,
            server: None,
            protected: false,
            lan_only_port: None,
            share_web: None,
            share_app: None,
            copied_at: None,
            encoder: None,
            codec_note: None,
            bitrate_note: None,
            audio: None,
            has_cam: camera.is_some(),
            cam_on: camera.is_some(),
            cam_status: None,
            viewers: 0,
            fps: 0.0,
            mbps: 0.0,
            slow_at: None,
            viewer_notice: None,
            watchers: Vec::new(),
            lagging: HashMap::new(),
            restarted: None,
            started: Instant::now(),
            live_since: None,
            sharing: self.share_label(),
            mbps_history: Vec::new(),
            preview_params,
            preview: None,
            #[cfg(windows)]
            _hotkey: hotkey,
            _events: events,
            _tick: cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }),
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_host_msg(&mut self, m: HostMsg, cx: &mut Context<Self>) {
        let Some(l) = self.live.as_mut() else { return };
        match m {
            HostMsg::Event(e) => match e {
                HostEvent::Live { server, protected, lan_only_port, .. } => {
                    l.server = Some(server);
                    l.live_since.get_or_insert_with(Instant::now);
                    l.protected = protected;
                    l.lan_only_port = lan_only_port;
                }
                HostEvent::Share { web, app } => {
                    l.share_web = web;
                    l.share_app = Some(app);
                }
                HostEvent::Capture { encoder, codec, best, fps, mbps, chosen_mbps, lowered, detail } => {
                    let res = match self.quality.height {
                        Some(h) => format!("{h}p"),
                        None => tr!("native", "nativa").into(),
                    };
                    let mut s = format!(
                        "{} {} · {res} · {fps} fps · {chosen_mbps:.0} Mbps",
                        encoder_label(encoder),
                        codec.label()
                    );
                    l.bitrate_note = lowered.map(|why| {
                        trf!(
                            "Sending {mbps:.1} Mbps for now ({why}). It goes back up to {chosen_mbps:.0} by itself when things get better.",
                            "Enviando {mbps:.1} Mbps por enquanto ({why}). Volta sozinho para {chosen_mbps:.0} quando \
                             melhorar."
                        )
                    });
                    if let Some(d) = detail {
                        s.push_str(&format!(" · {d}"));
                    }
                    l.encoder = Some(s);
                    l.codec_note = (codec != best).then(|| {
                        trf!(
                            "Sending {} because someone watching can't play {}. It goes back to {} when they leave.",
                            "Enviando {} porque alguém que está assistindo não consegue reproduzir {}. Volta para {} quando \
                             essa pessoa sair.",
                            codec.label(),
                            best.label(),
                            best.label()
                        )
                    });
                }
                HostEvent::Audio(a) => l.audio = Some(a),
                HostEvent::Camera(c) => {
                    l.cam_on = c.is_ok();
                    l.cam_status = Some(c);
                }
                HostEvent::Viewers(n) => l.viewers = n,
                HostEvent::ViewerJoined(nick) if nick != "(preview)" => {
                    l.viewer_notice = Some((Instant::now(), trf!("{nick} joined", "{nick} entrou")));
                    l.watchers.push((nick, Instant::now()));
                }
                HostEvent::ViewerLeft(nick) if nick != "(preview)" => {
                    l.viewer_notice = Some((Instant::now(), trf!("{nick} left", "{nick} saiu")));
                    // Two friends can share a nick ("a friend"): one goes.
                    if let Some(i) = l.watchers.iter().position(|(w, _)| w == &nick) {
                        l.watchers.remove(i);
                    }
                    if !l.watchers.iter().any(|(w, _)| w == &nick) {
                        l.lagging.remove(&nick);
                    }
                }
                HostEvent::Struggling(nick) => {
                    l.lagging.insert(nick, Instant::now());
                }
                HostEvent::ViewerJoined(_) | HostEvent::ViewerLeft(_) => {}
                HostEvent::Sending { fps, mbps, .. } => {
                    l.fps = fps;
                    l.mbps = mbps;
                    l.mbps_history.push(mbps as f32);
                    if l.mbps_history.len() > MBPS_HISTORY {
                        l.mbps_history.remove(0);
                    }
                }
                HostEvent::Slow => l.slow_at = Some(Instant::now()),
                HostEvent::Restarted(why) => l.restarted = Some((Instant::now(), why)),
            },
            HostMsg::Ended(why) => {
                self.live = None;
                #[cfg(windows)]
                if let Some(t) = &self.tray {
                    // The window stays hidden: coming up by itself could push
                    // a fullscreen game back.
                    let why = why
                        .as_deref()
                        .unwrap_or(tr!("Open Shoulder to go live again.", "Abra o Shoulder para entrar ao vivo de novo."));
                    t.tray.announce(TrayState { tip: trf!("The stream ended. {why}", "A transmissão terminou. {why}"), paused: None });
                }
                self.h_error = why.map(SharedString::from);
            }
            #[cfg(windows)]
            HostMsg::TogglePause => {
                l.paused = !l.paused;
                l.hosting.set_paused(l.paused);
            }
        }
        #[cfg(windows)]
        self.update_tray();
        cx.notify();
    }

    /// Hides the window, leaving an icon near the clock that brings it back.
    /// The stream goes on.
    #[cfg(windows)]
    fn hide_to_tray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Some(state) = self.live.as_ref().map(tray_state) else { return };
        let hwnd = match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get() as usize,
            _ => return window.minimize_window(),
        };
        let (tx, rx) = async_channel::unbounded();
        let tray = Tray::show(state, move |e| {
            let _ = tx.try_send(e);
        });
        // Without an icon there would be no way back.
        let Some(tray) = tray else { return window.minimize_window() };
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Ok(e) = rx.recv().await {
                let front = !matches!(e, TrayEvent::Lost);
                match this.update_in(cx, |s, window, cx| s.on_tray(e, window, cx)) {
                    Ok(true) => {
                        crate::tray::show_window(hwnd, front);
                        // Last: it drops this task.
                        let _ = this.update(cx, |s, _| s.tray = None);
                        return;
                    }
                    Ok(false) => {}
                    Err(_) => return,
                }
            }
        });
        self.tray = Some(InTray { tray, _events: events });
        crate::tray::hide_window(hwnd);
    }

    /// Whether the window should come back.
    #[cfg(windows)]
    fn on_tray(&mut self, e: TrayEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match e {
            TrayEvent::Open | TrayEvent::Lost => true,
            TrayEvent::TogglePause => {
                self.toggle_pause(&TogglePause, window, cx);
                self.update_tray();
                false
            }
            TrayEvent::Stop => {
                // It may have ended by itself with the menu open.
                if self.live.is_some() {
                    self.stop_live(window, cx);
                }
                true
            }
        }
    }

    #[cfg(windows)]
    fn update_tray(&self) {
        if let (Some(t), Some(l)) = (&self.tray, &self.live) {
            t.tray.set(tray_state(l));
        }
    }

    fn toggle_pause(&mut self, _: &TogglePause, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(l) = self.live.as_mut() {
            l.paused = !l.paused;
            l.hosting.set_paused(l.paused);
            cx.notify();
        }
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        let Some(l) = self.live.as_mut() else { return };
        if l.preview.take().is_some() {
            cx.notify();
            return;
        }
        let (tx, rx) = async_channel::bounded::<Event>(8);
        let notify = Arc::new(move |e: Event| {
            let _ = tx.try_send(e);
        });
        match Watch::start(l.preview_params.clone(), notify) {
            Ok(watch) => {
                let events = cx.spawn(async move |this, cx| {
                    while let Ok(ev) = rx.recv().await {
                        if this.update(cx, |s, cx| s.on_preview_event(ev, cx)).is_err() {
                            break;
                        }
                    }
                });
                l.preview = Some(Preview { watch, picture: Picture::default(), cam: CamImage::default(), resuming: None, _events: events });
            }
            Err(e) => l.restarted = Some((Instant::now(), trf!("preview failed: {e:#}", "a prévia falhou: {e:#}"))),
        }
        cx.notify();
    }

    fn on_preview_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        let Some(p) = self.live.as_mut().and_then(|l| l.preview.as_mut()) else { return };
        if let Event::Frame = ev {
            if let Some(f) = p.watch.shared.take_frame() {
                if let Some(r) = &mut p.resuming {
                    r.got_frame(f.received_at);
                }
                let Some(buf) = image::RgbaImage::from_raw(f.w, f.h, f.bgra) else { return };
                let img = Arc::new(RenderImage::new([image::Frame::new(buf)]));
                p.picture.set(img);
            }
        }
        if let Event::Cam = ev {
            p.cam.update(&p.watch.shared);
        }
        cx.notify();
    }

    fn stop_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live = None; // waits for ffmpeg to stop and the server to hear goodbye
        window.set_window_title("shoulder");
        self.focus_first(window, cx);
        cx.notify();
    }

    fn toggle_fullscreen(&mut self, _: &ToggleFullscreen, window: &mut Window, _: &mut Context<Self>) {
        window.toggle_fullscreen();
    }

    /// Tab and Shift+Tab: the fields, chips and buttons, in the order they're drawn.
    fn focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
    }

    fn focus_prev(&mut self, _: &FocusPrev, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
    }

    fn show_watch(&mut self, _: &ShowWatch, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Watch, window, cx);
    }

    fn show_host(&mut self, _: &ShowHost, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Host, window, cx);
    }

    fn show_settings(&mut self, _: &ShowSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Settings, window, cx);
    }

    /// Ctrl+Enter (Cmd+Enter): go live from anywhere on the Host tab.
    fn go_live_key(&mut self, _: &GoLive, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == Tab::Host {
            self.go_live(window, cx);
        }
    }

    // ---- Drawing ----

    fn render_home(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_window_title("shoulder");
        for old in self.thumbs_stale.drain(..) {
            let _ = window.drop_image(old);
        }
        self.thumbs_drawn = true;
        // A password problem sends us back here: point at the password field.
        if self.tab == Tab::Watch
            && self.password.read(cx).error().is_some()
            && !self.fields().iter().any(|f| f.focus_handle(cx).is_focused(window))
        {
            window.focus(&self.password.focus_handle(cx), cx);
        }
        let setup = self.tab == Tab::Setup;
        let tabs = div()
            .flex()
            .gap(px(6.))
            .p(px(4.))
            .rounded(px(10.))
            .bg(rgb(PANEL))
            .child(tab_button("tab-watch", tr!("Watch", "Assistir"), self.tab == Tab::Watch).on_click(
                cx.listener(|this, _, window, cx| this.set_tab(Tab::Watch, window, cx)),
            ))
            .child(tab_button("tab-host", tr!("Stream", "Transmitir"), self.tab == Tab::Host).on_click(
                cx.listener(|this, _, window, cx| this.set_tab(Tab::Host, window, cx)),
            ))
            .child(tab_button("tab-settings", tr!("Settings", "Configurações"), self.tab == Tab::Settings).on_click(
                cx.listener(|this, _, window, cx| this.set_tab(Tab::Settings, window, cx)),
            ));
        let (subtitle, body): (&str, AnyElement) = match self.tab {
            Tab::Setup => (tr!(
                "First, the server you and your friends use.",
                "Primeiro, o servidor que você e seus amigos usam.",
            ), self.render_setup(cx).into_any_element()),
            Tab::Watch => (tr!(
                "Watch a friend's stream. Type their name.",
                "Assista à transmissão de um amigo. Digite o nome dele.",
            ), self.render_watch_form(cx).into_any_element()),
            Tab::Host => (
                tr!(
                    "Stream your screen. Friends watch by typing your name.",
                    "Transmita sua tela. Os amigos assistem digitando seu nome.",
                ),
                self.render_host_form(cx).into_any_element(),
            ),
            Tab::Settings => (
                tr!(
                    "Your name and the server you and your friends use.",
                    "Seu nome e o servidor que você e seus amigos usam.",
                ),
                self.render_settings(cx).into_any_element(),
            ),
        };
        let go_live_bar = (self.tab == Tab::Host).then(|| self.render_go_live_bar(cx));
        let page = div()
            .id("home-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                // The header stays put whichever tab is open: same width, at the top.
                div()
                    .w_full()
                    .py(px(28.))
                    .px(px(24.))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(PAGE_W))
                            .flex()
                            .flex_col()
                            .gap(px(18.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(div().text_size(px(30.)).font_weight(gpui::FontWeight::BOLD).child("shoulder"))
                                            .children((!setup).then_some(tabs)),
                                    )
                                    .child(div().text_size(px(15.)).text_color(rgb(MUTED)).child(subtitle)),
                            )
                            .children(self.render_ffmpeg(cx))
                            .child(body),
                    ),
            );
        div()
            .key_context("Home")
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::focus_next))
            .on_action(cx.listener(Self::focus_prev))
            .on_action(cx.listener(Self::show_watch))
            .on_action(cx.listener(Self::show_host))
            .on_action(cx.listener(Self::show_settings))
            .on_action(cx.listener(Self::go_live_key))
            .on_action(cx.listener(Self::home_back))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .child(page)
            .children(go_live_bar)
    }

    fn render_watch_form(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(field(tr!("Friend's name", "Nome do amigo"), &self.nick, cx))
            .children(self.render_recent(cx))
            .child(field(tr!("Password", "Senha"), &self.password, cx))
            .child(self.server_line(cx))
            .children(self.error.clone().map(error_line))
            .child(
                big_button("watch", tr!("Watch", "Assistir"), ACCENT, ACCENT_HOVER)
                    .on_click(cx.listener(|this, _, window, cx| this.submit_watch(window, cx))),
            )
            .child(hint(tr!("Enter to watch", "Enter para assistir")));
        let step = |n: &'static str, title: &'static str, text: &'static str| {
            div()
                .flex()
                .gap(px(12.))
                .child(
                    div()
                        .flex_none()
                        .size(px(24.))
                        .rounded_full()
                        .bg(rgb(0x2a2550))
                        .text_color(rgb(ACCENT_HOVER))
                        .text_size(px(13.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(n),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(14.)).child(title))
                        .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(text)),
                )
        };
        let help = card(tr!("How it works", "Como funciona"))
            .child(step(
                "1",
                tr!("Your friend goes live", "Seu amigo entra ao vivo"),
                tr!(
                    "They open shoulder, pick what to share on the Stream tab and press Go live.",
                    "Ele abre o shoulder, escolhe o que compartilhar na aba Transmitir e aperta Entrar ao vivo.",
                ),
            ))
            .child(step("2", tr!("You type their name", "Você digita o nome dele"), tr!(
                "The name they stream as. A password only if they set one.",
                "O nome que ele usa para transmitir. Senha, só se ele definiu uma.",
            )))
            .child(step(
                "3",
                tr!("Watch", "Assistir"),
                tr!(
                    "If they aren't live yet, it waits and starts by itself. F goes fullscreen, Esc comes back.",
                    "Se ele ainda não estiver ao vivo, o app espera e começa sozinho. F abre em tela cheia, Esc \
                     volta.",
                ),
            ))
            .child(hint(tr!(
                "You both need the same server: it's set once, in Settings.",
                "Vocês dois precisam do mesmo servidor: ele é definido uma vez, em Configurações.",
            )));
        columns(form, help)
    }

    /// The hosts watched lately: one click watches again, × forgets one.
    fn render_recent(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let typed = normalize_nick(&self.nick.read(cx).text());
        // Only one, and it's already typed in: nothing to offer.
        if self.recent.is_empty() || (self.recent.len() == 1 && self.recent[0] == typed) {
            return None;
        }
        let chips: Vec<Stateful<Div>> = self
            .recent
            .iter()
            .map(|n| {
                let (watch, forget) = (n.clone(), n.clone());
                let forget_id = SharedString::from(format!("forget-{n}"));
                chip(format!("recent-{n}").into(), n.clone(), false)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.nick.update(cx, |f, cx| f.set_text(&watch, cx));
                        this.submit_watch(window, cx);
                    }))
                    .child(
                        div()
                            .id(forget_id.clone())
                            .px(px(2.))
                            .text_color(rgb(FAINT))
                            .hover(|s| s.text_color(rgb(TEXT)))
                            .child("×")
                            .tooltip(tooltip(tr!("Forget", "Esquecer")))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = Config::update(|c| c.forget_watched(&forget));
                                    this.recent.retain(|r| r != &forget);
                                    cx.notify();
                                }),
                            )
                            .tag("button", forget_id, tr!("Forget", "Esquecer")),
                    )
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .mt(px(-6.))
                .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Recent", "Recentes")))
                .children(chips),
        )
    }

    /// "Server: … · You: … · Change", leading to Settings.
    fn server_line(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.server.read(cx).text();
        let shown = if !s.trim().is_empty() {
            s.trim().to_string()
        } else if self.tab == Tab::Host {
            tr!("none: this PC will be the server", "nenhum: este PC será o servidor").into()
        } else {
            tr!("not set yet", "ainda não definido").into()
        };
        let me = normalize_nick(&self.my_nick.read(cx).text());
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .child(div().text_color(rgb(MUTED)).child(tr!("Server:", "Servidor:")))
            .child(div().child(shown));
        if self.server.read(cx).error().is_some() {
            row = row.child(div().text_color(rgb(ERROR)).child(tr!("can't be read", "não dá para ler")).tag("error", "server", tr!("can't be read", "não dá para ler")));
        }
        if self.tab == Tab::Watch && !me.is_empty() {
            row = row
                .child(div().text_color(rgb(FAINT)).child("·"))
                .child(div().text_color(rgb(MUTED)).child(tr!("You:", "Você:")))
                .child(div().child(me));
        }
        let change = div()
            .id("change-server")
            .px(px(3.))
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .text_color(rgb(ACCENT_HOVER))
            .cursor_pointer()
            .hover(|s| s.underline())
            .child(tr!("Change", "Alterar"))
            .on_click(cx.listener(|this, _, window, cx| this.set_tab(Tab::Settings, window, cx)))
            .tag("link", "change-server", tr!("Change", "Alterar"));
        row.child(keyboard(change, &"change-server".into()))
    }

    /// First run: the server, before the tabs.
    fn render_setup(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = card(tr!("Connect to a server", "Conectar a um servidor"))
            .child(field(tr!("Server address", "Endereço do servidor"), &self.server, cx))
            .child(field(tr!("Server password (optional)", "Senha do servidor (opcional)"), &self.server_password, cx))
            .child(hint(
                tr!(
                    "Ask whoever runs the server for its address, like play.example.com:4433. \
                 The password is only needed to stream, if the server has one.",
                    "Peça o endereço a quem cuida do servidor, como play.example.com:4433. A senha só é necessária \
                     para transmitir, se o servidor tiver uma.",
                ),
            ))
            .child(
                big_button("setup-continue", tr!("Continue", "Continuar"), ACCENT, ACCENT_HOVER)
                    .on_click(cx.listener(|this, _, window, cx| this.finish_setup(window, cx))),
            )
            .child(
                div().flex().child(
                    chip("setup-skip".into(), tr!("Skip for now", "Pular por enquanto"), false)
                        .on_click(cx.listener(|this, _, window, cx| this.skip_setup(window, cx))),
                ),
            )
            .child(hint(
                tr!(
                    "Skip if a friend sent you a link (paste it on the Watch tab), or to stream on your \
                 local network only. You can change this later in Settings.",
                    "Pule se um amigo te enviou um link (cole na aba Assistir), ou para transmitir só na sua rede \
                     local. Dá para mudar isso depois em Configurações.",
                ),
            ));
        div().w_full().max_w(px(460.)).child(form)
    }

    fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let you = card(tr!("You and the server", "Você e o servidor"))
            .child(field(tr!("Your name", "Seu nome"), &self.my_nick, cx))
            .child(hint(tr!(
                "What friends type to watch you, and what a streamer sees when you watch.",
                "O que os amigos digitam para te assistir, e o que quem transmite vê quando você assiste.",
            )))
            .child(field(tr!("Server address", "Endereço do servidor"), &self.server, cx))
            .child(field(tr!("Server password (optional)", "Senha do servidor (opcional)"), &self.server_password, cx))
            .child(hint(
                tr!(
                    "The address is what the server's owner gave you, like play.example.com:4433. \
                 Server password is only needed to host on it. Leave address empty to host locally.",
                    "O endereço é o que o dono do servidor te passou, como play.example.com:4433. A senha do \
                     servidor só é necessária para transmitir por ele. Deixe o endereço vazio para transmitir na \
                     rede local.",
                ),
            ))
            .child(
                big_button("save", tr!("Save", "Salvar"), ACCENT, ACCENT_HOVER)
                    .on_click(cx.listener(|this, _, window, cx| this.save_settings(window, cx))),
            )
            .child(hint(tr!("Enter to save · Esc to leave without saving", "Enter para salvar · Esc para sair sem salvar")));
        // Nothing here waits for Save: each section acts by itself.
        let app = card(tr!("This app", "Este app"))
            .child(self.render_language_settings(cx))
            .children(self.render_ffmpeg_settings(cx))
            .child(self.render_update_settings(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Diagnostics", "Diagnóstico")))
                    .child(hint(
                        tr!(
                            "Every run keeps a log of how the stream went: frames per second at each step, \
                         and every drop with its cause. If the picture stutters, send the newest file.",
                            "Cada execução guarda um log de como foi a transmissão: quadros por segundo em cada etapa, e \
                             cada perda com sua causa. Se a imagem travar, envie o arquivo mais recente.",
                        ),
                    ))
                    .child(
                        div().flex().child(
                            chip("open-logs".into(), tr!("Open logs folder", "Abrir pasta de logs"), false)
                                .on_click(|_, _, _| open_logs_folder()),
                        ),
                    ),
            )
            // Last: the one thing here that can't be undone.
            .child(self.render_remove_settings(cx));
        columns(you, app)
    }

    /// Which ffmpeg the app uses and, when it's the one the app downloaded,
    /// a way to delete it.
    #[cfg(windows)]
    fn render_ffmpeg_settings(&self, cx: &mut Context<Self>) -> Option<Div> {
        if matches!(self.ffmpeg, Ffmpeg::Checking | Ffmpeg::Downloading(_)) {
            return None;
        }
        let downloaded = crate::getffmpeg::downloaded_size();
        let used = crate::capture::ffmpeg_bin();
        let own = crate::capture::own_ffmpeg();
        let using_own = downloaded.is_some() && std::path::Path::new(&used) == own;
        let text = match (&self.ffmpeg, downloaded) {
            // Failing to get a newer one leaves the old one working.
            (Ffmpeg::Missing | Ffmpeg::Failed(_), _) if !self.old_ffmpeg => tr!("Not installed.", "Não instalado.").to_string(),
            (_, Some(size)) if using_own => trf!("Downloaded by this app ({} MB), in {}", "Baixado por este app ({} MB), em {}",
                size / 1_000_000,
                own.parent().map(|d| d.display().to_string()).unwrap_or_default()
            ),
            (_, Some(size)) => trf!(
                "Using {used}. The copy this app downloaded ({} MB) isn't used.",
                "Usando {used}. A cópia que este app baixou ({} MB) não está em uso.",
                size / 1_000_000
            ),
            (_, None) if used == "ffmpeg" => tr!("Using the one installed on this computer.", "Usando o que está instalado neste computador.").to_string(),
            (_, None) => trf!("Using {used}", "Usando {used}"),
        };
        let section = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child("ffmpeg"))
            .child(hint(text))
            .children(self.f_error.clone().map(error_line));
        Some(match downloaded {
            Some(_) => section.child(
                div().flex().child(
                    chip("delete-ffmpeg".into(), tr!("Delete downloaded ffmpeg", "Apagar o ffmpeg baixado"), false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.f_error = crate::getffmpeg::remove().err().map(|e| format!("{e:#}").into());
                            if this.f_error.is_none() {
                                this.check_ffmpeg(cx);
                            }
                            cx.notify();
                        },
                    )),
                ),
            ),
            None => section,
        })
    }

    #[cfg(not(windows))]
    fn render_ffmpeg_settings(&self, _: &mut Context<Self>) -> Option<Div> {
        None
    }

    fn render_host_form(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let q = self.quality;
        let res = [
            ("Native", tr!("Native", "Nativa"), None),
            ("1080p", "1080p", Some(1080)),
            ("720p", "720p", Some(720)),
        ]
        .map(|(id, label, h)| {
            chip(SharedString::from(format!("res-{id}")), label, q.height == h).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.quality.height = h;
                    cx.notify();
                },
            ))
        });
        let fps = [60u32, 30].map(|f| {
            chip(SharedString::from(format!("fps-{f}")), format!("{f}"), q.fps == f).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.quality.fps = f;
                    cx.notify();
                },
            ))
        });
        let rate = [6u32, 10, 15, 20].map(|m| {
            chip(SharedString::from(format!("mbps-{m}")), format!("{m}"), q.mbps == m).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.quality.mbps = m;
                    cx.notify();
                },
            ))
        });
        let capture = self.render_capture_picker(cx);
        let window_picker = self.render_window_picker(cx);
        let device_picker = self.render_device_picker(cx);
        let sound = self.render_sound_picker(cx);
        let camera = self.render_camera_picker(cx);
        #[cfg(windows)]
        let pause_opt = Some(group(
            tr!("Pause shortcut", "Atalho de pausa"),
            [
                chip("hotkey-off".into(), tr!("In-app (P)", "No app (P)"), !self.pause_hotkey).on_click(cx.listener(|this, _, _, cx| {
                    this.pause_hotkey = false;
                    cx.notify();
                })),
                chip("hotkey-on".into(), "Global (Ctrl+Shift+P)", self.pause_hotkey).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.pause_hotkey = true;
                        cx.notify();
                    },
                )),
            ],
        ));
        #[cfg(not(windows))]
        let pause_opt: Option<Div> = None;
        let res_label = match q.height {
            Some(h) => format!("{h}p"),
            None => tr!("Native", "Nativa").into(),
        };
        let quality_summary = format!("{res_label} · {} fps · {} Mbps", q.fps, q.mbps);
        // Presets first; "Custom" opens the separate choices (fewer choices up front).
        let custom = self.custom_quality;
        let mut presets: Vec<Stateful<Div>> = QUALITY_PRESETS
            .iter()
            .map(|&(id, preset)| {
                chip(SharedString::from(format!("preset-{id}")), preset_label(id), !custom && q == preset).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.quality = preset;
                        this.custom_quality = false;
                        cx.notify();
                    },
                ))
            })
            .collect();
        presets.push(chip("preset-custom".into(), tr!("Custom…", "Personalizada…"), custom).on_click(cx.listener(|this, _, _, cx| {
            this.custom_quality = true;
            cx.notify();
        })));
        let quality_drawer = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(keyboard(
                div()
                    .id("toggle-quality")
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .bg(rgb(PANEL))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x23232b)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_quality = !this.show_quality;
                        cx.notify();
                    }))
                    .tag("button", "toggle-quality", trf!("Quality & options: {quality_summary}", "Qualidade e opções: {quality_summary}"))
                    .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Quality & options", "Qualidade e opções")))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(TEXT))
                            .child(format!("{quality_summary}  {}", if self.show_quality { "▴" } else { "▾" })),
                    ),
                &"toggle-quality".into(),
            ))
            .children(self.show_quality.then(|| {
                let upload = q.mbps as f64 * 1.0;
                div()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(rgb(PANEL))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(group_list(tr!("Quality", "Qualidade"), presets))
                    .children(custom.then(|| {
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(16.))
                            .child(group(tr!("Resolution", "Resolução"), res))
                            .child(group("FPS", fps))
                            .child(group("Mbps", rate))
                    }))
                    .children(pause_opt)
                    .child(hint(trf!(
                        "Each friend watching uses ~{upload:.0} Mbps of server upload.",
                        "Cada amigo assistindo usa ~{upload:.0} Mbps de upload do servidor."
                    )))
            }));
        // Left: who you are and what friends see; right: what they hear.
        let left = div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .flex()
                    .gap(px(14.))
                    .child(field(tr!("Your name", "Seu nome"), &self.my_nick, cx).flex_1().min_w_0())
                    .child(field(tr!("Stream password", "Senha da transmissão"), &self.h_password, cx).flex_1().min_w_0()),
            )
            .child(hint(tr!(
                "A stream password encrypts the video end-to-end.",
                "A senha da transmissão criptografa o vídeo de ponta a ponta.",
            )).mt(px(-8.)))
            .child(self.server_line(cx))
            .children(capture)
            .children(window_picker)
            .children(device_picker)
            .child(camera)
            .child(quality_drawer);
        columns(left, sound)
    }

    /// The Host tab's Go live button, pinned to the bottom of the window so it
    /// is in reach however long the choices above get; what's wrong sits on it.
    /// What is shared, in words, for the go-live bar and the live screen.
    fn share_label(&self) -> String {
        if self.pick_device {
            tr!("a device", "um dispositivo").to_string()
        } else if self.pick_window {
            self.window_id
                .as_ref()
                .and_then(|id| self.windows.iter().find(|w| &w.id == id))
                .map(|w| if w.app.is_empty() { tr!("a window", "uma janela").to_string() } else { app_name(&w.app) })
                .unwrap_or_else(|| tr!("a window", "uma janela").into())
        } else if self.screens.len() > 1 {
            trf!("Screen {}", "Tela {}", self.monitor + 1)
        } else {
            tr!("your screen", "sua tela").into()
        }
    }

    fn render_go_live_bar(&mut self, cx: &mut Context<Self>) -> Div {
        let share = self.share_label();
        let options = self.sound_options();
        let sound = match self.picked_sound(&options) {
            Some(i) => options[i].title.clone(),
            None => match self.sound.mode {
                SoundMode::Only => trf!("Only {}", "Só {}", name_list(&self.sound.only)),
                _ => trf!("Everything except {}", "Tudo, menos {}", name_list(&self.sound.except)),
            },
        };
        let shortcut = if cfg!(target_os = "macos") { "⌘ Enter" } else { "Ctrl+Enter" };
        div()
            .flex_none()
            .w_full()
            .px(px(24.))
            .py(px(12.))
            .border_t_1()
            .border_color(rgb(0x24242c))
            .bg(rgb(BG))
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(PAGE_W))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(self.h_error.clone().map(error_line))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .text_size(px(13.))
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(6.))
                                            .child(div().text_color(rgb(TEXT)).child(trf!("Sharing {share}", "Compartilhando {share}")))
                                            .child(div().text_color(rgb(FAINT)).truncate().child(format!("· {shortcut}"))),
                                    )
                                    .child(div().text_color(rgb(FAINT)).truncate().child(trf!("Sound: {sound}", "Som: {sound}"))),
                            )
                            .child(
                                div().w(px(180.)).flex_none().child(
                                    big_button("go-live", tr!("Go live", "Entrar ao vivo"), LIVE, LIVE_HOVER)
                                        .mt(px(0.))
                                        .on_click(cx.listener(|this, _, window, cx| this.go_live(window, cx))),
                                ),
                            ),
                    ),
            )
    }

    /// "Camera": off, or one of the cameras, sent in a corner of the screen.
    /// "Camera": one line saying which (or Off); it opens into the list.
    fn render_camera_picker(&mut self, cx: &mut Context<Self>) -> Div {
        let missing = |this: &Self| match (&this.camera, &this.cameras) {
            (Some(c), Some(cams)) => !cams.iter().any(|k| &k.name == c),
            _ => false,
        };
        let shown = match &self.camera {
            None => tr!("Off", "Desligada").to_string(),
            Some(c) if missing(self) => trf!("{c} (not found)", "{c} (não encontrada)"),
            Some(c) => c.clone(),
        };
        let open = self.camera_open;
        let toggle = keyboard(
            div()
                .id("camera-toggle")
                .px(px(12.))
                .py(px(9.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(if open { ACCENT } else { 0x2a2a32 }))
                .bg(rgb(PANEL))
                .cursor_pointer()
                .hover(|s| s.border_color(rgb(0x4a4a58)))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(14.))
                        .text_color(rgb(if self.camera.is_some() { TEXT } else { MUTED }))
                        .child(shown.clone()),
                )
                .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(if open { "▴" } else { "▾" }))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.camera_open = !this.camera_open;
                    cx.notify();
                }))
                .tag("button", "camera-toggle", trf!("Camera: {shown}", "Câmera: {shown}")),
            &"camera-toggle".into(),
        );
        let list = open.then(|| {
            let mut rows: Vec<AnyElement> = vec![option_row(
                "cam-off".into(),
                tr!("Off", "Desligada").into(),
                tr!("Only the screen.", "Só a tela.").into(),
                self.camera.is_none(),
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.camera = None;
                this.camera_open = false;
                cx.notify();
            }))
            .into_any_element()];
            match &self.cameras {
                None => rows.push(hint(tr!("Looking for cameras…", "Procurando câmeras…")).into_any_element()),
                Some(cams) => {
                    // A camera picked before that isn't plugged in now still shows, so it can be unpicked.
                    let mut names: Vec<String> = cams.iter().map(|c| c.name.clone()).collect();
                    if let Some(c) = self.camera.as_ref().filter(|c| !names.contains(c)) {
                        names.push(c.clone());
                    }
                    for (i, name) in names.into_iter().enumerate() {
                        let on = self.camera.as_ref() == Some(&name);
                        let gone = !cams.iter().any(|c| c.name == name);
                        let detail = if gone { tr!("Not found: plugged out?", "Não encontrada: desconectada?").to_string() } else { String::new() };
                        rows.push(
                            option_row(SharedString::from(format!("cam-{i}")), name.clone(), detail, on, false)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.camera = Some(name.clone());
                                    this.camera_open = false;
                                    cx.notify();
                                }))
                                .into_any_element(),
                        );
                    }
                    if cams.is_empty() {
                        rows.push(hint(tr!("No camera found.", "Nenhuma câmera encontrada.")).into_any_element());
                    }
                }
            }
            div().flex().flex_col().gap(px(4.)).children(rows)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Camera", "Câmera")))
                    .children(open.then(|| {
                        chip("cam-refresh".into(), tr!("↻ Refresh", "↻ Atualizar"), false).py(px(2.)).text_size(px(12.)).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.cameras = None;
                                this.refresh_cameras(cx);
                                cx.notify();
                            }),
                        )
                    })),
            )
            .child(toggle)
            .children(list)
            .child(hint(tr!(
                "Sent in a corner of the screen; friends can hide it or move it.",
                "Enviada em um canto da tela; os amigos podem escondê-la ou movê-la.",
            )))
    }

    /// For "Device…": the camera-like devices (OBS Virtual Camera, capture cards), as chips.
    fn render_device_picker(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.pick_device {
            return None;
        }
        let mut chips: Vec<Stateful<Div>> = Vec::new();
        match &self.cameras {
            None => chips.push(chip("dev-looking".into(), tr!("Looking for devices…", "Procurando dispositivos…"), false)),
            Some(cams) => {
                for (i, c) in cams.iter().enumerate() {
                    let name = c.name.clone();
                    let on = self.device.as_ref() == Some(&name);
                    chips.push(chip(SharedString::from(format!("dev-{i}")), name.clone(), on).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.device = Some(name.clone());
                            this.h_error = None;
                            cx.notify();
                        },
                    )));
                }
                if cams.is_empty() {
                    chips.push(chip("dev-none".into(), tr!("No device found", "Nenhum dispositivo encontrado"), false));
                }
                chips.push(chip("dev-refresh".into(), tr!("↻ Refresh", "↻ Atualizar"), false).on_click(cx.listener(|this, _, _, cx| {
                    this.cameras = None;
                    this.refresh_cameras(cx);
                    cx.notify();
                })));
            }
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(group_list(tr!("Send instead of the screen", "Enviar no lugar da tela"), chips))
                .child(hint(tr!(
                    "OBS Virtual Camera, a capture card, NVIDIA Broadcast… Friends see it full size.",
                    "OBS Virtual Camera, placa de captura, NVIDIA Broadcast… Os amigos veem em tamanho cheio.",
                ))),
        )
    }

    /// "Share": each screen as a small picture of its shape, then a window or a device.
    fn render_capture_picker(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let has_windows = !self.windows.is_empty() || cfg!(windows) || std::env::var_os("WAYLAND_DISPLAY").is_none();
        let screen_on = !self.pick_window && !self.pick_device;
        let mut tiles: Vec<Stateful<Div>> = Vec::new();
        if self.screens.len() > 1 {
            for s in &self.screens {
                let i = s.index;
                // Same height for all; the width follows the screen's shape.
                let w = (TILE_H * s.width as f32 / s.height.max(1) as f32).clamp(44., 120.);
                let caption = format!("{}×{}{}", s.width, s.height, if s.primary { tr!(" · main", " · principal") } else { "" });
                tiles.push(
                    capture_tile(format!("screen-{i}").into(), format!("{}", i + 1), caption, w, screen_on && self.monitor == i, self.thumbs.get(&format!("screen-{i}")).cloned())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change_capture(|this| {
                                this.pick_window = false;
                                this.pick_device = false;
                                this.monitor = i;
                            });
                            cx.notify();
                        })),
                );
            }
        } else {
            tiles.push(capture_tile("screen-0".into(), tr!("Screen", "Tela"), tr!("the whole screen", "a tela inteira").into(), 96., screen_on, self.thumbs.get("screen-0").cloned()).on_click(
                cx.listener(|this, _, _, cx| {
                    this.change_capture(|this| {
                        this.pick_window = false;
                        this.pick_device = false;
                    });
                    cx.notify();
                }),
            ));
        }
        // The window tile shows the window picked, once there is one.
        let window_thumb = self.window_id.as_ref().filter(|_| self.pick_window).and_then(|id| self.thumbs.get(id).cloned());
        if has_windows {
            tiles.push(capture_tile("capture-window".into(), tr!("Window", "Janela"), tr!("one app", "um app").into(), 96., self.pick_window, window_thumb).on_click(
                cx.listener(|this, _, _, cx| {
                    this.change_capture(|this| {
                        this.pick_window = true;
                        this.pick_device = false;
                        this.refresh_windows();
                    });
                    this.watch_thumbs(cx);
                    cx.notify();
                }),
            ));
        }
        tiles.push(capture_tile("capture-device".into(), tr!("Device", "Dispositivo"), tr!("OBS, capture card", "OBS, placa de captura").into(), 96., self.pick_device, None).on_click(
            cx.listener(|this, _, _, cx| {
                this.pick_device = true;
                this.pick_window = false;
                this.h_error = None;
                cx.notify();
            }),
        ));
        (tiles.len() > 1).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Share", "Compartilhar")))
                .child(div().flex().flex_wrap().items_end().gap(px(10.)).children(tiles))
        })
    }

    /// For "Window": the open windows, one per row: the app, then its title.
    fn render_window_picker(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.pick_window {
            return None;
        }
        // A few rows, then "Show all": a list that scrolls inside the page
        // that scrolls catches the wheel half the time.
        const FEW: usize = 5;
        let many = self.windows.len() > FEW + 1;
        let picked_at = self.windows.iter().position(|w| self.window_id.as_deref() == Some(w.id.as_str()));
        let shown = |i: usize| !many || self.show_all_windows || i < FEW || Some(i) == picked_at;
        let hidden = (0..self.windows.len()).filter(|&i| !shown(i)).count();
        let any_thumb = self.windows.iter().any(|w| self.thumbs.contains_key(&w.id));
        let rows: Vec<Stateful<Div>> = self
            .windows
            .iter()
            .enumerate()
            .filter(|(i, _)| shown(*i))
            .map(|(_, w)| {
                let id = w.id.clone();
                let on = self.window_id.as_deref() == Some(id.as_str());
                let app = if w.app.is_empty() { w.title.clone() } else { app_name(&w.app) };
                let title = if w.app.is_empty() || w.title.eq_ignore_ascii_case(&app) { String::new() } else { w.title.clone() };
                option_row_with(SharedString::from(format!("win-{id}")), app, title, on, false, any_thumb.then(|| self.thumbs.get(&id).cloned()))
                    .on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.change_capture(|this| this.window_id = Some(id.clone()));
                        cx.notify();
                    },
                ))
            })
            .collect();
        let empty = rows.is_empty();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Pick a window", "Escolha uma janela")))
                        .child(chip("refresh-windows".into(), tr!("↻ Refresh", "↻ Atualizar"), false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.refresh_windows();
                                this.watch_thumbs(cx);
                                cx.notify();
                            },
                        ))),
                )
                .children(self.render_old_ffmpeg(cx))
                .child(div().flex().flex_col().gap(px(4.)).children(rows))
                .children(many.then(|| {
                    let label = if self.show_all_windows {
                        tr!("Show fewer", "Mostrar menos").to_string()
                    } else {
                        trf!("Show all {} windows ({hidden} more)", "Mostrar todas as {} janelas (mais {hidden})", self.windows.len())
                    };
                    div().flex().child(chip("windows-more".into(), label, false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.show_all_windows = !this.show_all_windows;
                            cx.notify();
                        },
                    )))
                }))
                .children(empty.then(|| hint(tr!(
                    "No windows found. Open the game, then press Refresh.",
                    "Nenhuma janela encontrada. Abra o jogo e aperte Atualizar.",
                )))),
        )
    }

    /// "Sound": a few choices that fit what's shared, then "Choose apps…" for anything else.
    fn render_sound_picker(&mut self, cx: &mut Context<Self>) -> Div {
        let options = self.sound_options();
        let picked = self.picked_sound(&options);
        let custom = picked.is_none();
        let supported = crate::audio::apps_supported();
        let voice_at = options.iter().position(|o| o.id == "no-voice");
        let mut rows: Vec<AnyElement> = options
            .into_iter()
            .enumerate()
            .map(|(i, o)| {
                let choice = o.choice.clone();
                let follows = o.id == "window" || o.id == "screen";
                option_row(
                    SharedString::from(format!("sound-{}", o.id)),
                    o.title,
                    o.detail,
                    picked == Some(i),
                    o.suggested,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sound = choice.clone();
                    this.sound_custom = false;
                    this.sound_follows = follows;
                    this.sound_auto = false;
                    this.h_error = None;
                    cx.notify();
                }))
                .into_any_element()
            })
            .collect();
        if supported {
            let detail = if custom {
                match self.sound.mode {
                    SoundMode::Only => trf!("Only: {}", "Só: {}", name_list(&self.sound.only)),
                    _ => trf!("Everything except: {}", "Tudo, menos: {}", name_list(&self.sound.except)),
                }
            } else {
                tr!("Pick which apps friends hear.", "Escolha quais apps os amigos ouvem.").to_string()
            };
            rows.push(option_row("sound-custom".into(), tr!("Choose apps…", "Escolher apps…").to_string(), detail, custom, false).on_click(
                cx.listener(|this, _, _, cx| {
                    this.sound_custom = true;
                    this.sound_follows = false;
                    this.sound_auto = false;
                    if !matches!(this.sound.mode, SoundMode::Except | SoundMode::Only) {
                        this.sound.mode = SoundMode::Except;
                    }
                    this.apps = crate::audio::sound_apps();
                    this.h_error = None;
                    cx.notify();
                }),
            ).into_any_element());
        }
        if let Some(i) = voice_at.filter(|i| picked == Some(*i)) {
            rows.insert(i + 1, self.render_voice_picker(cx).into_any_element());
        }
        let custom_panel = (supported && custom).then(|| {
            let mode = self.sound.mode;
            let toggle = [("except", tr!("Everything except…", "Tudo, menos…"), SoundMode::Except), ("only", tr!("Only…", "Só…"), SoundMode::Only)].map(
                |(id, label, m)| {
                    chip(SharedString::from(format!("sound-mode-{id}")), label, mode == m).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.sound.mode = m;
                            this.sound_custom = true;
                            this.h_error = None;
                            cx.notify();
                        },
                    ))
                },
            );
            div()
                .ml(px(28.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().flex().gap(px(6.)).children(toggle))
                .children(self.render_app_picker(cx))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Sound", "Som")))
            .child(div().flex().flex_col().gap(px(4.)).children(rows))
            .children(custom_panel)
    }

    /// Under "Everything except voice chat": the voice chats found, ticked when
    /// left out. Untick one friends should hear; tick an app found on the mic.
    fn render_voice_picker(&mut self, cx: &mut Context<Self>) -> Div {
        let candidates = self.voice_candidates();
        let any_mic = candidates.iter().any(|(e, mic)| *mic && !is_voice_app(e));
        let chips: Vec<Stateful<Div>> = candidates
            .into_iter()
            .map(|(exe, on_mic)| {
                let on = self.is_voice(&exe);
                let mic_note = if on_mic && !is_voice_app(&exe) { tr!(" · on the mic", " · no microfone") } else { "" };
                let label = format!("{}{}{}", if on { "✓ " } else { "" }, app_name(&exe), mic_note);
                chip(SharedString::from(format!("voice-{}", exe.to_ascii_lowercase())), label, on).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let list = if is_voice_app(&exe) { &mut this.voice_kept } else { &mut this.voice_added };
                        if let Some(i) = list.iter().position(|e| e.eq_ignore_ascii_case(&exe)) {
                            list.remove(i);
                        } else {
                            list.push(exe.clone());
                        }
                        if let Some(o) = this.sound_options().into_iter().find(|o| o.id == "no-voice") {
                            this.sound = o.choice;
                        }
                        this.sound_auto = false;
                        this.sound_custom = false;
                        this.sound_follows = false;
                        this.h_error = None;
                        cx.notify();
                    }),
                )
            })
            .collect();
        let help = if any_mic {
            tr!(
                "Ticked apps stay out. \"On the mic\" apps are recording your microphone now: tick one if it's a call.",
                "Os apps marcados ficam de fora. Os \"no microfone\" estão gravando seu microfone agora: marque se for \
                 uma chamada.",
            )
        } else {
            tr!(
                "Ticked apps stay out. Untick one to let friends hear it.",
                "Os apps marcados ficam de fora. Desmarque um para os amigos ouvirem.",
            )
        };
        div()
            .ml(px(28.))
            .mb(px(4.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().flex().flex_wrap().gap(px(6.)).children(chips))
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(help))
    }

    /// "Choose apps…": the apps that have made sound or have a window open, as chips.
    fn render_app_picker(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let mode = self.sound.mode;
        if !matches!(mode, SoundMode::Except | SoundMode::Only) {
            return None;
        }
        let picked: Vec<String> = match mode {
            SoundMode::Except => self.sound.except.clone(),
            _ => self.sound.only.clone(),
        };
        // Picked first (running or not, so they can be unpicked); then playing
        // now; then apps that made sound; then apps with a window (a game that
        // hasn't made a sound yet).
        let mut names: Vec<(String, bool)> = Vec::new();
        let mut add = |exe: &str, active: bool| {
            if !exe.is_empty() && !is_shell_app(exe) && !names.iter().any(|(n, _)| n.eq_ignore_ascii_case(exe)) {
                names.push((exe.to_string(), active));
            }
        };
        for p in &picked {
            add(p, self.apps.iter().any(|a| a.active && a.exe.eq_ignore_ascii_case(p)));
        }
        for a in self.apps.iter().filter(|a| a.active) {
            add(&a.exe, true);
        }
        for a in self.apps.iter().filter(|a| !a.active) {
            add(&a.exe, false);
        }
        for w in &self.windows {
            add(&w.app, false);
        }
        let any_playing = names.iter().any(|(_, a)| *a);
        let mut chips: Vec<Stateful<Div>> = names
            .into_iter()
            .map(|(exe, active)| {
                let on = picked.iter().any(|p| p.eq_ignore_ascii_case(&exe));
                let label = format!("{}{}", app_name(&exe), if active { " ♪" } else { "" });
                let id = SharedString::from(format!("app-{exe}"));
                chip(id, label, on).on_click(cx.listener(move |this, _, _, cx| {
                    let s = &mut this.sound;
                    let list = if s.mode == SoundMode::Except { &mut s.except } else { &mut s.only };
                    if on {
                        list.retain(|p| !p.eq_ignore_ascii_case(&exe));
                    } else {
                        list.push(exe.clone());
                    }
                    this.h_error = None;
                    cx.notify();
                }))
            })
            .collect();
        chips.push(chip("apps-refresh".into(), tr!("↻ Refresh", "↻ Atualizar"), false).on_click(cx.listener(|this, _, _, cx| {
            this.apps = crate::audio::sound_apps();
            this.refresh_windows();
            cx.notify();
        })));
        let explain = match mode {
            SoundMode::Except => tr!(
                "Friends hear everything but the apps you pick, including apps that start later.",
                "Os amigos ouvem tudo, menos os apps que você escolher, inclusive apps abertos depois.",
            ),
            _ => tr!(
                "Friends hear only the apps you pick, even if they start after you go live.",
                "Os amigos ouvem só os apps que você escolher, mesmo os abertos depois de entrar ao vivo.",
            ),
        };
        let explain = if any_playing { trf!("{explain} ♪ = playing now.", "{explain} ♪ = tocando agora.") } else { explain.to_string() };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().flex().flex_wrap().gap(px(6.)).children(chips))
                .child(hint(explain)),
        )
    }

    fn render_live(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(p) = self.live.as_mut().and_then(|l| l.preview.as_mut()) {
            p.picture.on_render(window);
            p.cam.picture.on_render(window);
        }
        let l = self.live.as_ref().unwrap();
        // The preview is a viewer too; count friends only.
        let friends = l.viewers.saturating_sub(l.preview.is_some() as usize);
        let connected = l.server.is_some();
        let title = match friends {
            _ if !connected => tr!("Going live… — shoulder", "Entrando ao vivo… — shoulder").to_string(),
            1 if l.paused => tr!("⏸ Paused · 1 watching — shoulder", "⏸ Pausado · 1 assistindo — shoulder").to_string(),
            n if l.paused => trf!("⏸ Paused · {n} watching — shoulder", "⏸ Pausado · {n} assistindo — shoulder"),
            1 => tr!("● Live · 1 watching — shoulder", "● Ao vivo · 1 assistindo — shoulder").to_string(),
            n => trf!("● Live · {n} watching — shoulder", "● Ao vivo · {n} assistindo — shoulder"),
        };
        window.set_window_title(&title);

        // ---- The status bar: the state, for how long, and the controls ----
        let (state, state_bg, state_fg) = if !connected {
            (tr!("CONNECTING", "CONECTANDO"), 0x2a2a32, MUTED)
        } else if l.paused {
            (tr!("PAUSED", "PAUSADO"), 0x3a2a12, WARN)
        } else {
            (tr!("LIVE", "AO VIVO"), LIVE, 0xffffff)
        };
        let badge = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .py(px(5.))
            .rounded(px(6.))
            .bg(rgb(state_bg))
            .text_color(rgb(state_fg))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::BOLD)
            .child(div().size(px(7.)).rounded_full().bg(rgb(state_fg)))
            .child(state)
            .tag("text", "live-state", state);
        let headline = if !connected {
            tr!("Going live…", "Entrando ao vivo…").to_string()
        } else if l.paused {
            tr!("Paused", "Pausado").to_string()
        } else {
            trf!("You're live as {}", "Você está ao vivo como {}", l.nick)
        };
        let subline = match l.live_since {
            Some(t) => trf!("Sharing {} · {}", "Compartilhando {} · {}", l.sharing, clock(t.elapsed())),
            None if l.started.elapsed() > Duration::from_secs(3) => {
                tr!(
                    "Connecting and starting the capture. On Linux/Wayland, pick the screen in the dialog.",
                    "Conectando e iniciando a captura. No Linux/Wayland, escolha a tela na janela que abrir.",
                ).to_string()
            }
            None => tr!("Connecting to the server…", "Conectando ao servidor…").to_string(),
        };
        let pause = {
            let (icon, label, tone) =
                if l.paused { ("icons/play.svg", tr!("Resume", "Retomar"), TONE_WARN) } else { ("icons/pause.svg", tr!("Pause", "Pausar"), TONE_PLAIN) };
            live_button("pause", icon, label, "P", tone)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_pause(&TogglePause, window, cx)))
        };
        let camera = l.has_cam.then(|| {
            let (icon, label, tone) = if l.cam_on {
                ("icons/camera.svg", tr!("Camera on", "Câmera ligada"), TONE_ON)
            } else {
                ("icons/camera-off.svg", tr!("Camera off", "Câmera desligada"), TONE_PLAIN)
            };
            live_button("camera", icon, label, "C", tone)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_camera(&ToggleCamera, window, cx)))
        });
        let stop = live_button("stop", "icons/stop.svg", tr!("Stop", "Parar"), "", TONE_STOP)
            .on_click(cx.listener(|this, _, window, cx| this.stop_live(window, cx)));
        let status = div()
            .w_full()
            .p(px(16.))
            .rounded(px(12.))
            .bg(rgb(CARD))
            .border_1()
            .border_color(rgb(if l.paused { 0x5a4218 } else { CARD_BORDER }))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .min_w_0()
                    .child(badge)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(19.))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(headline.clone())
                                    .tag("text", "", headline),
                            )
                            .child(hint(subline)),
                    ),
            )
            .child(div().flex().flex_wrap().items_center().gap(px(8.)).child(pause).children(camera).child(stop));

        // ---- Things that need the host's attention, most urgent first ----
        let slow = l.slow_at.is_some_and(|t| t.elapsed() < Duration::from_secs(8));
        let restarted = l
            .restarted
            .as_ref()
            .filter(|(t, _)| t.elapsed() < Duration::from_secs(10))
            .map(|(_, why)| trf!(
                "The screen capture was interrupted and restarted ({why}).",
                "A captura da tela foi interrompida e reiniciada ({why})."));
        let mut banners: Vec<Div> = Vec::new();
        if l.paused {
            banners.push(banner(
                tr!(
                    "Friends see a frozen picture and hear nothing until you resume (P).",
                    "Os amigos veem a imagem parada e não ouvem nada até você retomar (P).",
                ).into(),
                true,
            ));
        }
        if slow {
            banners.push(banner(
                tr!(
                    "Your upload can't keep up: friends may see skips until the bitrate comes down.",
                    "Seu upload não está dando conta: os amigos podem ver saltos até o bitrate baixar.",
                ).into(),
                true,
            ));
        }
        if let Some(port) = l.lan_only_port.filter(|_| connected) {
            banners.push(banner(
                trf!(
                    "This PC is the server, reachable on your local network only. For friends elsewhere, \
                     forward UDP port {port} on your router, or use a server.",
                    "Este PC é o servidor, acessível só na sua rede local. Para amigos de fora, redirecione a porta \
                     UDP {port} no roteador, ou use um servidor."
                ),
                true,
            ));
        }
        if let Some(Err(e)) = &l.audio {
            banners.push(banner(trf!("No sound: {e}", "Sem som: {e}"), true));
        }
        if let Some(Err(e)) = &l.cam_status {
            banners.push(banner(trf!("Camera off: {e}", "Câmera desligada: {e}"), true));
        }
        banners.extend(restarted.map(|s| banner(s, false)));
        banners.extend(l.bitrate_note.clone().map(|s| banner(s, false)));
        banners.extend(l.codec_note.clone().map(|s| banner(s, false)));

        // ---- Left: inviting friends, and who came ----
        let invite = match &l.server {
            None => live_card(tr!("Getting ready", "Preparando").into(), None).child(hint(
                tr!(
                    "Friends can join as soon as the server accepts you. This usually takes a second or two.",
                    "Os amigos podem entrar assim que o servidor te aceitar. Costuma levar um ou dois segundos.",
                ),
            )),
            Some(server) => {
                let mut c = live_card(tr!("Invite friends", "Convidar amigos").into(), None);
                if let Some(link) = l.share_web.clone().or_else(|| l.share_app.clone()) {
                    let copied = l.copied_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                    let note = if l.share_web.as_deref().is_some_and(|w| w.ends_with("&tls=ca")) {
                        tr!(
                            "Opens in the app if they have it, otherwise in their browser.",
                            "Abre no app, se a pessoa tiver; senão, no navegador.",
                        )
                    } else if l.share_web.is_some() {
                        tr!(
                            "Opens in the app if they have it, otherwise in their browser. It works for about a week.",
                            "Abre no app, se a pessoa tiver; senão, no navegador. Funciona por cerca de uma semana.",
                        )
                    } else {
                        tr!(
                            "Only for friends who have the app: this server is too old to take browsers.",
                            "Só para amigos que têm o app: este servidor é antigo demais para aceitar navegadores.",
                        )
                    };
                    let (icon, label) =
                        if copied { ("icons/check.svg", tr!("Copied", "Copiado")) } else { ("icons/link.svg", tr!("Copy link", "Copiar link")) };
                    c = c
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(38.))
                                        .px(px(12.))
                                        .flex()
                                        .items_center()
                                        .rounded(px(8.))
                                        .bg(rgb(PANEL))
                                        .border_1()
                                        .border_color(rgb(0x2a2a32))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(13.))
                                                .text_color(rgb(MUTED))
                                                .child(link.clone())
                                                .tag("text", "share-link", link.clone()),
                                        ),
                                )
                                .child(live_button("copy-link", icon, label, "", if copied { TONE_ON } else { TONE_ACCENT }).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
                                        if let Some(l) = this.live.as_mut() {
                                            l.copied_at = Some(Instant::now());
                                        }
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(hint(note))
                        .child(div().h(px(1.)).w_full().bg(rgb(CARD_BORDER)));
                }
                c.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(tr!("Or, in the app, they type", "Ou, no app, eles digitam")))
                        .child(
                            div()
                                .text_size(px(28.))
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(l.nick.clone())
                                .tag("text", "", l.nick.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(detail_row(tr!("Server", "Servidor"), trf!("{server}  (first time only)", "{server}  (só na primeira vez)")))
                        .child(detail_row(
                            tr!("Password", "Senha"),
                            if l.protected {
                                tr!("the one you set · end-to-end encrypted", "a que você definiu · criptografia de ponta a ponta").to_string()
                            } else {
                                tr!("none", "nenhuma").to_string()
                            },
                        )),
                )
            }
        };
        let left_notice = l
            .viewer_notice
            .as_ref()
            .filter(|(t, msg)| t.elapsed() < Duration::from_secs(8) && msg.ends_with(tr!(" left", " saiu")))
            .map(|(_, msg)| msg.clone());
        let watching = connected.then(|| {
            let lagging = |n: &str| l.lagging.get(n).is_some_and(|t| t.elapsed() < Duration::from_secs(15));
            let count = div()
                .px(px(8.))
                .py(px(1.))
                .rounded(px(10.))
                .bg(rgb(if friends > 0 { 0x2a2550 } else { PANEL }))
                .text_size(px(12.))
                .text_color(rgb(if friends > 0 { TEXT } else { MUTED }))
                .child(format!("{friends}"))
                .tag("text", "", trf!("{friends} watching", "{friends} assistindo"));
            let mut rows: Vec<Div> = l
                .watchers
                .iter()
                .map(|(nick, joined)| {
                    let new = joined.elapsed() < Duration::from_secs(8);
                    let slow = lagging(nick);
                    let (side, side_color) = if slow {
                        (tr!("slow connection", "conexão lenta").to_string(), WARN)
                    } else {
                        (since(joined.elapsed()), FAINT)
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .when(new, |d| d.bg(rgb(0x2a2550)))
                        .child(avatar(nick))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(14.))
                                .child(nick.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .text_color(rgb(side_color))
                                .children(slow.then(|| div().size(px(7.)).rounded_full().bg(rgb(WARN))))
                                .child(side),
                        )
                        .tag("text", "", if slow { trf!("{nick} (slow connection)", "{nick} (conexão lenta)") } else { nick.clone() })
                })
                .collect();
            // Friends who were there before we knew their names (after a reconnect).
            let unnamed = friends.saturating_sub(l.watchers.len());
            if unnamed > 0 {
                rows.push(div().px(px(8.)).child(hint(trf!("+{unnamed} more", "+{unnamed}"))));
            }
            let card = live_card(tr!("Watching", "Assistindo").into(), Some(count.into_any_element()));
            let card = if rows.is_empty() {
                card.child(
                    div()
                        .py(px(10.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(4.))
                        .child(div().text_size(px(14.)).text_color(rgb(MUTED)).child(tr!("No one yet", "Ninguém ainda")))
                        .child(hint(tr!(
                            "Send them the link: they show up here as they join.",
                            "Envie o link: os amigos aparecem aqui conforme entram.",
                        ))),
                )
            } else {
                card.child(div().flex().flex_col().gap(px(2.)).mx(px(-8.)).children(rows))
            };
            card.children(left_notice.map(|m| hint(m)))
        });

        // ---- Right: the preview, and how the stream is doing ----
        let preview = {
            let screen = div()
                .w_full()
                .when(l.preview.is_some(), |d| d.aspect_ratio(16. / 9.))
                .when(l.preview.is_none(), |d| d.h(px(120.)))
                .rounded(px(8.))
                .overflow_hidden()
                .bg(gpui::black())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .text_size(px(13.))
                .text_color(rgb(FAINT));
            let screen = match &l.preview {
                None => screen.child(tr!("See what your friends see", "Veja o que seus amigos veem")).child(
                    live_button("preview", "icons/fullscreen.svg", tr!("Show preview", "Mostrar prévia"), "", TONE_PLAIN)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx))),
                ),
                Some(p) => {
                    let screen = screen.relative().child(view_meter(p.watch.shared.clone(), 1.));
                    let screen = match &p.picture.image {
                        Some(i) => screen.child(fit_picture(i.clone())),
                        None => screen.child(tr!("Starting the preview…", "Iniciando a prévia…")),
                    };
                    let resuming = p.resuming.as_ref().is_some_and(Resuming::showing);
                    screen.children(resuming.then(|| resuming_note(8.))).children(p.cam.showing(&p.watch.shared).map(|(i, aspect)| {
                        let w = 110.;
                        div()
                            .absolute()
                            .right(px(8.))
                            .bottom(px(8.))
                            .w(px(w))
                            .h(px(w / aspect.max(0.1)))
                            .rounded(px(6.))
                            .overflow_hidden()
                            .child(img(i).size_full().object_fit(ObjectFit::Cover))
                    }))
                }
            };
            let hide = l.preview.is_some().then(|| {
                chip("preview-hide".into(), tr!("Hide", "Esconder"), false)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx)))
                    .into_any_element()
            });
            live_card(tr!("Preview", "Prévia").into(), hide)
                .child(screen)
                .child(hint(tr!(
                    "Your own stream, through the server. It counts as one more viewer.",
                    "Sua própria transmissão, passando pelo servidor. Conta como mais um espectador.",
                )))
        };
        let fps_tile = live_stat(tr!("fps sent", "fps enviados"), if l.fps > 0.0 { format!("{:.0}", l.fps) } else { "–".into() }, None);
        let mbps_tile = live_stat(
            tr!("Mbps up", "Mbps de upload"),
            if l.mbps > 0.0 { format!("{:.1}", l.mbps) } else { "–".into() },
            (l.mbps_history.len() >= 2).then(|| sparkline(&l.mbps_history)),
        );
        let video = l.encoder.clone().unwrap_or_else(|| tr!("starting…", "iniciando…").into());
        let sound = match &l.audio {
            Some(Ok(name)) => name.clone(),
            Some(Err(_)) => tr!("none (see above)", "nenhum (veja acima)").into(),
            None if self.sound.mode == SoundMode::Off => tr!("off", "desligado").into(),
            None => tr!("starting…", "iniciando…").into(),
        };
        let cam = l.has_cam.then(|| match (&l.cam_status, l.cam_on) {
            (Some(Err(_)), _) => tr!("off (see above)", "desligada (veja acima)").to_string(),
            (_, false) => tr!("off · C turns it on", "desligada · C liga").to_string(),
            (Some(Ok(name)), true) => name.clone(),
            (None, true) => tr!("starting…", "iniciando…").to_string(),
        });
        let stream = live_card(tr!("Stream", "Transmissão").into(), None)
            .child(div().flex().gap(px(10.)).child(fps_tile).child(mbps_tile))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(detail_row(tr!("Sharing", "Enviando"), l.sharing.clone()))
                    .child(detail_row(tr!("Video", "Vídeo"), video))
                    .child(detail_row(tr!("Sound", "Som"), sound))
                    .children(cam.map(|c| detail_row(tr!("Camera", "Câmera"), c))),
            );

        #[cfg(windows)]
        let pause_hint = if self.pause_hotkey {
            tr!(
                "You can minimize this window, or hide it to the tray, and play: P here (or Ctrl+Shift+P anywhere) pauses. Closing the window stops the stream.",
                "Você pode minimizar esta janela, ou escondê-la na bandeja, e jogar: P aqui (ou Ctrl+Shift+P em qualquer lugar) pausa. \
                 Fechar a janela encerra a transmissão.",
            )
        } else {
            tr!(
                "You can minimize this window, or hide it to the tray, and play: P here pauses. Closing the window stops the stream.",
                "Você pode minimizar esta janela, ou escondê-la na bandeja, e jogar: P aqui pausa. Fechar a janela encerra a transmissão.",
            )
        };
        #[cfg(not(windows))]
        let pause_hint = tr!(
            "You can minimize this window and play: P here pauses. Closing the window stops the stream.",
            "Você pode minimizar esta janela e jogar: P aqui pausa. Fechar a janela encerra a transmissão.",
        );

        let page = div()
            .w_full()
            .max_w(px(PAGE_W))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(status)
            .children(banners)
            .child(columns(
                div().flex().flex_col().gap(px(16.)).child(invite).children(watching),
                div().flex().flex_col().gap(px(16.)).child(stream).child(preview),
            ))
            .child(div().flex().justify_center().child(hint(pause_hint)));
        div()
            .id("live-scroll")
            .key_context("Live")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::toggle_pause))
            .on_action(cx.listener(Self::toggle_camera))
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .child(div().w_full().p(px(24.)).flex().justify_center().child(page))
    }

    fn render_watching(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let w = self.watching.as_mut().unwrap();
        w.picture.on_render(window);
        w.cam.picture.on_render(window);
        let dt = w.stats_at.elapsed();
        if dt >= Duration::from_secs(1) {
            let s = dt.as_secs_f64();
            w.fps = w.shown as f64 / s;
            w.mbps = w.watch.shared.bytes.swap(0, Relaxed) as f64 * 8.0 / s / 1e6;
            w.rtt_ms = w.watch.shared.rtt_ms.load(Relaxed);
            w.jitter_ms = w.watch.shared.jitter_ms.load(Relaxed);
            let total_dropped = w.watch.shared.skipped.load(Relaxed);
            w.dropped_s = total_dropped.saturating_sub(w.dropped);
            w.dropped = total_dropped;
            w.shown = 0;
            w.stats_at = Instant::now();
        }
        let state = w.watch.shared.state();
        let status: Option<String> = match &state {
            State::Connecting => Some(tr!("Connecting…", "Conectando…").into()),
            State::Waiting => Some(trf!(
                "{} isn't live yet. This starts by itself when they are.",
                "{} ainda não está ao vivo. Começa sozinho quando entrar.", w.nick)),
            State::Live if w.picture.image.is_none() => Some(match w.watch.shared.problem() {
                Some(p) => p,
                None => trf!("{} is live. Waiting for the picture…", "{} está ao vivo. Aguardando a imagem…", w.nick),
            }),
            State::Live => None,
            State::Trouble(e) => Some(trf!("{e}. Retrying…", "{e}. Tentando de novo…")),
            State::NeedPassword | State::WrongPassword => None,
        };
        let title = if state == State::Live && w.fps >= 0.5 {
            format!("{} · {:.0} fps · {:.1} Mbps — shoulder", w.nick, w.fps, w.mbps)
        } else {
            format!("{} — shoulder", w.nick)
        };
        window.set_window_title(&title);
        let has_sound = w.watch.has_sound();
        let live_stats = (state == State::Live && w.fps >= 0.5).then(|| format!("{:.0} fps · {:.1} Mbps", w.fps, w.mbps));
        let delay_ms = w.rtt_ms / 2 + w.jitter_ms + w.decode_ms;
        let stats_panel = (self.show_stats && state == State::Live).then(|| {
            let res = w.res.map(|(rw, rh)| format!("{rw}×{rh}")).unwrap_or_else(|| "–".into());
            let dropped = if w.dropped_s > 0 {
                format!("{} (+{}/s)", w.dropped, w.dropped_s)
            } else {
                format!("{}", w.dropped)
            };
            div()
                .absolute()
                .top(px(16.))
                .left(px(16.))
                .px(px(14.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(gpui::rgba(0x0e0e12d8))
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(kv(tr!("Delay", "Atraso"), format!("~{delay_ms} ms")))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(FAINT))
                        .child(trf!("ping {} ms · buffer {} ms · decode {} ms", "ping {} ms · buffer {} ms · decodificação {} ms", w.rtt_ms, w.jitter_ms, w.decode_ms)),
                )
                .child(kv(tr!("Dropped frames", "Quadros perdidos"), dropped))
                .child(kv("Bitrate", format!("{:.1} Mbps", w.mbps)))
                .child(kv("FPS", if w.fps > 0.0 { format!("{:.0}", w.fps) } else { "–".into() }))
                .child(kv(tr!("Resolution", "Resolução"), res))
                .children(w.watch.shared.decoder().map(|d| kv(tr!("Video", "Vídeo"), d)))
        });
        let resuming = status.is_none() && w.resuming.as_ref().is_some_and(Resuming::showing);
        let nick = w.nick.clone();
        let image = w.picture.image.clone();
        let shared = w.watch.shared.clone();
        // The window or the stream may have changed shape.
        let fit = w.fit_share(window);
        w.zoom.keep_inside(fit);
        let zoom = w.zoom;
        let cam = w.cam.showing(&shared).filter(|_| status.is_none());
        let has_cam = cam.is_some();
        // Up when the mouse goes near the bottom, while hovered, when pinned,
        // and whenever there is no picture.
        self.watch_status = status.is_some();
        let show = self.controls_hovered
            || self.bars_pinned
            || status.is_some()
            || self.controls_shown.is_some_and(|t| t.elapsed() < CONTROLS_SHOWN);
        // A clicked button keeps the keyboard; hidden, it would take the shortcuts with it.
        if !show && !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        let cam_box = cam.filter(|_| !self.cam_hidden).map(|(i, aspect)| {
            // A fifth of the window across, within reason.
            let vw = f32::from(window.viewport_size().width);
            let cw = (vw * 0.2).clamp(160., 420.);
            let ch = cw / aspect.max(0.1);
            let margin = px(16.);
            // Clear of the controls while they're up.
            let bottom = if show { px(72.) } else { margin };
            let b = div()
                .id("cam")
                .absolute()
                .w(px(cw))
                .h(px(ch))
                .rounded(px(10.))
                .overflow_hidden()
                .border_1()
                .border_color(gpui::rgba(0xffffff30))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| this.move_camera(cx)))
                .tag("button", "cam", tr!("Host's camera (click to move it)", "Câmera de quem transmite (clique para mover)"))
                .child(img(i).size_full().object_fit(ObjectFit::Cover));
            match self.cam_corner {
                1 => b.left(margin).bottom(bottom),
                2 => b.left(margin).top(margin),
                3 => b.right(margin).top(margin),
                _ => b.right(margin).bottom(bottom),
            }
        });
        let controls = show.then(|| {
            self.render_controls(nick, live_stats, has_sound, has_cam, zoom, window.is_fullscreen(), cx)
        });
        div()
            .key_context("Watching")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::toggle_mute))
            .on_action(cx.listener(Self::volume_up))
            .on_action(cx.listener(Self::volume_down))
            .on_action(cx.listener(Self::toggle_stats))
            .on_action(cx.listener(Self::toggle_camera))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .on_pinch(cx.listener(|this, e: &gpui::PinchEvent, window, cx| {
                this.zoom_by((1. + e.delta).max(0.1), Some(e.position), window, cx);
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                let dy = e.delta.pixel_delta(px(20.)).y;
                if e.modifiers.secondary(cx) {
                    // About 20% for one notch of a wheel.
                    this.zoom_by((f32::from(dy) * 0.003).exp(), Some(e.position), window, cx);
                    return;
                }
                if dy > px(0.) {
                    this.change_volume(0.05, cx);
                } else if dy < px(0.) {
                    this.change_volume(-0.05, cx);
                }
            }))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| this.watch_mouse_moved(e, window, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, _| {
                    if e.click_count == 2 {
                        window.toggle_fullscreen();
                    } else if let Some(w) = this.watching.as_mut().filter(|w| w.zoom.zoomed()) {
                        w.pan_from = Some(e.position);
                    }
                }),
            )
            .size_full()
            .relative()
            .overflow_hidden()
            .when(zoom.zoomed(), |d| d.cursor(CursorStyle::OpenHand))
            .bg(gpui::black())
            .text_color(rgb(TEXT))
            .child(view_meter(shared, zoom.level))
            .children(image.map(|i| {
                fit_picture(i)
                    .left(relative(0.5 - zoom.x * zoom.level))
                    .top(relative(0.5 - zoom.y * zoom.level))
                    .w(relative(zoom.level))
                    .h(relative(zoom.level))
            }))
            .children(status.map(|s| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .items_center()
                    .justify_center()
                    .px(px(24.))
                    .text_center()
                    .child(
                        // On a panel: the last picture may still be under it.
                        div()
                            .max_w(px(560.))
                            .px(px(22.))
                            .py(px(16.))
                            .rounded(px(12.))
                            .bg(gpui::rgba(0x0e0e12eb))
                            .border_1()
                            .border_color(rgb(0x2c2c34))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.))
                            .child(div().text_size(px(18.)).child(s.clone()).tag("text", "", s))
                            .child(div().text_size(px(13.)).text_color(rgb(0x8a8a96)).child(tr!("Esc to go back", "Esc para voltar"))),
                    )
            }))
            .children(cam_box)
            // Clear of the title bar, which is over the picture.
            .children(resuming.then(|| resuming_note(TITLEBAR + 14.)))
            .children(stats_panel)
            .children(controls)
    }

    /// The bar along the bottom while watching: back, who, sound and fullscreen.
    fn render_controls(
        &mut self,
        nick: String,
        live_stats: Option<String>,
        has_sound: bool,
        has_cam: bool,
        zoom: Zoom,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let level = if self.muted { 0 } else { (self.volume * 10.0).round() as usize };
        let segments: Vec<Stateful<Div>> = (0..10)
            .map(|i| {
                let on = has_sound && i < level;
                // Each bar takes a tall, gapless slice, so the whole control
                // is the target; dragging along it sets the volume too.
                let set = move |this: &mut Self, cx: &mut Context<Self>| {
                    this.volume = (i + 1) as f32 / 10.0;
                    this.muted = false;
                    this.apply_volume(cx);
                };
                div()
                    .id(SharedString::from(format!("vol-{i}")))
                    .h_full()
                    .w(px(14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .w(px(8.))
                            .h(px(6. + i as f32 * 1.8))
                            .rounded(px(2.))
                            .bg(rgb(if on { ACCENT_HOVER } else { 0x3a3a46 })),
                    )
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| set(this, cx)))
                    .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                        if e.pressed_button == Some(MouseButton::Left) {
                            set(this, cx);
                        }
                    }))
                    .tag("button", format!("vol-{i}"), format!("Volume {}%", (i + 1) * 10))
            })
            .collect();
        let sound: AnyElement = if has_sound {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    icon_button(
                        "mute",
                        if self.muted { "icons/muted.svg" } else { "icons/sound.svg" },
                        if self.muted { tr!("Unmute · M", "Ativar som · M") } else { tr!("Mute · M", "Silenciar · M") },
                        self.muted,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_mute(&ToggleMute, window, cx))),
                )
                .child(div().id("volume").h(px(32.)).flex().children(segments).on_scroll(cx.listener(
                    |this, e: &ScrollEvent, _, cx| {
                        let dy = e.delta.pixel_delta(px(20.)).y;
                        this.change_volume(if dy > px(0.) { 0.05 } else { -0.05 }, cx);
                        cx.stop_propagation();
                    },
                )))
                .child(
                    div()
                        .w(px(44.))
                        .text_size(px(13.))
                        .text_color(rgb(MUTED))
                        .child(if self.muted { tr!("muted", "mudo").to_string() } else { format!("{:.0}%", self.volume * 100.0) }),
                )
                .into_any_element()
        } else {
            div().text_size(px(13.)).text_color(rgb(FAINT)).child(tr!("No sound", "Sem som")).into_any_element()
        };
        div()
            .id("controls")
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .px(px(16.))
            .py(px(12.))
            .flex()
            // A narrow window puts what doesn't fit on a second row instead of cutting it off.
            .flex_wrap()
            .items_center()
            .gap(px(14.))
            .gap_y(px(8.))
            .bg(gpui::rgba(0x0e0e12e0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.controls_hovered = *hovered;
                if !hovered {
                    this.show_controls(cx);
                }
            }))
            .child(
                icon_button("back", "icons/back.svg", tr!("Back · Esc", "Voltar · Esc"), false)
                    .on_click(cx.listener(|this, _, window, cx| this.back(&Back, window, cx))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(14.)).font_weight(gpui::FontWeight::SEMIBOLD).child(nick))
                    .children(live_stats.map(|s| div().text_size(px(12.)).text_color(rgb(FAINT)).child(s))),
            )
            .child(div().flex_1())
            .child(sound)
            .children(has_cam.then(|| {
                let (icon, tip) = if self.cam_hidden {
                    ("icons/camera-off.svg", tr!("Show the host's camera · C", "Mostrar a câmera de quem transmite · C"))
                } else {
                    ("icons/camera.svg", tr!("Hide the host's camera · C", "Esconder a câmera de quem transmite · C"))
                };
                icon_button("camera", icon, tip, false)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_camera(&ToggleCamera, window, cx)))
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .children(zoom.zoomed().then(|| {
                        div().text_size(px(13.)).text_color(rgb(MUTED)).child(format!("{:.0}%", zoom.level * 100.))
                    }))
                    .child(
                        icon_button(
                            "zoom",
                            "icons/zoom.svg",
                            if zoom.zoomed() {
                                tr!("Show the whole picture · 0", "Mostrar a imagem inteira · 0")
                            } else if cfg!(target_os = "macos") {
                                tr!("Zoom in · Cmd+scroll or + / −, drag to move", "Ampliar · Cmd+rolagem ou + / −, arraste para mover")
                            } else {
                                tr!("Zoom in · Ctrl+scroll or + / −, drag to move", "Ampliar · Ctrl+rolagem ou + / −, arraste para mover")
                            },
                            zoom.zoomed(),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if zoom.zoomed() {
                                this.zoom_reset(&ZoomReset, window, cx);
                            } else {
                                this.zoom_by(2., None, window, cx);
                            }
                        })),
                    ),
            )
            .child(
                icon_button("stats", "icons/stats.svg", tr!("Stats · I", "Estatísticas · I"), self.show_stats)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_stats(&ToggleStats, window, cx))),
            )
            .child(
                icon_button(
                    "fullscreen",
                    if fullscreen { "icons/windowed.svg" } else { "icons/fullscreen.svg" },
                    if fullscreen { tr!("Exit fullscreen · F", "Sair da tela cheia · F") } else { tr!("Fullscreen · F", "Tela cheia · F") },
                    false,
                )
                .on_click(cx.listener(|_, _, window, _| window.toggle_fullscreen())),
            )
            .child(pin_box(self.bars_pinned).on_click(cx.listener(|this, _, _, cx| this.toggle_bars_pinned(cx))))
    }
}

/// What the empty text fields say: friend's name, their password, your name,
/// server, stream password, server password.
fn placeholders() -> [&'static str; 6] {
    [
        tr!("e.g. ivens, or a link they sent", "ex.: ivens, ou um link que te enviaram"),
        tr!("only if they set one", "só se a pessoa definiu uma"),
        tr!("what friends type to watch you", "o que os amigos digitam para te assistir"),
        tr!("e.g. play.example.com:4433", "ex.: play.example.com:4433"),
        tr!("optional", "opcional"),
        tr!("only to stream, if the server has one", "só para transmitir, se o servidor tiver uma"),
    ]
}

/// One of the Host tab's sound choices.
struct SoundOption {
    /// For the element id (`sound-<id>`).
    id: &'static str,
    title: String,
    detail: String,
    choice: SoundChoice,
    /// Fits what's being shared best.
    suggested: bool,
}

/// Voice chats (executable names, without `.exe`, lowercase): friends shouldn't hear themselves.
const VOICE_APPS: &[&str] = &[
    // Discord and its other clients
    "discord", "discordptb", "discordcanary", "discorddevelopment", "vesktop", "webcord", "armcord", "legcord",
    "dorion", "goofcord",
    // Gamer voice
    "teamspeak", "ts3client_win64", "ts3client_win32", "mumble", "ventrilo", "raidcall", "guilded", "revolt",
    "fluxer", "kook", "yy",
    // Meetings
    "zoom", "ms-teams", "teams", "slack", "skype", "webex", "ciscocollabhost", "webexmta", "atmgr", "g2mcomm",
    "goto", "ringcentral", "jitsi meet", "gather", "gatherv2", "around",
    // Messengers with calls
    "telegram", "ayugram", "whatsapp", "whatsapp.root", "signal", "element", "viber", "line", "wechat", "weixin",
    "kakaotalk", "qq", "messenger",
];

/// Windows that belong to the system, not to something friends want to hear.
const SHELL_APPS: &[&str] = &[
    "explorer", "textinputhost", "applicationframehost", "shellexperiencehost", "searchhost", "startmenuexperiencehost",
    "systemsettings", "lockapp",
];

fn exe_stem(exe: &str) -> &str {
    let n = exe.len();
    if n > 4 && exe[n - 4..].eq_ignore_ascii_case(".exe") {
        &exe[..n - 4]
    } else {
        exe
    }
}

fn is_voice_app(exe: &str) -> bool {
    VOICE_APPS.iter().any(|v| exe_stem(exe).eq_ignore_ascii_case(v))
}

fn is_shell_app(exe: &str) -> bool {
    SHELL_APPS.iter().any(|v| exe_stem(exe).eq_ignore_ascii_case(v))
        || own_exe().is_some_and(|me| exe.eq_ignore_ascii_case(&me))
}

/// This program's file name, e.g. `shoulder.exe`.
fn own_exe() -> Option<String> {
    std::env::current_exe().ok()?.file_name()?.to_str().map(String::from)
}

/// An app's name to show: `steamwebhelper.exe` → `Steamwebhelper`.
fn app_name(exe: &str) -> String {
    let s = exe_stem(exe);
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// "Zen, Steam and 3 more".
fn name_list(exes: &[String]) -> String {
    let names: Vec<String> = exes.iter().map(|e| app_name(e)).collect();
    match names.len() {
        0 => tr!("none picked", "nenhum escolhido").into(),
        1..=3 => names.join(", "),
        n => trf!("{} and {} more", "{} e mais {}", names[..3].join(", "), n - 3),
    }
}

/// The height of a capture tile's picture.
const TILE_H: f32 = 64.;

/// A "Share" choice: a box (a screen's shape, or a word) with a caption under
/// it. With a picture of what it shares, the word sits in a corner of it.
fn capture_tile(
    id: SharedString,
    big: impl Into<SharedString>,
    caption: String,
    w: f32,
    on: bool,
    thumb: Option<Arc<RenderImage>>,
) -> Stateful<Div> {
    let big = big.into();
    let said = format!("{big} · {caption}");
    let short = big.len() <= 2;
    let inside: AnyElement = match thumb {
        None => big.into_any_element(),
        Some(i) => div()
            .relative()
            .size_full()
            .rounded(px(4.))
            .overflow_hidden()
            .bg(gpui::black())
            .child(img(i).size_full().object_fit(ObjectFit::Cover).opacity(if on { 1. } else { 0.7 }))
            .child(
                div()
                    .absolute()
                    .left(px(3.))
                    .top(px(3.))
                    .px(px(5.))
                    .rounded(px(4.))
                    .bg(rgba(0x000000b0))
                    .text_size(px(11.))
                    .text_color(rgb(TEXT))
                    .child(big),
            )
            .into_any_element(),
    };
    let el = div()
        .id(id.clone())
        .p(px(2.))
        .rounded(px(8.))
        .border_1()
        .border_color(gpui::transparent_black())
        .flex()
        .flex_col()
        .items_center()
        .gap(px(5.))
        .cursor_pointer()
        .child(
            div()
                .w(px(w))
                .h(px(TILE_H))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_2()
                .text_size(px(if short { 20. } else { 14. }))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .when(on, |d| d.bg(rgb(0x2a2550)).border_color(rgb(ACCENT)).text_color(rgb(TEXT)))
                .when(!on, |d| {
                    d.bg(rgb(PANEL)).border_color(rgb(0x2a2a32)).text_color(rgb(MUTED)).hover(|s| s.border_color(rgb(0x4a4a58)))
                })
                .child(inside),
        )
        .child(div().text_size(px(12.)).text_color(rgb(if on { TEXT } else { FAINT })).child(caption))
        .tag("chip", id.clone(), said);
    keyboard(el, &id)
}

/// A row to pick one of a list: a round mark, a title and a line under it.
fn option_row(id: SharedString, title: String, detail: String, on: bool, suggested: bool) -> Stateful<Div> {
    option_row_with(id, title, detail, on, suggested, None)
}

/// `option_row` with a small picture of the choice (a window) after the mark.
fn option_row_with(
    id: SharedString,
    title: String,
    detail: String,
    on: bool,
    suggested: bool,
    // Some(None): a picture would go here but there is none (keeps a list lined up).
    thumb: Option<Option<Arc<RenderImage>>>,
) -> Stateful<Div> {
    let said = if detail.is_empty() { title.clone() } else { format!("{title} — {detail}") };
    let el = div()
        .id(id.clone())
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(12.))
        .py(px(5.))
        .rounded(px(8.))
        .border_1()
        .cursor_pointer()
        .when(on, |d| d.bg(rgb(0x2a2550)).border_color(rgb(ACCENT)))
        .when(!on, |d| d.bg(rgb(PANEL)).border_color(rgb(0x2a2a32)).hover(|s| s.border_color(rgb(0x4a4a58))))
        .child(
            div()
                .flex_none()
                .size(px(16.))
                .rounded_full()
                .border_2()
                .border_color(rgb(if on { ACCENT_HOVER } else { 0x4a4a58 }))
                .flex()
                .items_center()
                .justify_center()
                .children(on.then(|| div().size(px(6.)).rounded_full().bg(rgb(TEXT)))),
        )
        .children(thumb.map(|i| {
            div()
                .flex_none()
                .w(px(64.))
                .h(px(40.))
                .rounded(px(4.))
                .overflow_hidden()
                .relative()
                .bg(rgb(if i.is_some() { 0x000000 } else { 0x24242a }))
                .children(i.map(fit_picture))
        }))
        // The picked row has its detail on a line of its own; the others keep it
        // beside the title, on one line, so the list stays short.
        .child(if on {
            div()
                .flex_1()
                .min_w_0()
                .py(px(2.))
                .flex()
                .flex_col()
                .child(div().text_size(px(14.)).text_color(rgb(TEXT)).truncate().child(title))
                .children(
                    (!detail.is_empty())
                        .then(|| div().text_size(px(12.)).text_color(rgb(MUTED)).child(detail)),
                )
        } else {
            div()
                .flex_1()
                .min_w_0()
                .py(px(4.))
                .flex()
                .items_baseline()
                .gap(px(8.))
                .child(div().flex_none().text_size(px(14.)).text_color(rgb(TEXT)).child(title))
                .children(
                    (!detail.is_empty()).then(|| {
                        div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(FAINT)).truncate().child(detail)
                    }),
                )
        })
        .children(suggested.then(|| {
            div()
                .flex_none()
                .px(px(7.))
                .py(px(2.))
                .rounded(px(5.))
                .bg(rgba((ACCENT << 8) | 0x30))
                .text_size(px(11.))
                .text_color(rgb(ACCENT_HOVER))
                .child(tr!("Suggested", "Sugerido"))
        }))
        .tag("chip", id.clone(), said);
    keyboard(el, &id)
}

/// A square icon button on the watching controls; what it does (and its key)
/// shows as a tooltip. `on` draws it highlighted.
fn icon_button(id: &'static str, icon: &'static str, tip: &'static str, on: bool) -> Stateful<Div> {
    let el = div()
        .id(id)
        .size(px(34.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(gpui::transparent_black())
        .rounded(px(7.))
        .cursor_pointer()
        .text_color(rgb(if on { TEXT } else { 0xc8c8d2 }))
        .bg(rgb(if on { 0x2a2550 } else { 0x24242c }))
        .hover(|s| s.bg(rgb(0x34343e)).text_color(rgb(TEXT)))
        .child(svg().path(icon).size(px(16.)).flex_none().text_color(rgb(if on { TEXT } else { 0xd4d4dc })))
        .tooltip(tooltip(tip))
        .tag("button", id, tip);
    keyboard(el, &SharedString::from(id))
}

/// "Keep visible": the bars stop hiding while watching.
fn pin_box(on: bool) -> Stateful<Div> {
    let tip = tr!(
        "Keep the title bar and these controls visible",
        "Manter a barra de título e estes controles visíveis",
    );
    let el = div()
        .id("pin-bars")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .h(px(34.))
        .px(px(8.))
        .border_1()
        .border_color(gpui::transparent_black())
        .rounded(px(7.))
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(rgb(if on { TEXT } else { MUTED }))
        .hover(|s| s.bg(rgb(0x24242c)).text_color(rgb(TEXT)))
        .child(
            div()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(if on { ACCENT } else { 0x5a5a66 }))
                .when(on, |d| d.bg(rgb(ACCENT)))
                .children(on.then(|| svg().path("icons/check.svg").size(px(12.)).text_color(rgb(TEXT)))),
        )
        .child(tr!("Keep visible", "Manter visível"))
        .tooltip(tooltip(tip))
        .tag("checkbox", "pin-bars", if on { tr!("Keep visible (on)", "Manter visível (ligado)") } else { tr!("Keep visible (off)", "Manter visível (desligado)") });
    keyboard(el, &SharedString::from("pin-bars"))
}

/// A tooltip that says `text`.
fn tooltip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    move |_, cx| cx.new(|_| Tip(text.into())).into()
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(rgb(0x2a2a32))
            .border_1()
            .border_color(rgb(0x3a3a46))
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            .child(self.0.clone())
    }
}

/// Over the last picture, `top` below its edge: why it stands still for a moment.
fn resuming_note(top: f32) -> Div {
    div().absolute().top(px(top)).left_0().w_full().flex().justify_center().child(
        div()
            .px(px(16.))
            .py(px(9.))
            .rounded(px(10.))
            .bg(gpui::rgba(0x0e0e12eb))
            .border_1()
            .border_color(rgb(0x2c2c34))
            .text_size(px(14.))
            .text_color(rgb(TEXT))
            .child(resuming_text())
            .tag("text", "resuming", resuming_text()),
    )
}

/// A picture shrunk to fit its parent (which must be `relative`), with black
/// bars where the shapes differ. Absolute, so its box is the parent's: in the
/// flow `img` sizes its box by the picture's aspect ratio, so in a window
/// wider than the picture the box came out taller than the window and the
/// bottom was cut off.
fn fit_picture(i: Arc<RenderImage>) -> gpui::Img {
    img(i).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain)
}

/// Fills its parent without drawing anything, and tells the decoder how many
/// device pixels the picture gets, so it can send smaller frames to a small view
/// (and all the detail there is to a zoomed one).
fn view_meter(shared: Arc<Shared>, zoom: f32) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let s = window.scale_factor();
            let w = (f32::from(bounds.size.width) * s * zoom).round() as u32;
            let h = (f32::from(bounds.size.height) * s * zoom).round() as u32;
            shared.set_view_size(w, h);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn encoder_label(e: &str) -> &str {
    match e {
        "nvenc" => "NVIDIA NVENC",
        "amf" => "AMD AMF",
        "qsv" => "Intel Quick Sync",
        "vaapi" => "VAAPI",
        "x264" => "x264 (CPU)",
        other => other,
    }
}

/// A labeled text field, with its error (if any) right under it.
fn field(label: &'static str, input: &Entity<TextInput>, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(label).tag("text", "", label))
        .child(input.clone())
        .children(input.read(cx).error().map(|e| {
            div().text_size(px(13.)).text_color(rgb(ERROR)).child(e.clone()).tag("error", input.read(cx).name(), e)
        }))
}

/// Shows the diagnostic logs in the file manager, this run's file selected where possible.
fn open_logs_folder() {
    let dir = crate::diag::dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(windows)]
    let r = match crate::diag::path() {
        Some(f) => std::process::Command::new("explorer").arg(format!("/select,{}", f.display())).spawn(),
        None => std::process::Command::new("explorer").arg(&dir).spawn(),
    };
    #[cfg(not(windows))]
    let r = std::process::Command::new("xdg-open").arg(&dir).spawn();
    if let Err(e) = r {
        eprintln!("could not open {}: {e}", dir.display());
    }
}

fn hint(s: impl Into<SharedString>) -> Div {
    let s = s.into();
    div().text_size(px(12.)).text_color(rgb(FAINT)).child(s.clone()).tag("text", "", s)
}

fn error_line(e: SharedString) -> Div {
    div().text_size(px(14.)).text_color(rgb(ERROR)).child(e.clone()).tag("error", "", e)
}

fn kv(k: &'static str, v: String) -> Div {
    let said = format!("{k} {v}");
    div()
        .tag("text", "", said)
        .flex()
        .gap(px(8.))
        .text_size(px(14.))
        .child(div().text_color(rgb(MUTED)).child(k))
        .child(div().child(v))
}

// ---- Live screen widgets ----

const WARN: u32 = 0xffc46b;

/// A button's colours: background, background on hover, text.
type Tone = (u32, u32, u32);
const TONE_PLAIN: Tone = (0x2a2a32, 0x34343e, TEXT);
const TONE_ON: Tone = (0x2a2550, 0x342d66, TEXT);
const TONE_ACCENT: Tone = (ACCENT, ACCENT_HOVER, 0xffffff);
const TONE_WARN: Tone = (0xb8741e, 0xd18828, 0xffffff);
const TONE_STOP: Tone = (0x3a1d20, 0x4d2428, 0xff8a8d);

/// A compact button with an icon, and the key that does the same, if any.
fn live_button(id: &'static str, icon: &'static str, label: &'static str, key: &'static str, tone: Tone) -> Stateful<Div> {
    let (bg, hover, fg) = tone;
    let el = div()
        .id(id)
        .flex_none()
        .h(px(38.))
        .px(px(14.))
        .flex()
        .items_center()
        .gap(px(8.))
        .border_1()
        .border_color(gpui::transparent_black())
        .rounded(px(8.))
        .bg(rgb(bg))
        .hover(move |s| s.bg(rgb(hover)))
        .cursor_pointer()
        .text_size(px(14.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .child(svg().path(icon).size(px(14.)).flex_none().text_color(rgb(fg)))
        .child(label)
        .when(!key.is_empty(), |d| {
            d.child(
                div()
                    .px(px(5.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgba(0xffffff26))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(rgba(0xffffffa0))
                    .child(key),
            )
        })
        .tag("button", id, label);
    keyboard(el, &SharedString::from(id))
}

/// A card whose title can change, with something on the right of the title.
fn live_card(title: SharedString, action: Option<AnyElement>) -> Div {
    div()
        .w_full()
        .p(px(18.))
        .rounded(px(12.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(CARD_BORDER))
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(15.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .children(action),
        )
}

/// A notice across the page: `warn` for what needs the host, else plain information.
fn banner(text: String, warn: bool) -> Div {
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(10.))
        .px(px(14.))
        .py(px(10.))
        .rounded(px(10.))
        .border_1()
        .border_color(rgb(if warn { 0x4a3818 } else { CARD_BORDER }))
        .bg(rgb(if warn { 0x2a2114 } else { CARD }))
        .text_size(px(13.))
        .text_color(rgb(if warn { WARN } else { MUTED }))
        .child(div().mt(px(5.)).size(px(6.)).flex_none().rounded_full().bg(rgb(if warn { WARN } else { FAINT })))
        .child(div().flex_1().min_w_0().child(text.clone()))
        .tag("text", "", text)
}

/// A label and its value on one line, labels lined up.
fn detail_row(label: &'static str, value: String) -> Div {
    let said = format!("{label}: {value}");
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .text_size(px(13.))
        .child(div().w(px(70.)).flex_none().text_color(rgb(FAINT)).child(label))
        .child(div().flex_1().min_w_0().text_color(rgb(TEXT)).child(value))
        .tag("text", "", said)
}

/// A number with its label, and a small graph under it when there is one.
fn live_stat(label: &'static str, value: String, graph: Option<Div>) -> Div {
    let said = format!("{label}: {value}");
    div()
        .flex_1()
        .min_w_0()
        .p(px(12.))
        .rounded(px(10.))
        .bg(rgb(PANEL))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .flex()
                .items_end()
                .justify_between()
                .gap(px(8.))
                .child(div().flex_none().text_size(px(22.)).font_weight(gpui::FontWeight::BOLD).child(value))
                .children(graph),
        )
        .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(label))
        .tag("text", "", said)
}

/// Bars for recent values, the newest on the right, scaled to the highest.
fn sparkline(values: &[f32]) -> Div {
    const H: f32 = 26.;
    let max = values.iter().copied().fold(0.5_f32, f32::max);
    let n = values.len();
    // Takes the room it has and cuts the oldest bars off on the left, so it never spills out of its tile.
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .items_end()
        .justify_end()
        .gap(px(1.))
        .h(px(H))
        .children(values.iter().enumerate().map(|(i, v)| {
            let h = (v / max * H).clamp(1., H);
            div().flex_none().w(px(3.)).h(px(h)).rounded(px(1.)).bg(rgb(if i + 1 == n { ACCENT_HOVER } else { 0x3d3580 }))
        }))
}

/// A round mark with a friend's first letter, its colour picked from the nick.
fn avatar(nick: &str) -> Div {
    const COLORS: [u32; 6] = [0x6c5cff, 0x2f9e72, 0xc2563e, 0x2f7fc2, 0xa34fb0, 0x9a8a2a];
    let sum: usize = nick.bytes().map(usize::from).sum();
    let letter = nick.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    div()
        .size(px(26.))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(COLORS[sum % COLORS.len()]))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(0xffffff))
        .child(letter)
}

/// How long the stream has been live: "4:05", or "1:02:33".
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// How long a friend has been watching, in words.
fn since(d: Duration) -> String {
    let m = d.as_secs() / 60;
    match m {
        0 => tr!("just joined", "acabou de entrar").into(),
        1..=59 => format!("{m} min"),
        _ => format!("{} h {} min", m / 60, m % 60),
    }
}

// ---- Keyboard ----

thread_local! {
    /// Focus handles for the clickable elements, by element id, so Tab reaches
    /// them and Enter or Space presses them (gpui clicks a focused element).
    /// `Shell::render` keeps some spare ones, since the element helpers can't
    /// make them.
    static FOCUS: RefCell<(HashMap<SharedString, FocusHandle>, Vec<FocusHandle>)> = RefCell::default();
}

const FOCUS_RING: u32 = 0xc9c2ff;

/// Makes a clickable element a Tab stop, with a ring while the keyboard is on it.
fn keyboard(el: Stateful<Div>, id: &SharedString) -> Stateful<Div> {
    let handle = FOCUS.with_borrow_mut(|(by_id, spare)| {
        by_id.get(id).cloned().or_else(|| {
            let h = spare.pop()?;
            by_id.insert(id.clone(), h.clone());
            Some(h)
        })
    });
    match handle {
        Some(h) => el.track_focus(&h.tab_stop(true)).focus_visible(|s| s.border_color(rgb(FOCUS_RING))),
        None => el,
    }
}

fn big_button(id: &'static str, label: &'static str, bg: u32, hover: u32) -> Stateful<Div> {
    let el = div()
        .id(id)
        .border_1()
        .border_color(gpui::transparent_black())
        .mt(px(4.))
        .h(px(44.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .bg(rgb(bg))
        .hover(move |s| s.bg(rgb(hover)))
        .cursor_pointer()
        .text_size(px(16.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(label)
        .tag("button", id, label);
    keyboard(el, &SharedString::from(id))
}

fn tab_button(id: &'static str, label: &'static str, on: bool) -> Stateful<Div> {
    let el = div()
        .id(id)
        .border_1()
        .border_color(gpui::transparent_black())
        .px(px(16.))
        .py(px(6.))
        .rounded(px(7.))
        .text_size(px(14.))
        .cursor_pointer()
        .when(on, |d| d.bg(rgb(0x2e2e38)).text_color(rgb(TEXT)))
        .when(!on, |d| d.text_color(rgb(MUTED)).hover(|s| s.text_color(rgb(TEXT))))
        .child(label)
        .tag("tab", id, label);
    keyboard(el, &SharedString::from(id))
}

fn chip(id: SharedString, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let label = label.into();
    let el = div()
        .id(id.clone())
        .px(px(12.))
        .py(px(6.))
        .rounded(px(7.))
        .text_size(px(14.))
        .cursor_pointer()
        .border_1()
        .when(on, |d| d.bg(rgb(0x2a2550)).border_color(rgb(ACCENT)).text_color(rgb(TEXT)))
        .when(!on, |d| {
            d.bg(rgb(PANEL))
                .border_color(rgb(0x2a2a32))
                .text_color(rgb(MUTED))
                .hover(|s| s.text_color(rgb(TEXT)))
        })
        .child(label.clone())
        .tag("chip", id.clone(), label);
    keyboard(el, &id)
}

/// Pictures of these screens (`Screen::index`) and windows (their ids), keyed
/// `screen-N` and by window id. Slow-ish: run it off the UI thread.
#[cfg(windows)]
fn take_thumbs(screens: &[u32], windows: &[String]) -> Vec<(String, crate::win::Thumb)> {
    let monitors = crate::win::monitors();
    let mut out = Vec::new();
    for i in screens {
        if let Some(t) = monitors.iter().find(|m| m.index == *i).and_then(|m| crate::win::screen_thumb(m.handle, (240, 150))) {
            out.push((format!("screen-{i}"), t));
        }
    }
    for id in windows {
        if let Some(t) = crate::win::window_thumb(id, (128, 80)) {
            out.push((id.clone(), t));
        }
    }
    out
}

#[cfg(not(windows))]
struct NoThumb {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

#[cfg(not(windows))]
fn take_thumbs(_: &[u32], _: &[String]) -> Vec<(String, NoThumb)> {
    Vec::new()
}

/// Two columns side by side; in a narrow window the right one goes under the left.
fn columns(left: impl IntoElement, right: impl IntoElement) -> Div {
    let col = || div().flex_1().min_w(px(COLUMN_MIN_W)).flex().flex_col().gap(px(16.));
    div().w_full().flex().flex_wrap().items_start().gap(px(32.)).child(col().child(left)).child(col().child(right))
}

/// A titled card: a page section with its own heading.
fn card(title: &'static str) -> Div {
    div()
        .w_full()
        .p(px(20.))
        .rounded(px(12.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(CARD_BORDER))
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(div().text_size(px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
}

fn group<const N: usize>(label: &'static str, chips: [Stateful<Div>; N]) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(label))
        .child(div().flex().gap(px(6.)).children(chips))
}

fn group_list(label: &'static str, chips: Vec<Stateful<Div>>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(label))
        .child(div().flex().flex_wrap().gap(px(6.)).children(chips))
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "devtools")]
        devtools::begin_frame();
        // Spare focus handles for the clickable elements drawn this frame (see `keyboard`).
        FOCUS.with_borrow_mut(|(_, spare)| {
            while spare.len() < 32 {
                spare.push(cx.focus_handle());
            }
        });
        let page = if self.watching.is_some() {
            self.render_watching(window, cx).into_any_element()
        } else if self.live.is_some() {
            self.render_live(window, cx).into_any_element()
        } else {
            self.render_home(window, cx).into_any_element()
        };
        let root = div()
            .size_full()
            .font_family(".SystemUIFont")
            .on_action(cx.listener(Self::toggle_fullscreen));
        let chrome = Chrome::of(window);
        if window.is_fullscreen() || matches!(chrome, Chrome::System) {
            return root.child(page);
        }
        // Linux windows get a thin border while floating; Windows and macOS
        // draw their own around the window.
        let framed = match chrome {
            Chrome::Linux(tiling) => !tiling.is_tiled() && !window.is_maximized(),
            _ => false,
        };
        // While watching the picture gets the whole window; the title bar
        // comes over it when the mouse goes to the top (or is pinned).
        let watching = self.watching.is_some();
        let top_up = !watching
            || self.bars_pinned
            || self.watch_status
            || self.top_hovered
            || self.top_shown.is_some_and(|t| t.elapsed() < BAR_LINGER);
        let bar = top_up.then(|| {
            titlebar(chrome, window, self.update_badge(cx), self.tray_button(cx))
                .when(watching, |d| d.absolute().top_0().left_0())
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.top_hovered = *hovered;
                    if !hovered && this.watching.is_some() {
                        this.show_top(cx);
                    }
                }))
        });
        let (bar_in_flow, bar_over) = if watching { (None, bar) } else { (bar, None) };
        root.flex()
            .flex_col()
            .relative()
            .bg(rgb(BG))
            .when(framed, |d| d.border_1().border_color(rgb(0x2c2c34)))
            .when(watching, |d| {
                d.on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| this.watch_mouse_moved(e, window, cx)))
            })
            .children(bar_in_flow)
            .child(div().flex_1().min_h_0().relative().child(page))
            .children(bar_over)
            .when_some(
                match chrome {
                    Chrome::Linux(tiling) => Some(resize_edges(tiling)),
                    _ => None,
                },
                |d, edges| d.child(edges),
            )
    }
}

/// Who draws the window's frame, and how the app's title bar works with it.
#[derive(Clone, Copy)]
enum Chrome {
    /// The system draws the title bar (a Linux compositor that insists on
    /// its own): the app draws none.
    System,
    /// The system title bar is hidden; Windows resizes the window from its
    /// edges and is told which parts of the app's bar are which buttons.
    Windows,
    /// The system title bar is hidden but its traffic lights stay.
    Mac,
    /// The app draws everything (GNOME on Wayland, and wherever else the
    /// compositor lets it), resize edges included.
    Linux(Tiling),
}

impl Chrome {
    fn of(window: &Window) -> Self {
        if cfg!(windows) {
            Chrome::Windows
        } else if cfg!(target_os = "macos") {
            Chrome::Mac
        } else {
            match window.window_decorations() {
                Decorations::Client { tiling } => Chrome::Linux(tiling),
                Decorations::Server => Chrome::System,
            }
        }
    }
}

const TITLEBAR: f32 = 34.;
/// How far in from the window's edges a press resizes it (Linux).
const EDGE: f32 = 6.;
/// Room left for macOS's traffic lights.
const TRAFFIC_LIGHTS: f32 = 78.;

/// The app's title bar: the name, room to drag the window by, and minimize,
/// maximize and close (macOS keeps its own traffic lights instead).
fn titlebar(
    chrome: Chrome,
    window: &Window,
    update: Option<AnyElement>,
    tray: Option<AnyElement>,
) -> Stateful<Div> {
    let maximized = window.is_maximized();
    let windows = matches!(chrome, Chrome::Windows);
    let button = |id: &'static str, area: WindowControlArea, icon: Div| {
        let b = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(MUTED))
            // Close turns red; the others light up.
            .hover(move |s| {
                let bg = if area == WindowControlArea::Close { LIVE } else { PANEL };
                s.bg(rgb(bg)).text_color(rgb(TEXT))
            })
            .child(icon);
        if windows {
            // Windows works these itself, so they get its snap layouts
            // and the rest; a click never reaches the app.
            b.w(px(46.)).h_full().window_control_area(area)
        } else {
            b.w(px(28.)).h(px(24.)).rounded(px(6.)).cursor_pointer().on_click(move |_, window, _| {
                match area {
                    WindowControlArea::Min => window.minimize_window(),
                    WindowControlArea::Max => window.zoom_window(),
                    WindowControlArea::Close => window.remove_window(),
                    WindowControlArea::Drag => {}
                }
            })
        }
    };
    let outline = |s: f32| div().size(px(s)).border_1().border_color(rgb(MUTED));
    let max_icon = if maximized {
        // Two overlapping windows: restore.
        div()
            .size(px(10.))
            .relative()
            .child(outline(8.).absolute().top_0().right_0())
            .child(outline(8.).absolute().bottom_0().left_0().bg(rgb(BG)))
    } else {
        outline(10.)
    };
    let drag = div()
        .id("titlebar-drag")
        .flex_1()
        .h_full()
        .flex()
        .items_center()
        .pl(px(if matches!(chrome, Chrome::Mac) { TRAFFIC_LIGHTS } else { 14. }))
        .gap(px(8.))
        .text_size(px(13.))
        .text_color(rgb(MUTED))
        .child(img(logo()).size(px(16.)).flex_none())
        .child("Shoulder");
    let drag = match chrome {
        Chrome::Windows => drag.window_control_area(WindowControlArea::Drag),
        Chrome::Mac => drag.on_mouse_down(MouseButton::Left, |e, window, _| {
            if e.click_count == 2 {
                window.titlebar_double_click();
            } else {
                window.start_window_move();
            }
        }),
        _ => drag
            .on_mouse_down(MouseButton::Left, |e, window, _| {
                if e.click_count == 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .on_mouse_down(MouseButton::Right, |e, window, _| window.show_window_menu(e.position)),
    };
    div()
        .id("titlebar")
        .h(px(TITLEBAR))
        .flex_none()
        .w_full()
        .flex()
        .items_center()
        .when(!windows, |d| d.pr(px(6.)))
        .bg(rgb(BG))
        .child(drag)
        .children(update)
        .when(!matches!(chrome, Chrome::Mac), |d| {
            d.child(
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .when(!windows, |d| d.gap(px(4.)))
                    .children(tray)
                    .child(button(
                        "win-min",
                        WindowControlArea::Min,
                        div().w(px(10.)).h(px(1.)).bg(rgb(MUTED)),
                    ))
                    .child(button("win-max", WindowControlArea::Max, max_icon))
                    .child(
                        button("win-close", WindowControlArea::Close, div().text_size(px(14.)).child("✕")),
                    ),
            )
        })
}

/// Resize handles along the window's free edges: the cursor shows them, and
/// a press there resizes the window instead of reaching what's under it.
fn resize_edges(tiling: Tiling) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            if window.is_maximized() {
                return;
            }
            let size = window.viewport_size();
            if let Some(edge) = resize_edge(window.mouse_position(), size, tiling) {
                window.set_cursor_style(
                    match edge {
                        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
                        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
                        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
                        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
                    },
                    &hitbox,
                );
            }
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || e.button != MouseButton::Left || window.is_maximized() {
                    return;
                }
                if let Some(edge) = resize_edge(e.position, window.viewport_size(), tiling) {
                    window.start_window_resize(edge);
                    cx.stop_propagation();
                }
            });
            // Moving the pointer changes the cursor near the edges.
            window.on_mouse_event(|_: &MouseMoveEvent, phase, window, _| {
                if phase == DispatchPhase::Bubble {
                    let p = window.mouse_position();
                    let s = window.viewport_size();
                    if p.x < px(EDGE * 2.)
                        || p.y < px(EDGE * 2.)
                        || p.x > s.width - px(EDGE * 2.)
                        || p.y > s.height - px(EDGE * 2.)
                    {
                        window.refresh();
                    }
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Which edge or corner `pos` is on, leaving out the tiled sides.
fn resize_edge(pos: gpui::Point<Pixels>, size: gpui::Size<Pixels>, tiling: Tiling) -> Option<ResizeEdge> {
    let e = px(EDGE);
    let top = !tiling.top && pos.y < e;
    let bottom = !tiling.bottom && pos.y > size.height - e;
    let left = !tiling.left && pos.x < e;
    let right = !tiling.right && pos.x > size.width - e;
    Some(match (top, bottom, left, right) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::TopRight,
        (_, true, true, _) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (true, ..) => ResizeEdge::Top,
        (_, true, ..) => ResizeEdge::Bottom,
        (_, _, true, _) => ResizeEdge::Left,
        (_, _, _, true) => ResizeEdge::Right,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Arc<RenderImage> {
        Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::new(1, 1))]))
    }

    #[test]
    fn undrawn_frames_are_not_kept() {
        let mut p = Picture::default();
        let drawn = frame();
        p.set(drawn.clone());
        assert!(p.start_draw().is_empty());
        // Minimized: frames arrive, nothing is drawn.
        for _ in 0..100 {
            p.set(frame());
        }
        // Only the one the GPU atlas holds waits to be freed.
        let stale = p.start_draw();
        assert_eq!(stale.len(), 1);
        assert!(Arc::ptr_eq(&stale[0], &drawn));
        assert!(p.stale.is_empty());
    }

    #[test]
    fn zoom_keeps_the_point_under_the_mouse() {
        let mut z = Zoom::default();
        let at = (0.8, 0.3);
        // The point of the box shown at `at`.
        let under = |z: &Zoom| (z.x + (at.0 - 0.5) / z.level, z.y + (at.1 - 0.5) / z.level);
        let before = under(&z);
        for _ in 0..4 {
            z.by(ZOOM_STEP, at, (1., 1.));
            let now = under(&z);
            assert!((now.0 - before.0).abs() < 1e-4 && (now.1 - before.1).abs() < 1e-4);
        }
        for _ in 0..4 {
            z.by(1. / ZOOM_STEP, (0.1, 0.9), (1., 1.));
        }
        assert_eq!(z, Zoom::default());
        z.by(1000., at, (1., 1.));
        assert_eq!(z.level, ZOOM_MAX);
    }

    #[test]
    fn zoomed_picture_stays_in_the_window() {
        // A wide window: black at the sides.
        let fit = fit_share((1600., 900.), (3200., 900.));
        assert_eq!(fit, (0.5, 1.));
        let mut z = Zoom::default();
        z.by(1.5, (0.9, 0.5), fit);
        // Still narrower than the window: centred.
        assert_eq!(z.x, 0.5);
        z.by(4. / 1.5, (0.5, 0.5), fit);
        z.pan(-10., 10., fit);
        // The right and top edges of the picture are at the window's.
        assert!((z.x + 0.5 / z.level - 0.75).abs() < 1e-4);
        assert!((z.y - 0.5 / z.level).abs() < 1e-4);
        // No picture size yet.
        assert_eq!(fit_share((0., 0.), (100., 100.)), (1., 1.));
    }

    #[test]
    fn resuming_waits_for_a_new_picture() {
        let since = Instant::now().checked_sub(RESUMING_MIN * 2).unwrap();
        let mut r = Resuming { since, live: false };
        assert!(r.showing());
        // One from before the pause doesn't count.
        r.got_frame(since.checked_sub(Duration::from_secs(1)));
        assert!(r.showing());
        r.got_frame(Some(Instant::now()));
        assert!(!r.showing());
        // Readable even when the picture is back at once.
        assert!(Resuming { since: Instant::now(), live: true }.showing());
        // No picture for long: something else is the reason.
        assert!(!Resuming { since: Instant::now().checked_sub(RESUMING_MAX).unwrap(), live: false }.showing());
    }
}
