//! `shoulder://` links open the app.
//!
//! The browser viewer's "Open in the app" button, and links pasted anywhere
//! the system opens links, use them (see `link::WatchLink`). Each run makes
//! sure the system sends them to this copy of the app: on Windows a key in the
//! user's own part of the registry; on Linux the desktop entry (`desktop.rs`).

#[cfg(windows)]
const KEY: &str = r"Software\Classes\shoulder";

/// Points `shoulder://` links at this program. Failing only costs the links.
#[cfg(windows)]
pub fn register() {
    let Some(exe) = crate::remove::program() else { return };
    let command = format!("\"{}\" \"%1\"", exe.display());
    if get(&format!(r"{KEY}\shell\open\command"), None).as_deref() == Some(command.as_str()) {
        return;
    }
    set(KEY, None, "URL:Shoulder");
    set(KEY, Some("URL Protocol"), "");
    set(&format!(r"{KEY}\DefaultIcon"), None, &format!("\"{}\",0", exe.display()));
    set(&format!(r"{KEY}\shell\open\command"), None, &command);
}

/// Takes the links back, when the app is removed.
#[cfg(windows)]
pub fn unregister() {
    use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
    let key = wide(KEY);
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, windows::core::PCWSTR(key.as_ptr())) };
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
fn set(key: &str, name: Option<&str>, value: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let (k, v) = (wide(key), wide(value));
    let n = name.map(wide);
    let _ = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            n.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
            REG_SZ.0,
            Some(v.as_ptr().cast()),
            (v.len() * 2) as u32,
        )
    };
}

#[cfg(windows)]
fn get(key: &str, name: Option<&str>) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let k = wide(key);
    let n = name.map(wide);
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            n.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    }
    .is_ok();
    ok.then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
}

#[cfg(not(windows))]
pub fn register() {}
