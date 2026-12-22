//! The icon near the clock while the window is hidden during a stream
//! (Windows). It exists only then: it's the way back to the window.

use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// `tr!` for the Windows calls here, which take UTF-16.
macro_rules! wtr {
    ($en:literal, $pt:literal) => {
        if crate::lang::pt() { w!($pt) } else { w!($en) }
    };
}

pub enum TrayEvent {
    Open,
    TogglePause,
    Stop,
    /// The icon is gone and couldn't be put back.
    Lost,
}

/// What the icon says and offers.
#[derive(Clone, Default, PartialEq)]
pub struct TrayState {
    pub tip: String,
    /// `None` once the stream has ended: there is nothing to pause or stop.
    pub paused: Option<bool>,
}

struct Icon {
    state: Arc<Mutex<TrayState>>,
    image: HICON,
    /// Explorer says this when it (re)starts, having forgotten every icon.
    taskbar_created: u32,
    on_event: Box<dyn Fn(TrayEvent)>,
}

/// The icon; dropping it takes it away.
pub struct Tray {
    hwnd: usize,
    state: Arc<Mutex<TrayState>>,
}

const ID: u32 = 1;
/// From the icon: the mouse or keyboard did something on it.
const WM_ICON: u32 = WM_APP + 1;
/// `Tray::state` changed. With wparam 1, also shows it as a notification.
const WM_STATE: u32 = WM_APP + 2;
/// Enter or Space on the icon (missing from the `windows` crate).
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

const OPEN: usize = 1;
const PAUSE: usize = 2;
const STOP: usize = 3;

impl Tray {
    /// `None` when Windows won't show an icon.
    pub fn show(state: TrayState, on_event: impl Fn(TrayEvent) + Send + 'static) -> Option<Self> {
        let state = Arc::new(Mutex::new(state));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let shared = state.clone();
        std::thread::spawn(move || unsafe { run(shared, Box::new(on_event), tx) });
        let hwnd = rx.recv().ok()??;
        Some(Self { hwnd, state })
    }

    pub fn set(&self, state: TrayState) {
        if self.replace(state) {
            self.post(WM_STATE, 0);
        }
    }

    /// Like `set`, and Windows shows a notification with it.
    pub fn announce(&self, state: TrayState) {
        self.replace(state);
        self.post(WM_STATE, 1);
    }

    fn replace(&self, state: TrayState) -> bool {
        let mut s = self.state.lock().unwrap();
        let changed = *s != state;
        *s = state;
        changed
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    fn post(&self, msg: u32, wparam: usize) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), msg, WPARAM(wparam), LPARAM(0));
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // Here and not on the icon's thread, which may not get to it when the
        // app is quitting; the icon would stay until the mouse goes over it.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(self.hwnd()));
        }
        self.post(WM_CLOSE, 0);
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ID,
        ..Default::default()
    }
}

/// `s` as a zero-terminated string, cut to fit without splitting a character.
fn fill<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0; N];
    let mut at = 0;
    for c in s.chars() {
        if at + c.len_utf16() >= N {
            break;
        }
        at += c.encode_utf16(&mut out[at..]).len();
    }
    out
}

impl Icon {
    fn add(&self, hwnd: HWND) -> bool {
        let mut d = data(hwnd);
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        d.uCallbackMessage = WM_ICON;
        d.hIcon = self.image;
        d.szTip = fill(&self.state.lock().unwrap().tip);
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        unsafe {
            // A busy Explorer can say no and add it anyway: then it's there to change.
            let there = Shell_NotifyIconW(NIM_ADD, &d).as_bool() || Shell_NotifyIconW(NIM_MODIFY, &d).as_bool();
            there && Shell_NotifyIconW(NIM_SETVERSION, &d).as_bool()
        }
    }

