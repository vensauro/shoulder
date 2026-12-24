//! A control port for agents and scripts, only in builds with the `devtools`
//! feature: read what the window shows, click, type, press keys, run actions
//! and take screenshots, on the app as it runs.
//!
//! Line-delimited JSON over TCP on 127.0.0.1, port `SHOULDER_DEVTOOLS_PORT`
//! (default 47357): one `{"cmd": ...}` per line in, one JSON reply per line
//! out. `tools/devtools-mcp` offers it to agents as an MCP server.
//!
//! What can be clicked is known from tags (`Tagged::tag`) that the helper
//! builders (`big_button`, `chip`, …) put on their elements: each records its
//! bounds while the frame is laid out.

use super::text_input::TextInput;
use super::{Ffmpeg, Shell, Tab, Update};
use anyhow::{bail, Context as _, Result};
use gpui::{
    canvas, point, prelude::*, px, AnyWindowHandle, App, AsyncApp, Bounds, Context, Entity, EntityInputHandler,
    Focusable, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, SharedString, WeakEntity, Window,
};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 47357;

/// An element on screen, as its tag recorded it during the last frame.
struct Tag {
    kind: &'static str,
    id: SharedString,
    label: SharedString,
    bounds: Bounds<Pixels>,
    /// Not clipped away (scrolled out of a list, say).
    visible: bool,
}

thread_local! {
    static TAGS: RefCell<Vec<Tag>> = const { RefCell::new(Vec::new()) };
}

/// A new frame starts: forget the last one's tags.
pub(super) fn begin_frame() {
    TAGS.with_borrow_mut(|t| t.clear());
}

/// Fills its parent without drawing anything, and records where it is.
pub(super) fn marker(kind: &'static str, id: SharedString, label: SharedString) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let visible = window.content_mask().bounds.intersects(&bounds);
            TAGS.with_borrow_mut(|t| t.push(Tag { kind, id, label, bounds, visible }));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

type Reply = async_channel::Sender<Value>;

/// Listens for commands, and carries them out on the UI thread.
pub(super) fn serve(shell: WeakEntity<Shell>, win: AnyWindowHandle, cx: &mut App) {
    let port = std::env::var("SHOULDER_DEVTOOLS_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
    let listener = match std::net::TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("devtools: cannot listen on 127.0.0.1:{port}: {e}");
            return;
        }
    };
    eprintln!("devtools: listening on 127.0.0.1:{port}");
    let (tx, rx) = async_channel::unbounded::<(Value, Reply)>();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || connection(conn, tx));
        }
    });
    cx.spawn(async move |cx| {
        while let Ok((req, reply)) = rx.recv().await {
            let r = handle(&req, &shell, win, cx).await.unwrap_or_else(|e| json!({ "error": format!("{e:#}") }));
            let _ = reply.send(r).await;
        }
    })
    .detach();
}

fn connection(conn: TcpStream, tx: async_channel::Sender<(Value, Reply)>) {
    let Ok(read) = conn.try_clone() else { return };
    let mut out = conn;
    for line in BufReader::new(read).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(req) => {
                let (rtx, rrx) = async_channel::bounded(1);
                if tx.send_blocking((req, rtx)).is_err() {
                    break;
                }
                rrx.recv_blocking().unwrap_or_else(|_| json!({ "error": "the app is closing" }))
            }
            Err(e) => json!({ "error": format!("not JSON: {e}") }),
        };
        if writeln!(out, "{reply}").is_err() {
            break;
        }
    }
}

