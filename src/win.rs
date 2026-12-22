//! Windows-only pieces: the monitors ddagrab can capture, the apps playing
//! sound, and recording the sound of chosen apps (process loopback, Windows 10
//! 2004 or later) so a voice chat like Discord stays out of the stream.

use crate::audio::{AppAudio, Chunk};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use windows::core::{implement, Interface, Ref, HRESULT};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

/// A screen ddagrab can capture: `index` is its `output_idx`.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// Its `HMONITOR`, for gfxcapture's `hmonitor` option.
    pub handle: u64,
}

/// The size of a window's picture (its client area), while it's showing.
pub fn window_size(hwnd: u64) -> Option<(u32, u32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let mut r = RECT::default();
    unsafe { GetClientRect(HWND(hwnd as usize as *mut _), &mut r) }.ok()?;
    let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
    (w > 1 && h > 1).then_some((w, h))
}

/// The outputs of the first graphics adapter, the one ddagrab opens.
pub fn monitors() -> Vec<Monitor> {
    let list = || -> Result<Vec<Monitor>> {
        let mut out = Vec::new();
        unsafe {
            let f: IDXGIFactory1 = CreateDXGIFactory1()?;
            let adapter = f.EnumAdapters1(0)?;
            let mut i = 0;
            while let Ok(o) = adapter.EnumOutputs(i) {
                let d = o.GetDesc()?;
                let r = d.DesktopCoordinates;
                out.push(Monitor {
                    index: i,
                    width: (r.right - r.left).unsigned_abs(),
                    height: (r.bottom - r.top).unsigned_abs(),
                    primary: r.left == 0 && r.top == 0,
                    handle: d.Monitor.0 as usize as u64,
                });
                i += 1;
            }
        }
        Ok(out)
    };
    list().unwrap_or_default()
}

/// An app with an audio session on the default output.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// Executable name, e.g. `Discord.exe`: what settings remember.
    pub exe: String,
    /// Playing sound right now.
    pub active: bool,
}

struct Proc {
    exe: String,
    parent: u32,
}

fn processes() -> HashMap<u32, Proc> {
    let mut m = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return m };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            m.insert(e.th32ProcessID, Proc {
                exe: String::from_utf16_lossy(&e.szExeFile[..n]),
                parent: e.th32ParentProcessID,
            });
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    m
}

/// The topmost process of `pid`'s own app: Discord, Chrome and many games play
/// sound from a child process of the same executable.
fn app_root(procs: &HashMap<u32, Proc>, pid: u32) -> u32 {
    let mut cur = pid;
    let Some(exe) = procs.get(&pid).map(|p| p.exe.to_ascii_lowercase()) else { return pid };
    for _ in 0..16 {
        match procs.get(&cur).and_then(|p| procs.get(&p.parent).map(|pp| (p.parent, pp))) {
            Some((ppid, pp)) if ppid != cur && pp.exe.to_ascii_lowercase() == exe => cur = ppid,
            _ => break,
        }
    }
    cur
}

fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// Session process ids on the default output (or microphone), with whether each plays (records) now.
fn session_pids(flow: EDataFlow) -> Result<Vec<(u32, bool)>> {
    com();
    let mut out = Vec::new();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(flow, eConsole)?;
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
        let sessions = mgr.GetSessionEnumerator()?;
        for i in 0..sessions.GetCount()? {
            let Ok(s) = sessions.GetSession(i) else { continue };
            let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
            let Ok(pid) = s2.GetProcessId() else { continue };
            if pid == 0 || s2.IsSystemSoundsSession() == HRESULT(0) {
                continue;
            }
            let active = s.GetState().is_ok_and(|st| st == AudioSessionStateActive);
            out.push((pid, active));
        }
    }
    Ok(out)
}

/// Apps that have played sound since they started, playing ones first.
pub fn audio_apps() -> Vec<App> {
    let Ok(pids) = std::thread::spawn(|| session_pids(eRender)).join().unwrap_or_else(|_| Err(anyhow!("panic"))) else {
        return Vec::new();
    };
    let procs = processes();
    let me = std::process::id();
    let mut by_exe: BTreeMap<String, App> = BTreeMap::new();
    for (pid, active) in pids {
        if pid == me {
            continue;
        }
        let Some(p) = procs.get(&pid) else { continue };
        let a = by_exe
            .entry(p.exe.to_ascii_lowercase())
            .or_insert(App { exe: p.exe.clone(), active: false });
        a.active |= active;
    }
    let mut v: Vec<App> = by_exe.into_values().collect();
    v.sort_by_key(|a| (!a.active, a.exe.to_ascii_lowercase()));
    v
}

