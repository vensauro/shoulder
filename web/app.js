// The browser viewer: watches a shoulder stream from a share link.
//
// The link's `#` part names the stream: n (the host's nick), s (the server),
// fp (the server's certificate, for "Open in the app") and either wt (hashes
// of the short-lived certificates the server shows browsers; see src/tls.rs)
// or tls=ca (the server has a real certificate for its domain, so the browser
// checks it like any website's). Browsers never send the `#` part to this
// page's server.
//
// It speaks the app's protocol (src/proto.rs) over WebTransport: a control
// stream of length-prefixed JSON, and one stream each for video, sound and the
// camera, of length-prefixed encrypted records. Decrypting is crypto.wasm's
// job, decoding is WebCodecs'. Like the app, it only keeps the newest data:
// a decoder that falls behind skips to the next keyframe, and when video keeps
// arriving late the relay is asked to drop what it holds for us.

import { loadCrypto } from "./crypto.js";
import { tr, translatePage } from "./lang.js";

translatePage();

const PROTO_VERSION = 2;
const KIND_VIDEO = 1, KIND_AUDIO = 2, KIND_CAM = 3;
const F_KEY = 1, F_CONFIG = 2, F_OPUS = 4;
const DEFAULT_PORT = 4433;
const RELEASES = "https://github.com/vensauro/shoulder/releases/latest";
/// Video this much later than usual, for this long, means it's piling up.
const LATE_MS = 400, LATE_FOR = 1000;
/// Frames waiting in the decoder before it counts as behind.
const DECODER_BEHIND = 6;

const $ = (id) => document.getElementById(id);
const say = (el, text) => { el.textContent = text; };

// ---- The link ----

const q = new URLSearchParams(location.hash.slice(1));
const link = {
  nick: (q.get("n") || "").trim().toLowerCase(),
  server: (q.get("s") || "").trim(),
  fp: (q.get("fp") || "").trim(),
  hashes: (q.get("wt") || "").split(",").filter(Boolean),
  trusted: q.get("tls") === "ca",
};
const validNick = (n) => /^[a-z0-9_-]{2,32}$/.test(n);
const withPort = (a) => (/^\[.*\]:\d+$/.test(a) || /^[^:]+:\d+$/.test(a) ? a : a.includes(":") && !a.startsWith("[") ? `[${a}]:${DEFAULT_PORT}` : `${a}:${DEFAULT_PORT}`);
const appLink = () => `shoulder://${link.server}/${link.nick}#fp=${link.fp}`;

function b64url(s) {
  const b = atob(s.replace(/-/g, "+").replace(/_/g, "/"));
  return Uint8Array.from(b, (c) => c.charCodeAt(0));
}

for (const id of ["get-app-1", "get-app-2"]) $(id).href = RELEASES;

if (!validNick(link.nick) || !link.server) {
  setUpLanding();
} else {
  setUpIntro();
}

/// The page without a stream: a download for this computer, and a box to
/// paste a share link into.
function setUpLanding() {
  $("nolink").hidden = false;
  const dl = (file) => `${RELEASES}/download/${file}`;
  const ua = navigator.userAgent;
  const win = /Windows/i.test(ua), linux = /Linux/i.test(ua) && !/Android/i.test(ua);
  const get = $("get-app-1");
  if (win) {
    get.href = dl("shoulder-windows-x86_64.exe");
    say(get, tr("Download for Windows", "Baixar para Windows"));
    $("others").innerHTML = `${tr("Also for", "Também para")} <a href="${dl("shoulder-linux-x86_64")}">Linux</a>`;
  } else if (linux) {
    get.href = dl("shoulder-linux-x86_64");
    say(get, tr("Download for Linux", "Baixar para Linux"));
    $("others").innerHTML = `${tr("Also for", "Também para")} <a href="${dl("shoulder-windows-x86_64.exe")}">Windows</a> · ${tr("<code>chmod +x</code> it after downloading", "rode <code>chmod +x</code> nele depois de baixar")}`;
  } else {
    $("others").textContent = tr("For Windows and Linux", "Para Windows e Linux");
  }
  $("paste").addEventListener("submit", (e) => {
    e.preventDefault();
    const text = $("paste-link").value.trim();
    const hash = text.includes("#") ? text.slice(text.indexOf("#") + 1) : "";
    const p = new URLSearchParams(hash);
    const err = $("paste-error");
    if (text.startsWith("shoulder://")) {
      err.hidden = false;
      say(err, tr("That's an app link: open it with the shoulder app, or ask for the web share link.", "Esse link é do app: abra com o app do shoulder, ou peça o link para navegador."));
      return;
    }
    if (!validNick((p.get("n") || "").trim().toLowerCase()) || !p.get("s")) {
      err.hidden = false;
      say(err, tr("That doesn't look like a shoulder share link.", "Isso não parece um link do shoulder."));
      return;
    }
    location.hash = hash;
    location.reload();
  });
}

