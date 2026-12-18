//! Screen capture and encoding through an ffmpeg child process.
//!
//! On Windows the screen comes from Desktop Duplication (`ddagrab`), which
//! keeps frames on the GPU so NVENC/AMF encode them without a copy through the
//! CPU. On Linux it comes from X11 (`x11grab`). Encoder settings favour latency:
//! no B-frames, constant bitrate with a ~2-frame buffer and a keyframe every 2 s.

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

    fn codec(self) -> &'static str {
        match self {
            Encoder::Nvenc => "h264_nvenc",
            Encoder::Amf => "h264_amf",
            Encoder::Qsv => "h264_qsv",
            Encoder::Vaapi => "h264_vaapi",
            Encoder::X264 => "libx264",
        }
    }

    fn candidates() -> &'static [Encoder] {
        #[cfg(windows)]
        return &[Encoder::Nvenc, Encoder::Amf, Encoder::Qsv, Encoder::X264];
        #[cfg(not(windows))]
        return &[Encoder::Nvenc, Encoder::Vaapi, Encoder::Qsv, Encoder::X264];
    }
}

pub fn ffmpeg_bin() -> String {
    std::env::var("SHOULDER_FFMPEG").unwrap_or_else(|_| "ffmpeg".into())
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
        bail!("ffmpeg was not found. Install it with:  winget install Gyan.FFmpeg  (then open a new terminal)");
        #[cfg(not(windows))]
        bail!("ffmpeg was not found. Install it with your package manager, e.g.  sudo apt install ffmpeg");
    }
    Ok(())
}

/// Encodes a few test frames to see whether this encoder works here.
fn works(e: Encoder) -> bool {
    let mut a: Vec<&str> = vec!["-hide_banner", "-loglevel", "error", "-nostdin"];
    #[cfg(not(windows))]
    if e == Encoder::Vaapi {
        a.extend(["-vaapi_device", VAAPI_DEVICE]);
    }
    a.extend(["-f", "lavfi", "-i", "color=c=black:s=256x256:r=30", "-frames:v", "3"]);
    if e == Encoder::Vaapi {
        a.extend(["-vf", "format=nv12,hwupload"]);
    }
    a.extend(["-c:v", e.codec(), "-f", "null", "-"]);
    ffmpeg()
        .args(&a)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn pick(pref: &str) -> Result<Encoder> {
    check_ffmpeg()?;
    if pref == "auto" {
        for &e in Encoder::candidates() {
            if works(e) {
                return Ok(e);
            }
        }
        bail!("no H.264 encoder works (not even x264); check your ffmpeg build");
    }
    let Some(&e) = Encoder::candidates().iter().find(|e| e.name() == pref) else {
        let names: Vec<_> = Encoder::candidates().iter().map(|e| e.name()).collect();
        bail!("unknown encoder {pref:?}; choose one of: auto, {}", names.join(", "));
    };
    if !works(e) {
        bail!("the {pref} encoder does not work on this computer (see `shoulder encoders`)");
    }
    Ok(e)
}

pub fn print_encoders() -> Result<()> {
    check_ffmpeg()?;
    for &e in Encoder::candidates() {
        println!("{:6} {}", e.name(), if works(e) { "works" } else { "not available" });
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

#[allow(dead_code)] // some fields are only used on one platform
pub struct Opts {
    pub fps: u32,
    pub bitrate: u64,
    pub height: Option<u32>,
    pub monitor: u32,
    pub display: Option<String>,
    /// Linux/Wayland: frames arrive on stdin as raw BGRx of this size.
    pub raw_input: Option<(u32, u32)>,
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

    #[cfg(windows)]
    let vf: Option<String> = {
        push(&mut a, &[
            "-f",
            "lavfi",
            "-i",
            &format!("ddagrab=output_idx={}:framerate={fps}:draw_mouse=1", o.monitor),
        ]);
        match (e, &scale) {
            // GPU frames go straight into the hardware encoder.
            (Encoder::Nvenc | Encoder::Amf, None) => None,
            // Scale on the GPU too (ffmpeg 8+); copying frames back to the CPU
            // to scale them costs ~10 fps at 1080p.
            (Encoder::Nvenc | Encoder::Amf, Some(_)) if has_filter("scale_d3d11") => Some(format!(
                "scale_d3d11=width=trunc(iw*{h}/ih/2)*2:height={h}:format=nv12",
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
    let vf: Option<String> = {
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
                push(&mut a, &[
                    "-f", "x11grab", "-framerate", &fps.to_string(), "-draw_mouse", "1", "-i", &display,
                ]);
                scale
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
    let gop = (fps * 2).to_string();
    push(&mut a, &["-c:v", e.codec()]);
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
    let mut child = ffmpeg()
        .args(&args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting ffmpeg")?;
    let err = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
            eprintln!("{line}");
            if !line.trim().is_empty() {
                *LAST_ERROR.lock().unwrap() = line;
            }
        }
    });
    Ok(child)
}
