//! End-to-end encryption of media records.
//!
//! The 32-byte room key only exists in the link's `#k=` fragment; the relay never
//! has it. Each record is sealed with XChaCha20-Poly1305 under a random 192-bit
//! nonce. The cleartext flags byte and the room name are authenticated as AAD, so
//! the relay can read the keyframe flag but cannot change it or move records
//! between rooms.

use anyhow::{anyhow, bail, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use rand::RngCore;

pub struct Sealer {
    aead: XChaCha20Poly1305,
    room: Vec<u8>,
}

impl Sealer {
    pub fn new(key: &[u8; 32], room: &str) -> Self {
        Self {
            aead: XChaCha20Poly1305::new(Key::from_slice(key)),
            room: room.as_bytes().to_vec(),
        }
    }

    fn aad(&self, flags: u8) -> Vec<u8> {
        let mut a = Vec::with_capacity(1 + self.room.len());
        a.push(flags);
        a.extend_from_slice(&self.room);
        a
    }

    pub fn seal(&self, flags: u8, plaintext: &[u8]) -> Vec<u8> {
        let nonce: [u8; 24] = random_bytes();
        let ct = self
            .aead
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: &self.aad(flags),
                },
            )
            .expect("XChaCha20-Poly1305 encryption cannot fail");
        let mut out = Vec::with_capacity(1 + 24 + ct.len());
        out.push(flags);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    pub fn open(&self, rec: &[u8]) -> Result<(u8, Vec<u8>)> {
        if rec.len() < 1 + 24 + 16 {
            bail!("short record");
        }
        let flags = rec[0];
        let pt = self
            .aead
            .decrypt(
                XNonce::from_slice(&rec[1..25]),
                Payload {
                    msg: &rec[25..],
                    aad: &self.aad(flags),
                },
            )
            .map_err(|_| anyhow!("could not decrypt the video: wrong room password"))?;
        Ok((flags, pt))
    }
}

/// The room key for a nick. With a password it is stretched with Argon2id, so
/// the relay (which sees the nick but not the password) cannot cheaply guess it
/// and the video stays end-to-end encrypted. Without a password anyone who knows
/// the nick can derive it: the stream is then only protected in transit.
pub fn room_key(nick: &str, password: Option<&str>) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut out = [0u8; 32];
    match password.filter(|p| !p.is_empty()) {
        None => out = Sha256::digest(format!("shoulder-open-room:{nick}")).into(),
        Some(p) => {
            use argon2::{Algorithm, Argon2, Params, Version};
            let params = Params::new(64 * 1024, 3, 1, Some(32)).expect("valid params");
            Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
                .hash_password_into(p.as_bytes(), format!("shoulder-room:{nick}").as_bytes(), &mut out)
                .expect("argon2");
        }
    }
    out
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::thread_rng().fill_bytes(&mut b);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_tamper() {
        let k = random_bytes();
        let s = Sealer::new(&k, "room");
        let rec = s.seal(1, b"hello");
        assert_eq!(s.open(&rec).unwrap(), (1, b"hello".to_vec()));
        let mut bad = rec.clone();
        bad[0] = 0; // relay flips the keyframe flag
        assert!(s.open(&bad).is_err());
        assert!(Sealer::new(&k, "other").open(&rec).is_err());
    }
}