function setUpIntro() {
  document.title = tr(`Watch ${link.nick} on shoulder`, `Assistir ${link.nick} no shoulder`);
  say($("host"), link.nick);
  say($("bar-host"), link.nick);
  say($("server-line"), tr(`on ${link.server}`, `em ${link.server}`));
  $("intro").hidden = false;
  const open = $("open-app");
  if (/^[0-9a-f]{64}$/i.test(link.fp)) open.href = appLink();
  else { open.hidden = true; $("hint").hidden = true; }
  $("me").value = localStorage.getItem("shoulder-nick") || "";
  const missing = unsupported();
  if (missing) {
    showError(missing);
    $("watch-here").disabled = true;
    $("watch-here").style.opacity = 0.5;
    $("hint").hidden = true;
  } else if (!link.hashes.length && !link.trusted) {
    showError(tr("This link is for the app only: the server is too old for browsers.", "Este link é só para o app: o servidor é antigo demais para navegadores."));
    $("watch-here").hidden = true;
  }
  $("start").addEventListener("submit", (e) => {
    e.preventDefault();
    const me = $("me").value.trim();
    localStorage.setItem("shoulder-nick", me);
    watcher.start(me, $("pw").value);
  });
}

function unsupported() {
  if (!window.isSecureContext) return tr("This page must be opened over https.", "Esta página precisa ser aberta por https.");
  if (!("WebTransport" in window) || !("VideoDecoder" in window) || !("AudioDecoder" in window)) {
    return tr("This browser can't play shoulder streams. Use Chrome or Edge, or open it in the app.", "Este navegador não reproduz transmissões do shoulder. Use o Chrome ou o Edge, ou abra no app.");
  }
  return null;
}

function showError(msg) {
  const e = $("error");
  e.hidden = !msg;
  say(e, msg || "");
}

// ---- Bytes off a stream ----

class Bytes {
  constructor(readable) {
    this.reader = readable.getReader();
    this.buf = new Uint8Array(0);
    this.off = 0;
  }

  /// `n` bytes, or null when the stream ended first.
  async exact(n) {
    while (this.buf.length - this.off < n) {
      const { value, done } = await this.reader.read();
      if (done) return null;
      const rest = this.buf.subarray(this.off);
      const next = new Uint8Array(rest.length + value.length);
      next.set(rest);
      next.set(value, rest.length);
      this.buf = next;
      this.off = 0;
    }
    const out = this.buf.subarray(this.off, this.off + n);
    this.off += n;
    return out;
  }

  /// One length-prefixed record, or null when the stream ended cleanly.
  async record() {
    const h = await this.exact(4);
    if (!h) return null;
    const len = ((h[0] << 24) | (h[1] << 16) | (h[2] << 8) | h[3]) >>> 0;
    if (len > 16 << 20) throw new Error(`record too large (${len} bytes)`);
    const body = await this.exact(len);
    if (!body) throw new Error("stream ended in a record");
    return body.slice();
  }

  async msg() {
    const r = await this.record();
    return r && JSON.parse(new TextDecoder().decode(r));
  }

  cancel() {
    this.reader.cancel().catch(() => {});
  }
}

async function writeMsg(writer, m) {
  const body = new TextEncoder().encode(JSON.stringify(m));
  const out = new Uint8Array(4 + body.length);
  new DataView(out.buffer).setUint32(0, body.length);
  out.set(body, 4);
  await writer.write(out);
}

// ---- Video ----

const hex2 = (n) => n.toString(16).padStart(2, "0");

/// Reads the FLV video tag the host's ffmpeg wrote (src/flv.rs): which codec,
/// what the packet is, and where its data starts.
function flvTag(body) {
  const b0 = body[0];
  if (b0 & 0x80) {
    // Enhanced RTMP: a FourCC names the codec.
    const fourcc = String.fromCharCode(body[1], body[2], body[3], body[4]);
    const type = b0 & 0x0f;
    if (type === 0) return { fourcc, config: true, data: body.subarray(5) };
    // CodedFrames: H.264 and HEVC carry a 3-byte composition time first; AV1 doesn't.
    if (type === 1) return { fourcc, frame: true, data: body.subarray(fourcc === "avc1" || fourcc === "hvc1" ? 8 : 5) };
    if (type === 3) return { fourcc, frame: true, data: body.subarray(5) };
    return { fourcc };
  }
  if ((b0 & 0x0f) !== 7) return {};
  if (body[1] === 0) return { fourcc: "avc1", config: true, data: body.subarray(5) };
  if (body[1] === 1) return { fourcc: "avc1", frame: true, data: body.subarray(5) };
  return { fourcc: "avc1" };
}

