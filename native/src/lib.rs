//! FerretLink native remote access: the wire format and its end-to-end
//! encryption, shared by the device and the technician's app.
//!
//! The session runs over a tunnel that the server relays message by message.
//! The server can't read it:
//!
//! 1. The app sends `FLN1 1 | app ephemeral X25519 key | random`.
//! 2. The device replies `FLN1 2 | device ephemeral key | device identity key |
//!    signature`, signing both hellos with its long-term Ed25519 identity.
//! 3. Both derive one key per direction with HKDF-SHA256 from the X25519
//!    secret, salted with a hash of both hellos, and every later message is
//!    sealed with ChaCha20-Poly1305 under a per-direction counter nonce.
//!
//! The app checks the identity against the key it saw for this device before
//! (trust on first use) and the key the server has on record, so a relay that
//! swaps keys is caught. What this can't stop: a server that's fully taken
//! over posing as a technician of its own (it controls who is a technician),
//! which the consent prompt and audit log are for.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use x25519_dalek::{EphemeralSecret, PublicKey};

pub mod msg;

const MAGIC: &[u8; 4] = b"FLN1";
const SIG_CONTEXT: &[u8] = b"ferretlink native v1";
const APP_HELLO_LEN: usize = 4 + 1 + 32 + 32;
const DEVICE_HELLO_LEN: usize = 4 + 1 + 32 + 32 + 64;

/// A device's long-term signing key.
pub struct Identity(SigningKey);

impl Identity {
    /// Load the key from `path`, or make one and save it there (owner only).
    pub fn load_or_create(path: &std::path::Path) -> std::io::Result<Self> {
        if let Ok(b) = std::fs::read(path) {
            if let Ok(k) = <[u8; 32]>::try_from(b.as_slice()) {
                return Ok(Self(SigningKey::from_bytes(&k)));
            }
        }
        let key = SigningKey::generate(&mut OsRng);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        opts.open(path)?.write_all(&key.to_bytes())?;
        Ok(Self(key))
    }

