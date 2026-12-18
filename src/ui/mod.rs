//! The shoulder app (GPUI): type a nick, watch.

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

mod text_input;

use crate::config::{Config, Server};
use crate::proto::{normalize_nick, valid_nick};
use crate::viewer::{Event, State, Watch, WatchParams};
use anyhow::Result;
use gpui::{
    actions, div, img, prelude::*, px, rgb, size, App, Bounds, Context, Entity, FocusHandle,
    Focusable, KeyBinding, MouseButton, MouseDownEvent, ObjectFit, RenderImage, SharedString,
    Task, Window, WindowBounds, WindowOptions,
};
use gpui_platform::application;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};
use text_input::TextInput;

actions!(shoulder, [Submit, Back, ToggleFullscreen, FocusNext, Quit]);

/// What the app starts with.
pub struct Launch {
    pub watch: Option<WatchParams>,
    pub fullscreen: bool,
    pub hwdec: bool,
    pub audio: bool,
    pub bt601: bool,
}

pub fn run(launch: Launch) -> Result<()> {
    application().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("enter", Submit, Some("Home")),
            KeyBinding::new("tab", FocusNext, Some("Home")),
            KeyBinding::new("escape", Back, Some("Watching")),
            KeyBinding::new("f11", ToggleFullscreen, None),
            KeyBinding::new("f", ToggleFullscreen, Some("Watching")),
            KeyBinding::new(concat!(MOD!(), "-q"), Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        let bounds = Bounds::centered(None, size(px(1280.), px(720.)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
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
        cx.activate(true);
    });
    Ok(())
}

struct Watching {
    watch: Watch,
    nick: String,
    image: Option<Arc<RenderImage>>,
    /// Images replaced this frame; freed from the GPU atlas on the next render.
    stale: Vec<Arc<RenderImage>>,
    stats_at: Instant,
    shown: u64,
    fps: f64,
    mbps: f64,
    _events: Task<()>,
}

struct Shell {
    focus: FocusHandle,
    nick: Entity<TextInput>,
    password: Entity<TextInput>,
    server: Entity<TextInput>,
    error: Option<SharedString>,
    watching: Option<Watching>,
    launch: Launch,
    start_fullscreen: bool,
}

impl Shell {
    fn new(mut launch: Launch, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = Config::load();
        let server = launch
            .watch
            .as_ref()
            .map(|w| w.server.display())
            .or_else(|| cfg.default_server().and_then(|s| Server::parse(&s).ok()).map(|s| s.display()))
            .unwrap_or_default();
        let nick = cfg.last_watched.clone().unwrap_or_default();
        let start_fullscreen = launch.fullscreen;
        launch.fullscreen = false;
        Shell {
            focus: cx.focus_handle(),
            nick: cx.new(|cx| TextInput::new(cx, "e.g. ivens", &nick, false)),
            password: cx.new(|cx| TextInput::new(cx, "only if the host set one", "", true)),
            server: cx.new(|cx| TextInput::new(cx, "e.g. play.example.com", &server, false)),
            error: None,
            watching: None,
            launch,
            start_fullscreen,
        }
    }

    fn after_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.launch.watch.take() {
            self.start(p, window, cx);
            if self.start_fullscreen {
                window.toggle_fullscreen();
            }
        } else {
            let target = if self.server.read(cx).text().is_empty() { &self.server } else { &self.nick };
            window.focus(&target.focus_handle(cx), cx);
        }
        window.set_window_title("shoulder");
        cx.activate(true);
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        let nick = normalize_nick(&self.nick.read(cx).text());
        let password = self.password.read(cx).text();
        let server_text = self.server.read(cx).text();
        if !valid_nick(&nick) {
            self.error = Some("Type the host's nick (2-32 letters, digits, - or _).".into());
            window.focus(&self.nick.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        let server = match Server::parse(&server_text) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(format!("{e}").into());
                window.focus(&self.server.focus_handle(cx), cx);
                cx.notify();
                return;
            }
        };
        let (n, s) = (nick.clone(), server_text.trim().to_string());
        let _ = Config::update(|c| {
            c.last_watched = Some(n);
            if crate::config::BUILT_IN_SERVER != Some(s.as_str()) {
                c.server = Some(s);
            }
        });
        let p = WatchParams {
            server,
            nick,
            password: (!password.is_empty()).then_some(password),
            hwdec: self.launch.hwdec,
            audio: self.launch.audio,
            bt601: self.launch.bt601,
        };
        self.start(p, window, cx);
    }

    fn start(&mut self, p: WatchParams, window: &mut Window, cx: &mut Context<Self>) {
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
                if this.update(cx, |s, cx| s.on_event(ev, cx)).is_err() {
                    break;
                }
            }
        });
        self.error = None;
        self.watching = Some(Watching {
            watch,
            nick,
            image: None,
            stale: Vec::new(),
            stats_at: Instant::now(),
            shown: 0,
            fps: 0.0,
            mbps: 0.0,
            _events: events,
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        let Some(w) = self.watching.as_mut() else { return };
        match ev {
            Event::Frame => {
                if let Some(f) = w.watch.shared.take_frame() {
                    let Some(buf) = image::RgbaImage::from_raw(f.w, f.h, f.bgra) else { return };
                    let img = Arc::new(RenderImage::new([image::Frame::new(buf)]));
                    if let Some(old) = w.image.replace(img) {
                        w.stale.push(old);
                    }
                    w.shown += 1;
                    cx.notify();
                }
            }
            Event::State => {
                match w.watch.shared.state() {
                    State::NeedPassword => {
                        self.stop("This stream has a password. Type it below.");
                    }
                    State::WrongPassword => {
                        self.stop("Wrong password.");
                    }
                    _ => {}
                }
                cx.notify();
            }
        }
    }

    fn stop(&mut self, error: &str) {
        self.watching = None; // drops the Watch: network, decoder and audio stop
        self.error = (!error.is_empty()).then(|| SharedString::from(error.to_string()));
    }

    fn back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_fullscreen() {
            window.toggle_fullscreen();
            return;
        }
        let password_error = self.error.is_some();
        self.stop("");
        let target = if password_error { &self.password } else { &self.nick };
        window.focus(&target.focus_handle(cx), cx);
        window.set_window_title("shoulder");
        cx.notify();
    }

    fn toggle_fullscreen(&mut self, _: &ToggleFullscreen, window: &mut Window, _: &mut Context<Self>) {
        window.toggle_fullscreen();
    }

    fn focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        let order = [&self.nick, &self.password, &self.server];
        let i = order.iter().position(|e| e.focus_handle(cx).is_focused(window)).map_or(0, |i| i + 1);
        window.focus(&order[i % order.len()].focus_handle(cx), cx);
    }

    fn render_home(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A password problem sends us back here: point at the password field.
        if self.error.as_deref().is_some_and(|e| e.contains("assword"))
            && !self.password.focus_handle(cx).is_focused(window)
            && !self.nick.focus_handle(cx).is_focused(window)
            && !self.server.focus_handle(cx).is_focused(window)
        {
            window.focus(&self.password.focus_handle(cx), cx);
        }
        let field = |label: &'static str, input: &Entity<TextInput>| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(13.)).text_color(rgb(0x9a9aa6)).child(label))
                .child(input.clone())
        };
        div()
            .key_context("Home")
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::focus_next))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0x141418))
            .text_color(rgb(0xf2f2f2))
            .child(
                div()
                    .w(px(420.))
                    .flex()
                    .flex_col()
                    .gap(px(18.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(div().text_size(px(30.)).font_weight(gpui::FontWeight::BOLD).child("shoulder"))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .text_color(rgb(0x9a9aa6))
                                    .child("Watch a friend play. Type their nick."),
                            ),
                    )
                    .child(field("Host's nick", &self.nick))
                    .child(field("Password", &self.password))
                    .child(field("Server", &self.server))
                    .children(self.error.clone().map(|e| {
                        div().text_size(px(14.)).text_color(rgb(0xff7a7a)).child(e)
                    }))
                    .child(
                        div()
                            .id("watch")
                            .mt(px(4.))
                            .h(px(44.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgb(0x6c5cff))
                            .hover(|s| s.bg(rgb(0x7f71ff)))
                            .cursor_pointer()
                            .text_size(px(16.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Watch")
                            .on_click(cx.listener(|this, _, window, cx| this.submit(&Submit, window, cx))),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(0x6c6c78))
                            .child("Enter to watch · Tab to move · F11 fullscreen · Esc to come back"),
                    ),
            )
    }

    fn render_watching(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let w = self.watching.as_mut().unwrap();
        for old in w.stale.drain(..) {
            let _ = window.drop_image(old);
        }
        let dt = w.stats_at.elapsed();
        if dt >= Duration::from_secs(1) {
            let s = dt.as_secs_f64();
            w.fps = w.shown as f64 / s;
            w.mbps = w.watch.shared.bytes.swap(0, Relaxed) as f64 * 8.0 / s / 1e6;
            w.shown = 0;
            w.stats_at = Instant::now();
        }
        let state = w.watch.shared.state();
        let status: Option<String> = match &state {
            State::Connecting => Some("Connecting…".into()),
            State::Waiting => Some(format!("{} isn't live yet. This starts by itself when they are.", w.nick)),
            State::Live if w.image.is_none() => Some(format!("{} is live. Waiting for the picture…", w.nick)),
            State::Live => None,
            State::Trouble(e) => Some(format!("{e}. Retrying…")),
            State::NeedPassword | State::WrongPassword => None,
        };
        let title = if state == State::Live && w.fps >= 0.5 {
            format!("{} · {:.0} fps · {:.1} Mbps — shoulder", w.nick, w.fps, w.mbps)
        } else {
            format!("{} — shoulder", w.nick)
        };
        window.set_window_title(&title);
        div()
            .key_context("Watching")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::back))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, e: &MouseDownEvent, window, _| {
                    if e.click_count == 2 {
                        window.toggle_fullscreen();
                    }
                }),
            )
            .size_full()
            .relative()
            .bg(gpui::black())
            .text_color(rgb(0xf2f2f2))
            .children(
                w.image
                    .clone()
                    .map(|i| img(i).size_full().object_fit(ObjectFit::Contain)),
            )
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
                    .child(div().text_size(px(18.)).child(s))
                    .child(div().text_size(px(13.)).text_color(rgb(0x8a8a96)).child("Esc to go back"))
            }))
    }
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .size_full()
            .font_family(".SystemUIFont")
            .on_action(cx.listener(Self::toggle_fullscreen));
        if self.watching.is_some() {
            root.child(self.render_watching(window, cx).into_any_element())
        } else {
            root.child(self.render_home(window, cx).into_any_element())
        }
    }
}
