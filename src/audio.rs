//! Game audio: capture on the host, playback on viewers.
//!
//! Capture: Windows records what the speakers play (WASAPI loopback through
//! cpal); Linux records the monitor of the default output with `parec`, which
//! works with both PulseAudio and PipeWire. Audio travels as 16-bit stereo PCM
//! in 10 ms chunks (about 1.5 Mbps, small next to the video).
//!
//! Playback keeps a short buffer (~40 ms). If it grows past 150 ms it is cut
//! back so audio never drifts behind the picture.

use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub struct Chunk {
    pub rate: u32,
    /// Interleaved stereo.
    pub pcm: Vec<i16>,
}

/// Which apps' sound to send (Windows, and Linux with PipeWire).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum AppAudio {
    /// Everything the computer plays.
    #[default]
    All,
    /// Everything except these apps (executable names, e.g. `Discord.exe`).
    Except(Vec<String>),
    /// Only these apps.
    Only(Vec<String>),
}

/// An app with sound: its executable name and whether it plays right now.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundApp {
    pub exe: String,
    pub active: bool,
}

/// Whether this computer can send only some apps' sound: Windows 10 2004+,
/// or Linux with PipeWire.
pub fn apps_supported() -> bool {
    #[cfg(windows)]
    return true;
    #[cfg(target_os = "linux")]
    return crate::pipewire::available();
    #[allow(unreachable_code)]
    false
}

/// Apps whose sound can be picked; empty where that isn't supported.
pub fn sound_apps() -> Vec<SoundApp> {
    #[cfg(windows)]
    return crate::win::audio_apps().into_iter().map(|a| SoundApp { exe: a.exe, active: a.active }).collect();
    #[cfg(target_os = "linux")]
    return crate::pipewire::audio_apps();
    #[allow(unreachable_code)]
    Vec::new()
}

/// Undoes what sending some apps' sound set up (Linux: the virtual output). Call when the
/// session ends, before the program may exit.
pub fn stop_capture() {
    #[cfg(target_os = "linux")]
    crate::pipewire::cleanup();
}

pub fn start_capture(source: Option<String>, apps: &AppAudio, tx: mpsc::Sender<Chunk>) -> Result<String> {
    if *apps != AppAudio::All {
        #[cfg(windows)]
        return crate::win::capture_apps(apps, tx);
        #[cfg(target_os = "linux")]
        return crate::pipewire::capture_apps(apps, tx);
        #[allow(unreachable_code)]
        {
            bail!("choosing which apps to send only works on Windows and Linux (PipeWire)");
        }
    }
    #[cfg(target_os = "linux")]
    return linux_parec(source, tx);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = source;
        cpal_capture(tx)
    }
}

#[cfg(target_os = "linux")]
pub fn linux_parec(source: Option<String>, tx: mpsc::Sender<Chunk>) -> Result<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let dev = source.unwrap_or_else(|| "@DEFAULT_MONITOR@".into());
    let mut child = Command::new("parec")
        .args([
            "--format=s16le",
            "--rate=48000",
            "--channels=2",
            "--latency-msec=10",
            &format!("--device={dev}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not run parec (install pulseaudio-utils)")?;
    let mut out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 48000 / 100 * 4];
        while !tx.is_closed() && out.read_exact(&mut buf).is_ok() {
            let pcm = buf
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            let _ = tx.try_send(Chunk { rate: 48000, pcm });
        }
        let _ = child.kill();
        let _ = child.wait();
    });
    Ok(format!("pulse/pipewire source {dev}"))
}

#[cfg(not(target_os = "linux"))]
fn cpal_capture(tx: mpsc::Sender<Chunk>) -> Result<String> {
    let (rtx, rrx) = std::sync::mpsc::channel::<Result<String>>();
    let watch = tx.clone();
    std::thread::spawn(move || {
        let setup = || -> Result<(cpal::Stream, String)> {
            let host = cpal::default_host();
            // On Windows an *output* device opened for input is a loopback
            // recording of everything it plays.
            #[cfg(windows)]
            let (dev, sup) = {
                let d = host.default_output_device().context("no audio output device")?;
                let s = d.default_output_config()?;
                (d, s)
            };
            #[cfg(not(windows))]
            let (dev, sup) = {
                let d = host.default_input_device().context("no audio input device")?;
                let s = d.default_input_config()?;
                (d, s)
            };
            let name = dev.name().unwrap_or_else(|_| "default".into());
            let (rate, chans, fmt) = (sup.sample_rate().0, sup.channels() as usize, sup.sample_format());
            let cfg: cpal::StreamConfig = sup.into();
            let s = match fmt {
                SampleFormat::F32 => build_in::<f32>(&dev, &cfg, chans, rate, tx)?,
                SampleFormat::I16 => build_in::<i16>(&dev, &cfg, chans, rate, tx)?,
                SampleFormat::I32 => build_in::<i32>(&dev, &cfg, chans, rate, tx)?,
                SampleFormat::U16 => build_in::<u16>(&dev, &cfg, chans, rate, tx)?,
                f => bail!("unsupported capture sample format {f}"),
            };
            s.play()?;
            Ok((s, format!("{name} ({rate} Hz)")))
        };
        match setup() {
            Ok((stream, name)) => {
                let _ = rtx.send(Ok(name));
                // Runs until the session that reads the audio ends.
                while !watch.is_closed() {
                    std::thread::park_timeout(std::time::Duration::from_millis(250));
                }
                drop(stream);
            }
            Err(e) => {
                let _ = rtx.send(Err(e));
            }
        }
    });
    rrx.recv()?
}