    pub fn public(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    pub fn public_hex(&self) -> String {
        hex(&self.public())
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// A short, readable form of an identity key, for comparing by eye.
pub fn fingerprint(key: &[u8; 32]) -> String {
    let h = Sha256::digest(key);
    h[..8]
        .chunks(2)
        .map(hex)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Sealing and opening for one session.
pub struct Session {
    sealer: Sealer,
    opener: Opener,
}

/// The sending half of a [`Session`].
pub struct Sealer {
    cipher: ChaCha20Poly1305,
    n: u64,
}

/// The receiving half of a [`Session`].
pub struct Opener {
    cipher: ChaCha20Poly1305,
    n: u64,
}

impl Sealer {
    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let out = self
            .cipher
            .encrypt(&nonce(self.n), plain)
            .expect("encryption can't fail");
        self.n += 1;
        out
    }
}

impl Opener {
    /// Open the next message; anything tampered with, replayed or out of
    /// order fails.
    pub fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>, String> {
        let out = self
            .cipher
            .decrypt(&nonce(self.n), sealed)
            .map_err(|_| "a message failed its integrity check".to_string())?;
        self.n += 1;
        Ok(out)
    }
}

fn nonce(n: u64) -> Nonce {
    let mut b = [0u8; 12];
    b[4..].copy_from_slice(&n.to_le_bytes());
    *Nonce::from_slice(&b)
}

impl Session {
    fn new(shared: &[u8; 32], transcript: &[u8], app: bool) -> Self {
        let salt = Sha256::digest(transcript);
        let hk = hkdf::Hkdf::<Sha256>::new(Some(&salt), shared);
        let mut a2d = [0u8; 32];
        let mut d2a = [0u8; 32];
        hk.expand(b"ferretlink native app to device", &mut a2d)
            .expect("32 bytes");
        hk.expand(b"ferretlink native device to app", &mut d2a)
            .expect("32 bytes");
        let (s, r) = if app { (a2d, d2a) } else { (d2a, a2d) };
        Self {
            sealer: Sealer {
                cipher: ChaCha20Poly1305::new(Key::from_slice(&s)),
                n: 0,
            },
            opener: Opener {
                cipher: ChaCha20Poly1305::new(Key::from_slice(&r)),
                n: 0,
            },
        }
    }

    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        self.sealer.seal(plain)
    }

    pub fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>, String> {
        self.opener.open(sealed)
    }

    /// Separate halves, for sending and receiving on different tasks.
    pub fn split(self) -> (Sealer, Opener) {
        (self.sealer, self.opener)
    }
}

/// The app's half of the handshake, until the device answers.
pub struct AppHello {
    secret: EphemeralSecret,
    msg: Vec<u8>,
}

impl AppHello {
    pub fn new() -> Self {
        let secret = EphemeralSecret::random_from_rng(OsRng);
        let mut msg = Vec::with_capacity(APP_HELLO_LEN);
        msg.extend_from_slice(MAGIC);
        msg.push(1);
        msg.extend_from_slice(PublicKey::from(&secret).as_bytes());
        let mut r = [0u8; 32];
        OsRng.fill_bytes(&mut r);
        msg.extend_from_slice(&r);
        Self { secret, msg }
    }

    /// The message to send to the device.
    pub fn message(&self) -> &[u8] {
        &self.msg
    }

    /// Check the device's answer. Returns the session and the device's
    /// identity key (the caller checks it's the expected one).
    pub fn finish(self, reply: &[u8]) -> Result<(Session, [u8; 32]), String> {
        if reply.len() != DEVICE_HELLO_LEN || &reply[..4] != MAGIC || reply[4] != 2 {
            return Err("the device doesn't speak this version of native remote access".into());
        }
        let eph: [u8; 32] = reply[5..37].try_into().unwrap();
        let id: [u8; 32] = reply[37..69].try_into().unwrap();
        let sig = Signature::from_bytes(&reply[69..133].try_into().unwrap());
        let vk = VerifyingKey::from_bytes(&id).map_err(|_| "bad device key")?;
        vk.verify(&signed(&self.msg, &eph, &id), &sig)
            .map_err(|_| "the device's signature didn't check out")?;
        let shared = self.secret.diffie_hellman(&PublicKey::from(eph));
        if !shared.was_contributory() {
            return Err("bad key exchange".into());
        }
        let transcript = [self.msg.as_slice(), reply].concat();
        Ok((Session::new(shared.as_bytes(), &transcript, true), id))
    }
}

impl Default for AppHello {
    fn default() -> Self {
        Self::new()
    }
}

fn signed(app_hello: &[u8], eph: &[u8; 32], id: &[u8; 32]) -> Vec<u8> {
    [SIG_CONTEXT, app_hello, eph, id].concat()
}

/// The device's half: answer the app's hello. Returns the session and the
/// message to send back.
pub fn device_respond(id: &Identity, hello: &[u8]) -> Result<(Session, Vec<u8>), String> {
    if hello.len() != APP_HELLO_LEN || &hello[..4] != MAGIC || hello[4] != 1 {
        return Err("unexpected hello".into());
    }
    let app_eph: [u8; 32] = hello[5..37].try_into().unwrap();
    let secret = EphemeralSecret::random_from_rng(OsRng);
    let eph = PublicKey::from(&secret).to_bytes();
    let idk = id.public();
    let sig = id.0.sign(&signed(hello, &eph, &idk));
    let mut reply = Vec::with_capacity(DEVICE_HELLO_LEN);
    reply.extend_from_slice(MAGIC);
    reply.push(2);
    reply.extend_from_slice(&eph);
    reply.extend_from_slice(&idk);
    reply.extend_from_slice(&sig.to_bytes());
    let shared = secret.diffie_hellman(&PublicKey::from(app_eph));
    if !shared.was_contributory() {
        return Err("bad key exchange".into());
    }
    let transcript = [hello, reply.as_slice()].concat();
    Ok((Session::new(shared.as_bytes(), &transcript, false), reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Session, Session, [u8; 32], Identity) {
        let dir = std::env::temp_dir().join(format!("fln-test-{}", std::process::id()));
        let path = dir.join(format!("id-{}", OsRng.next_u32()));
        let id = Identity::load_or_create(&path).unwrap();
        let again = Identity::load_or_create(&path).unwrap();
        assert_eq!(id.public(), again.public(), "the key is kept");
        let hello = AppHello::new();
        let (dev, reply) = device_respond(&id, hello.message()).unwrap();
        let (app, seen) = hello.finish(&reply).unwrap();
        let _ = std::fs::remove_file(path);
        (app, dev, seen, id)
    }

    #[test]
    fn round_trip_both_ways() {
        let (mut app, mut dev, seen, id) = pair();
        assert_eq!(seen, id.public());
        for i in 0..3u8 {
            let m = app.seal(&[i; 10]);
            assert_eq!(dev.open(&m).unwrap(), vec![i; 10]);
            let m = dev.seal(&[i; 1000]);
            assert_eq!(app.open(&m).unwrap(), vec![i; 1000]);
        }
    }

    #[test]
    fn tampering_replay_and_reordering_fail() {
        let (mut app, mut dev, _, _) = pair();
        let mut m = app.seal(b"hello");
        m[0] ^= 1;
        assert!(dev.open(&m).is_err());
        let (mut app, mut dev, _, _) = pair();
        let a = app.seal(b"one");
        let b = app.seal(b"two");
        assert!(dev.open(&b).is_err(), "out of order");
        assert!(dev.open(&a).is_ok());
        assert!(dev.open(&a).is_err(), "replay");
    }

    #[test]
    fn a_swapped_key_is_caught() {
        let path = std::env::temp_dir().join(format!("fln-other-{}", OsRng.next_u32()));
        let real = Identity::load_or_create(&path.with_extension("a")).unwrap();
        let fake = Identity::load_or_create(&path.with_extension("b")).unwrap();
        let hello = AppHello::new();
        let (_, mut reply) = device_respond(&real, hello.message()).unwrap();
        // A relay putting its own key in place of the device's breaks the signature.
        reply[37..69].copy_from_slice(&fake.public());
        assert!(hello.finish(&reply).is_err());
        let _ = std::fs::remove_file(path.with_extension("a"));
        let _ = std::fs::remove_file(path.with_extension("b"));
    }

    #[test]
    fn hex_round_trip_and_fingerprint() {
        let k = [7u8; 32];
        assert_eq!(from_hex(&hex(&k)), Some(k));
        assert_eq!(fingerprint(&k).len(), 19);
    }
}
