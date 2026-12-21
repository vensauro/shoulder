//! Linux: sending only some apps' sound, through PipeWire.
//!
//! A silent virtual output ("shoulder-send") is created with `pactl`, and the
//! chosen apps' streams are linked to it with `pw-link` *in addition to* their
//! normal speakers, so you keep hearing everything at the same latency. Its
//! monitor is recorded with `parec` like the whole-system sound. The streams
//! are looked at again every second (`pw-dump`), so apps that start playing
//! later are included too. Needs PipeWire (the default on current Ubuntu,
//! Fedora, Arch, Debian 12+…) with `pipewire-pulse`.

use crate::audio::{AppAudio, Chunk, SoundApp};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;

const SINK: &str = "shoulder_send";

fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| trf!("could not run {cmd}", "não foi possível rodar {cmd}"))?;
    if !out.status.success() {
        bail!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// PipeWire's tools are there and the sound server is PipeWire.
pub fn available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        run("pw-link", &["--version"]).is_ok()
            && run("pactl", &["info"]).is_ok_and(|s| s.contains("PipeWire"))
            && run("pw-dump", &["--version"]).is_ok()
    })
}

fn prop<'a>(o: &'a Value, key: &str) -> Option<&'a Value> {
    o.pointer("/info/props").and_then(|p| p.get(key))
}