/// The WebCodecs codec string from the decoder configuration record.
function codecString(fourcc, d) {
  if (fourcc === "avc1") return `avc1.${hex2(d[1])}${hex2(d[2])}${hex2(d[3])}`;
  if (fourcc === "hvc1") {
    const space = ["", "A", "B", "C"][d[1] >> 6];
    const tier = (d[1] >> 5) & 1 ? "H" : "L";
    const profile = d[1] & 0x1f;
    let compat = ((d[2] << 24) | (d[3] << 16) | (d[4] << 8) | d[5]) >>> 0;
    let rev = 0;
    for (let i = 0; i < 32; i++) { rev = ((rev << 1) | (compat & 1)) >>> 0; compat >>>= 1; }
    const cons = Array.from(d.subarray(6, 12));
    while (cons.length && cons[cons.length - 1] === 0) cons.pop();
    return `hvc1.${space}${profile}.${rev.toString(16)}.${tier}${d[12]}` + cons.map((c) => "." + c.toString(16).toUpperCase()).join("");
  }
  if (fourcc === "av01") {
    const profile = d[1] >> 5, level = d[1] & 0x1f;
    const tier = d[2] >> 7 ? "H" : "M";
    const depth = (d[2] >> 6) & 1 ? ((d[2] >> 5) & 1 ? 12 : 10) : 8;
    return `av01.${profile}.${String(level).padStart(2, "0")}${tier}.${String(depth).padStart(2, "0")}`;
  }
  return null;
}

const LABELS = { avc1: "H.264", hvc1: "HEVC", av01: "AV1" };

/// One picture stream (the screen or the camera): decodes it and draws the
/// newest frame on its canvas.
class VideoPipe {
  constructor(canvas, onFirst) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d");
    this.onFirst = onFirst;
    this.decoder = null;
    this.config = null; // { codec, description, label }
    this.needKey = true;
    this.pending = null;
    this.drawn = 0;
    this.decoded = 0;
    this.skipped = 0;
  }

  setConfig(body) {
    const t = flvTag(body);
    if (!t.config) return;
    const codec = codecString(t.fourcc, t.data);
    if (!codec) return;
    const same = this.config && this.config.codec === codec && sameBytes(this.config.description, t.data);
    if (same && this.decoder && this.decoder.state === "configured") return;
    this.config = { codec, description: t.data.slice(), label: LABELS[t.fourcc] || t.fourcc };
    this.open();
  }

  open() {
    this.close();
    if (!this.config) return;
    this.decoder = new VideoDecoder({
      output: (f) => this.output(f),
      error: (e) => {
        console.warn("video decoder:", e);
        this.decoder = null;
        this.needKey = true;
      },
    });
    try {
      this.decoder.configure({ codec: this.config.codec, description: this.config.description, optimizeForLatency: true });
    } catch (e) {
      console.warn("can't decode", this.config.codec, e);
      this.decoder = null;
      status(tr(`This browser can't play this stream (${this.config.label}). Open it in the app.`, `Este navegador não reproduz esta transmissão (${this.config.label}). Abra no app.`));
    }
    this.needKey = true;
  }

  frame(key, ts, body) {
    if (this.needKey && !key) return;
    if (!this.decoder || this.decoder.state !== "configured") {
      if (!key || !this.config) return;
      this.open();
      if (!this.decoder) return;
    }
    if (this.decoder.decodeQueueSize > DECODER_BEHIND) {
      // Can't keep up: start again at the next keyframe.
      this.needKey = true;
      this.skipped++;
      return;
    }
    const t = flvTag(body);
    if (!t.frame) return;
    let data = t.data;
    if (key && t.fourcc === "av01" && this.config.description.length > 4) {
      // Browsers want AV1's sequence header in the keyframe itself; the host
      // only sends it in the configuration (av1C, after its 4-byte header).
      const seq = this.config.description.subarray(4);
      data = new Uint8Array(seq.length + t.data.length);
      data.set(seq);
      data.set(t.data, seq.length);
    }
    try {
      this.decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp: ts * 1000, data }));
      this.needKey = false;
    } catch (e) {
      console.warn("decode:", e);
      this.needKey = true;
    }
  }

  output(f) {
    this.decoded++;
    if (this.pending) this.pending.close();
    this.pending = f;
    if (!this.raf) this.raf = requestAnimationFrame(() => this.draw());
  }

  draw() {
    this.raf = 0;
    const f = this.pending;
    if (!f) return;
    this.pending = null;
    if (this.canvas.width !== f.displayWidth || this.canvas.height !== f.displayHeight) {
      this.canvas.width = f.displayWidth;
      this.canvas.height = f.displayHeight;
      if (this.canvas === $("video")) zoom.apply();
    }
    this.ctx.drawImage(f, 0, 0);
    f.close();
    if (this.drawn++ === 0 && this.onFirst) this.onFirst();
  }

  close() {
    if (this.decoder && this.decoder.state !== "closed") {
      try { this.decoder.close(); } catch {}
    }
    this.decoder = null;
    if (this.pending) { this.pending.close(); this.pending = null; }
  }
}

