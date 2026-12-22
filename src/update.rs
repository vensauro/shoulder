//! Updates the app from its GitHub releases, in place.
//!
//! The app stays one program you just run: no installer, no service. It asks
//! GitHub which release is the latest (the redirect of `releases/latest`, so
//! no API and no rate limit), downloads the file for this system next to the
//! program, checks it against the release's `SHA256SUMS`, and swaps it in:
//!
//! - Windows can't overwrite a running `.exe`, but it can rename it: the old
//!   one becomes `<name>.old` (deleted on the next start) and the new one takes
//!   its name.
//! - Linux replaces the file; the running program keeps the old one open.
//!
//! Then the app starts the new program and quits. Downloads use the `curl`
//! that comes with Windows 10 (1803+) and every Linux desktop, like ffmpeg's.
//!
//! Only release builds replace themselves (`SHOULDER_UPDATER=1` at build
//! time, set by the release workflow, or at run time to try it). Others only
//! say a newer version exists and open its page.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const REPO: &str = match option_env!("SHOULDER_UPDATE_REPO") {
    Some(r) => r,
    None => "vensauro/shoulder",
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where releases live. `SHOULDER_UPDATE_BASE` points elsewhere, for testing
/// against a local copy of GitHub's URLs.
fn base() -> String {
    std::env::var("SHOULDER_UPDATE_BASE").unwrap_or_else(|_| "https://github.com".into())
}

/// The release page of `tag`, or the latest one.
pub fn page(tag: Option<&str>) -> String {
    match tag {
        Some(t) => format!("{}/{REPO}/releases/tag/{t}", base()),
        None => format!("{}/{REPO}/releases/latest", base()),
    }
}

/// The release file that is this program, on this system.
fn asset() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("shoulder-windows-x86_64.exe")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("shoulder-linux-x86_64")
    } else {
        None
    }
}

/// Whether this program can replace itself (see the module's notes).
pub fn can_install() -> bool {
    let wanted = option_env!("SHOULDER_UPDATER").is_some_and(|v| v == "1")
        || std::env::var("SHOULDER_UPDATER").is_ok_and(|v| v == "1");
    wanted && asset().is_some()
}

fn curl() -> Command {
    #[cfg(windows)]
    let mut c = {
        // Windows' own: another `curl` on the PATH may be anything.
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let mut c = Command::new(Path::new(&root).join("System32").join("curl.exe"));
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(windows))]
    let mut c = Command::new("curl");
    c.stdin(Stdio::null());
    c
}

/// `v0.5.1` -> (0, 5, 1). Anything after a `-` (a pre-release) is ignored.
fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let v = v.split(['-', '+']).next()?;
    let mut it = v.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

fn newer(tag: &str, than: &str) -> bool {
    matches!((parse(tag), parse(than)), (Some(a), Some(b)) if a > b)
}

/// The latest release's tag, when it is newer than this program. Errors mean
/// GitHub couldn't be asked (offline, no curl): nothing to tell the user.
pub fn check() -> Result<Option<String>> {
    if std::env::var_os("SHOULDER_NO_UPDATE").is_some() {
        return Ok(None);
    }
    // github.com/<repo>/releases/latest redirects to .../releases/tag/<tag>.
    let out = curl()
        .args(["-sS", "-I", "--max-time", "15", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }])
        .args(["-w", "%{redirect_url}"])
        .arg(page(None))
        .stderr(Stdio::piped())
        .output()
        .context(tr!("starting curl", "iniciando o curl"))?;
    if !out.status.success() {
        bail!("curl: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let Some(tag) = url.rsplit_once("/tag/").map(|(_, t)| t.to_string()) else {
        bail!(trf!("no release found ({url:?})", "nenhuma versão encontrada ({url:?})"));
    };
    Ok(newer(&tag, VERSION).then_some(tag))
}

fn with_suffix(p: &Path, s: &str) -> PathBuf {
    let mut o = p.as_os_str().to_owned();
    o.push(s);
    o.into()
}

