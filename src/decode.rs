//! Video decoding for viewers.
//!
//! The decoder is an ffmpeg child: FLV in on stdin, raw YUV 4:2:0 frames out
//! on stdout. It decodes on the GPU whenever it can (D3D11 on Windows, NVDEC,
//! VA-API or Vulkan on Linux), which takes nearly no CPU, and falls back to
//! the CPU otherwise.
//!
//! What this computer can decode, and how, is found out once by decoding a
//! one-frame clip of each codec (`assets/probe`) every possible way. The
//! codecs it can decode on the GPU are the ones it offers the host; H.264 is
//! always offered, since any CPU decodes it.
//!
//! Frames are turned into BGRA for the window here, on all cores, and shrunk
//! on the way when the window shows them much smaller than they are.

use crate::capture::ffmpeg;
use crate::flv;
use crate::proto::Codec;
use yuvutils_rs::{yuv420_to_bgra, YuvPlanarImage, YuvRange, YuvStandardMatrix};
use std::io::Write;
use std::process::{Child, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// A GPU decoding API, as ffmpeg calls it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // each platform only has some of these
pub enum Accel {
    D3d11va,
    Cuda,
    Vaapi,
    Vulkan,
}

impl Accel {
    /// The ones to try on this platform, in order of preference.
    fn candidates() -> &'static [Accel] {
        #[cfg(windows)]
        return &[Accel::D3d11va];
        // NVDEC first: on NVIDIA's own driver it is the best way; elsewhere it
        // fails at once. VA-API covers AMD and Intel; Vulkan is the last resort.
        #[cfg(target_os = "linux")]
        return &[Accel::Cuda, Accel::Vaapi, Accel::Vulkan];
        #[allow(unreachable_code)]
        &[]
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Accel::D3d11va => &["-hwaccel", "d3d11va", "-hwaccel_output_format", "d3d11"],
            Accel::Cuda => &["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"],
            Accel::Vaapi => &[
                "-hwaccel", "vaapi", "-hwaccel_device", "/dev/dri/renderD128",
                "-hwaccel_output_format", "vaapi",
            ],
            Accel::Vulkan => &["-hwaccel", "vulkan", "-hwaccel_output_format", "vulkan"],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Accel::D3d11va => "D3D11",
            Accel::Cuda => "NVDEC",
            Accel::Vaapi => "VA-API",
            Accel::Vulkan => "Vulkan",
        }
    }
}

/// How a stream is decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Gpu(Accel),
    Cpu,
}

impl Method {
    pub fn label(self) -> String {
        match self {
            Method::Gpu(a) => format!("GPU ({})", a.label()),
            Method::Cpu => "CPU".into(),
        }
    }
}

/// What this computer can decode.
#[derive(Debug, Default)]
pub struct Caps {
    /// Per codec: the GPU API that decodes it, if any, and whether the CPU can.
    ways: Vec<(Codec, Option<Accel>, bool)>,
}

impl Caps {
    /// How to decode `codec`, best first; empty when this computer can't.
    pub fn methods(&self, codec: Codec, gpu: bool) -> Vec<Method> {
        let Some(&(_, accel, cpu)) = self.ways.iter().find(|w| w.0 == codec) else {
            return Vec::new();
        };
        let mut m = Vec::new();
        if let (true, Some(a)) = (gpu, accel) {
            m.push(Method::Gpu(a));
        }
        if cpu {
            m.push(Method::Cpu);
        }
        m
    }

    /// The codecs to offer the host, best first: those the GPU decodes, and
    /// H.264 (decoding it on the CPU is fine; the others cost much more there).
    pub fn offer(&self, gpu: bool) -> Vec<Codec> {
        Codec::ALL
            .into_iter()
            .filter(|&c| {
                let m = self.methods(c, gpu);
                m.iter().any(|m| matches!(m, Method::Gpu(_))) || (c == Codec::H264 && !m.is_empty())
            })
            .collect()
    }
}

static CAPS: OnceLock<Caps> = OnceLock::new();

/// What this computer can decode. Finding out takes up to a second or two
/// the first time; [`warm_up`] starts that early.
pub fn caps() -> &'static Caps {
    if let Some(c) = CAPS.get() {
        return c;
    }
    // Without ffmpeg nothing decodes. Don't keep that answer: the app can
    // download ffmpeg while it runs, and then this is asked again.
    if crate::capture::check_ffmpeg().is_err() {
        static NONE: OnceLock<Caps> = OnceLock::new();
        return NONE.get_or_init(probe);
    }
    CAPS.get_or_init(probe)
}