/// Apps recording the default microphone right now (executable names): a
/// voice chat in a call, but also a game with voice chat on or a recorder.
pub fn mic_apps() -> Vec<String> {
    let Ok(pids) = std::thread::spawn(|| session_pids(eCapture)).join().unwrap_or_else(|_| Err(anyhow!("panic"))) else {
        return Vec::new();
    };
    let procs = processes();
    let me = std::process::id();
    let mut out: Vec<String> = Vec::new();
    for (pid, active) in pids {
        let root = app_root(&procs, pid);
        let Some(p) = procs.get(&root) else { continue };
        if active && pid != me && !out.iter().any(|e| e.eq_ignore_ascii_case(&p.exe)) {
            out.push(p.exe.clone());
        }
    }
    out
}

/// The root process of each running copy of `exe`.
fn roots_of(procs: &HashMap<u32, Proc>, exe: &str) -> Vec<u32> {
    let mut r: Vec<u32> = procs
        .iter()
        .filter(|(_, p)| p.exe.eq_ignore_ascii_case(exe))
        .map(|(&pid, _)| app_root(procs, pid))
        .collect();
    r.sort();
    r.dedup();
    r
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Mutex<Sender<()>>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.lock().unwrap().send(());
        Ok(())
    }
}

const RATE: u32 = 48000;

/// An audio client recording `pid`'s process tree, or everything but it.
fn loopback_client(pid: u32, include: bool) -> Result<IAudioClient> {
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if include {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        };
        // ManuallyDrop: PROPVARIANT's Drop would PropVariantClear, freeing the
        // blob, which here points at `params` on the stack.
        let pv = std::mem::ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: &mut params as *mut _ as *mut u8,
                        },
                    },
                }),
            },
        });
        let (tx, rx) = channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Activated(Mutex::new(tx)).into();
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*pv), &handler)
            .context(tr!(
                "this needs Windows 10 version 2004 or later",
                "isto precisa do Windows 10 versão 2004 ou mais recente",
            ))?;
        rx.recv_timeout(Duration::from_secs(5)).context(tr!("Windows did not open the app's audio", "o Windows não abriu o áudio do app"))?;
        let mut hr = HRESULT(0);
        let mut unk = None;
        op.GetActivateResult(&mut hr, &mut unk)?;
        hr.ok().context(tr!("opening the app's audio", "abrindo o áudio do app"))?;
        let client: IAudioClient = unk.context(tr!("no audio client", "sem cliente de áudio"))?.cast()?;
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            200_000, // 20 ms
            0,
            &fmt,
            None,
        )?;
        Ok(client)
    }
}

/// Interleaved stereo samples from one app, waiting to be mixed.
type Pending = Arc<Mutex<VecDeque<i16>>>;

/// Runs one client until `alive` says stop, appending what it records to `q`.
fn record(client: IAudioClient, q: Pending, alive: impl Fn() -> bool) -> Result<()> {
    unsafe {
        let ev = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(ev)?;
        let cap: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        while alive() {
            if WaitForSingleObject(ev, 100) != WAIT_OBJECT_0 {
                continue;
            }
            loop {
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                if cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() || frames == 0 {
                    break;
                }
                let n = frames as usize * 2;
                let mut g = q.lock().unwrap();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    g.extend(std::iter::repeat_n(0, n));
                } else {
                    g.extend(std::slice::from_raw_parts(data as *const i16, n));
                }
                // Never hold more than 200 ms.
                let cap_len = RATE as usize / 5 * 2;
                if g.len() > cap_len {
                    let excess = g.len() - cap_len;
                    g.drain(..excess);
                }
                drop(g);
                let _ = cap.ReleaseBuffer(frames);
            }
        }
        let _ = client.Stop();
        let _ = CloseHandle(ev);
    }
    Ok(())
}

/// One app being recorded (or, in exclude mode, everything but it).
struct Source {
    /// (process id, include its tree)
    key: (u32, bool),
    q: Pending,
    stop: Arc<AtomicBool>,
    primed: bool,
}

