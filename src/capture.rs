//! Screen capture and encoding through an ffmpeg child process.
//!
//! On Windows the screen comes from Desktop Duplication (`ddagrab`), which
//! keeps frames on the GPU so NVENC/AMF encode them without a copy through the
//! CPU. On Linux it comes from X11 (`x11grab`). Encoder settings favour latency:
//! no B-frames, constant bitrate with a ~2-frame buffer and a keyframe every second.

use crate::proto::Codec;
use anyhow::{bail, Context, Result};
use std::process::{Child, Command, Stdio};

#[cfg(not(windows))]
const VAAPI_DEVICE: &str = "/dev/dri/renderD128";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // each platform only offers some of these
pub enum Encoder {
    Nvenc,
    Amf,
    Qsv,
    Vaapi,
    X264,
}

impl Encoder {
    pub fn name(self) -> &'static str {
        match self {
            Encoder::Nvenc => "nvenc",
            Encoder::Amf => "amf",
            Encoder::Qsv => "qsv",
            Encoder::Vaapi => "vaapi",
            Encoder::X264 => "x264",
        }
    }

    /// The ffmpeg encoder for `codec` on this hardware, if there is one. On the
    /// CPU only H.264 is offered: AV1 and HEVC are too slow to encode there
    /// while a game runs.
    fn ffmpeg_codec(self, codec: Codec) -> Option<&'static str> {
        Some(match (self, codec) {
            (Encoder::Nvenc, Codec::H264) => "h264_nvenc",
            (Encoder::Nvenc, Codec::Hevc) => "hevc_nvenc",
            (Encoder::Nvenc, Codec::Av1) => "av1_nvenc",
            (Encoder::Amf, Codec::H264) => "h264_amf",
            (Encoder::Amf, Codec::Hevc) => "hevc_amf",
            (Encoder::Amf, Codec::Av1) => "av1_amf",
            (Encoder::Qsv, Codec::H264) => "h264_qsv",
            (Encoder::Qsv, Codec::Hevc) => "hevc_qsv",
            (Encoder::Qsv, Codec::Av1) => "av1_qsv",
            (Encoder::Vaapi, Codec::H264) => "h264_vaapi",
            (Encoder::Vaapi, Codec::Hevc) => "hevc_vaapi",
            (Encoder::Vaapi, Codec::Av1) => "av1_vaapi",
            (Encoder::X264, Codec::H264) => "libx264",
            (Encoder::X264, _) => return None,
        })
    }

    fn candidates() -> &'static [Encoder] {
        #[cfg(windows)]
        return &[Encoder::Nvenc, Encoder::Amf, Encoder::Qsv, Encoder::X264];
        #[cfg(not(windows))]
        return &[Encoder::Nvenc, Encoder::Vaapi, Encoder::Qsv, Encoder::X264];
    }
}

#[cfg(windows)]
const FFMPEG_EXE: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG_EXE: &str = "ffmpeg";

/// Where the app keeps the ffmpeg it downloaded itself.
pub fn own_ffmpeg() -> std::path::PathBuf {
    crate::tls::data_dir().join("ffmpeg").join(FFMPEG_EXE)
}

/// The ffmpeg to run: `SHOULDER_FFMPEG`, else one next to this program, else
/// the one the app downloaded, else whatever `ffmpeg` is on the PATH.
pub fn ffmpeg_bin() -> String {
    if let Ok(p) = std::env::var("SHOULDER_FFMPEG") {
        return p;
    }
    let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join(FFMPEG_EXE)));
    [beside, Some(own_ffmpeg())]
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ffmpeg".into())
}

/// An ffmpeg command that opens no console window (the app has none).
pub fn ffmpeg() -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(ffmpeg_bin());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// The last lines the capture ffmpeg printed, to explain why it stopped.
pub static LAST_ERROR: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Set when the capture ffmpeg said its encoder couldn't start (as opposed to
/// the capture failing): then the codec, not the screen, is the problem.
pub static ENCODER_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn is_encoder_failure(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("error while opening encoder")
        || l.contains("could not open encoder")
        || l.contains("initializeencoder failed")
        || (l.contains("_nvenc") || l.contains("_amf") || l.contains("_qsv") || l.contains("_vaapi"))
            && (l.contains("not supported") || l.contains("failed"))
}

pub fn check_ffmpeg() -> Result<()> {
    let ok = ffmpeg()
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        #[cfg(windows)]
        bail!(
            tr!(
                "ffmpeg was not found. Download it from the app, or run:  shoulder get-ffmpeg  \
             (or install it with:  winget install Gyan.FFmpeg)",
                "O ffmpeg não foi encontrado. Baixe pelo app, ou rode:  shoulder get-ffmpeg  (ou instale com:  \
                 winget install Gyan.FFmpeg)",
            )
        );
        #[cfg(not(windows))]
        bail!(tr!(
            "ffmpeg was not found. Install it with your package manager, e.g.  sudo apt install ffmpeg",
            "O ffmpeg não foi encontrado. Instale pelo gerenciador de pacotes, ex.:  sudo apt install ffmpeg",
        ));
    }
    Ok(())
}

