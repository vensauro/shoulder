# shoulder

Native screen sharing for playing games with friends: no browser, no WebRTC.
It is a Rust rewrite of the idea behind [Overshoulder](https://github.com/dionatansimioni/overshoulder),
built because sharing a game through a browser stutters on some machines (especially Linux,
where browsers often decode video on the CPU and drop frames).

```
host PC                                   relay                         friends
screen ─▶ ffmpeg (GPU capture + NVENC/AMF/QSV/VAAPI/x264)
          ─▶ H.264 ─▶ encrypt (room key) ─▶ QUIC ─▶ fan-out ─▶ QUIC ─▶ decrypt ─▶ ffmpeg decode ─▶ wgpu window
game audio (WASAPI loopback / PipeWire monitor) ─────────────────────────────────▶ speakers
```

- **Low latency by design:** hardware encoders in ultra-low-latency mode, no B-frames, a frame is sent
  the moment the encoder writes it, and every queue keeps only the newest data. A viewer or uplink that
  can't keep up skips to the next keyframe (at most 2 s away) instead of building delay.
- **End-to-end encrypted:** the room key lives only in the link after `#`. The relay forwards
  ciphertext (XChaCha20-Poly1305) it cannot read.
- **No certificates or domains needed:** the link pins the server's self-signed certificate (`fp=`).
- **One upload, many viewers:** the host sends one copy; the relay copies it to each friend.
- **GPU everywhere it matters:** Windows capture stays on the GPU (Desktop Duplication into NVENC/AMF,
  including downscaling); the viewer converts YUV to RGB in a shader, so the CPU only copies planes.

Tested: Windows host with NVENC at 1080p60 and 720p60 (steady 60 fps, nothing skipped); Linux viewer
(Ubuntu) watching a Windows host over the LAN at 60 fps; Linux host (x11grab + x264) watched from Windows.

## Install

Needs **ffmpeg** on every machine (it does the encoding and decoding).

- Windows: `winget install Gyan.FFmpeg`
- Linux: `sudo apt install ffmpeg pulseaudio-utils` (`pulseaudio-utils` provides `parec`, used to send
  game audio; it works on PipeWire too)

Ready-made binaries are in `dist/` (`shoulder-windows-x86_64.exe`, and `shoulder-linux-x86_64`, which
needs glibc 2.39+, e.g. Ubuntu 24.04, Fedora 40, Arch; on Linux, `chmod +x` it first). Or build:

Build (Rust 1.80+):

```sh
cargo build --release          # binary in target/release/shoulder(.exe)
```

On Linux the build also needs `sudo apt install build-essential pkg-config libasound2-dev`.

## Use

**Host** (the one playing):

```sh
shoulder host
```

It prints a `shoulder://…` link. Send it to your friends. With no `--server`, your PC is also the server.

**Friends:**

```sh
shoulder watch "shoulder://192.168.1.15:4433/k6hq…#k=…&fp=…"
```

Keep the quotes: the link contains `&`. In the window: **F11**, **F** or **double-click** for fullscreen,
**Esc** to leave it.

### Friends outside your network

The host listens on **UDP 4433**. Pick one:

1. **Port forward** UDP 4433 on your router to your PC, then `shoulder host --public <your public IP>`.
2. **Tailscale / ZeroTier** on everyone's PC (no router changes): `shoulder host --public <your Tailscale IP>`.
3. **A VPS relay** (best when several friends watch, since your upload is used only once):
   ```sh
   # on the VPS (open UDP 4433 in its firewall)
   shoulder serve --public your.vps.example --password something-long
   # on your PC, with the server link it printed
   shoulder host --server "shoulder://your.vps.example:4433/#fp=…" --password something-long
   ```

### Host options

| Option | Default | |
|---|---|---|
| `--bitrate` | `10M` | Video bitrate (`6M`, `15M`, `8000k`). Each friend downloads this much. |
| `--fps` | `60` | Frames per second. |
| `--height` | native | Downscale, e.g. `720` or `1080`. |
| `--encoder` | `auto` | `nvenc`, `amf`, `qsv`, `vaapi` (Linux), `x264`. `shoulder encoders` shows which work. |
| `--monitor` | `0` | Which monitor (Windows). |
| `--display` | `$DISPLAY` | X11 display to capture (Linux). |
| `--room` | random | A fixed room name keeps the same link across sessions. |
| `--no-audio` | | Don't send sound. |
| `--audio-source` | default monitor | PulseAudio/PipeWire source (Linux; list them with `pactl list short sources`). |

### Viewer options

| Option | |
|---|---|
| `--fullscreen` | Start in fullscreen. |
| `--hwdec` | Decode on the GPU (useful for 4K or weak CPUs). |
| `--no-audio` | Don't play sound. |
| `--bt601` | If colors look slightly off with an unusual encoder. |

## Limits (for now)

- **Linux host on Wayland:** capture uses X11 (`x11grab`). On a Wayland session it only sees
  XWayland windows; log into an X11 session to host from Linux. Watching works fine on Wayland.
- **Windows host:** Desktop Duplication needs ffmpeg 6+ (winget installs 8). Exclusive-fullscreen games
  can show black on some drivers; use borderless windowed.
- **Audio** is sent as uncompressed PCM (about 1.5 Mbps), and the whole system's sound goes out, not
  only the game's.
- Not ported from Overshoulder: voice chat, text chat, webcam overlay, accounts/2FA/SSO, invitations and
  moderation, recording. Use Discord or similar for voice alongside it.
- H.264 only (AV1/HEVC would need a different container than FLV between ffmpeg and shoulder).

## How it works

| File | Role |
|---|---|
| `src/host.rs` | Starts ffmpeg, reads its FLV output tag by tag, encrypts and sends each frame |
| `src/capture.rs` | Picks a working encoder and builds the ffmpeg capture command |
| `src/relay.rs` | Rooms, host ownership, per-viewer queues that drop to the next keyframe |
| `src/viewer.rs` | Receives, decrypts, feeds the ffmpeg decoder, reads raw YUV frames back |
| `src/render.rs`, `src/yuv.wgsl` | winit window, wgpu YUV-to-RGB rendering with letterboxing |
| `src/audio.rs` | Loopback capture (WASAPI / parec), resampling playback buffer |
| `src/crypto.rs`, `src/link.rs`, `src/tls.rs`, `src/proto.rs` | Encryption, links, pinned QUIC/TLS, wire format |

Certificates and saved rooms are kept in `%APPDATA%\shoulder` or `~/.config/shoulder`
(override with `SHOULDER_DATA`). Set `SHOULDER_FFMPEG` to use a specific ffmpeg and `SHOULDER_DEBUG=1`
to print the ffmpeg command.
