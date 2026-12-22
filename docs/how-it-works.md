# How it works

The technical side: what the parts are and where they live in the code. Why they are this way is in
[decisions.md](decisions.md).

```
your PC                                           server (relay)                 friends (shoulder app)
screen ─▶ ffmpeg: GPU capture + NVENC/AMF/QSV/VAAPI/x264
          ─▶ AV1/HEVC/H.264 ─▶ encrypt ─▶ QUIC ───▶ copies to each ──▶ QUIC ─▶ decrypt ─▶ GPU decode ─▶ GPUI window
game audio (WASAPI loopback / PipeWire monitor) ───────────────────────────────────────────────▶ speakers
```

## The parts

| Part | Technology |
|---|---|
| Capture | Windows: Desktop Duplication (`ddagrab`) for a screen, Windows Graphics Capture (`gfxcapture`, ffmpeg 9+) for a window; frames stay on the GPU. Linux X11: `x11grab`. Linux Wayland: the xdg-desktop-portal ScreenCast dialog + PipeWire (via GStreamer `pipewiresrc`). |
| Encoding | ffmpeg with the GPU encoder: NVENC (NVIDIA), AMF (AMD), Quick Sync (Intel), VAAPI (Linux); x264 as fallback. **AV1**, else **HEVC**, else **H.264**: the best one the host's GPU encodes *and* everyone watching can play on their GPU (see [Codecs](#codecs)). Ultra-low-latency settings, no B-frames, keyframe every second. |
| Transport | QUIC (the `quinn` crate) over UDP: video and audio on separate streams so neither blocks the other; TLS 1.3. BBR congestion control: home links lose the odd packet, and QUIC's usual Cubic takes each loss for a full link (at 50 ms and 1% loss it carried only ~3 Mbps, so video stalled every few seconds). |
| Server | A small relay in the same program (`shoulder serve`): the host uploads once, it copies to every viewer. A viewer on a slow link, or whose PC stalls, skips to the next keyframe instead of falling behind, without slowing anyone else. |
| Encryption | TLS on every hop. With a stream password, also end-to-end: XChaCha20-Poly1305 with a key stretched from the password by Argon2id; the server can't watch. |
| Decoding | ffmpeg on the GPU: D3D11VA on Windows (any vendor); NVDEC, VA-API or Vulkan on Linux. Checked at start with a tiny clip per codec; the CPU (dav1d for AV1) when the GPU can't. Frames are shrunk to the window's size before they go to the screen. |
| App / window | [GPUI](https://gpui.rs) (Zed's GPU UI framework): DirectX on Windows, Vulkan on Linux, Wayland and X11. |
| Audio | 48 kHz stereo, compressed with Opus (96 kbps); Windows loopback via `cpal`, Linux via `parec` (PulseAudio and PipeWire). |

## What travels

Every connection is QUIC with TLS 1.3. The wire format is in `src/proto.rs`:

- One **control** stream of JSON messages: hello, who is watching, codecs, "I'm behind", "pause my video".
- One stream each for **video**, **audio** and **camera**, made of encrypted records. The server
  reads only a flags byte on each (keyframe, codec setup, Opus), which it needs to let a slow
  viewer skip ahead. The flags are authenticated, so it can't change them unnoticed.

New messages and fields are optional, so older apps and servers keep working together, with fewer
features (an older server means H.264 only, for example).

## Security

**Two passwords, checked in different places:**

| | Server password | Stream password |
|---|---|---|
| Set by | The server's owner (`SHOULDER_PASSWORD`) | The streamer, per stream |
| Checked by | The server, only when someone starts streaming | Nobody: it makes the key that decrypts the video |
| Protects | The server's bandwidth | The picture, sound and camera |

- **With a stream password** the key is the password stretched with Argon2id (64 MiB, 3 passes),
  salted with the nick. The server is told only *that* there is a password. A wrong one simply
  fails to decrypt.
- **Without one** the key comes from the nick alone. The stream is still protected on its way by
  TLS, but whoever runs the server could watch it, and so can anyone who knows the server and nick.
- **The server's identity.** A typed address is trusted the first time, and its certificate is
  remembered, like SSH. If it changes later, the app refuses to connect. A share link carries the
  certificate's fingerprint, so there is no first-time guess.
- **A nick belongs to whoever is live with it**, proven by a secret token the app keeps, so nobody
  can take over a stream while it runs.
- **In the browser** the friend also trusts whoever serves the viewer page (GitHub Pages, or the
  server's own domain), since that page is where the password is typed.
- **On your PC** settings are plain text, passwords included.

### What a share link holds

- For the browser: `https://…/#n=<nick>&s=<server>&fp=<certificate>&wt=<browser certificates>`
  (or `&tls=ca` instead of `wt` when the server has a real certificate).
- For the app: `shoulder://<server>/<nick>#fp=<certificate>`

No password of either kind is in it. In the browser link everything is after the `#`, which
browsers never send to the server the page comes from.

**Why browser links can expire.** Browsers accept a self-signed certificate by its hash only when it
is valid for 14 days at most, so the server makes a new one every 6 days and a link works for 6 to
12. With a domain and its Let's Encrypt certificate, links don't expire. `shoulder://` links never do.

## Codecs

At the same bitrate AV1 looks clearly better than HEVC, and HEVC better than H.264: it shows most
in fast games at 6–10 Mbps. Which one is sent is picked by itself:

- **The host** checks at start which codecs its GPU encodes. AV1 needs an RTX 40/50 (NVENC), a
  Radeon RX 7000 or newer (AMF), Intel Arc or Core Ultra (Quick Sync), or a recent VA-API driver;
  HEVC works on most GPUs since 2016; H.264 on all of them (and x264 on the CPU).
- **Each friend's app** checks which codecs its GPU decodes (AV1 on RTX 30+, RX 6000+, Intel 11th
  gen+; HEVC on most) and tells the server. H.264 is always accepted.
- The host sends the best codec it encodes that **everyone watching** can play. When someone with
  an older GPU joins it switches down at once (a short hiccup for everyone); when they leave it goes
  back up after 5 s. The live screen says when and why.
- If the encoder refuses a codec once running, the host falls back to the next one by itself.

`shoulder encoders` shows what your PC encodes. Watching with `--swdec` decodes on the CPU and asks
for H.264.

## When the window is minimized

Two seconds after the app's window is minimized (or left on another virtual desktop), a viewer stops
its video and camera: the app decodes nothing, and asks the server not to send them. The sound goes
on. When the window is back, the last picture stays with a note saying why until the next keyframe,
at most about a second. The streamer's own preview does the same. An older server keeps sending, and
the app throws the video away undecoded.

## When a connection is too slow

- Video that waited more than 300 ms in the server for a slow viewer is dropped up to the next
  keyframe (one every second). Nobody else is affected.
- A viewer that notices it is more than 400 ms late asks the server for a fresh start.
- The server tells the streamer's app, which lowers the bitrate by itself, down to a quarter of the
  chosen one, and raises it again after a while without trouble. Each change restarts the encoder,
  so friends see a short hiccup. Everyone gets the lower bitrate while one friend needs it.
- A viewer's GPU can stall for a moment while a game uses it. Up to 500 ms is caught up without
  dropping anything.

## Technical limits

- The video passes through the CPU once on its way to the window (GPUI can't show a GPU texture
  directly on Windows and Linux); it is shrunk to the window's size first.
- In the browser, picture and sound are scheduled separately, a few tens of ms apart at most.
- Codec choice, lag recovery, the camera and the automatic bitrate need the server to be recent too.

## Building

Rust 1.100 or newer:

```sh
cargo build --release                        # the app
cargo build --release --no-default-features  # the server alone: no GUI or audio libraries
```

On Linux the app needs: `sudo apt install build-essential pkg-config libasound2-dev
libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-xcb-dev libwayland-dev libfontconfig-dev`.
The program links to ALSA, libxcb and libxkbcommon(-x11), which every desktop has. GPUI loads
Wayland and Vulkan at run time, so it needs a working Vulkan driver (Mesa or the GPU vendor's).

Release programs are built by GitHub Actions when a `v*` tag is pushed. Only those replace
themselves when updating, after checking the download against the release's `SHA256SUMS`; one you built
yourself opens the release page instead.

## Where things are

| File | Role |
|---|---|
| `src/ui/` | GPUI app: home screen, video view, text input |
| `src/viewer.rs` | Receive, decrypt, decode, catch up when late |
| `src/decode.rs` | Which decoders work (GPU or CPU, per codec), the ffmpeg decoder command, YUV → BGRA |
| `src/host.rs` | Capture, encrypt, send under a nick |
| `src/capture.rs`, `src/wayland.rs` | Encoder and codec support, ffmpeg command; Wayland portal + PipeWire |
| `src/relay.rs` | The server: nick rooms, ownership, per-viewer queues that drop to the next keyframe |
| `src/conn.rs` | The app's QUIC connections and browsers' WebTransport sessions, as one kind for the relay |
| `src/link.rs`, `src/handler.rs` | Server and share links; making `shoulder://` links open the app |
| `web/` | The browser viewer (`app.js`), and `web/crypto`: its decryption, built to WebAssembly |
| `src/lang.rs`, `web/lang.js` | English and Brazilian Portuguese: each text of the app is written in both where it's used (`tr!`, `trf!`); the page's are in `lang.js` |
| `src/config.rs` | Saved server, trusted certificates, nick tokens, Wayland permission |
| `src/crypto.rs`, `src/tls.rs`, `src/proto.rs` | Encryption and key derivation, QUIC/TLS (and the certificates browsers meet), wire format |
| `src/audio.rs`, `src/flv.rs` | Audio capture/playback; reading ffmpeg's output frame by frame |
| `src/update.rs`, `src/desktop.rs`, `src/remove.rs` | Updating from GitHub releases; the Linux desktop entry and icon; removing everything the app keeps |
| `assets/icon/` | The app icon and the script that draws it (`node assets/icon/make-icon.mjs`); `build.rs` puts it in the Windows program |
| `deploy/` | Dockerfiles (relay; `web.Dockerfile`: the viewer page), compose files (`dokploy.yaml`: both, with a domain) and systemd unit |
| `tools/devtools-mcp` | Lets agents and scripts drive the app for testing ([its README](../tools/devtools-mcp/README.md)) |

Settings and logs live in `%APPDATA%\shoulder` or `~/.config/shoulder` (`SHOULDER_DATA` overrides it).
