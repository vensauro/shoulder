# devtools-mcp

Lets agents (and scripts) use the running app without computer use: read what
the window shows, click, type, press keys, take screenshots.

Two parts:

- **The control port** in the app (`src/ui/devtools.rs`), only in builds with
  `--features devtools`. Line-delimited JSON on `127.0.0.1:47357`
  (`SHOULDER_DEVTOOLS_PORT` to change it).
- **This MCP server**, which builds and starts the app and forwards tools to the
  port. `.mcp.json` at the repo root registers it for Claude Code.

## MCP tools

`app_start` (builds into `target/devtools`, then opens the app; again after code
changes), `app_stop`, `app_snapshot`, `app_click`, `app_type`, `app_key`,
`app_scroll`, `app_drag`, `app_hover`, `app_action`, `app_actions`, `app_screenshot` (Windows only),
`app_logs`.

## Without MCP

```sh
cargo build --features devtools --target-dir target/devtools
target/devtools/debug/shoulder &
exec 3<>/dev/tcp/127.0.0.1/47357
echo '{"cmd":"snapshot"}' >&3; head -1 <&3
echo '{"cmd":"click","id":"tab-host"}' >&3; head -1 <&3
echo '{"cmd":"type","field":"nick","text":"someone","replace":true}' >&3; head -1 <&3
echo '{"cmd":"key","keys":"enter"}' >&3; head -1 <&3
echo '{"cmd":"screenshot"}' >&3; head -1 <&3   # {"path": "...png", ...}
echo '{"cmd":"quit"}' >&3; head -1 <&3
```

## Making new UI reachable

Clickable things built with `big_button`, `chip`, `tab_button`, `icon_button` or `pin_box`
are tagged already. Anything else clickable needs
`.tag("button", "some-id", "What it says")` (the `Tagged` trait in
`src/ui/mod.rs`); it does nothing in normal builds.