/// Encodes a few test frames to see whether this encoder works here. The test
/// writes FLV like a real stream, so an ffmpeg too old to put HEVC or AV1 in
/// FLV (before 6.1) fails it too.
fn works(e: Encoder, codec: Codec) -> bool {
    let Some(c) = e.ffmpeg_codec(codec) else { return false };
    let mut a: Vec<&str> = vec!["-hide_banner", "-loglevel", "error", "-nostdin"];
    #[cfg(not(windows))]
    if e == Encoder::Vaapi {
        a.extend(["-vaapi_device", VAAPI_DEVICE]);
    }
    a.extend(["-f", "lavfi", "-i", "color=c=black:s=256x256:r=30", "-frames:v", "3"]);
    if e == Encoder::Vaapi {
        a.extend(["-vf", "format=nv12,hwupload"]);
    }
    a.extend(["-c:v", c, "-bf", "0", "-f", "flv", "-"]);
    ffmpeg()
        .args(&a)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The codecs this encoder can produce here, best first (tested at the same time).
fn codecs_of(e: Encoder) -> Vec<Codec> {
    let tests: Vec<_> = Codec::ALL
        .into_iter()
        .map(|c| (c, std::thread::spawn(move || works(e, c))))
        .collect();
    tests.into_iter().filter_map(|(c, t)| t.join().unwrap_or(false).then_some(c)).collect()
}

/// The encoder to use, and the codecs it can produce here (best first).
/// Every encoder that is picked can at least do H.264, which every viewer decodes.
pub fn pick(pref: &str) -> Result<(Encoder, Vec<Codec>)> {
    check_ffmpeg()?;
    if pref == "auto" {
        for &e in Encoder::candidates() {
            let codecs = codecs_of(e);
            if codecs.contains(&Codec::H264) {
                return Ok((e, codecs));
            }
        }
        bail!(tr!(
            "no H.264 encoder works (not even x264); check your ffmpeg build",
            "nenhum codificador H.264 funciona (nem o x264); verifique seu ffmpeg",
        ));
    }
    let Some(&e) = Encoder::candidates().iter().find(|e| e.name() == pref) else {
        let names: Vec<_> = Encoder::candidates().iter().map(|e| e.name()).collect();
        bail!("unknown encoder {pref:?}; choose one of: auto, {}", names.join(", "));
    };
    let codecs = codecs_of(e);
    if !codecs.contains(&Codec::H264) {
        bail!("the {pref} encoder does not work on this computer (see `shoulder encoders`)");
    }
    Ok((e, codecs))
}

pub fn print_encoders() -> Result<()> {
    check_ffmpeg()?;
    for &e in Encoder::candidates() {
        let codecs = codecs_of(e);
        if codecs.is_empty() {
            println!("{:6} not available", e.name());
        } else {
            let names: Vec<_> = codecs.iter().map(|c| c.label()).collect();
            println!("{:6} works: {}", e.name(), names.join(", "));
        }
    }
    Ok(())
}

/// A screen that can be captured, as the Host tab lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    /// `--monitor` / ddagrab's `output_idx`.
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// The screens to choose from; empty where the system picks (Linux).
pub fn screens() -> Vec<Screen> {
    #[cfg(windows)]
    return crate::win::monitors()
        .into_iter()
        .map(|m| Screen { index: m.index, width: m.width, height: m.height, primary: m.primary })
        .collect();
    #[cfg(not(windows))]
    Vec::new()
}

/// A window that can be captured instead of the whole screen.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowTarget {
    /// Platform handle passed to ffmpeg (`hwnd=0x...` on Windows, `0x...` on X11).
    pub id: String,
    pub title: String,
    pub app: String,
}

/// Capturable top-level windows (Windows, or Linux X11; empty on Wayland where the portal picks).
pub fn windows() -> Vec<WindowTarget> {
    #[cfg(windows)]
    return crate::win::windows()
        .into_iter()
        .map(|(id, title, app)| WindowTarget { id, title, app })
        .collect();
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return Vec::new();
        }
        let Ok(out) = Command::new("xwininfo").args(["-root", "-tree"]).output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        return parse_xwininfo(&String::from_utf8_lossy(&out.stdout));
    }
    #[allow(unreachable_code)]
    Vec::new()
}

