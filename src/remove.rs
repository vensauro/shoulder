//! "Remove Shoulder from this computer": deletes everything the app put
//! outside its own file, then the file itself.
//!
//! The app is one program you just run; what it keeps elsewhere is:
//! settings (`config.json`: servers, nicks, passwords), certificates (`host/`,
//! and `server/` when this PC ran a relay), the diagnostic `logs/`, the ffmpeg
//! it downloaded (`ffmpeg/`), on Windows the registry key that sends it
//! `shoulder://` links, and on Linux its app-menu entry and icon. Only
//! these are deleted, one by one, so a shared `SHOULDER_DATA` folder keeps
//! anything else that is in it.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Something the app keeps on this computer, and what it is.
pub struct Item {
    pub path: PathBuf,
    pub what: &'static str,
}

/// What would be deleted: only what exists, the program last.
pub fn items() -> Vec<Item> {
    let data = crate::tls::data_dir();
    let mut v = vec![
        Item { path: data.join("config.json"), what: tr!("Settings: servers, nicks and passwords", "Configurações: servidores, nomes e senhas") },
        Item { path: data.join("host"), what: tr!("This PC's certificate for hosting", "O certificado deste PC para transmitir") },
        Item { path: data.join("server"), what: tr!(
            "The server's certificate (from hosting with --local or shoulder serve)",
            "O certificado do servidor (de transmitir com --local ou do shoulder serve)",
        ) },
        Item { path: data.join("logs"), what: tr!("Diagnostic logs", "Logs de diagnóstico") },
        Item { path: data.join("ffmpeg"), what: tr!("The ffmpeg this app downloaded", "O ffmpeg que este app baixou") },
        Item { path: data.join("ffmpeg-download"), what: tr!("An unfinished ffmpeg download", "Um download incompleto do ffmpeg") },
    ];
    #[cfg(target_os = "linux")]
    v.extend(crate::desktop::files().into_iter().map(|path| Item { path, what: tr!("App menu entry and icon", "Entrada no menu de aplicativos e ícone") }));
    if let Some(exe) = program() {
        for s in [".old", ".new"] {
            let mut p = exe.as_os_str().to_owned();
            p.push(s);
            v.push(Item { path: p.into(), what: tr!("Left over from an update", "Sobra de uma atualização") });
        }
        v.push(Item { path: exe, what: tr!("The program itself", "O próprio programa") });
    }
    v.retain(|i| i.path.exists());
    v
}

/// The program's own file, as a plain path: `canonicalize` on Windows gives
/// `\\?\C:\…`, which `cmd`'s `del` can't use (and reads badly).
pub fn program() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let s = exe.to_string_lossy();
    Some(match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => exe,
    })
}

fn delete(p: &Path) -> std::io::Result<()> {
    let r = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
    match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Deletes everything [`items`] lists. The running program can't delete its
/// own file on Windows: a helper deletes it once the app has quit, so the
/// caller must quit right after. Stops at the first thing that can't go.
pub fn remove_all() -> Result<()> {
    let exe = program();
    for item in items() {
        if Some(&item.path) == exe.as_ref() {
            continue;
        }
        delete(&item.path).with_context(|| trf!("deleting {}", "apagando {}", item.path.display()))?;
    }
    // The data folder goes too, unless something else is in it.
    let _ = std::fs::remove_dir(crate::tls::data_dir());
    // shoulder:// links stop opening it.
    #[cfg(windows)]
    crate::handler::unregister();
    if let Some(exe) = exe {
        remove_program(&exe)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_program(exe: &Path) -> Result<()> {
    // Linux lets a running program's file go; it keeps running until it quits.
    delete(exe).with_context(|| trf!("deleting {}", "apagando {}", exe.display()))
}

#[cfg(windows)]
fn remove_program(exe: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let p = exe.display().to_string().replace('"', "");
    // Tries for about 20 s: the app quits right after starting this.
    let script = format!(
        r#"/d /c "for /l %i in (1,1,20) do (del /f /q "{p}" 2>nul & (if not exist "{p}" exit /b 0) & ping -n 2 127.0.0.1 >nul)""#
    );
    std::process::Command::new(Path::new(&root).join("System32").join("cmd.exe"))
        .raw_arg(script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000 | 0x0000_0008) // CREATE_NO_WINDOW | DETACHED_PROCESS
        .spawn()
        .context(tr!("starting the helper that deletes the program", "iniciando o auxiliar que apaga o programa"))?;
    Ok(())
}