/// What to record right now: (root process, include) pairs.
///
/// Windows can leave out only one process tree per recording, so leaving out
/// several apps records every *other* app with sound instead; the list is
/// checked again every two seconds, so apps that start later are picked up.
fn wanted(pick: &AppAudio) -> Vec<(u32, bool)> {
    let procs = processes();
    let me = std::process::id();
    let mut v: Vec<(u32, bool)> = match pick {
        AppAudio::All => Vec::new(),
        AppAudio::Only(exes) => exes.iter().flat_map(|e| roots_of(&procs, e)).map(|p| (p, true)).collect(),
        AppAudio::Except(exes) if exes.len() == 1 => {
            let roots = roots_of(&procs, &exes[0]);
            if roots.is_empty() {
                // Not running: nothing to leave out (it is checked again later).
                vec![(me, false)]
            } else {
                // Several separate copies: leave out the one with a sound session.
                let playing = session_pids(eRender)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(p, _)| app_root(&procs, p))
                    .find(|r| roots.contains(r));
                vec![(playing.unwrap_or(roots[0]), false)]
            }
        }
        AppAudio::Except(exes) => session_pids(eRender)
            .unwrap_or_default()
            .into_iter()
            .map(|(p, _)| app_root(&procs, p))
            .filter(|&r| {
                r != me
                    && procs
                        .get(&r)
                        .is_some_and(|p| !exes.iter().any(|e| e.eq_ignore_ascii_case(&p.exe)))
            })
            .map(|r| (r, true))
            .collect(),
    };
    v.sort();
    v.dedup();
    v
}

/// Starts recording the apps `pick` names and sends their mix to `tx`.
pub fn capture_apps(pick: &AppAudio, tx: mpsc::Sender<Chunk>) -> Result<String> {
    let names = |v: &[String]| v.iter().map(|e| e.trim_end_matches(".exe")).collect::<Vec<_>>().join(", ");
    let label = match pick {
        AppAudio::All => bail!(tr!("no apps chosen", "nenhum app escolhido")),
        AppAudio::Only(v) => trf!("only {}", "só {}", names(v)),
        AppAudio::Except(v) => trf!("everything except {}", "tudo, menos {}", names(v)),
    };
    let sources: Arc<Mutex<Vec<Source>>> = Arc::default();
    let failed: Arc<Mutex<HashSet<(u32, bool)>>> = Arc::default();
    // The first round reports whether recording works at all.
    let first = sync(pick, &sources, &failed, &tx)?;
    {
        let (pick, sources, tx) = (pick.clone(), sources.clone(), tx.clone());
        std::thread::spawn(move || {
            while !tx.is_closed() {
                std::thread::sleep(Duration::from_secs(2));
                let _ = sync(&pick, &sources, &failed, &tx);
            }
            for s in sources.lock().unwrap().drain(..) {
                s.stop.store(true, Relaxed);
            }
        });
    }
    std::thread::spawn(move || mix(sources, tx));
    let waiting = matches!(pick, AppAudio::Only(_)) && first == 0;
    Ok(format!("{label}{} ({RATE} Hz)", if waiting { " (none running yet)" } else { "" }))
}

/// Starts recorders for newly wanted apps and stops the ones no longer wanted.
/// Returns how many are recording; an error only if none could start.
fn sync(
    pick: &AppAudio,
    sources: &Mutex<Vec<Source>>,
    failed: &Mutex<HashSet<(u32, bool)>>,
    tx: &mpsc::Sender<Chunk>,
) -> Result<usize> {
    let want = wanted(pick);
    let mut new = Vec::new();
    {
        let mut s = sources.lock().unwrap();
        s.retain(|src| {
            let keep = want.contains(&src.key);
            if !keep {
                src.stop.store(true, Relaxed);
            }
            keep
        });
        let failed = failed.lock().unwrap();
        for &k in &want {
            if !s.iter().any(|src| src.key == k) && !failed.contains(&k) {
                new.push(k);
            }
        }
    }
    // Start the new ones in parallel; each opens in a few milliseconds.
    let (rtx, rrx) = channel::<((u32, bool), Result<Source>)>();
    for &key in &new {
        let (rtx, tx) = (rtx.clone(), tx.clone());
        std::thread::spawn(move || {
            com();
            match loopback_client(key.0, key.1) {
                Ok(c) => {
                    let q: Pending = Arc::default();
                    let stop = Arc::new(AtomicBool::new(false));
                    let src = Source { key, q: q.clone(), stop: stop.clone(), primed: false };
                    let _ = rtx.send((key, Ok(src)));
                    drop(rtx); // the caller waits for every new recorder to report
                    if let Err(e) = record(c, q, || !stop.load(Relaxed) && !tx.is_closed()) {
                        eprintln!("app audio stopped: {e:#}");
                    }
                }
                Err(e) => {
                    let _ = rtx.send((key, Err(e)));
                }
            }
        });
    }
    drop(rtx);
    let mut first_err = None;
    for (key, r) in rrx.iter() {
        match r {
            Ok(src) => sources.lock().unwrap().push(src),
            Err(e) => {
                // Don't retry this one every two seconds (e.g. a protected process).
                failed.lock().unwrap().insert(key);
                first_err = first_err.or(Some(e));
            }
        }
    }
    let n = sources.lock().unwrap().len();
    match first_err {
        Some(e) if n == 0 => Err(e),
        _ => Ok(n),
    }
}