#[cfg(any(target_os = "linux", test))]
fn parse_xwininfo(text: &str) -> Vec<WindowTarget> {
    let mut out = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        let Some(rest) = s.strip_prefix("0x") else { continue };
        let Some((hex, after_id)) = rest.split_once(' ') else { continue };
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let after_id = after_id.trim_start();
        let Some(after_q) = after_id.strip_prefix('"') else { continue };
        let Some((title, tail)) = after_q.split_once("\":") else { continue };
        if title.is_empty() {
            continue;
        }
        let app = tail
            .split_once('(')
            .and_then(|(_, p)| p.split_once(')'))
            .and_then(|(inner, _)| inner.rsplit('"').nth(1))
            .unwrap_or("")
            .to_string();
        // Skip tiny helper/dummy 1x1 windows.
        let size_ok = tail
            .split_whitespace()
            .find(|tok| tok.contains('x') && tok.contains('+'))
            .and_then(|tok| tok.split_once('+'))
            .and_then(|(wh, _)| wh.split_once('x'))
            .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
            .is_some_and(|(w, h)| w > 1 && h > 1);
        if !size_ok {
            continue;
        }
        out.push(WindowTarget {
            id: format!("0x{hex}"),
            title: title.to_string(),
            app,
        });
    }
    out
}

/// Resolves a `--window` argument (an id like `hwnd=0x...`/`0x...`, or a title/app substring).
pub fn resolve_window(query: &str) -> Result<WindowTarget> {
    let q = query.trim();
    if q.starts_with("hwnd=") || q.starts_with("0x") {
        if let Some(w) = windows().into_iter().find(|w| w.id.eq_ignore_ascii_case(q)) {
            return Ok(w);
        }
        return Ok(WindowTarget { id: q.to_string(), title: q.to_string(), app: String::new() });
    }
    let ql = q.to_lowercase();
    windows()
        .into_iter()
        .find(|w| w.title.to_lowercase().contains(&ql) || w.app.to_lowercase().contains(&ql))
        .ok_or_else(|| anyhow::anyhow!(trf!(
            "no open window matching {query:?} (see `shoulder devices`)",
            "nenhuma janela aberta corresponde a {query:?} (veja `shoulder devices`)",
        )))
}

#[allow(dead_code)] // some fields are only used on one platform
pub struct Opts {
    pub codec: Codec,
    pub fps: u32,
    pub bitrate: u64,
    pub height: Option<u32>,
    pub monitor: u32,
    pub window: Option<String>,
    pub display: Option<String>,
    /// Linux/Wayland: frames arrive on stdin as raw BGRx of this size.
    pub raw_input: Option<(u32, u32)>,
    /// Send this device (camera id, see [`Camera`]) instead of the screen,
    /// opened the way [`device_mode`] found works.
    pub device: Option<(String, usize)>,
}

/// `SHOULDER_TEST_PATTERN=1920x1080`: send a test pattern instead of the screen.
#[cfg(windows)]
fn test_pattern() -> Option<String> {
    std::env::var("SHOULDER_TEST_PATTERN").ok().filter(|s| !s.is_empty())
}

#[cfg(windows)]
fn has_filter(name: &str) -> bool {
    ffmpeg()
        .args(["-hide_banner", "-h", &format!("filter={name}")])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("Filter {name}")))
        .unwrap_or(false)
}

/// Asks `f` once per ffmpeg binary: the app may download one while it runs,
/// also over an older one in the same place, which the file's date tells apart.
#[cfg(windows)]
fn cached(cache: &std::sync::Mutex<Option<(String, bool)>>, f: impl FnOnce() -> bool) -> bool {
    let bin = ffmpeg_bin();
    let date = std::fs::metadata(&bin).and_then(|m| m.modified()).ok();
    let bin = format!("{bin} {date:?}");
    let mut c = cache.lock().unwrap();
    match &*c {
        Some((b, v)) if *b == bin => *v,
        _ => {
            let v = f();
            *c = Some((bin, v));
            v
        }
    }
}

