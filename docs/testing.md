# Testing (QA)

What is checked by itself, what to check by hand before a release, and how to find out why a stream
stutters.

## Automatic tests

```sh
cargo test
```

They cover encryption, links, settings from older versions, codec choice, the automatic bitrate,
video parsing, colors and version numbers. They don't cover the screens, real capture, or a full
stream between two computers.

Two more need ffmpeg or measure speed, so they only run when asked:

```sh
cargo test --release -- --ignored --nocapture
```

GitHub Actions runs the tests on Windows and Linux **only when a `v*` tag is pushed** (or the
*release* workflow is started by hand), not on pull requests. Run them yourself before merging.

## Before a release

Two computers are best. One is enough for most of it: open the app twice, or use **Show preview**.

**Start**
- [ ] With an empty settings folder (`SHOULDER_DATA=<new folder>`), the app asks for a server; both
      Continue and Skip work.
- [ ] Without ffmpeg, the app says so (and offers to download it on Windows).

- [ ] In both languages (Settings → Language), no text is cut off and none is left in the other one.

**Stream**
- [ ] A screen, a window and a device each go live.
- [ ] Friends hear the game, and don't hear themselves with "Everything except voice chat".
- [ ] The camera shows in the corner, and turns off and on.
- [ ] Pause freezes the picture and mutes the sound; Resume brings both back.
- [ ] The stream survives a game going fullscreen or a resolution change.
- [ ] Windows: hidden to the tray, the stream goes on, and the icon opens the window, pauses and stops.
      Restarting Explorer brings the icon back. If the server goes away, a notification says so.

**Watch**
- [ ] By name, by pasted link, and by **Open in the app** from the browser page.
- [ ] In Chrome or Edge with **Watch here**.
- [ ] Opened before the streamer is live, it waits and then starts.
- [ ] Stopping removes the friend from the streamer's list at once.
- [ ] Fullscreen, mute, volume and stats work, and volume is remembered.
- [ ] Ctrl+scroll zooms where the mouse is, dragging moves the picture, and 0 shows all of it, in the app
      and in the browser. Scrolling without Ctrl still changes the volume in the app.
- [ ] Minimized for a few seconds, the sound goes on and the picture is back within about a second of
      restoring the window, with a note saying why it waited.

**Passwords**
- [ ] Streaming with a wrong server password is refused; watching works without it.
- [ ] A stream with a password asks for it, in the app and in the browser. A wrong one says so.
- [ ] The copied link contains neither password.

**Different versions**
- [ ] The new app works with the server version people are running now, and the previous app works
      with the new server.

**Update**
- [ ] After publishing, the previous version shows **Update to vX**, updates and restarts.

## What has been tried

| | |
|---|---|
| Windows streaming and watching | RTX 5060 Ti: a steady 60 fps at 1080p and 720p, nothing skipped, viewer memory flat over time. |
| Two viewers on the streamer's own PC | 1080p60 at 10 Mbps: both at 60 fps, a few ms behind live, under one CPU core each (7 to 8 fps with CPU decoding). |
| Linux | The app's window, Wayland capture and cameras work. X11 capture, and AV1 from NVENC to NVDEC, tried under WSL. |
| Bad network | 50 ms and 1% loss, simulated: 60 fps at 6 Mbps. |
| Browser | Chrome and Edge. **Not tried:** Firefox and Safari. |

## When a stream stutters

Look at the log: **Settings → Open logs folder** (`%APPDATA%\shoulder\logs` or
`~/.config/shoulder/logs`; one file per run, the last 10 kept).

Each stage writes a line a second (encoder, send queue, arrival, decoder, window), and every dropped
frame has a line saying why. Times are UTC, so the streamer's and the friend's logs line up: ask for
both. The server writes its drops to its own output (`docker logs`).

## Test switches

| | |
|---|---|
| `SHOULDER_DATA=<folder>` | Separate settings, to run a second copy or start fresh. |
| `SHOULDER_TEST_PATTERN=1920x1080` | Send a moving test picture instead of the screen (Windows). |
| `SHOULDER_CC=cubic` | Use Cubic instead of BBR, to compare. |
| `SHOULDER_DEBUG=1` | Print the ffmpeg commands. |
| `SHOULDER_UPDATE_BASE=<url>` | Look for updates somewhere other than GitHub. |
| `shoulder watch <name> --headless` | No window: decode and print statistics. |
| `shoulder audio-meter` | Record the sound a stream would send and print its level. |

## Checking the screens

A build with the `devtools` feature can be read, clicked and photographed by scripts and agents: see
[devtools-mcp](../tools/devtools-mcp/README.md). It is never part of a release. The usability reviews
done this way, with what was fixed and what wasn't checked, are in [ux-review.md](ux-review.md).
