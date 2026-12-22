//! Downloads ffmpeg for the app on Windows, so nobody has to install it by hand.
//!
//! Uses the `curl.exe` and `tar.exe` that come with Windows 10 (1803) and later,
//! so the app needs no HTTP or zip code of its own. The build is gyan.dev's
//! "essentials" release: it has every encoder and decoder the app uses
//! (NVENC, AMF, Quick Sync, D3D11VA, dav1d, x264). Only `ffmpeg.exe` is kept,
//! in the app's data folder, where [`crate::capture::ffmpeg_bin`] finds it.

use crate::capture::{check_ffmpeg, own_ffmpeg};
use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// gyan.dev's own GitHub mirror: much faster than gyan.dev, and a fixed
/// version, so every PC gets the same ffmpeg. Bump it now and then.
const URL: &str = "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.zip";

/// Roughly how big the download is, to tell the user before they start.
pub const SIZE_MB: u64 = 120;

/// A program from Windows' own System32: Git and others put a `tar` on the
/// PATH that can't open zip files.
fn system(program: &str) -> Command {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut c = Command::new(Path::new(&root).join("System32").join(program));
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    c
}

fn run(mut c: Command, what: &str, progress: &dyn Fn()) -> Result<()> {
    let mut child = c.spawn().with_context(|| trf!("starting {what}", "iniciando {what}"))?;
    let mut stderr = child.stderr.take();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        progress();
        std::thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let mut msg = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut msg);
        }
        let msg = msg.trim();
        bail!(trf!("{what} failed{}{msg}", "{what} falhou{}{msg}", if msg.is_empty() { "" } else { ": " }));
    }
    Ok(())
}

/// The `ffmpeg.exe` somewhere under `dir` (the zip has it in `<version>/bin/`).
fn find_exe(dir: &Path) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_exe(&p) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ffmpeg.exe")) {
            return Some(p);
        }
    }
    None
}

/// The size of the ffmpeg the app downloaded, if it's there.
pub fn downloaded_size() -> Option<u64> {
    std::fs::metadata(own_ffmpeg()).ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// Deletes the ffmpeg the app downloaded (its whole folder). Fails while
/// a stream is using it.
pub fn remove() -> Result<()> {
    let dir = own_ffmpeg().parent().context(tr!("ffmpeg folder", "pasta do ffmpeg"))?.to_path_buf();
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            bail!(tr!(
                "ffmpeg is in use: stop watching and hosting first",
                "o ffmpeg está em uso: pare de assistir e de transmitir primeiro",
            ))
        }
        Err(e) => Err(e).with_context(|| trf!("deleting {}", "apagando {}", dir.display())),
    }
}

/// Downloads ffmpeg into the app's data folder. `progress` gets the bytes
/// downloaded so far, now and then. Blocks until done (a minute or so).
pub fn download(progress: impl Fn(u64)) -> Result<PathBuf> {
    let dest = own_ffmpeg();
    let dir = dest.parent().context(tr!("ffmpeg folder", "pasta do ffmpeg"))?;
    let work = dir.with_file_name("ffmpeg-download");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).with_context(|| trf!("creating {}", "criando {}", work.display()))?;
    let result = (|| {
        let zip = work.join("ffmpeg.zip");
        let mut curl = system("curl.exe");
        curl.args(["-fL", "--silent", "--show-error", "--retry", "2", "-o"]).arg(&zip).arg(URL);
        let size = || std::fs::metadata(&zip).map(|m| m.len()).unwrap_or(0);
        run(curl, "downloading ffmpeg", &|| progress(size()))?;
        progress(size());

        let out = work.join("x");
        std::fs::create_dir_all(&out)?;
        let mut tar = system("tar.exe");
        tar.arg("-xf").arg(&zip).arg("-C").arg(&out);
        run(tar, "unpacking ffmpeg", &|| {})?;

        let exe = find_exe(&out).context(tr!("the download has no ffmpeg.exe", "o download não tem o ffmpeg.exe"))?;
        std::fs::create_dir_all(dir)?;
        let _ = std::fs::remove_file(&dest);
        std::fs::rename(&exe, &dest).with_context(|| trf!("moving ffmpeg to {}", "movendo o ffmpeg para {}", dest.display()))?;
        anyhow::Ok(())
    })();
    let _ = std::fs::remove_dir_all(&work);
    result?;
    check_ffmpeg().context(tr!("the downloaded ffmpeg doesn't start", "o ffmpeg baixado não inicia"))?;
    Ok(dest)
}