/// Whether ffmpeg can scale screen frames on the GPU. Being there isn't
/// enough: ffmpeg 9.1's `scale_d3d11` can't create its output texture, and
/// every capture through it stops before the first frame.
#[cfg(windows)]
fn gpu_scale_works() -> bool {
    static C: std::sync::Mutex<Option<(String, bool)>> = std::sync::Mutex::new(None);
    cached(&C, || {
        has_filter("scale_d3d11")
            && ffmpeg()
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg("ddagrab=framerate=10,scale_d3d11=width=64:height=64:format=nv12")
                .args(["-frames:v", "1", "-f", "null", "-"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    })
}

/// Whether ffmpeg has Windows Graphics Capture (`gfxcapture`, ffmpeg 9+),
/// which captures a window itself, even behind others, rather than the
/// part of the screen where it is.
#[cfg(windows)]
fn has_gfxcapture() -> bool {
    static C: std::sync::Mutex<Option<(String, bool)>> = std::sync::Mutex::new(None);
    cached(&C, || has_filter("gfxcapture"))
}

/// Whether windows are captured the old way (GDI), which misses what a program
/// draws with the GPU: embedded browsers, video, many games. Runs ffmpeg the
/// first time.
#[cfg(windows)]
pub fn old_window_capture() -> bool {
    !has_gfxcapture()
}

#[cfg(not(windows))]
pub fn old_window_capture() -> bool {
    false
}

/// Whether an ffmpeg downloaded by the app would be the one used: not when
/// `SHOULDER_FFMPEG` or one next to the program comes first.
#[cfg(windows)]
pub fn download_would_be_used() -> bool {
    let bin = ffmpeg_bin();
    bin == "ffmpeg" || std::path::Path::new(&bin) == own_ffmpeg()
}

/// `hwnd=0x1234` → `4660`, as gfxcapture's `hwnd` option takes it.
#[cfg(windows)]
fn hwnd_number(id: &str) -> Option<u64> {
    let hex = id.trim().trim_start_matches("hwnd=");
    u64::from_str_radix(hex.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
}

pub fn ffmpeg_args(e: Encoder, o: &Opts) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "warning", "-nostdin"]
        .map(String::from)
        .to_vec();
    let push = |a: &mut Vec<String>, xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
    let fps = o.fps.max(1);
    // x264 goes through swscale, whose default matrix is BT.601; the viewer expects BT.709.
    let to_yuv = match o.height {
        Some(h) => format!("scale=-2:{h}:out_color_matrix=bt709:out_range=tv,format=yuv420p"),
        None => "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p".to_string(),
    };
    let scale = o.height.map(|h| format!("scale=-2:{h},"));

    // A camera-like device (OBS Virtual Camera, a capture card, NVIDIA
    // Broadcast) instead of the screen. Its frames arrive in the CPU's memory.
    let device_vf: Option<String> = o.device.as_ref().map(|(id, mode)| {
        #[cfg(not(windows))]
        if e == Encoder::Vaapi {
            push(&mut a, &["-vaapi_device", VAAPI_DEVICE]);
        }
        a.extend(device_input(id, *mode, fps));
        // Devices send at their own rate (OBS at its own fps): hold it to the chosen one.
        let even = match o.height {
            Some(h) => format!("fps={fps},scale=-2:{h}"),
            None => format!("fps={fps},scale=trunc(iw/2)*2:trunc(ih/2)*2"),
        };
        match e {
            Encoder::Nvenc | Encoder::Amf | Encoder::Qsv => {
                format!("{even}:out_color_matrix=bt709:out_range=tv,format=nv12")
            }
            Encoder::X264 => format!("{even}:out_color_matrix=bt709:out_range=tv,format=yuv420p"),
            Encoder::Vaapi => format!("{even}:out_color_matrix=bt709:out_range=tv,format=nv12,hwupload"),
        }
    });

    #[cfg(windows)]
    let vf: Option<String> = if device_vf.is_some() {
        device_vf
    } else if let Some(size) = test_pattern() {
        // A moving picture at a steady rate, for measuring without a screen
        // that changes (benchmarks, a monitor that's asleep).
        push(&mut a, &["-re", "-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate={fps}")]);
        match e {
            Encoder::Nvenc | Encoder::Amf | Encoder::Qsv => Some("scale=out_color_matrix=bt709:out_range=tv,format=nv12".into()),
            Encoder::X264 | Encoder::Vaapi => Some(to_yuv.clone()),
        }
    } else if let Some(win) = o.window.as_ref().filter(|w| hwnd_number(w).is_none() || !has_gfxcapture()) {
        // An older ffmpeg: GDI misses what the program draws with the GPU
        // (embedded browsers, video), and games often freeze on one frame.
        // The app says so where the window is picked (`old_window_capture`).
        push(&mut a, &[
            "-f",
            "gdigrab",
            "-framerate",
            &fps.to_string(),
            "-draw_mouse",
            "1",
            "-i",
            win,
        ]);
        // Window dimensions can be odd; H.264 requires even width and height.
        let even_scale = match o.height {
            Some(h) => format!("scale=-2:{h}"),
            None => "scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string(),
        };
        match e {
            // BT.709 like everything else (swscale would pick BT.601), and
            // tagged so, which AV1 encoders insist on.
            Encoder::Nvenc | Encoder::Amf | Encoder::Qsv => {
                Some(format!("{even_scale}:out_color_matrix=bt709:out_range=tv,format=nv12"))
            }
            Encoder::X264 | Encoder::Vaapi => {
                Some(format!("{even_scale}:out_color_matrix=bt709:out_range=tv,format=yuv420p"))
            }
        }
    } else {
        // Frames on the GPU: a window through Windows Graphics Capture (it
        // keeps sending the last picture while the window is minimized), or
        // a whole screen through Desktop Duplication.
        //
        // To make the picture smaller, `scale_d3d11` (ffmpeg 8) is best, but
        // ffmpeg 9 broke it (see `gpu_scale_works`). There gfxcapture scales
        // on the GPU itself, to a size fixed when it starts.
        let d3d11_scale = || matches!(e, Encoder::Nvenc | Encoder::Amf) && gpu_scale_works();
        // `w`×`h` shrunk to `to` lines tall, keeping its shape, in even sizes.
        let fit = |w: u32, h: u32, to: u32| {
            let w = (w as u64 * to as u64 / h.max(1) as u64 / 2 * 2).max(2);
            format!("width={w}:height={}:resize_mode=scale_aspect", to / 2 * 2)
        };
        let (source, scale) = match o.window.as_deref().and_then(hwnd_number) {
            Some(hwnd) => {
                let gfx = format!("gfxcapture=hwnd={hwnd}:max_framerate={fps}");
                match (o.height, crate::win::window_size(hwnd)) {
                    (Some(to), Some((w, h))) if !d3d11_scale() => (format!("{gfx}:{}", fit(w, h, to)), None),
                    // Even sizes, which the encoders need; a window can be any size.
                    _ => (format!("{gfx}:width=-2:height=-2"), scale.clone()),
                }
            }
            None => {
                let ddagrab = format!("ddagrab=output_idx={}:framerate={fps}:draw_mouse=1", o.monitor);
                let mon = crate::win::monitors().into_iter().find(|m| m.index == o.monitor);
                match (o.height, mon) {
                    // Already that tall: no scaling to do.
                    (Some(to), Some(m)) if m.height == to => (ddagrab, None),
                    (Some(to), Some(m)) if !d3d11_scale() && has_gfxcapture() => (
                        format!("gfxcapture=hmonitor={}:max_framerate={fps}:{}", m.handle, fit(m.width, m.height, to)),
                        None,
                    ),
                    _ => (ddagrab, scale.clone()),
                }
            }
        };
        push(&mut a, &["-f", "lavfi", "-i", &source]);
        match (e, &scale) {
            // GPU frames go straight into the hardware encoder.
            (Encoder::Nvenc | Encoder::Amf, None) => None,
            // Scale on the GPU too (ffmpeg 8+); copying frames back to the CPU
            // to scale them costs ~10 fps at 1080p.
            // The scaled frames keep the screen's RGB color tags, which AV1
            // encoders refuse for YUV: say what they are now.
            (Encoder::Nvenc | Encoder::Amf, Some(_)) if gpu_scale_works() => Some(format!(
                "scale_d3d11=width=trunc(iw*{h}/ih/2)*2:height={h}:format=nv12,\
                 setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv",
                h = o.height.unwrap()
            )),
            (Encoder::Nvenc | Encoder::Amf, Some(s)) => {
                Some(format!("hwdownload,format=bgra,{}", s.trim_end_matches(',')))
            }
            (Encoder::Qsv, None) => Some("hwmap=derive_device=qsv,format=qsv".into()),
            (Encoder::Qsv, Some(s)) => Some(format!("hwdownload,format=bgra,{s}format=nv12")),
            (Encoder::X264 | Encoder::Vaapi, _) => Some(format!("hwdownload,format=bgra,{to_yuv}")),
        }
    };

    #[cfg(not(windows))]
    let vf: Option<String> = if device_vf.is_some() {
        device_vf
    } else {
        let _ = o.monitor;
        if e == Encoder::Vaapi {
            push(&mut a, &["-vaapi_device", VAAPI_DEVICE]);
        }
        let display = o
            .display
            .clone()
            .or_else(|| std::env::var("DISPLAY").ok())
            .unwrap_or_else(|| ":0".into());
        let scale = match o.raw_input {
            // Raw frames piped in from the Wayland portal (already at the target size).
            Some((w, h)) => {
                push(&mut a, &[
                    "-f", "rawvideo", "-pix_fmt", "bgr0", "-video_size", &format!("{w}x{h}"),
                    "-framerate", &fps.to_string(), "-use_wallclock_as_timestamps", "1", "-i", "pipe:0",
                ]);
                None
            }
            None => {
                if let Some(win) = &o.window {
                    push(&mut a, &[
                        "-f", "x11grab", "-window_id", win, "-framerate", &fps.to_string(),
                        "-draw_mouse", "1", "-i", &display,
                    ]);
                    Some(match o.height {
                        Some(h) => format!("scale=-2:{h},"),
                        None => "scale=trunc(iw/2)*2:trunc(ih/2)*2,".to_string(),
                    })
                } else {
                    push(&mut a, &[
                        "-f", "x11grab", "-framerate", &fps.to_string(), "-draw_mouse", "1", "-i", &display,
                    ]);
                    scale
                }
            }
        };
        let to_yuv = if o.raw_input.is_some() {
            "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p".to_string()
        } else {
            to_yuv
        };
        let s = scale.clone().unwrap_or_default();
        match e {
            Encoder::Vaapi => Some(format!("{s}format=nv12,hwupload")),
            Encoder::Qsv => Some(format!("{s}format=nv12")),
            Encoder::X264 => Some(to_yuv.clone()),
            Encoder::Nvenc | Encoder::Amf => scale.map(|s| s.trim_end_matches(',').to_string()),
        }
    };
    if let Some(vf) = vf {
        push(&mut a, &["-vf", &vf]);
    }

    let b = o.bitrate.to_string();
    let buf = (o.bitrate / fps as u64 * 2).to_string();
    // A keyframe a second: a viewer that has to skip ahead (slow link, busy
    // GPU) waits at most this long for the picture to come back.
    let gop = fps.to_string();
    // `pick` only offers codecs this encoder has; H.264 is the safe answer otherwise.
    let codec = e.ffmpeg_codec(o.codec).or(e.ffmpeg_codec(Codec::H264)).unwrap_or("libx264");
    push(&mut a, &["-c:v", codec]);
    match e {
        Encoder::Nvenc => push(&mut a, &[
            "-preset", "p1", "-tune", "ull", "-zerolatency", "1", "-delay", "0", "-rc", "cbr",
        ]),
        Encoder::Amf => push(&mut a, &["-usage", "ultralowlatency", "-quality", "speed", "-rc", "cbr"]),
        Encoder::Qsv => push(&mut a, &["-preset", "veryfast", "-low_delay_brc", "1", "-async_depth", "1"]),
        Encoder::Vaapi => push(&mut a, &["-rc_mode", "CBR"]),
        Encoder::X264 => push(&mut a, &["-preset", "veryfast", "-tune", "zerolatency"]),
    }
    push(&mut a, &[
        "-b:v", &b, "-maxrate", &b, "-bufsize", &buf, "-g", &gop, "-bf", "0",
        "-an", "-f", "flv", "-flvflags", "no_duration_filesize", "-flush_packets", "1", "pipe:1",
    ]);
    a
}