function sameBytes(a, b) {
  if (!a || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

// ---- Sound ----

/// Opus, 48 kHz stereo, played as it comes with a small cushion; when it
/// drifts too far ahead it starts over, so the sound never lags the picture.
class AudioPipe {
  constructor(ctx, out) {
    this.ctx = ctx;
    this.out = out;
    this.playAt = 0;
    this.ts = 0;
    this.decoder = new AudioDecoder({ output: (d) => this.play(d), error: (e) => console.warn("audio decoder:", e) });
    this.decoder.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 2 });
  }

  push(pt) {
    if (pt.length < 5 || this.decoder.state !== "configured") return;
    this.decoder.decode(new EncodedAudioChunk({ type: "key", timestamp: (this.ts += 10000), data: pt.subarray(4) }));
  }

  play(d) {
    const n = d.numberOfFrames, ch = Math.min(d.numberOfChannels, 2);
    const buf = this.ctx.createBuffer(ch, n, d.sampleRate);
    try {
      for (let c = 0; c < ch; c++) {
        const plane = new Float32Array(n);
        d.copyTo(plane, { planeIndex: c, format: "f32-planar" });
        buf.copyToChannel(plane, c);
      }
    } catch {
      // Interleaved only: split it here.
      const all = new Float32Array(n * d.numberOfChannels);
      d.copyTo(all, { planeIndex: 0 });
      for (let c = 0; c < ch; c++) {
        const plane = new Float32Array(n);
        for (let i = 0; i < n; i++) plane[i] = all[i * d.numberOfChannels + c];
        buf.copyToChannel(plane, c);
      }
    }
    d.close();
    const src = this.ctx.createBufferSource();
    src.buffer = buf;
    src.connect(this.out);
    const now = this.ctx.currentTime;
    if (this.playAt < now + 0.01 || this.playAt > now + 0.25) this.playAt = now + 0.06;
    src.start(this.playAt);
    this.playAt += buf.duration;
  }

  close() {
    if (this.decoder.state !== "closed") this.decoder.close();
  }
}

// ---- Watching ----

/// The message over the picture; one still in progress ("…") gets a spinner.
function status(text) {
  text = text || "";
  say($("status-text"), text);
  $("status").hidden = !text;
  $("spin").hidden = !text.endsWith("…");
}