/// Starts finding out what this computer can decode, in the background.
pub fn warm_up() {
    std::thread::spawn(|| {
        caps();
    });
}

/// A one-frame clip of `codec`, as the decoder gets a live stream: the FLV
/// header, the configuration and the frame (no metadata, which the host doesn't send).
fn probe_clip(codec: Codec) -> Vec<u8> {
    let file: &[u8] = match codec {
        Codec::Av1 => include_bytes!("../assets/probe/av1.flv"),
        Codec::Hevc => include_bytes!("../assets/probe/hevc.flv"),
        Codec::H264 => include_bytes!("../assets/probe/h264.flv"),
    };
    let mut out = flv::HEADER_VIDEO_ONLY.to_vec();
    let Ok(Some(mut r)) = flv::Reader::new(file) else { return out };
    while let Ok(Some(tag)) = r.next_tag() {
        let keep = tag.kind == flv::TAG_VIDEO
            && matches!(flv::video_packet(&tag.body), Some((_, flv::Packet::Config | flv::Packet::Frame { .. })));
        if keep {
            let _ = flv::write_tag(&mut out, flv::TAG_VIDEO, tag.ts, &tag.body);
        }
    }
    out
}

/// Decodes each codec's clip every possible way at once.
fn probe() -> Caps {
    let t = Instant::now();
    let mut tests = Vec::new();
    for codec in Codec::ALL {
        let ways = Accel::candidates().iter().map(|&a| Method::Gpu(a)).chain([Method::Cpu]);
        for m in ways {
            tests.push((codec, m, std::thread::spawn(move || decodes(codec, m))));
        }
    }
    let results: Vec<(Codec, Method, bool)> =
        tests.into_iter().map(|(c, m, t)| (c, m, t.join().unwrap_or(false))).collect();
    let ways = Codec::ALL
        .into_iter()
        .map(|c| {
            let ok = |m: Method| results.iter().any(|r| r.0 == c && r.1 == m && r.2);
            let accel = Accel::candidates().iter().copied().find(|&a| ok(Method::Gpu(a)));
            (c, accel, ok(Method::Cpu))
        })
        .collect();
    let caps = Caps { ways };
    if std::env::var_os("SHOULDER_DEBUG").is_some() {
        eprintln!("decoders ({} ms): {:?}", t.elapsed().as_millis(), caps.ways);
    }
    caps
}

/// Whether ffmpeg decodes `codec`'s test clip this way. For the GPU the frames
/// must really come out of it: ffmpeg would otherwise quietly use the CPU.
fn decodes(codec: Codec, m: Method) -> bool {
    let mut a: Vec<&str> = vec!["-hide_banner", "-loglevel", "error"];
    a.extend(input_args(codec, m));
    a.extend(["-f", "flv", "-i", "pipe:0"]);
    if let Method::Gpu(_) = m {
        a.extend(["-vf", "hwdownload,format=nv12"]);
    }
    a.extend(["-f", "null", "-"]);
    let Ok(mut child) = ffmpeg()
        .args(&a)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(&probe_clip(codec));
    }
    wait_for(&mut child, Duration::from_secs(8)).is_some_and(|ok| ok)
}

/// Waits for the child to exit; kills it after `limit`. `Some(success)`.
fn wait_for(child: &mut Child, limit: Duration) -> Option<bool> {
    let t = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s.success()),
            Ok(None) if t.elapsed() < limit => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Options before `-i`: the GPU API and the decoder.
fn input_args(codec: Codec, m: Method) -> Vec<&'static str> {
    let mut a = Vec::new();
    if let Method::Gpu(accel) = m {
        a.extend(accel.args());
    }
    match (codec, m) {
        // ffmpeg's own AV1 decoder only works with a GPU; dav1d is the CPU one.
        (Codec::Av1, Method::Gpu(_)) => a.extend(["-c:v", "av1"]),
        (Codec::Av1, Method::Cpu) => a.extend(["-c:v", "libdav1d"]),
        _ => {}
    }
    a
}