pub fn spawn(e: Encoder, o: &Opts, stdin: Stdio) -> Result<Child> {
    let args = ffmpeg_args(e, o);
    if std::env::var_os("SHOULDER_DEBUG").is_some() {
        eprintln!("ffmpeg {}", args.join(" "));
    }
    LAST_ERROR.lock().unwrap().clear();
    ENCODER_FAILED.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut child = ffmpeg()
        .args(&args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(tr!("starting ffmpeg", "iniciando o ffmpeg"))?;
    let err = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
            eprintln!("{line}");
            if is_encoder_failure(&line) {
                ENCODER_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if !line.trim().is_empty() {
                *LAST_ERROR.lock().unwrap() = line;
            }
        }
    });
    Ok(child)
}

// ---- Camera ----

/// A webcam (or virtual camera) that can be sent beside the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Camera {
    /// What ffmpeg opens: DirectShow's unique "alternative name" on Windows
    /// (or the plain name when there is none), `/dev/videoN` on Linux.
    pub id: String,
    pub name: String,
}

/// The camera picture: small, since it sits in a corner of the screen.
pub const CAM_HEIGHT: u32 = 360;
pub const CAM_FPS: u32 = 30;
pub const CAM_BITRATE: u64 = 800_000;

/// The cameras on this computer.
pub fn cameras() -> Vec<Camera> {
    #[cfg(windows)]
    {
        let Ok(out) = ffmpeg()
            .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
            .stdin(Stdio::null())
            .output()
        else {
            return Vec::new();
        };
        return parse_dshow(&String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(target_os = "linux")]
    {
        let mut cams: Vec<(u32, Camera)> = Vec::new();
        let Ok(dir) = std::fs::read_dir("/sys/class/video4linux") else { return Vec::new() };
        for e in dir.flatten() {
            let node = e.file_name().to_string_lossy().into_owned();
            let Some(n) = node.strip_prefix("video").and_then(|n| n.parse::<u32>().ok()) else { continue };
            // A camera has several nodes; the one with index 0 gives the picture.
            let index = std::fs::read_to_string(e.path().join("index")).unwrap_or_default();
            if index.trim().parse::<u32>().unwrap_or(0) != 0 {
                continue;
            }
            let name = std::fs::read_to_string(e.path().join("name")).unwrap_or_default().trim().to_string();
            let id = format!("/dev/{node}");
            cams.push((n, Camera { name: if name.is_empty() { id.clone() } else { name }, id }));
        }
        cams.sort_by_key(|c| c.0);
        return cams.into_iter().map(|c| c.1).collect();
    }
    #[allow(unreachable_code)]
    Vec::new()
}

/// Reads ffmpeg's DirectShow device list: the video devices, with their
/// unique names when ffmpeg gives them.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_dshow(text: &str) -> Vec<Camera> {
    let mut cams: Vec<Camera> = Vec::new();
    // Older ffmpeg lists video devices under a heading instead of tagging each.
    let mut in_video = false;
    let mut last_was_video = false;
    for line in text.lines() {
        let Some(rest) = line.split_once("] ").map(|(_, r)| r.trim()) else { continue };
        if !line.contains("[dshow") {
            continue;
        }
        if rest.starts_with("DirectShow video devices") {
            in_video = true;
            continue;
        }
        if rest.starts_with("DirectShow audio devices") {
            in_video = false;
            continue;
        }
        if let Some(alt) = rest.strip_prefix("Alternative name ") {
            if last_was_video {
                if let Some(c) = cams.last_mut() {
                    c.id = alt.trim_matches('"').to_string();
                }
            }
            last_was_video = false;
            continue;
        }
        last_was_video = false;
        let Some(after) = rest.strip_prefix('"') else { continue };
        let Some((name, tail)) = after.split_once('"') else { continue };
        let tail = tail.trim();
        if tail == "(video)" || (tail.is_empty() && in_video) {
            cams.push(Camera { id: name.to_string(), name: name.to_string() });
            last_was_video = true;
        }
    }
    cams
}