    /// Puts it back after Explorer forgot it. Just started, Explorer may not
    /// take icons at once.
    fn add_again(&self, hwnd: HWND) -> bool {
        (0..10).any(|i| {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(300));
            }
            self.add(hwnd)
        })
    }

    fn update(&self, hwnd: HWND, announce: bool) {
        let mut d = data(hwnd);
        d.uFlags = NIF_TIP | NIF_SHOWTIP;
        {
            let s = self.state.lock().unwrap();
            d.szTip = fill(&s.tip);
            if announce {
                d.uFlags |= NIF_INFO;
                d.szInfo = fill(&s.tip);
                d.szInfoTitle = fill("Shoulder");
                d.dwInfoFlags = NIIF_USER | NIIF_RESPECT_QUIET_TIME;
            }
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    unsafe fn menu(&self, hwnd: HWND, x: i32, y: i32) {
        let paused = self.state.lock().unwrap().paused;
        let picked = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let _ = AppendMenuW(menu, MF_STRING, OPEN, wtr!("Open Shoulder", "Abrir o Shoulder"));
            if let Some(paused) = paused {
                let _ = AppendMenuW(menu, MF_STRING, PAUSE, if paused { wtr!("Resume", "Retomar") } else { wtr!("Pause", "Pausar") });
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, STOP, wtr!("Stop streaming", "Parar a transmissão"));
            }
            let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
            // Without the focus, a click elsewhere wouldn't close the menu.
            let _ = SetForegroundWindow(hwnd);
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
            let picked = TrackPopupMenu(menu, flags, x, y, None, hwnd, None);
            let _ = DestroyMenu(menu);
            picked.0 as usize
        };
        match picked {
            OPEN => (self.on_event)(TrayEvent::Open),
            PAUSE => (self.on_event)(TrayEvent::TogglePause),
            STOP => (self.on_event)(TrayEvent::Stop),
            _ => {}
        }
    }
}

/// The icon's own thread: a window nobody sees, which gets its messages.
unsafe fn run(
    state: Arc<Mutex<TrayState>>,
    on_event: Box<dyn Fn(TrayEvent)>,
    ready: std::sync::mpsc::SyncSender<Option<usize>>,
) {
    unsafe {
        let class = w!("ShoulderTray");
        let module = GetModuleHandleW(None).unwrap_or_default();
        // Fails when it's registered already, from the last time.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        });
        // Icon 1 is the app's own (build.rs).
        let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let image = LoadImageW(Some(module.into()), PCWSTR(1 as _), IMAGE_ICON, w, h, LR_SHARED)
            .map(|i| HICON(i.0))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();
        let icon = Icon { state, image, taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")), on_event };
        // Not a message-only window: those don't get "TaskbarCreated".
        let made = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("Shoulder"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        );
        let Ok(hwnd) = made else {
            let _ = ready.send(None);
            return;
        };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &raw const icon as isize);
        let added = icon.add(hwnd);
        let _ = ready.send(added.then_some(hwnd.0 as usize));
        if !added {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
            let _ = DestroyWindow(hwnd);
            return;
        }
        // `icon` outlives the window: the loop ends once it's destroyed.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn on_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let icon = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Icon;
        let Some(icon) = icon.as_ref() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
        match msg {
            WM_ICON => match lparam.0 as u32 & 0xffff {
                NIN_SELECT | NIN_KEYSELECT | NIN_BALLOONUSERCLICK => (icon.on_event)(TrayEvent::Open),
                WM_CONTEXTMENU => icon.menu(hwnd, wparam.0 as i16 as i32, (wparam.0 >> 16) as i16 as i32),
                _ => {}
            },
            WM_STATE => icon.update(hwnd, wparam.0 == 1),
            WM_DESTROY => PostQuitMessage(0),
            m if m == icon.taskbar_created => {
                if !icon.add_again(hwnd) {
                    (icon.on_event)(TrayEvent::Lost);
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
        }
        LRESULT(0)
    }
}

/// Takes a window off the screen and the taskbar.
pub fn hide_window(hwnd: usize) {
    unsafe {
        let _ = ShowWindowAsync(HWND(hwnd as *mut _), SW_HIDE);
    }
}

/// Brings a hidden window back as it was. `front` puts it before the others:
/// only when the user asked, or it would push a fullscreen game back.
///
/// Call it outside GPUI's updates: the window draws before this returns.
pub fn show_window(hwnd: usize, front: bool) {
    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        let _ = ShowWindow(hwnd, if front { SW_SHOW } else { SW_SHOWNA });
        if front {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_to_fit() {
        assert_eq!(fill::<4>("ab"), [97, 98, 0, 0]);
        assert_eq!(fill::<4>("abcdef"), [97, 98, 99, 0]);
        // A character of two units goes whole or not at all.
        assert_eq!(fill::<4>("ab😀"), [97, 98, 0, 0]);
    }
}
