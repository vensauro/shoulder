//! Decryption for the browser viewer, as plain WebAssembly exports (no
//! bindings generator): JS copies bytes into memory from [`alloc`], calls,
//! and reads the result back. Must match `src/crypto.rs` in the app.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};

/// Room for `n` bytes, for JS to fill. Give it back with [`dealloc`].
#[unsafe(no_mangle)]
pub extern "C" fn alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `p` and `n` must come from one [`alloc`] call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(p: *mut u8, n: usize) {
    drop(unsafe { Vec::from_raw_parts(p, 0, n.max(1)) });
}

unsafe fn bytes<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if n == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, n) } }
}

/// The room key for `nick` (and the stream password, empty for none) into
/// the 32 bytes at `out`. Same as the app's `crypto::room_key`.
///
/// # Safety
/// The pointers must hold the lengths given; `out` 32 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn room_key(nick: *const u8, nick_len: usize, pw: *const u8, pw_len: usize, out: *mut u8) -> i32 {
    let (nick, pw) = unsafe { (bytes(nick, nick_len), bytes(pw, pw_len)) };
    let out = unsafe { std::slice::from_raw_parts_mut(out, 32) };
    if pw.is_empty() {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"shoulder-open-room:");
        h.update(nick);
        out.copy_from_slice(&h.finalize());
        return 0;
    }
    use argon2::{Algorithm, Argon2, Params, Version};
    let Ok(params) = Params::new(64 * 1024, 3, 1, Some(32)) else { return -1 };
    let mut salt = b"shoulder-room:".to_vec();
    salt.extend_from_slice(nick);
    match Argon2::new(Algorithm::Argon2id, Version::V0x13, params).hash_password_into(pw, &salt, out) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Opens one record (`[flags][nonce 24][ciphertext]`) of room `room` with
/// `key` (32 bytes). Writes the plaintext to `out` (room for `rec_len - 41`
/// bytes) and returns its length, or -1 when it doesn't open (wrong key).
///
/// # Safety
/// The pointers must hold the lengths given.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn open(
    key: *const u8,
    room: *const u8,
    room_len: usize,
    rec: *const u8,
    rec_len: usize,
    out: *mut u8,
) -> i32 {
    let (key, room, rec) = unsafe { (bytes(key, 32), bytes(room, room_len), bytes(rec, rec_len)) };
    if rec.len() < 1 + 24 + 16 {
        return -1;
    }
    let mut aad = Vec::with_capacity(1 + room.len());
    aad.push(rec[0]);
    aad.extend_from_slice(room);
    let aead = XChaCha20Poly1305::new(Key::from_slice(key));
    match aead.decrypt(XNonce::from_slice(&rec[1..25]), Payload { msg: &rec[25..], aad: &aad }) {
        Ok(pt) => {
            let dst = unsafe { std::slice::from_raw_parts_mut(out, pt.len()) };
            dst.copy_from_slice(&pt);
            pt.len() as i32
        }
        Err(_) => -1,
    }
}