/// Finds a camera by id, name or part of its name.
pub fn resolve_camera(query: &str) -> Result<Camera> {
    let q = query.trim();
    if q.starts_with("@device") || q.starts_with("/dev/") {
        return Ok(Camera { id: q.to_string(), name: q.to_string() });
    }
    let cams = cameras();
    let lower = q.to_lowercase();
    cams.iter()
        .find(|c| c.id == q || c.name.to_lowercase() == lower)
        .or_else(|| cams.iter().find(|c| c.name.to_lowercase().contains(&lower)))
        .cloned()
        .with_context(|| {
            let names: Vec<_> = cams.iter().map(|c| c.name.as_str()).collect();
            if names.is_empty() {
                trf!(
                    "no camera called {q:?}: this computer has none (see `shoulder devices`)",
                    "nenhuma câmera chamada {q:?}: este computador não tem câmeras (veja `shoulder devices`)")
            } else {
                trf!("no camera called {q:?}; there are: {}", "nenhuma câmera chamada {q:?}; as disponíveis são: {}", names.join(", "))
            }
        })
}

/// The ffmpeg input for a device sent as the main picture. Modes, tried in
/// order by [`device_mode`]: 1080p at `fps`, its own size at `fps`, then
/// whatever it offers by itself.
fn device_input(id: &str, mode: usize, fps: u32) -> Vec<String> {
    let fps = fps.to_string();
    let mut a: Vec<String> = Vec::new();
    let push = |a: &mut Vec<String>, xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
    #[cfg(windows)]
    {
        push(&mut a, &["-f", "dshow", "-rtbufsize", "256M"]);
        match mode {
            0 => push(&mut a, &["-video_size", "1920x1080", "-framerate", &fps]),
            1 => push(&mut a, &["-framerate", &fps]),
            _ => {}
        }
        push(&mut a, &["-i", &format!("video={id}")]);
    }
    #[cfg(not(windows))]
    {
        push(&mut a, &["-f", "v4l2"]);
        match mode {
            0 => push(&mut a, &["-video_size", "1920x1080", "-framerate", &fps]),
            1 => push(&mut a, &["-framerate", &fps]),
            _ => {}
        }
        push(&mut a, &["-i", id]);
    }
    a
}