async fn handle(req: &Value, shell: &WeakEntity<Shell>, win: AnyWindowHandle, cx: &mut AsyncApp) -> Result<Value> {
    let cmd = req["cmd"].as_str().unwrap_or_default();
    let r = match cmd {
        "snapshot" => {
            next_frame(win, cx).await;
            let all = req["all"].as_bool().unwrap_or(false);
            let mut snap = with_shell(shell, win, cx, |s, window, cx| state(s, window, cx))?;
            snap["elements"] = elements(all);
            snap
        }
        "click" => {
            let at = target(req)?;
            let count = req["count"].as_u64().unwrap_or(1).max(1) as usize;
            let button = match req["button"].as_str() {
                Some("right") => MouseButton::Right,
                Some("middle") => MouseButton::Middle,
                _ => MouseButton::Left,
            };
            cx.update_window(win, |_, window, cx| {
                let modifiers = Modifiers::default();
                let moved = MouseMoveEvent { position: at, pressed_button: None, modifiers };
                window.dispatch_event(PlatformInput::MouseMove(moved), cx);
                for click_count in 1..=count {
                    let down = MouseDownEvent { button, position: at, modifiers, click_count, first_mouse: false };
                    window.dispatch_event(PlatformInput::MouseDown(down), cx);
                    let up = MouseUpEvent { button, position: at, modifiers, click_count };
                    window.dispatch_event(PlatformInput::MouseUp(up), cx);
                }
            })?;
            next_frame(win, cx).await;
            json!({ "ok": true, "at": [f32::from(at.x), f32::from(at.y)] })
        }
        "scroll" => {
            let at = target(req)?;
            let dy = req["dy"].as_f64().unwrap_or(-200.) as f32;
            let dx = req["dx"].as_f64().unwrap_or(0.) as f32;
            let ctrl = req["ctrl"].as_bool().unwrap_or(false);
            cx.update_window(win, |_, window, cx| {
                let modifiers = if ctrl { Modifiers::secondary_key(cx) } else { Modifiers::default() };
                let moved = MouseMoveEvent { position: at, pressed_button: None, modifiers };
                window.dispatch_event(PlatformInput::MouseMove(moved), cx);
                let scroll = ScrollEvent {
                    position: at,
                    delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
                    modifiers,
                    touch_phase: Default::default(),
                    source: Default::default(),
                };
                window.dispatch_event(PlatformInput::Scroll(scroll), cx);
            })?;
            next_frame(win, cx).await;
            json!({ "ok": true })
        }
        "drag" => {
            let at = target(req)?;
            let by = point(
                px(req["dx"].as_f64().unwrap_or(0.) as f32),
                px(req["dy"].as_f64().unwrap_or(0.) as f32),
            );
            cx.update_window(win, |_, window, cx| {
                let (button, modifiers) = (MouseButton::Left, Modifiers::default());
                let moved = |position, pressed_button| {
                    PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button, modifiers })
                };
                window.dispatch_event(moved(at, None), cx);
                let down = MouseDownEvent { button, position: at, modifiers, click_count: 1, first_mouse: false };
                window.dispatch_event(PlatformInput::MouseDown(down), cx);
                window.dispatch_event(moved(at + by, Some(button)), cx);
                let up = MouseUpEvent { button, position: at + by, modifiers, click_count: 1 };
                window.dispatch_event(PlatformInput::MouseUp(up), cx);
            })?;
            next_frame(win, cx).await;
            json!({ "ok": true })
        }
        "hover" => {
            // Only a move: shows hover styles and, after a moment, tooltips.
            let at = target(req)?;
            cx.update_window(win, |_, window, cx| {
                let moved = MouseMoveEvent { position: at, pressed_button: None, modifiers: Modifiers::default() };
                window.dispatch_event(PlatformInput::MouseMove(moved), cx);
            })?;
            let wait = req["wait_ms"].as_u64().unwrap_or(700);
            cx.background_executor().timer(Duration::from_millis(wait)).await;
            next_frame(win, cx).await;
            json!({ "ok": true, "at": [f32::from(at.x), f32::from(at.y)] })
        }
        "type" => {
            let text = req["text"].as_str().context("`text` is missing")?.to_string();
            let field = req["field"].as_str().map(str::to_string);
            let replace = req["replace"].as_bool().unwrap_or(false);
            let name = with_shell(shell, win, cx, |s, window, cx| type_text(s, field, &text, replace, window, cx))??;
            next_frame(win, cx).await;
            json!({ "ok": true, "field": name })
        }
        "key" => {
            let keys = req["keys"].as_str().context("`keys` is missing, e.g. \"enter\" or \"ctrl-a backspace\"")?;
            let mut strokes = Vec::new();
            for k in keys.split_whitespace() {
                // `parse` wants a 'static str; a few leaked bytes per command is fine here.
                let k: &'static str = Box::leak(k.to_string().into_boxed_str());
                strokes.push(Keystroke::parse(k).map_err(|e| anyhow::anyhow!("{k}: {e:?}"))?);
            }
            cx.update_window(win, |_, window, cx| {
                for keystroke in strokes {
                    let down = KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false };
                    window.dispatch_event(PlatformInput::KeyDown(down), cx);
                    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
                }
            })?;
            next_frame(win, cx).await;
            json!({ "ok": true })
        }
        "action" => {
            let name = req["name"].as_str().context("`name` is missing, e.g. \"shoulder::Back\"")?;
            let data = req.get("data").filter(|d| !d.is_null()).cloned();
            let action = cx.update(|cx| cx.build_action(name, data)).map_err(|e| anyhow::anyhow!("{e:?}"))?;
            cx.update_window(win, |_, window, cx| window.dispatch_action(action, cx))?;
            next_frame(win, cx).await;
            json!({ "ok": true })
        }
        "actions" => {
            let names: Vec<&str> = cx.update(|cx| cx.all_action_names().to_vec());
            json!({ "actions": names })
        }
        "screenshot" => {
            next_frame(win, cx).await;
            let path = match req["path"].as_str() {
                Some(p) => std::path::PathBuf::from(p),
                None => {
                    let dir = std::env::temp_dir().join("shoulder-devtools");
                    std::fs::create_dir_all(&dir)?;
                    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
                    dir.join(format!("shot-{ms}.png"))
                }
            };
            let (w, h) = cx.update_window(win, |_, window, _| screenshot(window, &path))??;
            json!({ "path": path, "width": w, "height": h })
        }
        "quit" => {
            cx.update(|cx| cx.quit());
            json!({ "ok": true })
        }
        _ => bail!(
            "unknown cmd {cmd:?}; the commands are snapshot, click, drag, hover, scroll, type, key, action, actions, screenshot, quit"
        ),
    };
    Ok(r)
}

