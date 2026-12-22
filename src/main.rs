// A server-only build leaves the client half of shared modules unused.
#![cfg_attr(not(feature = "client"), allow(dead_code))]

// Every decoded frame is a new 8 MB picture for the window (GPUI takes it
// over). The system allocator gets those straight from the OS each time, and
// touching fresh pages costs ~2.5 ms a frame; mimalloc reuses the memory.
#[cfg(feature = "client")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[macro_use]
mod lang;
mod config;
mod conn;
mod crypto;
mod diag;
mod link;
mod proto;
mod relay;
mod tls;

#[cfg(feature = "client")]
mod audio;
#[cfg(feature = "client")]
mod capture;
#[cfg(feature = "client")]
mod decode;
#[cfg(feature = "client")]
mod flv;
#[cfg(feature = "client")]
mod host;
#[cfg(feature = "client")]
mod ui;
#[cfg(feature = "client")]
mod viewer;
#[cfg(all(feature = "client", target_os = "linux"))]
mod wayland;
#[cfg(all(feature = "client", target_os = "linux"))]
mod pipewire;
#[cfg(all(feature = "client", windows))]
mod win;
#[cfg(all(feature = "client", windows))]
mod tray;
#[cfg(all(feature = "client", windows))]
mod getffmpeg;
#[cfg(feature = "client")]
mod update;
#[cfg(feature = "client")]
mod remove;
#[cfg(feature = "client")]
mod handler;
#[cfg(all(feature = "client", target_os = "linux"))]
mod desktop;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "shoulder",
    version,
    about = "Native low-latency screen sharing for playing games with friends.\n\
             Run with no arguments to open the app."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Share your screen under a nick.
    #[cfg(feature = "client")]
    Host(host::HostArgs),
    /// Watch someone by nick (opens the app straight into their stream).
    #[cfg(feature = "client")]
    Watch(WatchArgs),
    /// Run the relay server (on a VPS, so nobody needs port forwarding).
    Serve(relay::ServeArgs),
    /// Show which hardware video encoders work on this computer.
    #[cfg(feature = "client")]
    Encoders,
    /// Download ffmpeg into the app's folder (the app offers this too).
    #[cfg(all(feature = "client", windows))]
    GetFfmpeg,
    /// List the monitors (for --monitor) and the apps playing sound (for --audio-only/--audio-except).
    #[cfg(feature = "client")]
    Devices,
    /// Record the sound a host would send for a few seconds and print its level.
    #[cfg(feature = "client")]
    #[command(hide = true)]
    AudioMeter {
        #[arg(long, value_name = "EXE")]
        audio_only: Vec<String>,
        #[arg(long, value_name = "EXE")]
        audio_except: Vec<String>,
        #[arg(long, default_value_t = 4)]
        seconds: u64,
    },
}

#[cfg(feature = "client")]
#[derive(clap::Args, Debug)]
struct WatchArgs {
    /// The host's nick, or a link they shared
    nick: String,
    /// Server address (saved for next time). Default: the last one used
    #[arg(long)]
    server: Option<String>,
    /// The stream's password, if the host set one
    #[arg(long, env = "SHOULDER_ROOM_PASSWORD")]
    password: Option<String>,
    #[arg(long)]
    fullscreen: bool,
    /// Decode video on the CPU, even where the GPU could (it does by default)
    #[arg(long)]
    swdec: bool,
    /// Decode on the GPU: the default now; kept so older commands still work
    #[arg(long, hide = true)]
    hwdec: bool,
    #[arg(long)]
    no_audio: bool,
    /// Interpret colors as BT.601 instead of BT.709
    #[arg(long)]
    bt601: bool,
    /// No window: decode and print statistics (for testing)
    #[arg(long, hide = true)]
    headless: bool,
}