/// The ffmpeg arguments for a live decoder.
pub fn decoder_args(codec: Codec, m: Method) -> Vec<String> {
    let mut a: Vec<&str> = vec!["-hide_banner", "-loglevel", "error"];
    a.extend(input_args(codec, m));
    match m {
        // One frame in, one frame out.
        Method::Gpu(_) => a.extend(["-flags", "low_delay"]),
        // On the CPU one thread can't keep up with 1080p60, and spreading
        // the work over frames is what all these decoders do best. Four
        // threads hold back three frames at most.
        Method::Cpu => a.extend(["-threads", "4"]),
    }
    // Read as little as possible before decoding starts. (`-fflags nobuffer`
    // would throw away what was read to find the stream's format, the
    // keyframe included, and nothing would show until the next one.)
    a.extend([
        "-probesize", "32", "-analyzeduration", "0",
        "-f", "flv", "-i", "pipe:0", "-map", "0:v:0", "-fps_mode", "passthrough",
    ]);
    if let Method::Gpu(_) = m {
        a.extend(["-vf", "hwdownload,format=nv12"]);
    }
    a.extend(["-pix_fmt", "yuv420p", "-f", "yuv4mpegpipe", "-flush_packets", "1", "pipe:1"]);
    a.into_iter().map(String::from).collect()
}

/// Reads one y4m stream header: width, height and whether the range is full.
pub fn read_y4m_header(r: &mut impl std::io::BufRead) -> anyhow::Result<Option<(usize, usize, bool)>> {
    let mut line = Vec::new();
    if r.read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    let hdr = String::from_utf8_lossy(&line).to_string();
    if !hdr.starts_with("YUV4MPEG2") {
        anyhow::bail!("decoder sent an unexpected header");
    }
    let (mut w, mut h, mut full) = (0usize, 0usize, false);
    for tok in hdr.split_whitespace().skip(1) {
        match tok.as_bytes()[0] {
            b'W' => w = tok[1..].parse()?,
            b'H' => h = tok[1..].parse()?,
            b'C' if !tok.starts_with("C420") => anyhow::bail!("unsupported pixel layout {tok}"),
            b'X' if tok.eq_ignore_ascii_case("XCOLORRANGE=FULL") => full = true,
            _ => {}
        }
    }
    if w == 0 || h == 0 {
        anyhow::bail!("decoder sent no frame size");
    }
    Ok(Some((w, h, full)))
}

