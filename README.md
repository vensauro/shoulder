# shoulder

Native screen sharing for playing games with friends: no browser, no WebRTC.
A Rust take on the idea behind [Overshoulder](https://github.com/dionatansimioni/overshoulder),
built because sharing a game through a browser stutters on some machines (especially Linux).

**Friends open the app, type your nick, and they're watching.**

```
your PC                                           server (relay)                 friends (shoulder app)
screen ─▶ ffmpeg: GPU capture + NVENC/AMF/QSV/VAAPI/x264
          ─▶ AV1/HEVC/H.264 ─▶ encrypt ─▶ QUIC ───▶ copies to each ──▶ QUIC ─▶ decrypt ─▶ GPU decode ─▶ GPUI window
game audio (WASAPI loopback / PipeWire monitor) ───────────────────────────────────────────────▶ speakers
```

## What it uses for streaming

| Part | Technology |
|---|---|
| Capture | Windows: Desktop Duplication (`ddagrab`) for a screen, Windows Graphics Capture (`gfxcapture`, ffmpeg 9+) for a window; frames stay on the GPU. Linux X11: `x11grab`. Linux Wayland: the xdg-desktop-portal ScreenCast dialog + PipeWire (via GStreamer `pipewiresrc`). |
| Encoding | ffmpeg with the GPU encoder: NVENC (NVIDIA), AMF (AMD), Quick Sync (Intel), VAAPI (Linux); x264 as fallback. **AV1**, else **HEVC**, else **H.264**: the best one the host's GPU encodes *and* everyone watching can play on their GPU (see [Codecs](#codecs)). Ultra-low-latency settings, no B-frames, keyframe every second. |
| Transport | QUIC (the `quinn` crate) over UDP: video and audio on separate streams so neither blocks the other; TLS 1.3. BBR congestion control: home links lose the odd packet, and QUIC's usual Cubic takes each loss for a full link (at 50 ms and 1% loss it carried only ~3 Mbps, so video stalled every few seconds). |
| Server | A small relay in the same program (`shoulder serve`): the host uploads once, it copies to every viewer. A viewer on a slow link, or whose PC stalls, skips to the next keyframe instead of falling behind, without slowing anyone else. |
| Encryption | TLS on every hop. With a stream password, also end-to-end: XChaCha20-Poly1305 with a key stretched from the password by Argon2id; the server can't watch. |
| Decoding | ffmpeg on the GPU: D3D11VA on Windows (any vendor); NVDEC, VA-API or Vulkan on Linux. Checked at start with a tiny clip per codec; the CPU (dav1d for AV1) when the GPU can't. Frames are shrunk to the window's size before they go to the screen. |
| App / window | [GPUI](https://gpui.rs) (Zed's GPU UI framework): DirectX on Windows, Vulkan on Linux, Wayland and X11. |
| Audio | 48 kHz stereo PCM; Windows loopback via `cpal`, Linux via `parec` (PulseAudio and PipeWire). |

Tested on Windows (RTX 5060 Ti): capture → server → viewer at a steady 60 fps (1080p and 720p),
nothing skipped, viewer memory flat over time (no GPU leaks). Two viewers on the same PC as the
host, 1080p60 at 10 Mbps: both at 60 fps, a few ms behind live, under one CPU core each (with CPU
decoding they managed 7–8 fps). A Linux viewer decoded a Windows host at 60 fps; Linux hosting via
X11 works (AV1 from NVENC to NVDEC tested under WSL). Wayland capture and the Linux window are built and start
cleanly but are **not yet tried on a real Linux desktop**.

## Install

Every computer needs **ffmpeg**, 6.1 or newer for AV1 and HEVC (an older one still works, with H.264):

- Windows: nothing to do. If ffmpeg isn't there, the app offers to download it (about 120 MB,
  gyan.dev's "essentials" build of ffmpeg 9.1) into its own folder; `shoulder get-ffmpeg` does the same from a terminal.
  Or install it yourself: `winget install Gyan.FFmpeg`.
- Anywhere: an `ffmpeg` (`ffmpeg.exe`) next to the `shoulder` program is used before the one on the PATH,
  and `SHOULDER_FFMPEG=/path/to/ffmpeg` picks one explicitly.
- Ubuntu/Debian: `sudo apt install ffmpeg pulseaudio-utils`. Picking which apps friends hear also
  uses PipeWire's `pw-link` and `pw-dump` (package `pipewire-bin`, already there on desktops running PipeWire).
- Hosting from Linux **Wayland** also needs GStreamer's PipeWire plugin:
  `sudo apt install gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-base`
  (Fedora: `gstreamer1-plugins-base-tools pipewire-gstreamer`; Arch: `gstreamer gst-plugin-pipewire`)

Download the app from [Releases](https://github.com/vensauro/shoulder/releases/latest):
`shoulder-windows-x86_64.exe`, `shoulder-linux-x86_64` (`chmod +x` it), and `shoulder-server-linux-x86_64`
for a VPS. They are built by GitHub Actions when a `v*` tag is pushed. Or build with Rust 1.100+:

**Updates:** when a newer release is out, the app shows **Update to vX** in its title bar (and in
Settings → Version). One click downloads it next to the program, checks it against the release's
`SHA256SUMS`, swaps it in and restarts; it never does this while you're live or watching. It's
still one file you just run: no installer. Only the release builds replace themselves; one you
built yourself opens the release page instead. `SHOULDER_NO_UPDATE=1` turns the check off.
On Linux the app also adds itself to the app menu (`~/.local/share/applications/shoulder.desktop`),
which is where Wayland desktops find its icon.

**Removing it:** Settings → **Remove Shoulder…** lists everything the app keeps on the computer
(settings, certificates, logs, the ffmpeg it downloaded, the Linux app-menu entry and icon) and
the program itself, and deletes them all after you confirm. Anything else in the data folder stays.

```sh
cargo build --release
```

Linux build dependencies: `sudo apt install build-essential pkg-config libasound2-dev
libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-xcb-dev libwayland-dev libfontconfig-dev`.
The Linux binary links to ALSA, libxcb and libxkbcommon(-x11), which every desktop has; GPUI loads
Wayland and Vulkan at run time, so it needs a working Vulkan driver (Mesa or the GPU vendor's, as on
any normal desktop).

## The app

Run `shoulder` (double-click it on Windows). It has three tabs:

- **Settings**: the server address (and its password, only needed to host). Set once; the
  Watch and Host tabs show it with a **Change** link.
- **Watch**: type the host's **nick**, and the stream **password** if they set one. Press Enter.
- **Host**: your nick, an optional stream password, resolution (native, 1080p, 720p), 30 or 60 fps,
  6 to 20 Mbps, which screen or **Window…** to capture (or **Device…**: OBS Virtual Camera, a capture
  card, NVIDIA Broadcast… sent full size instead of the screen), a **Camera** shown in a corner of the
  picture, and the sound: **All**, **All except…** the apps you pick
  (pick Discord so friends don't hear themselves), **Only…** the apps you pick (your game), or **Off**
  (picking apps needs Windows 10 2004 or later, or Linux with PipeWire; apps that start after you go
  live are picked up too). Press **Go live**. The live screen shows what friends type,
  how many are watching, the fps and Mbps being sent, and says when the bitrate was lowered
  because a friend's connection (or your upload) can't keep up.
  **Show preview** watches your own stream back through the server, so you see what friends see
  (with the real delay); it counts as one more viewer for the server. **Pause** (**P**, or optional
  **Ctrl+Shift+P** global shortcut on Windows) freezes the picture and mutes sound; **Camera off/on**
  (**C**) frees the camera and brings it back; **Stop** ends the stream.
  You can minimize the window while you play.

Everything you type is remembered in the settings file (passwords included, in plain text).
If Windows interrupts the screen capture (a game switching to fullscreen, a resolution change,
a UAC prompt), the capture restarts by itself and friends keep watching.

## Watch (friends)

In the app's **Watch** tab, type the host's nick (and the stream password, if any), or paste a
link they sent.

- **F11**, **F** or **double-click**: fullscreen. **Esc**: leave fullscreen, then go back.
- Moving the mouse shows a bar with **Back**, **Mute**, the volume (click a level, or scroll),
  **Stats** and **Fullscreen**. Keys: **M** mute, **↑ / ↓** volume, **I** stats (delay, dropped frames, Mbps).
  Volume and mute are remembered.
- The host's camera, if they send one, sits in a corner: **click** it to move it to the next corner,
  **C** (or **Hide camera** on the bar) hides it. Both are remembered.
- If the host isn't live yet, the app waits and starts by itself when they are.
- From a terminal: `shoulder watch ivens --server play.example.com` (or `shoulder watch <link>`).

### Share links

While you're live, the live screen shows a link with **Copy link** (the command line prints it).
Send it in Discord or anywhere: it names your nick and your server (with its certificate), so
friends don't set anything up first.

- **Friends with the app** click **Open in the app** on the page (the app registers `shoulder://`
  links when it runs), or paste the link in the Watch tab. If they have no server set yet, yours
  becomes theirs, so next time your nick is enough; a server they already use stays.
- **Friends without it** press **Watch here**: the page plays the stream in the browser
  (Chrome or Edge; WebTransport and WebCodecs), with sound, the camera, fullscreen and stats.
  It asks for the stream password if you set one, and decrypts in the browser like the app does.
  The page ([`web/`](web)) is on your server's domain when it has one (see [Dokploy](#dokploy)),
  else on GitHub Pages; the stream goes straight from the server to the browser, and the link's
  `#` part (server and nick) never reaches whoever serves the page.
- **With a domain and its Let's Encrypt certificate** (the Dokploy setup below), links don't expire:
  browsers trust the server like any website. **Without one**, a link keeps working for 6 to 12 days:
  browsers only accept a self-signed certificate by its hash when it is valid for 14 days at most,
  so the server makes a new one every 6 days. Copy a new link when an old one stops. The app's own
  link (`shoulder://`) never expires.
- No server is built into the app: the link is how friends find yours.

## Host (you)

Use the app's **Host** tab, or the command line:

```sh
shoulder host --nick ivens --server play.example.com --server-password <server's password>
```

The server and nick are remembered, so next time `shoulder host` is enough. Options:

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
  back up after 5 s. The Host tab says when and why.
- If the encoder refuses a codec once running, the host falls back to the next one by itself.

`shoulder encoders` shows what your PC encodes. Watching with `--swdec` decodes on the CPU and asks
for H.264.

## How to host the server

Friends connect to a server (relay). Three ways, from easiest for friends to cheapest:

### 1. A small VPS (recommended)

Any Linux VPS with a public IP works (1 vCPU / 512 MB is plenty; what matters is bandwidth:
the server uploads `bitrate × viewers`, e.g. 10 Mbps × 4 friends = 40 Mbps, about 18 GB per hour).
Open **UDP 4433** in the provider's firewall.

**Docker:**

```sh
git clone <this repo> shoulder && cd shoulder
docker build -f deploy/Dockerfile -t shoulder-relay .
docker run -d --name shoulder --restart unless-stopped -p 4433:4433/udp \
  -v shoulder-data:/data -e SHOULDER_PASSWORD=pick-a-long-one \
  -e SHOULDER_PUBLIC=play.example.com shoulder-relay
```

(or put `SHOULDER_PASSWORD=...` and `SHOULDER_PUBLIC=...` in `deploy/.env` and run
`docker compose -f deploy/compose.yaml up -d --build`).

**Without Docker** (systemd): build the server only, with no GUI or audio libraries
(`cargo build --release --no-default-features`, a 5 MB binary that only needs libc), copy it to
`/usr/local/bin/shoulder`, then use [`deploy/shoulder-relay.service`](deploy/shoulder-relay.service).

Then tell friends the address (`play.example.com`, or the VPS IP). A domain is optional and no
certificate setup is needed: the app trusts the server the first time and pins its certificate,
like SSH. `SHOULDER_PASSWORD` stops strangers from going live on your server; watching only
needs a nick (plus the stream password, if any).

Browsers watching from share links use the same UDP port (WebTransport, HTTP/3): nothing more
to open. Their certificates are kept in the data folder's `web/`, next to the server's own.

**Can a proxy hide the server's address?** Not for this. Everyone watching connects straight to
the server over UDP (QUIC), and Cloudflare's proxy (and similar free ones) only carries web
traffic over TCP: UDP is Spectrum, a paid plan. A domain pointed at the server, with the proxy
off (DNS only), still lets you move the server later without new links or settings for friends.
Whoever has a link can find the address either way; `SHOULDER_PASSWORD` is what keeps others
from streaming through it.

To ship the app with your server built in, so friends only ever type a nick:

```sh
SHOULDER_DEFAULT_SERVER=play.example.com cargo build --release
```

### Dokploy

**With a domain (recommended):** the relay and the browser viewer page, in one Compose service.
The page gets a normal Dokploy Domain with Let's Encrypt; the relay reads that same certificate
(read-only) and shows it to browsers on its UDP port, so share links open
`https://watch.example.com/…` and never expire.

1. DNS: an **A** record for `watch.example.com` to the server's IP. With Cloudflare, **DNS only**
   (grey cloud): the proxy can't carry UDP. Leave out an AAAA record unless the server is reachable
   over IPv6 on UDP 4433 too (browsers try IPv6 first).
2. Create a **Compose** service, source = this repository, **Compose Path** `./deploy/dokploy.yaml`.
3. **Environment**:
   ```
   SHOULDER_PASSWORD=pick-a-long-one
   SHOULDER_DOMAIN=watch.example.com
   ```
4. **Domains** → add: service `web`, host `watch.example.com`, path `/`, container port `80`,
   **HTTPS** on, certificate **Let's Encrypt**.
5. Deploy, and open **UDP 4433** in the firewall (`sudo ufw allow 4433/udp`, and the provider's panel).

Within a minute or two Traefik has the certificate and the relay logs
`Browsers get the certificate for watch.example.com from /traefik/acme.json` (it checks the file
every minute, and again when Traefik renews it). Until then browsers get short-lived certificates,
as without a domain. In the app, Settings → server: `watch.example.com`.

The relay mounts Traefik's folder (`/etc/dokploy/traefik/dynamic`) read-only to read `acme.json`.
If your Dokploy keeps it elsewhere (`docker inspect dokploy-traefik` shows its mounts), set
`TRAEFIK_DIR` to that folder in the Environment tab. The file also holds Traefik's Let's Encrypt
account key; the relay only reads the certificate for `SHOULDER_DOMAIN`.

**Without a domain**, the relay alone (links then expire after 6 to 12 days, and the page comes
from GitHub Pages). The relay speaks **UDP** on port 4433, so it does not go through Traefik or a
Domain: it gets a published port.

**Option A: Docker Compose** (repo on GitHub/GitLab/Gitea or any Git URL)

1. Create a **Compose** service, source = this repository.
2. **Compose Path**: `./deploy/compose.yaml`.
3. **Environment** tab:
   ```
   SHOULDER_PASSWORD=pick-a-long-one
   SHOULDER_PUBLIC=play.example.com
   ```
   (`SHOULDER_PUBLIC` is the IP or domain friends type; it only changes what the logs print.)
4. Deploy. Don't add a Domain. The compose file already publishes `4433:4433/udp` and keeps the
   certificate in the named volume `shoulder-data`.

**Option B: Application** (works without a Git repo: upload a zip with the **Drop** source)

1. Create an **Application**. Source: your Git repo, or **Drop** and upload a zip of the repo
   (`git archive -o shoulder.zip HEAD`).
2. **Build Type**: Dockerfile. **Dockerfile Path** `deploy/Dockerfile`, **Docker Context Path** `.`.
3. **Environment**: `SHOULDER_PASSWORD` and `SHOULDER_PUBLIC` as above.
4. **Advanced > Ports**: Published Port `4433`, Target Port `4433`, Protocol **UDP**.
5. **Advanced > Volumes**: Volume Mount, Volume Name `shoulder-data`, Mount Path `/data`.
   Without it the certificate changes on every deploy and friends get a "certificate changed" error.
6. Deploy.

Either way:

- Open **UDP 4433** in the VPS firewall (`sudo ufw allow 4433/udp`) and in the provider's
  firewall panel, if it has one. Dokploy doesn't open it for you.
- The deploy logs show `shoulder relay listening on UDP 0.0.0.0:4433` and the server address.
- Host with `shoulder host --nick you --server play.example.com --server-password pick-a-long-one`;
  friends type `play.example.com` once, then your nick.
- Pick another port if 4433 is taken: change the published port only (e.g. `5000:4433/udp`) and
  use `play.example.com:5000` everywhere.

### 2. Your own PC (`--local`)

`shoulder host --local` makes your PC the server. Friends on your network use the address it
prints. For friends elsewhere: forward **UDP 4433** on your router and use `--public <your public IP>`,
or put everyone on [Tailscale](https://tailscale.com)/ZeroTier and use `--public <your Tailscale IP>`.
Your upload is then used once per friend.

### 3. A home server / Raspberry Pi

Same as the VPS, with UDP 4433 forwarded on the router. The ARM build works the same
(`cargo build --release --no-default-features`).

## Limits (for now)

- **Browser viewer:** Chrome and Edge (Firefox and Safari aren't tried). It plays what the browser
  decodes; it tells the host which codecs, and like any viewer it can make the host send H.264
  for everyone. Picture and sound are scheduled separately, a few tens of ms apart at most.
- **Windows host:** exclusive-fullscreen games can capture black on some drivers; use borderless windowed.
- **Audio** is Opus-compressed (~0.1 Mbps) and includes the whole system's sound unless you pick apps.
- Not ported from Overshoulder: voice/text chat, accounts, invitations and
  moderation, recording. Use Discord or similar for voice alongside it.
- **Camera and devices:** only the host sends a camera. A device sent instead of the screen
  (`--device`) brings its picture only: its sound still comes from the PC's. A camera that another app
  (Discord, OBS) already uses may not open; the live screen says why. Friends need this version to see
  the camera, and the server too.
- The video still passes through the CPU once on its way to the window (GPUI can't show a GPU
  texture directly on Windows and Linux); it is shrunk to the window's size first.
- If a friend's connection (or your upload) is slower than the bitrate, the server tells the host,
  which lowers the bitrate by itself (down to a quarter of the chosen one) and raises it again
  after a while without trouble. Each change restarts the encoder: friends see a short hiccup.
  Everyone gets the lower bitrate while one friend needs it. Needs the server to run this version.
- Codec choice and lag recovery need the server to run this version; with an older server
  everything still works, in H.264.
- If the picture stutters, look at the diagnostic log (**Settings → Open logs folder**; the files are
  in `%APPDATA%\shoulder\logs` or `~/.config/shoulder/logs`, one per run, the last 10 kept). Each
  stage writes a line a second (encoder, send queue, arrival, decoder, window) and a line for every
  frame dropped, with why. Times are UTC, so a host's and a viewer's logs line up. A server writes
  its drops to its own output (`docker logs`).
- If something misbehaves, run with `SHOULDER_LOG=info` to see what the app and GPUI are doing.

## Files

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
| `src/config.rs` | Saved server, trusted certificates, nick tokens, Wayland permission |
| `src/crypto.rs`, `src/tls.rs`, `src/proto.rs` | Encryption and key derivation, QUIC/TLS (and the certificates browsers meet), wire format |
| `src/audio.rs`, `src/flv.rs` | Audio capture/playback; reading ffmpeg's output frame by frame |
| `src/update.rs`, `src/desktop.rs`, `src/remove.rs` | Updating from GitHub releases; the Linux desktop entry and icon; removing everything the app keeps |
| `assets/icon/` | The app icon and the script that draws it (`node assets/icon/make-icon.mjs`); `build.rs` puts it in the Windows program |
| `deploy/` | Dockerfiles (relay; `web.Dockerfile`: the viewer page), compose files (`dokploy.yaml`: both, with a domain) and systemd unit |

Settings live in `%APPDATA%\shoulder` or `~/.config/shoulder` (`SHOULDER_DATA` overrides it).