fn prop_str(o: &Value, key: &str) -> Option<String> {
    match prop(o, key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn prop_u32(o: &Value, key: &str) -> Option<u32> {
    prop_str(o, key)?.parse().ok()
}

fn is(o: &Value, kind: &str) -> bool {
    o.get("type").and_then(Value::as_str) == Some(kind)
}

/// An app's playback stream.
struct Stream {
    id: u32,
    app: String,
    pid: Option<u32>,
    running: bool,
}

/// What the graph looks like: app streams, ports and links.
struct Graph {
    streams: Vec<Stream>,
    /// (port id, node id, output?, channel)
    ports: Vec<(u32, u32, bool, String)>,
    links: HashSet<(u32, u32)>,
    sink: Option<u32>,
}

/// The app name shown and remembered: the executable, else the stream's app name.
fn app_name(o: &Value) -> Option<String> {
    prop_str(o, "application.process.binary").or_else(|| prop_str(o, "application.name"))
}

fn graph() -> Result<Graph> {
    // pw-dump prints one JSON array, then more if the graph changed while it ran:
    // apply them in order (an object with "info": null was removed).
    let out = run("pw-dump", &[])?;
    let mut by_id: BTreeMap<u64, Value> = BTreeMap::new();
    for batch in serde_json::Deserializer::from_str(&out).into_iter::<Vec<Value>>() {
        for o in batch.context("reading pw-dump")? {
            let Some(id) = o.get("id").and_then(Value::as_u64) else { continue };
            if o.get("info").is_some_and(Value::is_null) {
                by_id.remove(&id);
            } else {
                by_id.insert(id, o);
            }
        }
    }
    let all: Vec<Value> = by_id.into_values().collect();
    let mut g = Graph { streams: Vec::new(), ports: Vec::new(), links: HashSet::new(), sink: None };
    for o in &all {
        let Some(id) = o.get("id").and_then(Value::as_u64).map(|i| i as u32) else { continue };
        if is(o, "PipeWire:Interface:Node") {
            let class = prop_str(o, "media.class").unwrap_or_default();
            if class == "Stream/Output/Audio" {
                let Some(app) = app_name(o) else { continue };
                g.streams.push(Stream {
                    id,
                    app,
                    pid: prop_u32(o, "application.process.id"),
                    running: o.pointer("/info/state").and_then(Value::as_str) == Some("running"),
                });
            } else if prop_str(o, "node.name").as_deref() == Some(SINK) {
                g.sink = Some(id);
            }
        } else if is(o, "PipeWire:Interface:Port") {
            let Some(node) = prop_u32(o, "node.id") else { continue };
            let output = match o.pointer("/info/direction").and_then(Value::as_str) {
                Some(d) => d == "output",
                None => prop_str(o, "port.direction").as_deref() == Some("out"),
            };
            if prop_str(o, "port.monitor").as_deref() == Some("true") {
                continue;
            }
            let ch = prop_str(o, "audio.channel").unwrap_or_else(|| "MONO".into());
            g.ports.push((id, node, output, ch));
        } else if is(o, "PipeWire:Interface:Link") {
            let out = o.pointer("/info/output-port-id").and_then(Value::as_u64);
            let inp = o.pointer("/info/input-port-id").and_then(Value::as_u64);
            if let (Some(a), Some(b)) = (out, inp) {
                g.links.insert((a as u32, b as u32));
            }
        }
    }
    Ok(g)
}

/// Apps playing (or that played) sound, playing ones first.
pub fn audio_apps() -> Vec<SoundApp> {
    let Ok(g) = graph() else { return Vec::new() };
    let me = std::process::id();
    let mut by: BTreeMap<String, SoundApp> = BTreeMap::new();
    for s in g.streams.iter().filter(|s| s.pid != Some(me)) {
        let a = by.entry(s.app.to_lowercase()).or_insert(SoundApp { exe: s.app.clone(), active: false });
        a.active |= s.running;
    }
    let mut v: Vec<SoundApp> = by.into_values().collect();
    v.sort_by_key(|a| (!a.active, a.exe.to_lowercase()));
    v
}

fn wanted(pick: &AppAudio, s: &Stream) -> bool {
    let matches = |list: &[String]| list.iter().any(|e| e.eq_ignore_ascii_case(&s.app));
    s.pid != Some(std::process::id())
        && match pick {
            AppAudio::All => true,
            AppAudio::Only(v) => matches(v),
            AppAudio::Except(v) => !matches(v),
        }
}

/// Links every wanted stream's outputs to the virtual output's inputs.
fn link_wanted(pick: &AppAudio) -> Result<()> {
    let g = graph()?;
    let sink = g.sink.context("the shoulder-send output disappeared")?;
    let sink_in: Vec<&(u32, u32, bool, String)> = g.ports.iter().filter(|p| p.1 == sink && !p.2).collect();
    for s in g.streams.iter().filter(|s| wanted(pick, s)) {
        for (out, _, _, ch) in g.ports.iter().filter(|p| p.1 == s.id && p.2) {
            // Same channel; a mono stream goes to both sides.
            for (inp, ..) in sink_in.iter().filter(|p| &p.3 == ch || ch == "MONO") {
                if !g.links.contains(&(*out, *inp)) {
                    let _ = run("pw-link", &[&out.to_string(), &inp.to_string()]);
                }
            }
        }
    }
    Ok(())
}

/// The loaded virtual output's module, while sending.
static MODULE: Mutex<Option<String>> = Mutex::new(None);

/// Removes the virtual output now. Runs when sending stops; call it too before
/// the program exits, which may be sooner than the watcher notices.
pub fn cleanup() {
    if let Some(m) = MODULE.lock().unwrap().take() {
        let _ = run("pactl", &["unload-module", &m]);
    }
}

/// Removes virtual outputs left behind by an earlier run that didn't end cleanly.
fn unload_stale() {
    if let Ok(list) = run("pactl", &["list", "short", "modules"]) {
        for l in list.lines().filter(|l| l.contains(&format!("sink_name={SINK}"))) {
            if let Some(id) = l.split_whitespace().next() {
                let _ = run("pactl", &["unload-module", id]);
            }
        }
    }
}

/// Starts sending only the apps `pick` names.
pub fn capture_apps(pick: &AppAudio, tx: mpsc::Sender<Chunk>) -> Result<String> {
    if !available() {
        bail!(tr!(
            "choosing apps' sound on Linux needs PipeWire with pipewire-pulse (pw-link, pw-dump, pactl)",
            "escolher o som dos apps no Linux precisa do PipeWire com pipewire-pulse (pw-link, pw-dump, \
             pactl)",
        ));
    }
    unload_stale();
    let default = run("pactl", &["get-default-sink"]).map(|s| s.trim().to_string()).ok();
    let module = run("pactl", &[
        "load-module",
        "module-null-sink",
        &format!("sink_name={SINK}"),
        "sink_properties=device.description=shoulder-send",
    ])?
    .trim()
    .to_string();
    // A new output must not become the one everything plays to.
    if let Some(d) = default.filter(|d| !d.is_empty()) {
        let _ = run("pactl", &["set-default-sink", &d]);
    }
    let setup = || -> Result<String> {
        // The node and its ports show up a moment after the module loads.
        for _ in 0..40 {
            let g = graph()?;
            if g.sink.is_some_and(|s| g.ports.iter().filter(|p| p.1 == s && !p.2).count() >= 2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        link_wanted(pick)?;
        crate::audio::linux_parec(Some(format!("{SINK}.monitor")), tx.clone())
    };
    *MODULE.lock().unwrap() = Some(module);
    if let Err(e) = setup() {
        cleanup();
        return Err(e);
    }
    let pick2 = pick.clone();
    std::thread::spawn(move || {
        while !tx.is_closed() {
            std::thread::sleep(Duration::from_secs(1));
            if let Err(e) = link_wanted(&pick2) {
                eprintln!("app sound: {e:#}");
            }
        }
        cleanup();
    });
    let names = |v: &[String]| v.join(", ");
    Ok(match pick {
        AppAudio::All => tr!("everything", "tudo").into(),
        AppAudio::Only(v) => trf!("only {} (PipeWire)", "só {} (PipeWire)", names(v)),
        AppAudio::Except(v) => trf!("everything except {} (PipeWire)", "tudo, menos {} (PipeWire)", names(v)),
    })
}