/// Reads the next y4m frame into `yuv`; false at the end of the stream.
pub fn read_y4m_frame(r: &mut impl std::io::BufRead, yuv: &mut [u8]) -> anyhow::Result<bool> {
    let mut line = Vec::with_capacity(16);
    if r.read_until(b'\n', &mut line)? == 0 {
        return Ok(false);
    }
    if !line.starts_with(b"FRAME") {
        anyhow::bail!("decoder output out of sync");
    }
    match r.read_exact(yuv) {
        Ok(()) => Ok(true),
        // The decoder was stopped (restart or exit) in the middle of a frame.
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// How the decoder's YUV maps to RGB.
#[derive(Clone, Copy)]
pub struct Colors {
    range: YuvRange,
    matrix: YuvStandardMatrix,
}

impl Colors {
    pub fn new(full: bool, bt601: bool) -> Self {
        Colors {
            range: if full { YuvRange::Full } else { YuvRange::Limited },
            matrix: if bt601 { YuvStandardMatrix::Bt601 } else { YuvStandardMatrix::Bt709 },
        }
    }
}

/// How much to shrink a `w` x `h` frame shown in `tw` x `th` device pixels:
/// the largest whole factor that still leaves at least the shown size, so the
/// GPU only ever scales by less than 2 (where its filtering looks right).
pub fn shrink_factor(w: usize, h: usize, tw: usize, th: usize) -> usize {
    if tw == 0 || th == 0 {
        return 1;
    }
    // The size the frame is shown at, keeping its shape inside the target.
    let scale = (tw as f64 / w as f64).min(th as f64 / h as f64);
    if scale >= 1.0 {
        return 1;
    }
    ((1.0 / scale).floor() as usize).clamp(1, 8)
}

/// Shrinks a plane: each output sample is the average of a `k` x `k` block.
/// Blocks are clipped at the right and bottom edges; an output sample past
/// the end of the plane (an odd chroma size) repeats the last one.
fn shrink_plane(src: &[u8], sw: usize, sh: usize, k: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh];
    out.chunks_mut(dw).enumerate().for_each(|(dy, row)| {
        let y0 = (dy * k).min(sh - 1);
        let y1 = (y0 + k).min(sh);
        let mut sums = vec![0u32; dw];
        let mut counts = vec![0u32; dw];
        for sy in y0..y1 {
            let r = &src[sy * sw..sy * sw + sw];
            let mut blocks = r.chunks_exact(k);
            if k == 2 {
                // The common case, written so it compiles to vector code.
                for (s, b) in sums.iter_mut().zip(&mut blocks) {
                    *s += b[0] as u32 + b[1] as u32;
                }
            } else {
                for (s, b) in sums.iter_mut().zip(&mut blocks) {
                    *s += b.iter().map(|&v| v as u32).sum::<u32>();
                }
            }
            let full = (sw / k).min(dw);
            counts[..full].iter_mut().for_each(|n| *n += k as u32);
            let rest = blocks.remainder();
            if let (Some(s), Some(n)) = (sums.get_mut(sw / k), counts.get_mut(sw / k)) {
                *s += rest.iter().map(|&v| v as u32).sum::<u32>();
                *n += rest.len() as u32;
            }
        }
        let mut last = 0u8;
        for ((o, s), n) in row.iter_mut().zip(sums).zip(counts) {
            if n > 0 {
                last = ((s + n / 2) / n) as u8;
            }
            *o = last;
        }
    });
    out
}

/// Converts a YUV 4:2:0 frame (planar, `w` x `h`) to BGRA, shrunk by `k`
/// (each output pixel the average of a `k` x `k` block). Returns the output
/// size and pixels.
pub fn to_bgra(yuv: &[u8], w: usize, h: usize, k: usize, colors: Colors) -> (usize, usize, Vec<u8>) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (yp, rest) = yuv.split_at(w * h);
    let (up, vp) = rest.split_at(cw * ch);
    let k = k.max(1);
    let (ow, oh) = ((w / k).max(1), (h / k).max(1));
    let shrunk;
    let (yp, up, vp) = if k == 1 {
        (yp, &up[..cw * ch], &vp[..cw * ch])
    } else {
        // Shrink in YUV: three small planes instead of four bytes a pixel.
        let (ocw, och) = (ow.div_ceil(2), oh.div_ceil(2));
        shrunk = (
            shrink_plane(yp, w, h, k, ow, oh),
            shrink_plane(up, cw, ch, k, ocw, och),
            shrink_plane(vp, cw, ch, k, ocw, och),
        );
        (&shrunk.0[..], &shrunk.1[..], &shrunk.2[..])
    };
    let (ocw, och) = (ow.div_ceil(2), oh.div_ceil(2));
    let image = YuvPlanarImage {
        y_plane: yp,
        y_stride: ow as u32,
        u_plane: &up[..ocw * och],
        u_stride: ocw as u32,
        v_plane: &vp[..ocw * och],
        v_stride: ocw as u32,
        width: ow as u32,
        height: oh as u32,
    };
    let mut out = vec![0u8; ow * oh * 4];
    // The sizes are right by construction; a failure would only leave black.
    let _ = yuv420_to_bgra(&image, &mut out, ow as u32 * 4, colors.range, colors.matrix);
    (ow, oh, out)
}