fn with_shell<R>(
    shell: &WeakEntity<Shell>,
    win: AnyWindowHandle,
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) -> R,
) -> Result<R> {
    let shell = shell.upgrade().context("the app is closing")?;
    cx.update_window(win, |_, window, cx| shell.update(cx, |s, cx| f(s, window, cx)))
}

/// Waits until the window has drawn a frame (so the tags are current), or a
/// moment, when it draws none (minimized, say).
async fn next_frame(win: AnyWindowHandle, cx: &mut AsyncApp) {
    let (tx, rx) = async_channel::bounded::<()>(2);
    let drawn = tx.clone();
    let _ = cx.update_window(win, move |_, window, _| {
        window.on_next_frame(move |_, _| {
            let _ = drawn.try_send(());
        });
        window.refresh();
    });
    let timer = cx.background_executor().timer(Duration::from_millis(500));
    cx.background_executor()
        .spawn(async move {
            timer.await;
            let _ = tx.try_send(());
        })
        .detach();
    let _ = rx.recv().await;
}

/// Where to point: the middle of the element `id`, or `x`, `y` in window pixels.
fn target(req: &Value) -> Result<Point<Pixels>> {
    if let Some(id) = req["id"].as_str() {
        return TAGS.with_borrow(|tags| {
            let pick = tags.iter().filter(|t| t.id == id);
            let tag = pick.clone().find(|t| t.visible).or(pick.clone().next());
            match tag {
                Some(t) => Ok(t.bounds.center()),
                None => {
                    let ids: Vec<&str> =
                        tags.iter().filter(|t| t.visible && !t.id.is_empty()).map(|t| t.id.as_ref()).collect();
                    bail!("no element {id:?} on screen; there are: {}", ids.join(", "))
                }
            }
        });
    }
    match (req["x"].as_f64(), req["y"].as_f64()) {
        (Some(x), Some(y)) => Ok(point(px(x as f32), px(y as f32))),
        _ => bail!("give `id` (from snapshot) or `x` and `y`"),
    }
}

