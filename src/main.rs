mod audio;
mod capture;
mod crypto;
mod flv;
mod host;
mod link;
mod proto;
mod relay;
mod render;
mod tls;
mod viewer;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "shoulder",
    version,
    about = "Native low-latency screen sharing for playing games with friends"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Share your screen. Without --server, this computer is also the server.
    Host(host::HostArgs),
    /// Watch a room from the shoulder:// link the host sent you.
    Watch(viewer::WatchArgs),
    /// Run a standalone relay server (for a VPS, so nobody needs port forwarding).
    Serve(relay::ServeArgs),
    /// Show which hardware video encoders work on this computer.
    Encoders,
}

#[allow(deprecated)] // ring is fine here; post-quantum key exchange is not needed
fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Host(a) => runtime()?.block_on(host::run(a)),
        // The window has to live on the main thread, so the viewer builds its own runtime.
        Cmd::Watch(a) => viewer::run(a),
        Cmd::Serve(a) => runtime()?.block_on(relay::serve(a)),
        Cmd::Encoders => capture::print_encoders(),
    }
}

pub fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}
