//! The app's icon on Linux.
//!
//! X11 takes the window's icon from the window itself. Wayland desktops look
//! it up in the `.desktop` file named after the window's app id, so the app
//! writes one (and its icon) into the user's own folders the first time it
//! runs, and again when it has moved. That also puts Shoulder in the app menu,
//! and makes it the app for `shoulder://` links (see `handler.rs`).

use std::path::PathBuf;

pub const APP_ID: &str = "shoulder";
pub const ICON_PNG: &[u8] = include_bytes!("../assets/icon/shoulder.png");

fn data_home() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return Some(d.into());
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
}

/// The icon and the desktop entry, where the app writes them.
pub fn files() -> Vec<PathBuf> {
    let Some(home) = data_home() else { return Vec::new() };
    vec![
        home.join("icons/hicolor/256x256/apps").join(format!("{APP_ID}.png")),
        home.join("applications").join(format!("{APP_ID}.desktop")),
    ]
}

/// Writes the desktop entry and icon when they're missing or out of date.
/// Failing only costs the icon.
pub fn install() {
    let files = files();
    let (Ok(exe), [icon, entry]) = (std::env::current_exe(), files.as_slice()) else { return };
    let exe = exe.display().to_string().replace('"', "");
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Shoulder\n\
         Comment=Share your screen with friends while you play\n\
         Comment[pt_BR]=Compartilhe sua tela com os amigos enquanto joga\n\
         Exec=\"{exe}\" %u\nIcon={APP_ID}\nStartupWMClass={APP_ID}\n\
         Categories=Network;Video;Game;\nTerminal=false\n\
         MimeType=x-scheme-handler/shoulder;\n"
    );
    // True when it had to be written.
    let write = |path: &PathBuf, bytes: &[u8]| {
        if std::fs::read(path).is_ok_and(|b| b == bytes) {
            return false;
        }
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        std::fs::write(path, bytes).is_ok()
    };
    write(&icon, ICON_PNG);
    if write(&entry, text.as_bytes()) {
        // The desktop sends shoulder:// links to the app from now on.
        let _ = std::process::Command::new("xdg-mime")
            .args(["default", &format!("{APP_ID}.desktop"), "x-scheme-handler/shoulder"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// The icon for X11 windows.
pub fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    let img = image::load_from_memory_with_format(ICON_PNG, image::ImageFormat::Png).ok()?;
    Some(std::sync::Arc::new(img.to_rgba8()))
}
