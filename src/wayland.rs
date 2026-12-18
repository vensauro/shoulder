//! Screen capture on Wayland.
//!
//! Wayland doesn't let programs read the screen directly. The desktop's
//! screen-cast portal asks the user what to share (once: the choice is
//! remembered with a restore token) and hands back a PipeWire stream.
//! GStreamer's `pipewiresrc` turns that stream into raw BGRx frames at a fixed
//! size, which go into ffmpeg's encoder through a pipe.

use crate::config::Config;
use anyhow::{Context, Result};
use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    StartCastOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

pub fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "wayland")
}

pub struct PortalCapture {
    /// gst-launch, writing raw frames to its stdout.
    pub gst: Child,
    pub width: u32,
    pub height: u32,
    // The portal session and PipeWire connection must outlive the capture.
    _keep: Box<dyn std::any::Any + Send>,
}

impl Drop for PortalCapture {
    fn drop(&mut self) {
        let _ = self.gst.kill();
    }
}

pub async fn start(fps: u32, height: Option<u32>) -> Result<PortalCapture> {
    which("gst-launch-1.0").context(
        "Wayland capture needs GStreamer: install gstreamer1.0-tools and gstreamer1.0-pipewire \
         (Fedora: gstreamer1-plugins-base-tools pipewire-gstreamer; Arch: gstreamer gst-plugin-pipewire)",
    )?;
    let proxy = Screencast::new()
        .await
        .context("no screen-sharing portal: install xdg-desktop-portal and your desktop's portal backend")?;
    let session = proxy.create_session(CreateSessionOptions::default()).await?;
    let token = Config::load().portal_restore_token;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token.as_deref()),
        )
        .await?
        .response()?;
    if token.is_none() {
        println!("  Pick the screen or window to share in the dialog that opened…");
    }
    let streams = proxy
        .start(&session, None, StartCastOptions::default())
        .await?
        .response()
        .context("screen sharing was cancelled")?;
    if let Some(t) = streams.restore_token() {
        let t = t.to_string();
        let _ = Config::update(|c| c.portal_restore_token = Some(t));
    }
    let stream = streams.streams().first().context("the portal returned no stream")?;
    let node = stream.pipe_wire_node_id();
    let (sw, sh) = stream.size().unwrap_or((1920, 1080));
    let (sw, sh) = (sw.max(2) as u32, sh.max(2) as u32);
    let (width, height) = match height {
        Some(h) => ((sw * h / sh) & !1, h & !1),
        None => (sw & !1, sh & !1),
    };
    let fd: OwnedFd = proxy
        .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
        .await?;
    let gst = spawn_gst(&fd, node, width, height, fps)?;
    Ok(PortalCapture { gst, width, height, _keep: Box::new((proxy, session, fd)) })
}

fn spawn_gst(fd: &OwnedFd, node: u32, w: u32, h: u32, fps: u32) -> Result<Child> {
    let raw = fd.as_raw_fd();
    let keepalive = (1000 / fps.max(1)).max(1);
    let mut cmd = Command::new("gst-launch-1.0");
    cmd.args([
        "-q",
        "pipewiresrc",
        "fd=3",
        &format!("path={node}"),
        "do-timestamp=true",
        "always-copy=true",
        // Repeats the last frame when the screen is still, so a constant frame
        // rate (and regular keyframes) reach viewers who just joined.
        &format!("keepalive-time={keepalive}"),
        "!",
        "videoconvert",
        "!",
        "videoscale",
        "!",
        &format!("video/x-raw,format=BGRx,width={w},height={h}"),
        "!",
        "fdsink",
        "fd=1",
        "sync=false",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::inherit());
    // Hand the PipeWire connection to the child as fd 3.
    unsafe {
        cmd.pre_exec(move || {
            if raw == 3 {
                let flags = libc::fcntl(3, libc::F_GETFD);
                if flags < 0 || libc::fcntl(3, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            } else if libc::dup2(raw, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().context("starting gst-launch-1.0")
}

fn which(bin: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| std::path::Path::new(d).join(bin))
        .find(|p| p.is_file())
}