const watcher = {
  running: false,
  me: "",
  password: "",
  crypto: null,
  audioCtx: null,
  gain: null,
  transport: null,
  attempt: 0,

  async start(me, password) {
    showError("");
    this.me = me;
    this.password = password;
    // Made here, on the click: browsers only let sound start from one.
    if (!this.audioCtx) {
      this.audioCtx = new AudioContext({ sampleRate: 48000, latencyHint: "interactive" });
      this.gain = this.audioCtx.createGain();
      this.gain.connect(this.audioCtx.destination);
      applyVolume();
    }
    this.audioCtx.resume();
    if (!this.crypto) {
      try {
        this.crypto = await loadCrypto(await (await fetch("crypto.wasm")).arrayBuffer());
      } catch (e) {
        showError(tr(`This page didn't load completely (${e.message}). Reload it.`, `Esta página não carregou por completo (${e.message}). Recarregue.`));
        return;
      }
    }
    $("intro").hidden = true;
    $("stage").hidden = false;
    zoom.reset();
    this.running = true;
    this.attempt = 0;
    this.loop();
  },

  stop(back = true) {
    this.running = false;
    if (this.transport) { try { this.transport.close(); } catch {} this.transport = null; }
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    if (back) {
      $("stage").hidden = true;
      $("intro").hidden = false;
    }
  },

  /// Fatal: back to the form with a message.
  fail(msg, needPassword) {
    this.stop();
    if (needPassword) {
      $("pw-box").hidden = false;
      $("pw").focus();
    }
    showError(msg);
  },

  async loop() {
    while (this.running) {
      const t0 = Date.now();
      let why;
      try {
        why = await this.session();
      } catch (e) {
        why = e;
      }
      if (!this.running) return;
      if (why && why.fatal) return this.fail(why.message, why.needPassword);
      // Connected for a while: retry at once. Otherwise wait longer each time.
      if (Date.now() - t0 > 10000) this.attempt = 0;
      const wait = Math.min(2000 * 2 ** this.attempt++, 15000);
      status(reachMessage(why, this.attempt));
      await new Promise((r) => setTimeout(r, wait));
    }
  },

  async session() {
    status(tr("Connecting…", "Conectando…"));
    const t = new WebTransport(
      `https://${withPort(link.server)}/shoulder`,
      link.trusted ? {} : { serverCertificateHashes: link.hashes.map((h) => ({ algorithm: "sha-256", value: b64url(h) })) },
    );
    this.transport = t;
    t.closed.catch(() => {});
    await t.ready;
    const bidi = await t.createBidirectionalStream();
    const writer = bidi.writable.getWriter();
    const ctl = new Bytes(bidi.readable);
    await writeMsg(writer, {
      t: "hello",
      v: PROTO_VERSION,
      room: link.nick,
      role: "viewer",
      viewer_nick: this.me || "a friend (browser)",
      codecs: await decodable(),
      cam: true,
    });
    const first = await ctl.msg();
    if (!first) throw new Error("the server closed the connection");
    if (first.t === "error") throw Object.assign(new Error(refusal(first.msg)), { fatal: true });
    if (first.t !== "welcome") throw new Error(`unexpected answer: ${first.t}`);
    this.attempt = 0;

    const s = new Session(t, writer, this);
    const control = (async () => {
      for (;;) {
        const m = await ctl.msg();
        if (!m) throw new Error("the server closed the connection");
        if (m.t === "host_online") {
          if (m.protected && !this.password) {
            throw Object.assign(new Error(tr(`${link.nick} set a password for this stream.`, `${link.nick} definiu uma senha para esta transmissão.`)), { fatal: true, needPassword: true });
          }
          if (m.protected) status(tr("Unlocking…", "Desbloqueando…"));
          // Argon2id takes a moment: let the status show first.
          await new Promise((r) => setTimeout(r, 30));
          s.setKey(this.crypto.opener(this.crypto.roomKey(link.nick, m.protected ? this.password : ""), link.nick));
          if (!s.video.drawn) status(tr("Starting…", "Iniciando…"));
        } else if (m.t === "host_offline") {
          s.waiting();
        }
      }
    })();
    const media = (async () => {
      const rd = t.incomingUnidirectionalStreams.getReader();
      for (;;) {
        const { value, done } = await rd.read();
        if (done) throw new Error("the server closed the connection");
        s.stream(value);
      }
    })();
    try {
      await Promise.race([control, media, s.fatal, t.closed.then(() => { throw new Error("connection closed"); })]);
    } finally {
      s.close();
      try { t.close(); } catch {}
    }
  },
};

/// Why the server refused us. Servers only speak English (src/relay.rs); a
/// reason this page doesn't know is shown as it came.
function refusal(msg) {
  if (msg === "invalid nick") return tr(msg, "nome inválido");
  if (msg.startsWith("version mismatch")) return tr(msg, "esta página e o servidor são de versões incompatíveis");
  if (/^nobody called .* is hosting here$/.test(msg)) return tr(msg, `ninguém chamado ${link.nick} está transmitindo aqui`);
  return msg;
}

function reachMessage(e, attempt) {
  const msg = String((e && e.message) || e || "");
  if (/handshake|certificate|Opening|WebTransportError/i.test(msg) && attempt >= 2) {
    return link.trusted
      ? tr(`Can't reach ${link.server} from this browser (is its UDP port open?). You can open it in the app instead. Still trying…`, `Não foi possível acessar ${link.server} por este navegador (a porta UDP está aberta?). Você pode abrir no app. Ainda tentando…`)
      : tr(`Can't reach ${link.server} from this browser. The link may be too old (they work for about a week): ask for a new one, or open it in the app. Still trying…`, `Não foi possível acessar ${link.server} por este navegador. O link pode estar velho (eles funcionam por cerca de uma semana): peça um novo, ou abra no app. Ainda tentando…`);
  }
  return tr("Connection lost. Reconnecting…", "Conexão perdida. Reconectando…");
}

