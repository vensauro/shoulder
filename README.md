# shoulder

Native screen sharing for playing games with friends.

**Friends open the app, type your name, and they're watching.** Or you send them a link, and they can
watch in the browser.

Smooth 60 fps video on the GPU, game sound without your voice chat in it, and an optional camera in
the corner. No accounts. The idea comes from
[Overshoulder](https://github.com/dionatansimioni/overshoulder); shoulder is a native Rust take on it,
because sharing a game through a browser stutters on some machines (especially Linux).

- [Install](#install) · [Stream](#stream) · [Watch](#watch) · [Passwords](#passwords) ·
  [Problems and limits](#problems-and-limits) · [More documentation](#more-documentation)

## Install

Download the app from [Releases](https://github.com/vensauro/shoulder/releases/latest):

- **Windows:** `shoulder-windows-x86_64.exe`. Double-click it. If ffmpeg is missing, the app offers to
  download it (about 120 MB), or install it yourself: `winget install Gyan.FFmpeg`.
- **Linux:** `shoulder-linux-x86_64`. Run `chmod +x` on it, and install ffmpeg:
  - Ubuntu/Debian: `sudo apt install ffmpeg pulseaudio-utils`
  - To stream from **Wayland**, also
    `sudo apt install gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-base`
    (Fedora: `gstreamer1-plugins-base-tools pipewire-gstreamer`; Arch: `gstreamer gst-plugin-pipewire`)
  - Picking which apps friends hear uses PipeWire's `pw-link` and `pw-dump` (package `pipewire-bin`,
    already there on desktops running PipeWire).

ffmpeg 6.1 or newer is best; an older one works, with lower quality at the same bitrate (H.264 only).
On Windows, sharing **one window** needs 9 or newer to show all of it (videos and web pages inside it
too); with an older one, the app says so and offers to download it. An `ffmpeg` next to the program is
used before the installed one.

**The first time**, the app asks for a server address: the server passes your stream on to your
friends. Get it from whoever runs one, or [run your own](docs/server.md). Press **Skip for now** if a
friend sent you a link, or to stream only on your local network.

**Language:** English or Brazilian Portuguese, the same as your system. Settings → **Language** changes
it. The browser page has the same choice at the bottom.

**Updates:** the app shows **Update to vX** when there is a new version. One click downloads, checks
and restarts it, never while you're live or watching.

**Removing it:** Settings → **Remove Shoulder…** shows everything the app keeps on the computer, and
deletes it after you confirm.

## Stream

On the **Stream** tab:

1. **What to share:** a screen, one window, or a device (OBS Virtual Camera, a capture card).
2. **What friends hear:** the app suggests what fits. *Everything except voice chat* keeps friends
   from hearing themselves. Picking apps needs Windows 10 2004 or later, or Linux with PipeWire.
3. Optional: a **camera**, a **stream password**, and the **quality** (resolution, fps, Mbps).
4. **Go live**, then **Copy link** and send it to your friends.

While you're live you see who is watching, the fps and Mbps being sent, and why the quality was
lowered if someone's connection can't keep up. You can minimize the window while you play.

On Windows, the **⌄** button beside minimize hides the window to the tray (near the clock, maybe behind
**^**). Click the icon to bring it back, or right-click it to pause or stop.

- **Pause** (**P**, or **Ctrl+Shift+P** from any program on Windows if you turn it on) freezes the
  picture and mutes the sound.
- **Camera on/off** (**C**).
- **Show preview** plays your stream back through the server, so you see what friends see.

On Wayland, the desktop asks once which screen or window to share and remembers it.

## Watch

On the **Watch** tab, type your friend's name, or paste the link they sent. If they aren't live yet,
it waits and starts by itself.

Minimize the window to only listen: the video stops, saving your connection and your PC, and is back
about a second after you restore it.

| | |
|---|---|
| **F**, **F11** or double-click | Fullscreen |
| **Esc** | Leave fullscreen, then go back |
| **M**, **↑ / ↓** | Mute, volume |
| **C** | Hide or show their camera (click it to move it to another corner) |
| **Ctrl+scroll**, **+ / −**, pinch | Zoom in and out (**Cmd** on macOS). Drag to move the picture, **0** to see all of it |
| **I** | Stats: delay, dropped frames, Mbps |

### Share links

A link has the streamer's name and server in it, so there is nothing to set up. Opening it shows a
page with two choices:

- **Open in the app**, if you have it. (Run the app once first, so the system knows it.) If you had no
  server set, the link's becomes yours, and next time the name is enough.
- **Watch here**, in the browser (Chrome or Edge).

If a browser link stops working, ask for a new one: on servers without a domain they last 6 to 12 days.

## Passwords

There are two, and **neither is ever in the link**:

| | Who needs it | What it's for |
|---|---|---|
| **Server password** | Only people who **stream** | Keeps strangers from streaming through the server. Its owner sets it. |
| **Stream password** (optional) | Everyone who **watches** that stream | Encrypts the video end-to-end, so not even the server can watch. The streamer sets it. |

- **To watch, you never need the server password.** Don't send it to friends who only watch.
- **Without a stream password**, anyone with the link can watch, and so can anyone who knows your
  server and your name.
- **With one**, friends are asked for it when they open the link. Send it to them yourself, best not
  in the same message as the link.

The app remembers what you type, passwords included, in plain text in its settings folder.

## Problems and limits

- **The picture stutters:** Settings → **Open logs folder**. The newest file says where frames were
  lost and why ([how to read it](docs/testing.md#when-a-stream-stutters)).
- **A fullscreen game shows black (Windows):** use borderless windowed. Some drivers don't allow
  capturing exclusive fullscreen.
- **Part of a shared window is missing or frozen (Windows):** ffmpeg is older than 9. Pick the window
  again on the **Stream** tab and press **Download a newer ffmpeg**. A minimized window doesn't
  update either.
- **The camera doesn't open:** another app (Discord, OBS) may be using it. The live screen says why.
- **A device sent instead of the screen** brings only its picture; the sound is still the PC's.
- **Only the streamer** can send a camera.
- **Everyone gets the same quality**, so one slow connection lowers it for all, for a while.
- **In the browser**, Firefox and Safari haven't been tried.
- **No chat, voice or recording**, [on purpose](docs/decisions.md#what-it-leaves-out-on-purpose). Use
  Discord or similar beside it.

## More documentation

| | |
|---|---|
| [Running a server](docs/server.md) | A VPS, Docker, Dokploy, your own PC |
| [Command line](docs/command-line.md) | Every command, option and environment variable |
| [How it works](docs/how-it-works.md) | The technical side: video, network, security, code map, building |
| [Why it is this way](docs/decisions.md) | The philosophy, and the reasons behind the decisions |
| [Testing](docs/testing.md) | Automatic tests, the release checklist, reading the logs |
| [UX review](docs/ux-review.md) | What was improved in the app's screens, and why |
