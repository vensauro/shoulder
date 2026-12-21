# Command line

The app does all of this with buttons; the commands are for terminals, scripts and servers.
`shoulder <command> --help` lists every option.

| Command | |
|---|---|
| `shoulder` | Opens the app. |
| `shoulder host` | Streams your screen. |
| `shoulder watch <name or link>` | Opens the app straight into a stream. |
| `shoulder serve` | Runs a server (see [server.md](server.md)). |
| `shoulder devices` | Lists monitors, apps with sound, and cameras. |
| `shoulder encoders` | Shows which GPU encoders work, and with which codecs. |
| `shoulder get-ffmpeg` | Downloads ffmpeg into the app's folder (Windows). |

## Stream

```sh
shoulder host --nick ivens --server play.example.com --server-password <server's password>
```

The server and nick are remembered, so next time `shoulder host` is enough. (On the command line
the name friends type is called the *nick*.)

| Option | Default | |
|---|---|---|
| `--nick` | last used / user name | What friends type. Only one person can be live under a nick on a server. |
| `--password` | none | Stream password. Makes the video end-to-end encrypted. |
| `--server` | saved | Server address. `--local` makes this PC the server instead. |
| `--server-password` | | Needed if the server's owner set one. |
| `--bitrate` | `10M` | `6M`, `15M`, `8000k`… Each friend downloads this much. Lowered by itself while someone's connection can't carry it. |
| `--fps` | `60` | |
| `--height` | native | Downscale, e.g. `720` or `1080` (on the GPU on Windows). |
| `--encoder` | `auto` | `nvenc`, `amf`, `qsv`, `vaapi`, `x264`. `shoulder encoders` lists what works, and with which codecs. |
| `--codec` | `auto` | `av1`, `hevc` or `h264` to always send that one. Auto picks the best everyone can play. |
| `--monitor` | `0` | Which monitor (Windows). |
| `--capture` | `auto` | Linux: `wayland` (portal) or `x11`. Auto picks Wayland in a Wayland session. |
| `--window` | | Capture a specific window (title, app name, or id) instead of the whole screen (Windows, Linux X11). |
| `--device` | | Send a camera-like device instead of the screen: OBS Virtual Camera, a capture card, NVIDIA Broadcast (name or part of it). Encoded like the screen, at `--fps` and `--height`. |
| `--camera` | | Send this webcam beside the screen, shown in a corner (640×360, 30 fps, ~0.8 Mbps more per friend, H.264 on the CPU). `shoulder devices` lists cameras. |
| `--no-audio` | | Don't send sound. |
| `--audio-source` | default monitor | Linux PulseAudio/PipeWire source (`pactl list short sources`). |
| `--audio-except` | | Send everything except this app (repeat for more), e.g. `Discord.exe`. Windows, or Linux with PipeWire. |
| `--audio-only` | | Send only this app (repeat for more), e.g. `game.exe`. `shoulder devices` lists monitors, apps with sound and cameras. |

**On Wayland** the desktop asks once which screen or window to share; the choice is remembered.

## Watch

```sh
shoulder watch ivens --server play.example.com
shoulder watch "<a share link>"
```

| Option | |
|---|---|
| `--server` | Server address, saved for next time. Default: the last one used. |
| `--password` | The stream password, if the streamer set one. |
| `--fullscreen` | Start in fullscreen. |
| `--no-audio` | Don't play sound. |
| `--swdec` | Decode on the CPU, and ask for H.264. |
| `--bt601` | Read colors as BT.601 instead of BT.709, if they look wrong. |

## Environment variables

| Variable | |
|---|---|
| `SHOULDER_SERVER_PASSWORD` | Same as `host --server-password`. |
| `SHOULDER_ROOM_PASSWORD` | The stream password: same as `--password` on `host` and `watch`. |
| `SHOULDER_DATA` | The settings folder. Default: `%APPDATA%\shoulder` or `~/.config/shoulder`. |
| `SHOULDER_FFMPEG` | The ffmpeg to use. |
| `SHOULDER_NO_UPDATE=1` | Don't check for updates. |
| `SHOULDER_WEB_URL` | Point share links at another copy of the viewer page. |
| `SHOULDER_LOG=info` | Print what the app and GPUI are doing. |

For a server (`shoulder serve`):

| Variable | |
|---|---|
| `SHOULDER_PASSWORD` | The server password: needed to stream, not to watch. |
| `SHOULDER_LISTEN` | UDP address to listen on. Default `0.0.0.0:4433`. |
| `SHOULDER_PUBLIC` | The address people type; only changes what is printed. |
| `SHOULDER_DOMAIN`, `SHOULDER_ACME_JSON` | A domain, and the Traefik file with its certificate, so share links don't expire. |
| `SHOULDER_PAGE` | Where the browser viewer page is. Default with a domain: `https://<domain>/`. |

The ones used for testing are in [testing.md](testing.md#test-switches).
