// A server-only build leaves the client half of shared modules unused.
#![cfg_attr(not(feature = "client"), allow(dead_code))]

mod config;
mod crypto;
mod link;
mod proto;
mod relay;
mod tls;

#[cfg(feature = "client")]
mod audio;
#[cfg(feature = "client")]
mod capture;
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
}

#[cfg(feature = "client")]
#[derive(clap::Args, Debug)]
struct WatchArgs {
    /// The host's nick
    nick: String,
    /// Server address (saved for next time). Default: the last one used
    #[arg(long)]
    server: Option<String>,
    /// The stream's password, if the host set one
    #[arg(long, env = "SHOULDER_ROOM_PASSWORD")]
    password: Option<String>,
    #[arg(long)]
    fullscreen: bool,
    /// Decode video on the GPU (ffmpeg -hwaccel auto)
    #[arg(long)]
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
    let cli = Cli::parse();
    match cli.cmd {
        Some(Cmd::Serve(a)) => runtime()?.block_on(relay::serve(a)),
        #[cfg(feature = "client")]
        Some(Cmd::Host(a)) => runtime()?.block_on(host::run(a)),
        #[cfg(feature = "client")]
        Some(Cmd::Encoders) => capture::print_encoders(),
        #[cfg(feature = "client")]
        Some(Cmd::Watch(a)) => watch(a),
        #[cfg(feature = "client")]
        None => {
            hide_own_console();
            ui::run(ui::Launch { watch: None, fullscreen: false, hwdec: false, audio: true, bt601: false })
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
        }
        let mut pids = [0u32; 4];
        if GetConsoleProcessList(pids.as_mut_ptr(), 4) == 1 {
            FreeConsole();
        }
    }
}

#[cfg(feature = "client")]
fn watch(a: WatchArgs) -> Result<()> {
    use anyhow::{bail, Context};
    let nick = proto::normalize_nick(&a.nick);
    if !proto::valid_nick(&nick) {
        bail!("{:?} is not a valid nick", a.nick);
    }
    let cfg = config::Config::load();
    let server_text = a
        .server
        .clone()
        .or_else(|| cfg.default_server())
        .context("no server yet: pass --server <address> once (it is remembered)")?;
    let server = config::Server::parse(&server_text)?;
    if a.server.is_some() {
        config::Config::update(|c| c.server = Some(server_text.clone()))?;
    }
    let p = viewer::WatchParams {
        server,
        nick,
        password: a.password.clone(),
        hwdec: a.hwdec,
        audio: !a.no_audio,
        bt601: a.bt601,
    };
    if a.headless {
        return viewer::run_headless(p);
    }
    ui::run(ui::Launch {
        watch: Some(p),
        fullscreen: a.fullscreen,
        hwdec: a.hwdec,
        audio: !a.no_audio,
        bt601: a.bt601,
    })
}

pub fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}