/// The codecs this browser decodes, best first (names as in src/proto.rs).
let codecsCache;
async function decodable() {
  if (codecsCache) return codecsCache;
  const probe = [["av1", "av01.0.08M.08"], ["hevc", "hvc1.1.6.L120.90"], ["h264", "avc1.64002a"]];
  const out = [];
  for (const [name, codec] of probe) {
    try {
      if ((await VideoDecoder.isConfigSupported({ codec })).supported) out.push(name);
    } catch {}
  }
  return (codecsCache = out.length ? out : ["h264"]);
}

/// One connection: its media streams, the key, the lateness check.
class Session {
  constructor(transport, writer, w) {
    this.t = transport;
    this.writer = writer;
    this.w = w;
    this.open = null;
    this.keyWaiters = [];
    this.readers = [];
    let fail;
    this.fatal = new Promise((_, rej) => (fail = rej));
    this.fail = fail;
    this.video = new VideoPipe($("video"), () => { status(""); markLive(); });
    this.cam = new VideoPipe($("cam"), () => { if (!camHidden) $("cam").hidden = false; $("cam-toggle").hidden = false; });
    this.audio = w.audioCtx ? new AudioPipe(w.audioCtx, w.gain) : null;
    this.timing = null;
    this.bytes = 0;
    stats.session = this;
  }

  setKey(open) {
    this.open = open;
    for (const r of this.keyWaiters.splice(0)) r(open);
  }

  key() {
    return this.open ? Promise.resolve(this.open) : new Promise((r) => this.keyWaiters.push(r));
  }

  waiting() {
    this.open = null;
    // The last picture would look like a frozen stream.
    for (const p of [this.video, this.cam]) {
      p.ctx.clearRect(0, 0, p.canvas.width, p.canvas.height);
      p.drawn = 0;
      p.needKey = true;
    }
    document.title = tr(`Watch ${link.nick} on shoulder`, `Assistir ${link.nick} no shoulder`);
    $("live-badge").hidden = true;
    status(tr(`${link.nick} isn't live yet. This starts by itself when they are.`, `${link.nick} ainda não está ao vivo. Começa sozinho quando entrar.`));
    $("cam").hidden = true;
  }

  async stream(readable) {
    const b = new Bytes(readable);
    this.readers.push(b);
    try {
      const k = await b.exact(1);
      if (!k) return;
      const kind = k[0];
      for (;;) {
        const rec = await b.record();
        if (!rec) return;
        this.bytes += rec.length + 4;
        const open = await this.key();
        const r = open(rec);
        if (!r) {
          if (kind === KIND_VIDEO) {
            this.fail(Object.assign(new Error(tr("Wrong password.", "Senha incorreta.")), { fatal: true, needPassword: true }));
          }
          continue;
        }
        const { flags, pt } = r;
        if (kind === KIND_AUDIO) {
          if (flags & F_OPUS && this.audio) this.audio.push(pt);
          continue;
        }
        if (pt.length < 4) continue;
        const ts = ((pt[0] << 24) | (pt[1] << 16) | (pt[2] << 8) | pt[3]) >>> 0;
        const body = pt.subarray(4);
        const pipe = kind === KIND_CAM ? this.cam : kind === KIND_VIDEO ? this.video : null;
        if (!pipe) continue;
        if (flags & F_CONFIG) {
          pipe.setConfig(body);
          continue;
        }
        if (kind === KIND_VIDEO) this.arrived(ts);
        pipe.frame((flags & F_KEY) !== 0, ts, body);
      }
    } catch (e) {
      // A stream the relay started over ends like this; the new one follows.
    }
  }

  /// When video arrives compared to when it was sent; asks the relay to
  /// start us over when it keeps coming late.
  arrived(ts) {
    const now = performance.now();
    let t = this.timing;
    if (!t || ts + 1000 < t.lastTs) {
      t = this.timing = { baseAt: now, baseTs: ts, minOff: 0, lastTs: ts, lateSince: null, asked: 0, askedAt: 0, late: 0 };
    }
    t.lastTs = ts;
    const off = now - t.baseAt - (ts - t.baseTs);
    t.minOff = Math.min(t.minOff, off);
    t.late = off - t.minOff;
    if (t.late < LATE_MS) {
      t.lateSince = null;
      if (t.late < 100) t.asked = 0;
      return;
    }
    t.lateSince ??= now;
    const backoff = 3000 * (1 + t.asked);
    if (now - t.lateSince > LATE_FOR && now - t.askedAt > backoff) {
      t.askedAt = now;
      t.asked++;
      t.lateSince = null;
      writeMsg(this.writer, { t: "behind" }).catch(() => {});
    }
  }

