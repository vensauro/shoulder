//! Puts the app icon (and the version) into the Windows executable, where
//! Explorer, the taskbar and the window's title bar find it.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/shoulder.ico");
    // The server-only build has no window, so no icon.
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    if !windows || std::env::var_os("CARGO_FEATURE_CLIENT").is_none() {
        return;
    }
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        // ID 1: the one GPUI loads for its windows.
        res.set_icon_with_id("assets/icon/shoulder.ico", "1");
        res.set("FileDescription", "Shoulder");
        res.set("ProductName", "Shoulder");
        if let Err(e) = res.compile() {
            // A missing resource compiler costs the icon, not the build.
            println!("cargo:warning=no app icon: {e}");
        }
    }
}
