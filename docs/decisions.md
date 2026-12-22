# Why shoulder is the way it is

What the project is for, and the reasons behind its main choices. When a choice changes, edit it here
and say what changed your mind.

## Philosophy

**Friends open the app, type your name, and they're watching.** Everything else is judged by whether
it keeps that true.

- **Simple beats complete.** A feature has to earn its place. If another program already does it well
  (Discord for talking), shoulder doesn't.
- **Works by itself.** The app picks the encoder, codec and bitrate, and recovers from problems
  alone. Settings are for people who want to change something, not a step before streaming.
- **Say what is happening.** When something gets worse (lower bitrate, older codec, slow friend), the
  app says so and why, in plain words.
- **The game comes first.** Work goes to the GPU, and the app must not disturb the game being played.
- **No company in the middle.** No accounts, and no server chosen for you. You run your own, or use a
  friend's.
- **Measure before fixing.** Performance changes start from logs or a reproduction, not a guess.

## What it leaves out on purpose

Voice and text chat, accounts, invitations, moderation and recording.
[Overshoulder](https://github.com/dionatansimioni/overshoulder), the idea shoulder started from, has
some of these. They would make the app and the server bigger without making the stream better.

## Decisions

### A native app, not a browser

Sharing a game through a browser stutters on some machines, especially on Linux. A native app can
capture, encode and decode on the GPU and choose its own transport.
**Cost:** friends have to install something, and each system needs its own code.

### ffmpeg does the video

It already supports every GPU maker's encoder and decoder. It runs as a separate program, so a video
crash doesn't take the app down.
**Cost:** it must be installed. On Windows the app offers to download it.

### QUIC instead of WebRTC

Video and audio go on separate streams, so a delay in one doesn't hold the other, and encryption is
built in. It's also far less machinery than WebRTC.
**Cost:** it runs on UDP, so free web proxies such as Cloudflare's can't carry it or hide the
server's address.

### BBR congestion control

QUIC's usual choice, Cubic, treats every lost packet as a full connection. In a test with 50 ms of
delay and 1% loss, it carried 0.5 to 3.4 Mbps and the video kept stalling. BBR carried the full
6 Mbps at 60 fps.

### A server that only copies

The streamer uploads once and the server copies it to everyone. It never decodes or re-encodes, so a
tiny VPS is enough, and it can't see streams that have a password.
**Cost:** everyone gets the same video. One friend with an old GPU or a slow connection lowers the
codec or bitrate for all. Separate qualities per friend would need a much heavier server or more
upload from the streamer.

### Names instead of room codes

Friends type the streamer's name: easy to remember, and the same every time.
**Cost:** a name is easy to guess, so it isn't a secret. The stream password is there for that.

### Two passwords, and neither is needed by default to watch

The *server password* answers "who may use my bandwidth?", so only streamers need it. The *stream
password* answers "who may see this?", so only that stream's viewers need it. Mixing them would mean
giving every viewer the right to stream on your server.

### Passwords are never in the share link

Links get pasted in group chats and forwarded. Leaving the password out means a leaked link to a
protected stream isn't enough to watch it.
**Cost:** the friend has to be sent the password separately.

### No server built into the app

The official app doesn't point at anyone's server, so no one has to pay for or run one for strangers.
The share link says which server to use, and a friend who has none yet keeps that one. The first run
asks for a server, because nobody guessed it had to be set in Settings.

### Certificates remembered, like SSH

Running a server needs no domain or certificate setup: the app trusts it the first time and refuses
if it changes later.
**Cost:** the first connection to a typed address is taken on trust. Share links avoid that by
carrying the certificate's fingerprint.

### A browser viewer after all

For the friend who won't install anything. The app is still the main way to watch; the page only
watches, never streams. It decrypts in the browser, with the same encryption as the app.
**Cost:** Chrome and Edge only so far, and links expire on a server without a domain. The password is
typed into a web page, so you also trust whoever serves that page; the app has no such middleman.

### The best codec everyone can play

AV1 looks better than HEVC, and HEVC better than H.264, at the same bitrate. The app sends the best
one that every viewer's GPU can play and changes as people come and go, so nobody has to know what a
codec is.
**Cost:** a short hiccup at each change.

### Lower the bitrate rather than keep skipping

When a friend's connection can't carry the video, it would play a few seconds and jump, again and
again. A slightly softer picture is better in a game.

### One file, no installer

You download it and run it. It updates itself only when you click, after checking the download, and
never while live or watching. *Remove Shoulder…* deletes everything it left on the computer.

### The app draws its own title bar

GNOME on Wayland draws no frame around other apps' windows, so shoulder's couldn't be moved. Drawing
it ourselves makes it work, and look the same, everywhere.

### Hiding to the tray is a button, and only on Windows

✕ still stops the stream, so closing never leaves one running unnoticed. The button is there only
while live, and the icon only while the window is hidden. If the stream ends meanwhile, the icon says
why and the window stays hidden: coming up by itself could push a fullscreen game back.

**Not on Linux:** a Wayland window can't hide itself, and GNOME shows no tray icons.

## Still open

- **Rooms.** Only the streamer can send a screen or camera. A room where several people share, and
  each viewer picks what to see, would solve that. Several copies of the app already come close, so
  the question is whether it belongs in shoulder, in a separate small app that opens several
  shoulders, or nowhere. Nothing is decided.

The reasons behind the look and wording of the app are in [ux-review.md](ux-review.md).