#[allow(deprecated)] // ring is fine here; post-quantum key exchange is not needed
fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    if std::env::var_os("SHOULDER_LOG").is_some() {
        env_logger::Builder::from_env("SHOULDER_LOG").init();
    }
    // Opened from a share link (`shoulder://…`, see link.rs): straight into the stream.
    #[cfg(feature = "client")]
    if let Some(l) = std::env::args().nth(1).filter(|_| std::env::args().len() == 2).and_then(|a| link::WatchLink::parse(&a)) {
        hide_own_console();
        diag::start("watch");
        let launch = |watch| ui::Launch { watch, fullscreen: false, swdec: false, audio: true, bt601: false };
        return match l {
            Ok(l) => {
                let _ = config::Config::update(|c| c.watched(&l.nick));
                let cfg = config::Config::load();
                ui::run(launch(Some(viewer::WatchParams {
                    server: config::Server::from_link(&l),
                    nick: l.nick.clone(),
                    viewer_nick: cfg.nick().or_else(host::default_nick),
                    password: None,
                    swdec: false,
                    audio: true,
                    bt601: false,
                })))
            }
            Err(e) => {
                eprintln!("that link can't be read: {e:#}");
                ui::run(launch(None))
            }
        };
    }
    let cli = Cli::parse();
    match cli.cmd {
        Some(Cmd::Serve(a)) => runtime()?.block_on(relay::serve(a)),
        #[cfg(feature = "client")]
        Some(Cmd::Host(a)) => {
            diag::start("host");
            runtime()?.block_on(host::run(a))
        }
        #[cfg(feature = "client")]
        Some(Cmd::Encoders) => capture::print_encoders(),
        #[cfg(all(feature = "client", windows))]
        Some(Cmd::GetFfmpeg) => {
            use std::io::Write;
            println!("Downloading ffmpeg (about {} MB)...", getffmpeg::SIZE_MB);
            let path = getffmpeg::download(|b| {
                print!("\r{} MB", b / 1_000_000);
                let _ = std::io::stdout().flush();
            })?;
            println!("\rffmpeg is ready: {}", path.display());
            Ok(())
        }
        #[cfg(feature = "client")]
        Some(Cmd::Devices) => {
            let screens = capture::screens();
            if screens.is_empty() {
                println!("monitors: chosen by the system (X11 display or the Wayland dialog)");
            }
            for s in screens {
                let main = if s.primary { "  (main)" } else { "" };
                println!("--monitor {}   {}x{}{main}", s.index, s.width, s.height);
            }
            let apps = audio::sound_apps();
            if apps.is_empty() {
                println!("\napps: none found (picking apps needs Windows, or Linux with PipeWire)");
            } else {
                println!("\napps with sound:");
            }
            for a in apps {
                println!("  {}{}", a.exe, if a.active { "   (playing)" } else { "" });
            }
            let wins = capture::windows();
            if !wins.is_empty() {
                println!("\nwindows:");
                for w in wins {
                    if w.app.is_empty() {
                        println!("  {}  {}", w.id, w.title);
                    } else {
                        println!("  {}  [{}] {}", w.id, w.app, w.title);
                    }
                }
            }
            let cams = capture::cameras();
            if cams.is_empty() {
                println!("\ncameras: none found");
            } else {
                println!("\ncameras (--camera \"<name>\"):");
                for c in cams {
                    println!("  {}", c.name);
                }
            }
            Ok(())
        }
        #[cfg(feature = "client")]
        Some(Cmd::AudioMeter { audio_only, audio_except, seconds }) => {
            let apps = match (audio_except.is_empty(), audio_only.is_empty()) {
                (false, _) => audio::AppAudio::Except(audio_except),
                (true, false) => audio::AppAudio::Only(audio_only),
                (true, true) => audio::AppAudio::All,
            };
            let (tx, mut rx) = tokio::sync::mpsc::channel(64);
            println!("recording {}", audio::start_capture(None, &apps, tx)?);
            let end = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
            let (mut sum, mut n, mut chunks) = (0f64, 0u64, 0u32);
            while std::time::Instant::now() < end {
                let c = match rx.try_recv() {
                    Ok(c) => c,
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        continue;
                    }
                    Err(_) => break,
                };
                chunks += 1;
                for s in c.pcm {
                    sum += (s as f64).powi(2);
                    n += 1;
                }
                if chunks % 100 == 0 {
                    let rms = (sum / n.max(1) as f64).sqrt();
                    println!("{chunks:5} chunks  rms {rms:7.1}");
                    (sum, n) = (0.0, 0);
                }
            }
            audio::stop_capture();
            Ok(())
        }
        #[cfg(feature = "client")]
        Some(Cmd::Watch(a)) => {
            diag::start("watch");
            watch(a)
        }
        #[cfg(feature = "client")]
        None => {
            hide_own_console();
            diag::start("app");
            ui::run(ui::Launch { watch: None, fullscreen: false, swdec: false, audio: true, bt601: false })
        }
        #[cfg(not(feature = "client"))]
        None => {
            use clap::CommandFactory;
            Cli::command().print_help()?;
            Ok(())
        }
    }
}

/// Started by double-click, Windows gives the app a console window of its own: close it.
/// Started from a terminal, the terminal stays.
#[cfg(feature = "client")]
fn hide_own_console() {
    #[cfg(windows)]
    unsafe {
        unsafe extern "system" {
            fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
            fn FreeConsole() -> i32;
            fn SetStdHandle(which: u32, handle: *mut core::ffi::c_void) -> i32;
        }
        let mut pids = [0u32; 4];
        if GetConsoleProcessList(pids.as_mut_ptr(), 4) == 1 {
            FreeConsole();
            // The std handles still name the console that is gone: a child given them
            // (Stdio::inherit) fails to start with "invalid handle". With none, it gets none.
            for which in [-10i32, -11, -12] {
                SetStdHandle(which as u32, core::ptr::null_mut());
            }
        }
    }
}

#[cfg(feature = "client")]
fn watch(a: WatchArgs) -> Result<()> {
    use anyhow::{bail, Context};
    let cfg = config::Config::load();
    let (nick, server) = match link::WatchLink::parse(&a.nick) {
        Some(l) => {
            let l = l?;
            (l.nick.clone(), config::Server::from_link(&l))
        }
        None => {
            let nick = proto::normalize_nick(&a.nick);
            if !proto::valid_nick(&nick) {
                bail!("{:?} is not a valid nick", a.nick);
            }
            let server_text = a
                .server
                .clone()
                .or_else(|| cfg.default_server())
                .context("no server yet: pass --server <address> once (it is remembered)")?;
            let server = config::Server::parse(&server_text)?;
            if a.server.is_some() {
                config::Config::update(|c| c.server = Some(server_text.clone()))?;
            }
            (nick, server)
        }
    };
    let _ = a.hwdec; // the default now
    let p = viewer::WatchParams {
        server,
        nick,
        viewer_nick: cfg.nick().or_else(host::default_nick),
        password: a.password.clone(),
        swdec: a.swdec,
        audio: !a.no_audio,
        bt601: a.bt601,
    };
    if a.headless {
        return viewer::run_headless(p);
    }
    ui::run(ui::Launch {
        watch: Some(p),
        fullscreen: a.fullscreen,
        swdec: a.swdec,
        audio: !a.no_audio,
        bt601: a.bt601,
    })
}

pub fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}