#[cfg(not(target_os = "linux"))]
fn build_in<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    chans: usize,
    rate: u32,
    tx: mpsc::Sender<Chunk>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let per = (rate / 100) as usize * 2;
    let mut acc: Vec<i16> = Vec::with_capacity(per * 2);
    let s = dev.build_input_stream(
        cfg,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            for fr in data.chunks(chans) {
                let l = f32::from_sample_(fr[0]);
                let r = if chans > 1 { f32::from_sample_(fr[1]) } else { l };
                acc.push(to_i16(l));
                acc.push(to_i16(r));
                if acc.len() >= per {
                    let pcm = std::mem::replace(&mut acc, Vec::with_capacity(per * 2));
                    let _ = tx.try_send(Chunk { rate, pcm });
                }
            }
        },
        |e| eprintln!("audio capture error: {e}"),
        None,
    )?;
    Ok(s)
}

#[cfg(not(target_os = "linux"))]
fn to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0) as i16
}

struct PlayBuf {
    q: VecDeque<f32>,
    out_rate: u32,
    frac: f64,
    prev: [f32; 2],
    primed: bool,
    /// 0 = muted, 1 = as sent.
    gain: f32,
}

pub struct Player {
    buf: Arc<Mutex<PlayBuf>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

const TARGET_MS: usize = 40;
const MAX_MS: usize = 150;

impl Player {
    pub fn start() -> Result<Arc<Player>> {
        let buf = Arc::new(Mutex::new(PlayBuf {
            q: VecDeque::new(),
            out_rate: 48000,
            frac: 0.0,
            prev: [0.0; 2],
            primed: false,
            gain: 1.0,
        }));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let (rtx, rrx) = std::sync::mpsc::channel::<Result<()>>();
        let b = buf.clone();
        std::thread::spawn(move || {
            let setup = || -> Result<cpal::Stream> {
                let host = cpal::default_host();
                let dev = host.default_output_device().context("no audio output device")?;
                let sup = dev.default_output_config()?;
                let (chans, fmt) = (sup.channels() as usize, sup.sample_format());
                b.lock().unwrap().out_rate = sup.sample_rate().0;
                let cfg: cpal::StreamConfig = sup.into();
                let s = match fmt {
                    SampleFormat::F32 => build_out::<f32>(&dev, &cfg, chans, b.clone())?,
                    SampleFormat::I16 => build_out::<i16>(&dev, &cfg, chans, b.clone())?,
                    SampleFormat::I32 => build_out::<i32>(&dev, &cfg, chans, b.clone())?,
                    SampleFormat::U16 => build_out::<u16>(&dev, &cfg, chans, b.clone())?,
                    f => bail!("unsupported playback sample format {f}"),
                };
                s.play()?;
                Ok(s)
            };
            match setup() {
                Ok(stream) => {
                    let _ = rtx.send(Ok(()));
                    while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                        std::thread::park_timeout(std::time::Duration::from_millis(200));
                    }
                    drop(stream);
                }
                Err(e) => {
                    let _ = rtx.send(Err(e));
                }
            }
        });
        rrx.recv()??;
        Ok(Arc::new(Player { buf, stop }))
    }

    /// Volume from 0 (muted) to 1.
    pub fn set_gain(&self, gain: f32) {
        self.buf.lock().unwrap().gain = gain.clamp(0.0, 1.0);
    }

    /// Queues interleaved stereo PCM recorded at `in_rate`, resampling linearly.
    pub fn push(&self, in_rate: u32, pcm: &[i16]) {
        let mut b = self.buf.lock().unwrap();
        let b = &mut *b;
        let step = in_rate as f64 / b.out_rate as f64;
        let n = pcm.len() / 2;
        let prev = b.prev;
        // Index 0 is the last frame of the previous chunk, 1..=n this chunk.
        let at = |i: usize| -> [f32; 2] {
            if i == 0 {
                prev
            } else {
                [pcm[(i - 1) * 2] as f32 / 32768.0, pcm[(i - 1) * 2 + 1] as f32 / 32768.0]
            }
        };
        let mut t = b.frac;
        while t < n as f64 {
            let i = t as usize;
            let f = (t - i as f64) as f32;
            let (a, c) = (at(i), at(i + 1));
            b.q.push_back(a[0] + (c[0] - a[0]) * f);
            b.q.push_back(a[1] + (c[1] - a[1]) * f);
            t += step;
        }
        b.frac = t - n as f64;
        if n > 0 {
            b.prev = at(n);
        }
        let per_ms = b.out_rate as usize / 1000 * 2;
        if b.q.len() > MAX_MS * per_ms {
            let excess = b.q.len() - TARGET_MS * per_ms;
            b.q.drain(..excess);
        }
    }
}

fn build_out<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    chans: usize,
    buf: Arc<Mutex<PlayBuf>>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let s = dev.build_output_stream(
        cfg,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            let mut b = buf.lock().unwrap();
            let target = b.out_rate as usize / 1000 * TARGET_MS * 2;
            if !b.primed && b.q.len() >= target {
                b.primed = true;
            }
            // Squared, so each volume step sounds about as big as the last.
            let g = b.gain * b.gain;
            for fr in out.chunks_mut(chans) {
                let (l, r) = if b.primed && b.q.len() >= 2 {
                    (b.q.pop_front().unwrap() * g, b.q.pop_front().unwrap() * g)
                } else {
                    b.primed = false;
                    (0.0, 0.0)
                };
                for (c, s) in fr.iter_mut().enumerate() {
                    let v = match (chans, c) {
                        (1, _) => (l + r) * 0.5,
                        (_, 0) => l,
                        (_, 1) => r,
                        _ => 0.0,
                    };
                    *s = T::from_sample_(v);
                }
            }
        },
        |e| eprintln!("audio playback error: {e}"),
        None,
    )?;
    Ok(s)
}