/// Every 10 ms sends 10 ms of the apps' sound added together. An app's queue is
/// only drawn from once it holds 20 ms, so small delivery jitter doesn't click.
fn mix(sources: Arc<Mutex<Vec<Source>>>, tx: mpsc::Sender<Chunk>) {
    let per = RATE as usize / 100 * 2;
    let start = Instant::now();
    let mut sent: u64 = 0;
    while !tx.is_closed() {
        let due = start.elapsed().as_millis() as u64 / 10;
        if sent >= due {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        // Fell far behind (the PC was suspended): don't catch up in a burst.
        if due - sent > 10 {
            sent = due - 1;
        }
        sent += 1;
        let mut acc = vec![0i32; per];
        for src in sources.lock().unwrap().iter_mut() {
            let mut q = src.q.lock().unwrap();
            if !src.primed && q.len() >= per * 2 {
                src.primed = true;
            }
            if !src.primed {
                continue;
            }
            let n = per.min(q.len());
            for (a, s) in acc.iter_mut().zip(q.drain(..n)) {
                *a += s as i32;
            }
            if q.is_empty() {
                src.primed = false;
            }
            // Keep latency low if this app's clock runs a little fast.
            if q.len() > per * 6 {
                let excess = q.len() - per * 2;
                q.drain(..excess);
            }
        }
        let pcm = acc.into_iter().map(|s| s.clamp(i16::MIN as i32, i16::MAX as i32) as i16).collect();
        let _ = tx.try_send(Chunk { rate: RATE, pcm });
    }
}

/// Global `Ctrl+Shift+P` hotkey on Windows so the host can pause/resume even
/// when another window (a game, browser, or password prompt) has focus.
pub struct GlobalHotkey {
    tid: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        unsafe {
            let _ = PostThreadMessageW(self.tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn register_pause_hotkey(on_press: impl Fn() + Send + 'static) -> Option<GlobalHotkey> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    let (tx, rx) = std::sync::mpsc::sync_channel::<Option<u32>>(1);
    let thread = std::thread::spawn(move || unsafe {
        let tid = GetCurrentThreadId();
        let mods = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
        if RegisterHotKey(None, 1, mods, b'P' as u32).is_err() {
            let _ = tx.send(None);
            return;
        }
        let _ = tx.send(Some(tid));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                on_press();
            }
        }
        let _ = UnregisterHotKey(None, 1);
    });
    match rx.recv().ok().flatten() {
        Some(tid) => Some(GlobalHotkey { tid, thread: Some(thread) }),
        None => {
            let _ = thread.join();
            None
        }
    }
}

/// The screen (`Monitor::index`) showing most of a window from `windows()`
/// (its `hwnd=0x...` id), for "the sound of the apps on this screen".
pub fn window_monitor(id: &str, monitors: &[Monitor]) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
    let hwnd = usize::from_str_radix(id.strip_prefix("hwnd=0x")?, 16).ok()?;
    let m = unsafe { MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONULL) };
    if m.0.is_null() {
        return None;
    }
    monitors.iter().find(|x| x.handle == m.0 as usize as u64).map(|x| x.index)
}

