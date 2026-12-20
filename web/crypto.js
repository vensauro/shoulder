// The stream's decryption, from crypto.wasm (built from web/crypto). Same
// keys and records as the app: see src/crypto.rs.

export async function loadCrypto(wasmBytes) {
  const { instance } = await WebAssembly.instantiate(wasmBytes, {});
  return new Crypto(instance.exports);
}

const enc = new TextEncoder();

class Crypto {
  constructor(x) {
    this.x = x;
    // A buffer kept between records, grown when one is bigger.
    this.scratch = { ptr: 0, size: 0 };
  }

  put(bytes) {
    const p = this.x.alloc(bytes.length);
    new Uint8Array(this.x.memory.buffer, p, bytes.length).set(bytes);
    return p;
  }

  /// The room key (32 bytes) for a nick and a password ("" for none). With a
  /// password it takes a moment (Argon2id, 64 MiB).
  roomKey(nick, password) {
    const n = enc.encode(nick), pw = enc.encode(password || "");
    const np = this.put(n), pp = this.put(pw), out = this.x.alloc(32);
    try {
      if (this.x.room_key(np, n.length, pp, pw.length, out) !== 0) throw new Error("room key failed");
      return new Uint8Array(this.x.memory.buffer, out, 32).slice();
    } finally {
      this.x.dealloc(np, n.length);
      this.x.dealloc(pp, pw.length);
      this.x.dealloc(out, 32);
    }
  }

  /// An opener for one room's records: `open(rec)` gives `{ flags, pt }`, or
  /// null when the record doesn't open (the wrong password).
  opener(key, room) {
    const kp = this.put(key);
    const r = enc.encode(room);
    const rp = this.put(r);
    return (rec) => {
      const need = rec.length * 2 + 64;
      if (this.scratch.size < need) {
        if (this.scratch.size) this.x.dealloc(this.scratch.ptr, this.scratch.size);
        this.scratch = { ptr: this.x.alloc(need), size: need };
      }
      const inp = this.scratch.ptr, out = inp + rec.length;
      new Uint8Array(this.x.memory.buffer, inp, rec.length).set(rec);
      const n = this.x.open(kp, rp, r.length, inp, rec.length, out);
      if (n < 0) return null;
      return { flags: rec[0], pt: new Uint8Array(this.x.memory.buffer, out, n).slice() };
    };
  }
}