/// Finds a way to open a device as the main picture (see [`device_input`]),
/// by reading one frame each way. Takes a second or two.
pub fn device_mode(id: &str, fps: u32) -> Result<usize> {
    let mut why = String::new();
    for mode in 0..CAM_MODES {
        let mut child = ffmpeg()
            .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
            .args(device_input(id, mode, fps))
            .args(["-frames:v", "1", "-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context(tr!("starting ffmpeg", "iniciando o ffmpeg"))?;
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if start.elapsed() > std::time::Duration::from_secs(8) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        if status.is_some_and(|s| s.success()) {
            return Ok(mode);
        }
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut err);
        }
        why = err
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.contains("[VCAMDS]"))
            .last()
            .unwrap_or(if status.is_none() { tr!("no picture within 8 s", "nenhuma imagem em 8 s") } else { tr!("it would not open", "ele não abriu") })
            .trim()
            .to_string();
    }
    bail!(trf!(
        "could not open it: {why} (is another app using it?)",
        "não foi possível abrir: {why} (outro app está usando?)",
    ))
}

/// How many ways [`camera_args`] knows to open a camera: 720p30, 480p30,
/// then whatever the camera offers by itself.
pub const CAM_MODES: usize = 3;

/// The ffmpeg command for the camera: H.264 on the CPU (a small picture
/// costs little there and leaves the GPU's encoder to the screen).
pub fn camera_args(id: &str, mode: usize) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "warning", "-nostdin"].map(String::from).to_vec();
    let push = |a: &mut Vec<String>, xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
    let fps = CAM_FPS.to_string();
    #[cfg(windows)]
    {
        push(&mut a, &["-f", "dshow", "-rtbufsize", "64M"]);
        match mode {
            0 => push(&mut a, &["-video_size", "1280x720", "-framerate", &fps]),
            1 => push(&mut a, &["-video_size", "640x480", "-framerate", &fps]),
            _ => {}
        }
        push(&mut a, &["-i", &format!("video={id}")]);
    }
    #[cfg(not(windows))]
    {
        push(&mut a, &["-f", "v4l2"]);
        match mode {
            0 => push(&mut a, &["-input_format", "mjpeg", "-video_size", "1280x720", "-framerate", &fps]),
            1 => push(&mut a, &["-video_size", "640x480", "-framerate", &fps]),
            _ => {}
        }
        push(&mut a, &["-i", id]);
    }
    let b = CAM_BITRATE.to_string();
    let buf = (CAM_BITRATE / CAM_FPS as u64 * 2).to_string();
    push(&mut a, &[
        "-vf",
        &format!("fps={fps},scale=-2:{CAM_HEIGHT}:out_color_matrix=bt709:out_range=tv,format=yuv420p"),
        "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
        "-b:v", &b, "-maxrate", &b, "-bufsize", &buf, "-g", &fps, "-bf", "0",
        "-an", "-f", "flv", "-flvflags", "no_duration_filesize", "-flush_packets", "1", "pipe:1",
    ]);
    a
}