/// The program's own file.
fn exe() -> Result<PathBuf> {
    let p = std::env::current_exe().context(tr!("finding the app's own file", "procurando o arquivo do próprio app"))?;
    Ok(std::fs::canonicalize(&p).unwrap_or(p))
}

/// Downloads `tag`'s program, checks it and puts it in this one's place.
/// `progress` gets the bytes downloaded so far, now and then. Returns the
/// program to start.
pub fn install(tag: &str, progress: impl Fn(u64)) -> Result<PathBuf> {
    let name = asset().context(tr!("there's no release for this system", "não há versão para este sistema"))?;
    let exe = exe()?;
    let new = with_suffix(&exe, ".new");
    let base = format!("{}/{REPO}/releases/download/{tag}", base());

    let sums = curl()
        .args(["-fsSL", "--max-time", "30"])
        .arg(format!("{base}/SHA256SUMS"))
        .stderr(Stdio::piped())
        .output()
        .context(tr!("starting curl", "iniciando o curl"))?;
    if !sums.status.success() {
        bail!(trf!(
            "couldn't get the release's checksums: {}",
            "não foi possível obter os checksums da versão: {}",
            String::from_utf8_lossy(&sums.stderr).trim()
        ));
    }
    let want = String::from_utf8_lossy(&sums.stdout)
        .lines()
        .find_map(|l| {
            let (sum, file) = l.split_once(char::is_whitespace)?;
            (file.trim().trim_start_matches('*') == name).then(|| sum.trim().to_ascii_lowercase())
        })
        .with_context(|| trf!("the release has no checksum for {name}", "a versão não tem checksum para {name}"))?;

    let _ = std::fs::remove_file(&new);
    let mut child = curl()
        .args(["-fsSL", "--retry", "2", "--connect-timeout", "20", "-o"])
        .arg(&new)
        .arg(format!("{base}/{name}"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context(tr!("starting curl", "iniciando o curl"))?;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        progress(std::fs::metadata(&new).map(|m| m.len()).unwrap_or(0));
        std::thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let mut msg = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut msg);
        }
        let _ = std::fs::remove_file(&new);
        bail!(trf!("download failed: {}", "o download falhou: {}", msg.trim()));
    }

    let got = hex::encode(Sha256::digest(std::fs::read(&new).context(tr!("reading the download", "lendo o download"))?));
    if got != want {
        let _ = std::fs::remove_file(&new);
        bail!(tr!(
            "the download is damaged (its checksum doesn't match); nothing was changed",
            "o download está corrompido (o checksum não confere); nada foi alterado",
        ));
    }
    swap(&exe, &new)?;
    Ok(exe)
}

#[cfg(windows)]
fn swap(exe: &Path, new: &Path) -> Result<()> {
    let old = with_suffix(exe, ".old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).context(tr!("moving the running app aside", "movendo o app em execução"))?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e).context(tr!("putting the new version in place", "colocando a nova versão no lugar"));
    }
    Ok(())
}

#[cfg(not(windows))]
fn swap(exe: &Path, new: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(new, exe).context(tr!("putting the new version in place", "colocando a nova versão no lugar"))
}

/// Starts the program at `exe`, on its own (the caller quits next).
pub fn relaunch(exe: &Path) -> Result<()> {
    let mut c = Command::new(exe);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0000_0008); // DETACHED_PROCESS: no console
    }
    c.spawn().context(tr!("starting the new version", "iniciando a nova versão"))?;
    Ok(())
}

/// Deletes what an update left behind: the previous program (Windows) and a
/// download that didn't finish. The previous one may still be quitting.
pub fn clean_up() {
    let Ok(exe) = exe() else { return };
    std::thread::spawn(move || {
        let _ = std::fs::remove_file(with_suffix(&exe, ".new"));
        let old = with_suffix(&exe, ".old");
        for _ in 0..20 {
            if !old.exists() || std::fs::remove_file(&old).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("v0.5.1", "0.5.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0", "0.99.0"));
        assert!(!newer("v0.5.0", "0.5.0"));
        assert!(!newer("v0.4.9", "0.5.0"));
        assert!(!newer("v0.5.1-rc1", "0.5.1"));
        assert!(!newer("nightly", "0.5.0"));
    }
}