  close() {
    for (const b of this.readers) b.cancel();
    this.video.close();
    this.cam.close();
    if (this.audio) this.audio.close();
    $("cam").hidden = true;
    $("live-badge").hidden = true;
  }
}

// ---- Controls ----

let muted = localStorage.getItem("shoulder-muted") === "1";
let volume = Number(localStorage.getItem("shoulder-volume") ?? 1);
let camHidden = localStorage.getItem("shoulder-cam-hidden") === "1";
let camCorner = Number(localStorage.getItem("shoulder-cam-corner") || 0);
$("vol").value = volume;
$("cam").className = `c${camCorner}`;

function applyVolume() {
  if (watcher.gain) watcher.gain.gain.value = muted ? 0 : volume;
  say($("mute"), muted ? tr("Unmute", "Ativar som") : tr("Mute", "Silenciar"));
  localStorage.setItem("shoulder-muted", muted ? "1" : "0");
  localStorage.setItem("shoulder-volume", String(volume));
}
applyVolume();

function markLive() {
  document.title = `● ${link.nick} — shoulder`;
  $("live-badge").hidden = false;
}

function toggleFullscreen() {
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  else $("stage").requestFullscreen().catch(() => {});
}

/// Which part of the picture shows. At level 1 it fits the window. Same as
/// `Zoom` in src/ui/mod.rs: x and y are the point of the canvas's box (0 to 1)
/// in the middle of the window.
const ZOOM_MAX = 8, ZOOM_STEP = 1.25;
const zoom = {
  level: 1, x: 0.5, y: 0.5,

  /// Zooms by `factor`, keeping what's at (px, py) in the window in place.
  by(factor, px = innerWidth / 2, py = innerHeight / 2) {
    const old = this.level;
    this.level = Math.min(ZOOM_MAX, Math.max(1, old * factor));
    if (this.level < 1.01) this.level = 1;
    const k = 1 / old - 1 / this.level;
    this.x += (px / innerWidth - 0.5) * k;
    this.y += (py / innerHeight - 0.5) * k;
    this.apply();
  },

  pan(dx, dy) {
    this.x -= dx / innerWidth / this.level;
    this.y -= dy / innerHeight / this.level;
    this.apply();
  },

  reset() {
    this.level = 1;
    this.apply();
  },

  apply() {
    const c = $("video");
    // No black past the picture's edges, except where it's smaller than the window.
    const s = Math.min(innerWidth / c.width, innerHeight / c.height);
    const inside = (v, share) => {
      const room = Math.max(0, (share - 1 / this.level) / 2);
      return Math.min(0.5 + room, Math.max(0.5 - room, v));
    };
    this.x = inside(this.x, (c.width * s) / innerWidth);
    this.y = inside(this.y, (c.height * s) / innerHeight);
    const left = (0.5 - this.x * this.level) * innerWidth;
    const top = (0.5 - this.y * this.level) * innerHeight;
    const zoomed = this.level > 1;
    c.style.transform = zoomed ? `translate(${left}px, ${top}px) scale(${this.level})` : "";
    c.classList.toggle("zoomed", zoomed);
    say($("zoom"), zoomed ? `${Math.round(this.level * 100)}%` : "Zoom");
  },
};

function toggleCam() {
  camHidden = !camHidden;
  localStorage.setItem("shoulder-cam-hidden", camHidden ? "1" : "0");
  $("cam").hidden = camHidden || !stats.session || !stats.session.cam.drawn;
  say($("cam-toggle"), camHidden ? tr("Show camera", "Mostrar câmera") : tr("Hide camera", "Esconder câmera"));
}
say($("cam-toggle"), camHidden ? tr("Show camera", "Mostrar câmera") : tr("Hide camera", "Esconder câmera"));

$("back").onclick = () => watcher.stop();
$("mute").onclick = () => { muted = !muted; applyVolume(); };
$("vol").oninput = (e) => { volume = Number(e.target.value); muted = false; applyVolume(); };
$("full").onclick = toggleFullscreen;
$("video").ondblclick = toggleFullscreen;
$("zoom").onclick = () => { if (zoom.level > 1) zoom.reset(); else zoom.by(2); };
addEventListener("resize", () => zoom.apply());
$("stage").addEventListener("wheel", (e) => {
  // A touchpad pinch comes as Ctrl+wheel too.
  if (!e.ctrlKey && !e.metaKey) return;
  e.preventDefault();
  const dy = e.deltaMode === WheelEvent.DOM_DELTA_LINE ? e.deltaY * 33 : e.deltaY;
  // Wheels send ~100 a notch, pinches a few at a time.
  zoom.by(Math.exp(-dy * (Math.abs(dy) < 50 ? 0.01 : 0.002)), e.clientX, e.clientY);
}, { passive: false });