fn elements(all: bool) -> Value {
    TAGS.with_borrow(|tags| {
        let list: Vec<Value> = tags
            .iter()
            .filter(|t| all || t.visible)
            .map(|t| {
                let b = t.bounds;
                let mut e = json!({
                    "kind": t.kind,
                    "label": t.label,
                    "x": f32::from(b.origin.x).round(),
                    "y": f32::from(b.origin.y).round(),
                    "w": f32::from(b.size.width).round(),
                    "h": f32::from(b.size.height).round(),
                });
                if !t.id.is_empty() {
                    e["id"] = json!(t.id);
                }
                if !t.visible {
                    e["hidden"] = json!(true);
                }
                e
            })
            .collect();
        Value::Array(list)
    })
}

/// The text fields, by the names `type` takes.
fn inputs(s: &Shell) -> [(&'static str, &Entity<TextInput>); 6] {
    [
        ("nick", &s.nick),
        ("password", &s.password),
        ("my_nick", &s.my_nick),
        ("server", &s.server),
        ("server_password", &s.server_password),
        ("h_password", &s.h_password),
    ]
}

fn type_text(
    s: &mut Shell,
    field: Option<String>,
    text: &str,
    replace: bool,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> Result<&'static str> {
    let fields = inputs(s);
    let (name, input) = match &field {
        Some(f) => *fields.iter().find(|(n, _)| n == f).with_context(|| {
            let names: Vec<_> = fields.iter().map(|(n, _)| *n).collect();
            format!("no field {f:?}; the fields are {}", names.join(", "))
        })?,
        None => *fields
            .iter()
            .find(|(_, i)| i.focus_handle(cx).is_focused(window))
            .context("no text field has focus; click one or pass `field`")?,
    };
    let input = input.clone();
    if field.is_some() {
        window.focus(&input.focus_handle(cx), cx);
    }
    input.update(cx, |i, cx| {
        let range = if replace { Some(0..i.text_length_utf16(window, cx).unwrap_or(0)) } else { None };
        i.replace_text_in_range(range, text, window, cx);
    });
    Ok(name)
}

/// What the app shows, in words: the screen, its fields and messages.
fn state(s: &Shell, window: &Window, cx: &App) -> Value {
    let focused = inputs(s).into_iter().find(|(_, i)| i.focus_handle(cx).is_focused(window)).map(|(n, _)| n);
    let screen = if s.watching.is_some() {
        "watching"
    } else if s.live.is_some() {
        "live"
    } else {
        "home"
    };
    #[cfg(windows)]
    let in_tray = s.tray.is_some();
    #[cfg(not(windows))]
    let in_tray = false;
    let size = window.viewport_size();
    let mut v = json!({
        "screen": screen,
        "window": {
            "width": f32::from(size.width),
            "height": f32::from(size.height),
            "scale": window.scale_factor(),
            "fullscreen": window.is_fullscreen(),
            "active": window.is_window_active(),
        },
        "in_tray": in_tray,
        "focused": focused,
        "log_file": crate::diag::path(),
    });
    match (&s.watching, &s.live) {
        (Some(w), _) => {
            v["watching"] = json!({
                "nick": w.nick,
                "has_picture": w.picture.image.is_some(),
                "fps": w.fps,
                "mbps": w.mbps,
                "resolution": w.res,
                "decode_ms": w.decode_ms,
                "rtt_ms": w.rtt_ms,
                "jitter_ms": w.jitter_ms,
                "dropped": w.dropped,
                "volume": s.volume,
                "zoom": [w.zoom.level, w.zoom.x, w.zoom.y],
                "muted": s.muted,
                "stats_shown": s.show_stats,
                "camera_hidden": s.cam_hidden,
                "video_paused": w.watch.video_paused(),
                "resuming": w.resuming.as_ref().is_some_and(super::Resuming::showing),
            });
        }
        (None, Some(l)) => {
            v["live"] = json!({
                "nick": l.nick,
                "paused": l.paused,
                "server": l.server,
                "protected": l.protected,
                "lan_only_port": l.lan_only_port,
                "encoder": l.encoder,
                "codec_note": l.codec_note,
                "bitrate_note": l.bitrate_note,
                "audio": l.audio.as_ref().map(|a| match a {
                    Ok(s) => json!({ "ok": s }),
                    Err(e) => json!({ "error": e }),
                }),
                "camera_on": l.cam_on,
                "camera": l.cam_status.as_ref().map(|a| match a {
                    Ok(s) => json!({ "ok": s }),
                    Err(e) => json!({ "error": e }),
                }),
                "viewers": l.viewers,
                "fps": l.fps,
                "mbps": l.mbps,
                "preview": l.preview.is_some(),
                "seconds": l.started.elapsed().as_secs(),
            });
        }
        (None, None) => {
            v["tab"] = json!(match s.tab {
                Tab::Setup => "setup",
                Tab::Watch => "watch",
                Tab::Host => "host",
                Tab::Settings => "settings",
            });
        }
    }
    let fields: serde_json::Map<String, Value> = inputs(s)
        .into_iter()
        .map(|(n, i)| {
            let i = i.read(cx);
            let text = i.text();
            let shown = if i.masked() { format!("({} characters, hidden)", text.chars().count()) } else { text };
            (n.to_string(), json!(shown))
        })
        .collect();
    v["fields"] = Value::Object(fields);
    // Page errors, then each field's own (shown under it until its value changes).
    let errors: serde_json::Map<String, Value> = [
        ("watch", &s.error),
        ("host", &s.h_error),
        ("ffmpeg", &s.f_error),
        ("remove", &s.remove_error),
    ]
    .into_iter()
    .filter_map(|(k, e)| e.as_ref().map(|e| (k.to_string(), json!(e))))
    .chain(inputs(s).into_iter().filter_map(|(n, i)| i.read(cx).error().map(|e| (n.to_string(), json!(e)))))
    .collect();
    v["errors"] = Value::Object(errors);
    v["host_options"] = json!({
        "quality": s.quality,
        "sound": s.sound,
        "monitor": s.monitor,
        "window": s.pick_window.then(|| s.window_id.clone()),
        "device": s.pick_device.then(|| s.device.clone()),
        "camera": s.camera,
        "global_pause_hotkey": s.pause_hotkey,
        "options_open": s.show_quality,
    });
    v["ffmpeg"] = json!(match &s.ffmpeg {
        Ffmpeg::Checking => "checking".to_string(),
        Ffmpeg::Found => "found".to_string(),
        Ffmpeg::Missing => "missing".to_string(),
        Ffmpeg::Downloading(got) => format!("downloading ({} MB)", got.load(Relaxed) / 1_000_000),
        Ffmpeg::Failed(e) => format!("failed: {e}"),
    });
    v["update"] = json!(match &s.update {
        Update::None => None,
        Update::Available(t) => Some(format!("available: {t}")),
        Update::Installing(t, _) => Some(format!("installing {t}")),
        Update::Failed(t, e) => Some(format!("failed to install {t}: {e}")),
    });
    if let Some(n) = &s.update_note {
        v["update_note"] = json!(n);
    }
    v
}

/// Saves what the window shows as a PNG; its size in pixels.
#[cfg(windows)]
fn screenshot(window: &Window, path: &std::path::Path) -> Result<(u32, u32)> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS, PW_CLIENTONLY};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    // Takes what DirectX drew too, not only GDI.
    const PW_RENDERFULLCONTENT: u32 = 2;

    let handle = HasWindowHandle::window_handle(window).map_err(|e| anyhow::anyhow!("{e}"))?;
    let RawWindowHandle::Win32(h) = handle.as_raw() else { bail!("not a Win32 window") };
    let hwnd = HWND(h.hwnd.get() as *mut _);
    let mut r = RECT::default();
    unsafe { GetClientRect(hwnd, &mut r) }?;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        bail!("the window has no size (minimized?)");
    }
    let mut buf = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let screen = GetDC(Some(hwnd));
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let printed = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(PW_CLIENTONLY.0 | PW_RENDERFULLCONTENT));
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top row first
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(Some(hwnd), screen);
        if !printed.as_bool() || rows == 0 {
            bail!("could not copy the window");
        }
    }
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2); // BGRA → RGBA
        px[3] = 255;
    }
    let img = image::RgbaImage::from_raw(w as u32, h as u32, buf).context("bad image size")?;
    img.save(path)?;
    Ok((w as u32, h as u32))
}

#[cfg(not(windows))]
fn screenshot(_: &Window, _: &std::path::Path) -> Result<(u32, u32)> {
    bail!("screenshots are only done on Windows so far")
}
