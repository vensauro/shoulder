//! An MCP server (stdio) that lets agents use shoulder like a person would:
//! build and start it, read what the window shows, click, type, press keys
//! and take screenshots. It talks to the app's devtools control port (see
//! `src/ui/devtools.rs`), which only builds with `--features devtools`.
//!
//! The app is built into `target/devtools`, apart from normal builds, so
//! switching between the two doesn't rebuild everything each time.

use base64::Engine;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_PORT: u16 = 47357;
/// Lines of the app's output kept for `app_logs`.
const LOG_LINES: usize = 3000;

const INSTRUCTIONS: &str = "Drives the shoulder desktop app (GPUI) without computer use. \
app_start builds it (cargo, features devtools) and opens it; it also restarts it after code changes. \
app_snapshot says what the window shows: the screen, field values, errors, and the elements with ids to click. \
Click by id (app_click), type into text fields (app_type), press keys for shortcuts (app_key), \
check the look with app_screenshot. The first build takes several minutes.";

fn port() -> u16 {
    std::env::var("SHOULDER_DEVTOOLS_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT)
}

/// The shoulder checkout: `SHOULDER_REPO`, or two folders up from this crate.
fn repo() -> PathBuf {
    if let Ok(r) = std::env::var("SHOULDER_REPO") {
        return r.into();
    }
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    here.canonicalize().unwrap_or(here)
}

fn hidden(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[derive(Default)]
struct App {
    child: Option<Child>,
    logs: Arc<Mutex<VecDeque<String>>>,
}

fn main() {
    let mut app = App::default();
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        // Notifications (no id) need no answer.
        let Some(id) = msg.get("id").cloned() else { continue };
        let method = msg["method"].as_str().unwrap_or_default();
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "shoulder-devtools", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => Ok(app.call(&msg["params"])),
            _ => Err(json!({ "code": -32601, "message": format!("no method {method}") })),
        };
        let reply = match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        };
        if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    // The agent went away: don't leave its app running.
    app.stop();
}

fn tools() -> Value {
    let target = json!({
        "id": { "type": "string", "description": "An element id from app_snapshot" },
        "x": { "type": "number", "description": "Window x in logical pixels (instead of id)" },
        "y": { "type": "number", "description": "Window y in logical pixels (instead of id)" },
    });
    let mut click = target.clone();
    click["count"] = json!({ "type": "integer", "description": "2 for a double click" });
    click["button"] = json!({ "type": "string", "enum": ["left", "right", "middle"] });
    let hover = target.clone();
    let mut scroll = target;
    scroll["dy"] = json!({ "type": "number", "description": "Pixels; negative scrolls down (default -200)" });
    scroll["dx"] = json!({ "type": "number" });
    let mut drag = scroll.clone();
    drag["dy"] = json!({ "type": "number", "description": "Pixels to move down" });
    drag["dx"] = json!({ "type": "number", "description": "Pixels to move right" });
    scroll["ctrl"] = json!({ "type": "boolean", "description": "Hold Ctrl (Cmd on macOS)" });
    json!([
        {
            "name": "app_start",
            "description": "Build shoulder with the devtools feature and open it (closing one opened before). \
                Use it again after changing code. Fails with the compiler errors if the build fails.",
            "inputSchema": { "type": "object", "properties": {
                "args": { "type": "array", "items": { "type": "string" },
                    "description": "Command-line arguments, e.g. [\"watch\", \"somenick\"]" },
                "build": { "type": "boolean", "description": "Build first (default true)" },
            } },
        },
        {
            "name": "app_stop",
            "description": "Close the app.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "app_snapshot",
            "description": "What the window shows now: screen (home/live/watching), tab, text field values, \
                errors, status, and the elements on screen (kind, id, label, bounds). Click elements by id.",
            "inputSchema": { "type": "object", "properties": {
                "all": { "type": "boolean", "description": "Also list elements scrolled out of view" },
            } },
        },
        {
            "name": "app_click",
            "description": "Click an element by id (from app_snapshot), or a point in the window.",
            "inputSchema": { "type": "object", "properties": click },
        },
        {
            "name": "app_type",
            "description": "Type text into a text field: the focused one, or `field` by name \
                (nick, password, my_nick, server, server_password, h_password).",
            "inputSchema": { "type": "object", "required": ["text"], "properties": {
                "text": { "type": "string" },
                "field": { "type": "string" },
                "replace": { "type": "boolean", "description": "Replace what the field holds (default: insert)" },
            } },
        },
        {
            "name": "app_key",
            "description": "Press keys, space-separated, e.g. \"enter\", \"escape\", \"ctrl-a backspace\", \"f\". \
                Triggers shortcuts and editing keys; use app_type for text.",
            "inputSchema": { "type": "object", "required": ["keys"], "properties": {
                "keys": { "type": "string" },
            } },
        },
        {
            "name": "app_scroll",
            "description": "Scroll at an element or a point.",
            "inputSchema": { "type": "object", "properties": scroll },
        },
        {
            "name": "app_drag",
            "description": "Drag with the left button from an element or a point, by dx and dy.",
            "inputSchema": { "type": "object", "properties": drag },
        },
        {
            "name": "app_hover",
            "description": "Move the mouse over an element or a point without clicking, then wait a moment: \
                shows hover styles and tooltips (take app_screenshot after).",
            "inputSchema": { "type": "object", "properties": hover },
        },
        {
            "name": "app_action",
            "description": "Dispatch a GPUI action by name to the focused element, e.g. \"shoulder::Back\". \
                app_actions lists them.",
            "inputSchema": { "type": "object", "required": ["name"], "properties": {
                "name": { "type": "string" },
                "data": { "description": "The action's fields, if it has any" },
            } },
        },
        {
            "name": "app_actions",
            "description": "List the GPUI actions the app knows.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "app_screenshot",
            "description": "A picture of the window, as it is now (Windows only).",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "app_logs",
            "description": "The end of the app's output and of its diagnostic log file.",
            "inputSchema": { "type": "object", "properties": {
                "lines": { "type": "integer", "description": "How many lines of each (default 60)" },
            } },
        },
    ])
}