/// Starts the camera's ffmpeg. The string holds the last thing it printed.
pub fn spawn_camera(id: &str, mode: usize) -> Result<(Child, std::sync::Arc<std::sync::Mutex<String>>)> {
    let args = camera_args(id, mode);
    if std::env::var_os("SHOULDER_DEBUG").is_some() {
        eprintln!("ffmpeg {}", args.join(" "));
    }
    let mut child = ffmpeg()
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(tr!("starting ffmpeg for the camera", "iniciando o ffmpeg para a câmera"))?;
    let last = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let err = child.stderr.take().unwrap();
    let l = last.clone();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
            // Some virtual cameras chat on stderr; only ffmpeg's own lines matter.
            let line = line.trim();
            if line.is_empty() || line.contains("[VCAMDS]") || line.contains("deprecated pixel format") {
                continue;
            }
            crate::diag!("camera", "ffmpeg: {line}");
            *l.lock().unwrap() = line.to_string();
        }
    });
    Ok((child, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dshow_cameras() {
        let new = r#"[dshow @ 01] "UGREEN Camera" (video)
[dshow @ 01]   Alternative name "@device_pnp_\\?\usb#vid_0c45\global"
I2026 [INFO] [VCAMDS] noise
[dshow @ 01] "OBS Virtual Camera" (video)
[dshow @ 01]   Alternative name "@device_sw_{860B}\{A3FC}"
[dshow @ 01] "Microfone (Fifine)" (audio)
[dshow @ 01]   Alternative name "@device_cm_{33D9}\wave_{C4AF}""#;
        assert_eq!(
            parse_dshow(new),
            vec![
                Camera { id: r"@device_pnp_\\?\usb#vid_0c45\global".into(), name: "UGREEN Camera".into() },
                Camera { id: r"@device_sw_{860B}\{A3FC}".into(), name: "OBS Virtual Camera".into() },
            ]
        );
        let old = r#"[dshow @ 01] DirectShow video devices
[dshow @ 01]  "Integrated Webcam"
[dshow @ 01] DirectShow audio devices
[dshow @ 01]  "Microphone""#;
        assert_eq!(parse_dshow(old), vec![Camera { id: "Integrated Webcam".into(), name: "Integrated Webcam".into() }]);
    }

    #[test]
    fn encoder_failures() {
        assert!(is_encoder_failure(
            "[av1_nvenc @ 0000] InitializeEncoder failed: invalid param (8): invalid color configuration."
        ));
        assert!(is_encoder_failure("[vost#0:0/av1_nvenc] Error while opening encoder - maybe incorrect parameters"));
        assert!(!is_encoder_failure("[Parsed_ddagrab_0 @ 0000] DDA error: access lost"));
        assert!(!is_encoder_failure("frame=  120 fps= 60"));
    }

    #[test]
    fn parse_xwininfo_windows() {
        let sample = r#"
xwininfo: Window id: 0x1e0 (the root window) (has no name)
  Root window id: 0x1e0 (the root window) (has no name)
     0x2400003 "Mozilla Firefox": ("Navigator" "firefox")  1920x1080+0+0  +0+0
     0x2400004 (has no name): ("firefox" "firefox")  1x1+0+0  +0+0
     0x3800007 "Terminal - bash": ("gnome-terminal-server" "Gnome-terminal")  800x600+100+50  +100+50
"#;
        let wins = parse_xwininfo(sample);
        assert_eq!(wins.len(), 2);
        assert_eq!(wins[0].id, "0x2400003");
        assert_eq!(wins[0].title, "Mozilla Firefox");
        assert_eq!(wins[0].app, "firefox");
        assert_eq!(wins[1].id, "0x3800007");
        assert_eq!(wins[1].title, "Terminal - bash");
    }
}