/// Reads frames until the end of the stream, to check the decoder runs.
#[cfg(test)]
fn count_frames(out: impl std::io::Read) -> usize {
    let mut r = std::io::BufReader::new(out);
    let Ok(Some((w, h, _))) = read_y4m_header(&mut r) else { return 0 };
    let mut yuv = vec![0u8; w * h + 2 * w.div_ceil(2) * h.div_ceil(2)];
    let mut n = 0;
    while let Ok(true) = read_y4m_frame(&mut r, &mut yuv) {
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        // 2x2 limited-range BT.709 pure red: Y=63, U=102, V=240.
        let yuv = [63, 63, 63, 63, 102, 240];
        let (w, h, out) = to_bgra(&yuv, 2, 2, 1, Colors::new(false, false));
        assert_eq!((w, h), (2, 2));
        let (b, g, r) = (out[0], out[1], out[2]);
        assert!(r > 250 && g < 5 && b < 5, "got r{r} g{g} b{b}");
    }

    #[test]
    fn shrinking_averages_blocks() {
        // 4x2 luma: a dark left half and a bright right half, grey chroma.
        let (w, h) = (4, 2);
        let mut yuv = vec![16, 16, 235, 235, 16, 16, 235, 235];
        yuv.extend([128, 128, 128, 128]);
        let (ow, oh, out) = to_bgra(&yuv, w, h, 2, Colors::new(false, false));
        assert_eq!((ow, oh), (2, 1));
        assert!(out[0] < 3 && out[4] > 252, "got {out:?}");
        // Odd sizes and factors that don't divide them.
        let (w, h) = (7, 5);
        let yuv = vec![128u8; w * h + 2 * 4 * 3];
        let (ow, oh, out) = to_bgra(&yuv, w, h, 3, Colors::new(true, false));
        assert_eq!((ow, oh, out.len()), (2, 1, 8));
        assert!(out.chunks(4).all(|p| p[..3].iter().all(|&c| (127..=129).contains(&c))), "got {out:?}");
    }

    #[test]
    fn shrink_factors() {
        assert_eq!(shrink_factor(1920, 1080, 1920, 1080), 1);
        assert_eq!(shrink_factor(1920, 1080, 2560, 1440), 1);
        assert_eq!(shrink_factor(1920, 1080, 1280, 720), 1); // 1.5: the GPU does it
        assert_eq!(shrink_factor(1920, 1080, 600, 338), 3); // the host's preview
        assert_eq!(shrink_factor(1920, 1080, 960, 1080), 2); // tall narrow window
        assert_eq!(shrink_factor(1920, 1080, 0, 0), 1);
    }

    #[test]
    fn offers_h264_and_what_the_gpu_decodes() {
        let caps = Caps {
            ways: vec![
                (Codec::Av1, None, true),
                (Codec::Hevc, Some(Accel::D3d11va), true),
                (Codec::H264, None, true),
            ],
        };
        assert_eq!(caps.offer(true), vec![Codec::Hevc, Codec::H264]);
        assert_eq!(caps.offer(false), vec![Codec::H264]);
        assert_eq!(caps.methods(Codec::Hevc, true), vec![Method::Gpu(Accel::D3d11va), Method::Cpu]);
        assert_eq!(caps.methods(Codec::Av1, true), vec![Method::Cpu]);
    }

    /// Speed of the conversion: `cargo test --release -- --ignored convert_speed --nocapture`.
    #[test]
    #[ignore]
    fn convert_speed() {
        let (w, h) = (1920, 1080);
        let yuv: Vec<u8> = (0..w * h * 3 / 2).map(|i| (i * 7 % 251) as u8).collect();
        let m = Colors::new(false, false);
        for k in [1, 2, 3] {
            let t = Instant::now();
            let n = 120;
            for _ in 0..n {
                std::hint::black_box(to_bgra(&yuv, w, h, k, m));
            }
            println!("k={k}: {:.2} ms a frame", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
        }
        let t = Instant::now();
        for _ in 0..120 {
            let mut v = vec![0u8; w * h * 4];
            v.iter_mut().step_by(4096).for_each(|b| *b = 1);
            std::hint::black_box(v);
        }
        println!("allocating and touching 8 MB: {:.2} ms", t.elapsed().as_secs_f64() * 1000.0 / 120.0);
        let t = Instant::now();
        for _ in 0..120 {
            let mut v: Vec<u8> = Vec::with_capacity(w * h * 4);
            v.spare_capacity_mut().iter_mut().step_by(4096).for_each(|b| {
                b.write(1);
            });
            std::hint::black_box(v);
        }
        println!("same without zeroing: {:.2} ms", t.elapsed().as_secs_f64() * 1000.0 / 120.0);
        // As in the app: made here, freed by the window's thread a frame later.
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let ui = std::thread::spawn(move || {
            for v in rx {
                std::thread::sleep(Duration::from_millis(16));
                drop(v);
            }
        });
        let mut spent = Duration::ZERO;
        for _ in 0..60 {
            let t = Instant::now();
            let (_, _, v) = to_bgra(&yuv, w, h, 1, m);
            spent += t.elapsed();
            tx.send(v).unwrap();
            std::thread::sleep(Duration::from_millis(16));
        }
        drop(tx);
        ui.join().unwrap();
        println!("at 60 fps, freed elsewhere: {:.2} ms a frame", spent.as_secs_f64() * 1000.0 / 60.0);
    }

    /// Needs ffmpeg; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn probe_clips_decode() {
        for codec in Codec::ALL {
            let mut child = ffmpeg()
                .args(decoder_args(codec, Method::Cpu))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut si = child.stdin.take().unwrap();
            si.write_all(&probe_clip(codec)).unwrap();
            drop(si);
            let n = count_frames(child.stdout.take().unwrap());
            let _ = child.wait();
            assert_eq!(n, 1, "{codec:?}");
        }
        println!("{:?}", caps());
    }
}
