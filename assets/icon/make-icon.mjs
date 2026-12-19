// Draws the app icon and writes shoulder.ico (Windows) and shoulder.png (256 px, Linux).
// No image tools needed: every size is drawn from the shapes below, 4x4 samples a pixel.
//
//   node assets/icon/make-icon.mjs
//
// The picture: someone watching a screen over a friend's shoulder. A screen on
// the app's violet, with a play mark, and a person in front of it.

import { deflateSync } from "node:zlib";
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

const hex = (h) => [(h >> 16) & 255, (h >> 8) & 255, h & 255];
const TOP = hex(0x8577ff);
const BOTTOM = hex(0x5241e0);
const WHITE = hex(0xf4f3ff);
const DARK = hex(0x141418);
const PLAY = hex(0xb9b1ff);

// Shapes, on a 256 x 256 grid.
function roundRect(x0, y0, x1, y1, r) {
  return (x, y) => {
    if (x < x0 || x > x1 || y < y0 || y > y1) return false;
    const dx = Math.max(x0 + r - x, 0, x - (x1 - r));
    const dy = Math.max(y0 + r - y, 0, y - (y1 - r));
    return dx * dx + dy * dy <= r * r;
  };
}
const circle = (cx, cy, r) => (x, y) => (x - cx) ** 2 + (y - cy) ** 2 <= r * r;
const ellipse = (cx, cy, rx, ry) => (x, y) => ((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2 <= 1;
function triangle(a, b, c) {
  const side = (p, q, x, y) => (q[0] - p[0]) * (y - p[1]) - (q[1] - p[1]) * (x - p[0]);
  return (x, y) => {
    const s1 = side(a, b, x, y), s2 = side(b, c, x, y), s3 = side(c, a, x, y);
    return (s1 >= 0 && s2 >= 0 && s3 >= 0) || (s1 <= 0 && s2 <= 0 && s3 <= 0);
  };
}
const any = (...fs) => (x, y) => fs.some((f) => f(x, y));

const tile = roundRect(0, 0, 256, 256, 56);
const screen = roundRect(70, 50, 222, 150, 14);
const glass = roundRect(82, 62, 210, 138, 6);
const stand = any(roundRect(136, 148, 156, 172, 2), roundRect(110, 168, 182, 180, 6));
const play = triangle([136, 78], [136, 122], [172, 100]);
const person = any(circle(84, 150, 30), ellipse(84, 248, 64, 58));
// A ring of the tile's colour around the person, so it reads in front of the screen.
const halo = any(circle(84, 150, 40), ellipse(84, 248, 74, 68));

function colorAt(x, y) {
  if (!tile(x, y)) return null;
  const t = y / 256;
  let c = TOP.map((v, i) => v + (BOTTOM[i] - v) * t);
  if (halo(x, y)) return person(x, y) ? DARK : c;
  if (screen(x, y)) c = WHITE;
  if (glass(x, y)) c = play(x, y) ? PLAY : DARK;
  if (stand(x, y)) c = WHITE;
  return c;
}

function draw(size) {
  const px = new Uint8Array(size * size * 4);
  const n = 4;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let r = 0, g = 0, b = 0, a = 0;
      for (let j = 0; j < n; j++) {
        for (let i = 0; i < n; i++) {
          const c = colorAt(((x + (i + 0.5) / n) * 256) / size, ((y + (j + 0.5) / n) * 256) / size);
          if (c) {
            r += c[0]; g += c[1]; b += c[2]; a++;
          }
        }
      }
      const o = (y * size + x) * 4;
      if (a) {
        px[o] = Math.round(r / a);
        px[o + 1] = Math.round(g / a);
        px[o + 2] = Math.round(b / a);
        px[o + 3] = Math.round((a * 255) / (n * n));
      }
    }
  }
  return px;
}

const crcTable = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = crcTable[(c ^ b) & 255] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, "ascii");
  data.copy(out, 8);
  out.writeUInt32BE(crc32(out.subarray(4, 8 + data.length)), 8 + data.length);
  return out;
}
function png(size) {
  const px = draw(size);
  const raw = Buffer.alloc(size * (size * 4 + 1));
  for (let y = 0; y < size; y++) {
    raw[y * (size * 4 + 1)] = 0; // no filter
    Buffer.from(px.buffer, y * size * 4, size * 4).copy(raw, y * (size * 4 + 1) + 1);
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", deflateSync(raw, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

// An .ico holding PNGs, which Windows Vista and later read at every size.
const sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256];
const images = sizes.map(png);
const head = Buffer.alloc(6 + 16 * sizes.length);
head.writeUInt16LE(0, 0);
head.writeUInt16LE(1, 2); // icon
head.writeUInt16LE(sizes.length, 4);
let offset = head.length;
sizes.forEach((s, i) => {
  const e = 6 + 16 * i;
  head[e] = s >= 256 ? 0 : s;
  head[e + 1] = s >= 256 ? 0 : s;
  head.writeUInt16LE(1, e + 4); // planes
  head.writeUInt16LE(32, e + 6); // bits per pixel
  head.writeUInt32LE(images[i].length, e + 8);
  head.writeUInt32LE(offset, e + 12);
  offset += images[i].length;
});
writeFileSync(join(here, "shoulder.ico"), Buffer.concat([head, ...images]));
writeFileSync(join(here, "shoulder.png"), images[sizes.indexOf(256)]);
writeFileSync(join(here, "shoulder-32.png"), images[sizes.indexOf(32)]);
console.log("wrote shoulder.ico, shoulder.png and shoulder-32.png");