/// Visible top-level windows on Windows: `(hwnd=0x..., title, exe_name)`.
pub fn windows() -> Vec<(String, String, String)> {
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, GW_OWNER,
    };

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return true.into();
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.0.is_null()) {
                return true.into();
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return true.into();
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err()
                || rect.right - rect.left <= 0
                || rect.bottom - rect.top <= 0
            {
                return true.into();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let n = GetWindowTextW(hwnd, &mut buf);
            if n <= 0 {
                return true.into();
            }
            let title = String::from_utf16_lossy(&buf[..n as usize]);
            if title == "Program Manager" || title == "Windows Input Experience" {
                return true.into();
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let exe = if pid != 0 {
                if let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let mut pbuf = vec![0u16; 260];
                    let mut plen = pbuf.len() as u32;
                    let name = if QueryFullProcessImageNameW(
                        proc,
                        PROCESS_NAME_FORMAT(0),
                        windows::core::PWSTR(pbuf.as_mut_ptr()),
                        &mut plen,
                    )
                    .is_ok()
                    {
                        let full = String::from_utf16_lossy(&pbuf[..plen as usize]);
                        full.rsplit('\\').next().unwrap_or("").to_string()
                    } else {
                        String::new()
                    };
                    let _ = CloseHandle(proc);
                    name
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            let list = &mut *(lparam.0 as *mut Vec<(String, String, String)>);
            list.push((format!("hwnd=0x{:x}", hwnd.0 as usize), title, exe));
            true.into()
        }
    }

    let mut list: Vec<(String, String, String)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// A small picture for the Host tab's Share choices: BGRA, top row first.
pub struct Thumb {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

/// The size `(w, h)` fits in `max` keeping its shape.
fn fit(w: i32, h: i32, max: (u32, u32)) -> (i32, i32) {
    let s = (max.0 as f32 / w as f32).min(max.1 as f32 / h as f32).min(1.0);
    (((w as f32 * s).round() as i32).max(1), ((h as f32 * s).round() as i32).max(1))
}

/// Scales `src`'s `(x, y, w, h)` into a new picture at most `max` big.
unsafe fn shrink(
    src: windows::Win32::Graphics::Gdi::HDC,
    (x, y, w, h): (i32, i32, i32, i32),
    max: (u32, u32),
) -> Option<Thumb> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, SelectObject, SetBrushOrgEx,
        SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, SRCCOPY,
    };
    if w <= 0 || h <= 0 {
        return None;
    }
    let (tw, th) = fit(w, h, max);
    let mut bgra = vec![0u8; (tw * th * 4) as usize];
    unsafe {
        let mem = CreateCompatibleDC(Some(src));
        let bmp = CreateCompatibleBitmap(src, tw, th);
        let old = SelectObject(mem, bmp.into());
        SetStretchBltMode(mem, HALFTONE);
        let _ = SetBrushOrgEx(mem, 0, 0, None);
        let copied = StretchBlt(mem, 0, 0, tw, th, Some(src), x, y, w, h, SRCCOPY).as_bool();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw,
                biHeight: -th,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = GetDIBits(mem, bmp, 0, th as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        if !copied || rows == 0 {
            return None;
        }
    }
    for p in bgra.chunks_exact_mut(4) {
        p[3] = 255;
    }
    Some(Thumb { w: tw as u32, h: th as u32, bgra })
}

/// A small picture of a screen (its `Monitor::handle`).
pub fn screen_thumb(handle: u64, max: (u32, u32)) -> Option<Thumb> {
    use windows::Win32::Graphics::Gdi::{GetDC, GetMonitorInfoW, ReleaseDC, HMONITOR, MONITORINFO};
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(HMONITOR(handle as usize as *mut _), &mut info) }.as_bool() {
        return None;
    }
    let r = info.rcMonitor;
    unsafe {
        let screen = GetDC(None);
        let t = shrink(screen, (r.left, r.top, r.right - r.left, r.bottom - r.top), max);
        ReleaseDC(None, screen);
        t
    }
}

/// A small picture of a window (`hwnd=0x…`), what it draws with DirectX too.
pub fn window_thumb(id: &str, max: (u32, u32)) -> Option<Thumb> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS, PW_CLIENTONLY};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    const PW_RENDERFULLCONTENT: u32 = 2;
    let hwnd = HWND(usize::from_str_radix(id.strip_prefix("hwnd=0x")?, 16).ok()? as *mut _);
    let mut r = RECT::default();
    unsafe { GetClientRect(hwnd, &mut r) }.ok()?;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 1 || h <= 1 {
        return None;
    }
    unsafe {
        let screen = GetDC(Some(hwnd));
        let full = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(full, bmp.into());
        let printed = PrintWindow(hwnd, full, PRINT_WINDOW_FLAGS(PW_CLIENTONLY.0 | PW_RENDERFULLCONTENT)).as_bool();
        let t = if printed { shrink(full, (0, 0, w, h), max) } else { None };
        SelectObject(full, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(full);
        ReleaseDC(Some(hwnd), screen);
        t
    }
}