fn text(s: impl Into<String>) -> Vec<Value> {
    vec![json!({ "type": "text", "text": s.into() })]
}

impl App {
    fn call(&mut self, params: &Value) -> Value {
        let name = params["name"].as_str().unwrap_or_default();
        let args = if params["arguments"].is_object() { params["arguments"].clone() } else { json!({}) };
        let r = match name {
            "app_start" => self.start(&args).map(text),
            "app_stop" => {
                self.stop();
                Ok(text("closed"))
            }
            "app_snapshot" => send(json!({ "cmd": "snapshot", "all": args["all"] })).map(|v| text(snapshot_text(v))),
            "app_click" => forward("click", args),
            "app_type" => forward("type", args),
            "app_key" => forward("key", args),
            "app_scroll" => forward("scroll", args),
            "app_drag" => forward("drag", args),
            "app_hover" => forward("hover", args),
            "app_action" => forward("action", args),
            "app_actions" => send(json!({ "cmd": "actions" })).map(|v| {
                let names: Vec<&str> =
                    v["actions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                text(names.join("\n"))
            }),
            "app_screenshot" => screenshot(),
            "app_logs" => Ok(text(self.logs(args["lines"].as_u64().unwrap_or(60) as usize))),
            _ => Err(format!("no tool {name}")),
        };
        match r {
            Ok(content) => json!({ "content": content }),
            Err(e) => json!({ "content": text(e), "isError": true }),
        }
    }

    fn start(&mut self, args: &Value) -> Result<String, String> {
        self.stop();
        let repo = repo();
        if args["build"].as_bool() != Some(false) {
            let out = hidden(
                Command::new("cargo")
                    .args(["build", "--features", "devtools", "--target-dir", "target/devtools"])
                    .args(["--message-format", "short", "--color", "never"])
                    .current_dir(&repo)
                    .stdin(Stdio::null()),
            )
            .output()
            .map_err(|e| format!("cannot run cargo: {e}"))?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                let lines: Vec<&str> = err.lines().filter(|l| !l.trim_start().starts_with("Compiling")).collect();
                let tail = &lines[lines.len().saturating_sub(80)..];
                return Err(format!("build failed:\n{}", tail.join("\n")));
            }
        }
        let exe = repo.join("target/devtools/debug").join(format!("shoulder{}", std::env::consts::EXE_SUFFIX));
        let extra: Vec<String> =
            args["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(String::from)).collect();
        let mut child = hidden(
            Command::new(&exe)
                .args(&extra)
                .env("SHOULDER_DEVTOOLS_PORT", port().to_string())
                .current_dir(&repo)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        self.logs.lock().unwrap().clear();
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)]
            .into_iter()
            .flatten()
        {
            let logs = self.logs.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines() {
                    let Ok(line) = line else { break };
                    let mut l = logs.lock().unwrap();
                    if l.len() == LOG_LINES {
                        l.pop_front();
                    }
                    l.push_back(line);
                }
            });
        }
        let pid = child.id();
        self.child = Some(child);
        // The port opens once the window is up.
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(60) {
            if let Some(Ok(Some(status))) = self.child.as_mut().map(|c| c.try_wait()) {
                self.child = None;
                return Err(format!("the app exited ({status}) before its window opened:\n{}", self.logs(40)));
            }
            if TcpStream::connect(("127.0.0.1", port())).is_ok() {
                return Ok(format!("started (pid {pid}); the window is open. Next: app_snapshot."));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(format!("the window did not open within a minute:\n{}", self.logs(40)))
    }

    /// Closes the app: the one this started, or any answering on the port.
    fn stop(&mut self) {
        let answered = send(json!({ "cmd": "quit" })).is_ok();
        if let Some(mut c) = self.child.take() {
            let since = Instant::now();
            while answered && since.elapsed() < Duration::from_secs(5) {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = c.kill();
            let _ = c.wait();
        } else if answered {
            // Someone else's: wait for the port to free up.
            let since = Instant::now();
            while since.elapsed() < Duration::from_secs(5) && TcpStream::connect(("127.0.0.1", port())).is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn logs(&self, n: usize) -> String {
        let mut s = String::new();
        {
            let l = self.logs.lock().unwrap();
            s.push_str(&format!("== app output (last {n} lines) ==\n"));
            for line in l.iter().skip(l.len().saturating_sub(n)) {
                s.push_str(line);
                s.push('\n');
            }
        }
        if let Ok(v) = send(json!({ "cmd": "snapshot" })) {
            if let Some(path) = v["log_file"].as_str() {
                if let Ok(log) = std::fs::read_to_string(path) {
                    let lines: Vec<&str> = log.lines().collect();
                    s.push_str(&format!("== {path} (last {n} lines) ==\n"));
                    for line in &lines[lines.len().saturating_sub(n)..] {
                        s.push_str(line);
                        s.push('\n');
                    }
                }
            }
        }
        s
    }
}

/// One command to the app's control port, and its answer.
fn send(req: Value) -> Result<Value, String> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port()));
    let mut conn = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|_| format!("the app is not running with devtools on port {}; use app_start", port()))?;
    conn.set_read_timeout(Some(Duration::from_secs(30))).ok();
    writeln!(conn, "{req}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(conn).read_line(&mut line).map_err(|e| format!("no answer from the app: {e}"))?;
    let v: Value = serde_json::from_str(&line).map_err(|e| format!("bad answer from the app: {e}"))?;
    match v["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(v),
    }
}