// One finger (or the mouse) moves the zoomed picture, two pinch it.
const fingers = new Map();
$("video").addEventListener("pointerdown", (e) => {
  if (e.button !== 0) return;
  fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  $("video").setPointerCapture(e.pointerId);
});
$("video").addEventListener("pointermove", (e) => {
  const was = fingers.get(e.pointerId);
  if (!was) return;
  const now = { x: e.clientX, y: e.clientY };
  const other = [...fingers].find(([id]) => id !== e.pointerId)?.[1];
  fingers.set(e.pointerId, now);
  if (!other) {
    zoom.pan(now.x - was.x, now.y - was.y);
    return;
  }
  const apart = (p) => Math.max(1, Math.hypot(p.x - other.x, p.y - other.y));
  zoom.pan((now.x - was.x) / 2, (now.y - was.y) / 2);
  zoom.by(apart(now) / apart(was), (now.x + other.x) / 2, (now.y + other.y) / 2);
});
for (const end of ["pointerup", "pointercancel"]) {
  $("video").addEventListener(end, (e) => fingers.delete(e.pointerId));
}
$("cam-toggle").onclick = toggleCam;
$("cam").onclick = () => {
  camCorner = (camCorner + 1) % 4;
  localStorage.setItem("shoulder-cam-corner", String(camCorner));
  $("cam").className = `c${camCorner}`;
};
$("stats-toggle").onclick = () => { $("stats").hidden = !$("stats").hidden; };

document.addEventListener("keydown", (e) => {
  if ($("stage").hidden || e.target.tagName === "INPUT" && e.target.type !== "range") return;
  const k = e.key.toLowerCase();
  if (k === "escape" && !document.fullscreenElement) watcher.stop();
  else if (k === "f" || k === "f11") { e.preventDefault(); toggleFullscreen(); }
  else if (k === "m") { muted = !muted; applyVolume(); }
  else if (k === "arrowup" || k === "arrowdown") {
    e.preventDefault();
    volume = Math.min(1, Math.max(0, volume + (k === "arrowup" ? 0.1 : -0.1)));
    $("vol").value = volume;
    muted = false;
    applyVolume();
  } else if (k === "i") $("stats").hidden = !$("stats").hidden;
  else if (k === "c") toggleCam();
  // With Ctrl they're the browser's own zoom.
  else if (e.ctrlKey || e.metaKey) return;
  else if (k === "+" || k === "=") zoom.by(ZOOM_STEP);
  else if (k === "-") zoom.by(1 / ZOOM_STEP);
  else if (k === "0") zoom.reset();
});

// The bar hides when the mouse rests.
let idleTimer;
function wake() {
  $("stage").classList.remove("idle");
  clearTimeout(idleTimer);
  idleTimer = setTimeout(() => $("stage").classList.add("idle"), 3000);
}
$("stage").addEventListener("mousemove", wake);
$("stage").addEventListener("touchstart", wake);

// Statistics, once a second.
const stats = {
  session: null,
  last: { drawn: 0, decoded: 0, bytes: 0, skipped: 0 },
};
setInterval(() => {
  const s = stats.session;
  if (!s || $("stage").hidden) return;
  const v = s.video;
  const fps = v.drawn - stats.last.drawn;
  const decoded = v.decoded - stats.last.decoded;
  const mbps = ((s.bytes - stats.last.bytes) * 8) / 1e6;
  const skipped = v.skipped - stats.last.skipped;
  stats.last = { drawn: v.drawn, decoded: v.decoded, bytes: s.bytes, skipped: v.skipped };
  if ($("stats").hidden) return;
  const lines = [
    `${v.config ? v.config.label : "–"} · ${v.canvas.width}×${v.canvas.height}`,
    tr(`${decoded} fps decoded, ${fps} shown · ${mbps.toFixed(1)} Mbps`, `${decoded} fps decodificados, ${fps} exibidos · ${mbps.toFixed(1)} Mbps`),
    tr(`late ${s.timing ? Math.round(s.timing.late) : 0} ms · skipped ${skipped}`, `atraso ${s.timing ? Math.round(s.timing.late) : 0} ms · pulados ${skipped}`),
    tr(`decoder queue ${v.decoder ? v.decoder.decodeQueueSize : 0}`, `fila do decodificador ${v.decoder ? v.decoder.decodeQueueSize : 0}`),
  ];
  say($("stats"), lines.join("\n"));
}, 1000);