fn forward(cmd: &str, mut args: Value) -> Result<Vec<Value>, String> {
    args["cmd"] = json!(cmd);
    send(args).map(|v| text(v.to_string()))
}

/// The state as indented JSON, then one line per element.
fn snapshot_text(mut v: Value) -> String {
    let elements = v.as_object_mut().and_then(|o| o.remove("elements")).unwrap_or_default();
    let mut s = serde_json::to_string_pretty(&v).unwrap_or_default();
    s.push_str("\n\nelements (kind id \"label\" @x,y wxh):\n");
    for e in elements.as_array().into_iter().flatten() {
        s.push_str(&format!(
            "{} {} {} @{},{} {}x{}{}\n",
            e["kind"].as_str().unwrap_or("?"),
            e["id"].as_str().unwrap_or("-"),
            e["label"],
            e["x"],
            e["y"],
            e["w"],
            e["h"],
            if e["hidden"].as_bool() == Some(true) { " (scrolled out of view)" } else { "" },
        ));
    }
    s
}

fn screenshot() -> Result<Vec<Value>, String> {
    let v = send(json!({ "cmd": "screenshot" }))?;
    let path = v["path"].as_str().ok_or("no path in the answer")?;
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(vec![
        json!({ "type": "image", "data": data, "mimeType": "image/png" }),
        json!({ "type": "text", "text": format!("{}x{} px, saved at {path}", v["width"], v["height"]) }),
    ])
}
