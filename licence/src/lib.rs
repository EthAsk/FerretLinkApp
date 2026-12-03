//! Licence files and update manifests for the paid edition.
//!
//! Both are signed with Ed25519 and checked offline, so no licence server has
//! to be reachable. Ferret Link holds the private keys; only the public
//! halves are in this repository (`keys.rs`). Licences and update manifests
//! use different keys, so a leaked licence key can't be used to push updates.
//!
//! Format of a licence: `FLLIC1.<base64url payload>.<base64url signature>`
//! where the payload is the JSON of [`Licence`]. An update manifest is JSON,
//! `{"payload": "<base64 of the manifest JSON>", "sig": "<base64 signature>"}`.

pub mod keys;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

/// A licence stays fully working this long after it expires.
pub const GRACE_SECS: i64 = 30 * 24 * 3600;
const PREFIX: &str = "FLLIC1";

/// How the licence is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Model {
    /// Named technician accounts that can sign in.
    Technician,
    /// Remote sessions open at the same time.
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Licence {
    pub v: u32,
    /// Licence reference, e.g. FL-2026-0001.
    pub id: String,
    pub customer: String,
    /// The console's host name (e.g. support.example.com). Empty: any.
    #[serde(default)]
    pub console: String,
    pub model: Model,
    pub seats: u32,
    /// Fully custom builds (own program name and installer) are included.
    #[serde(default)]
    pub custom_build: bool,
    pub issued: i64,
    pub expires: i64,
}

/// Where a licence stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// No licence: the free edition.
    Free,
    Valid,
    /// Expired less than [`GRACE_SECS`] ago: still working, with a warning.
    Grace,
    /// Expired and out of grace: back to the free edition's behaviour.
    Expired,
    /// Not signed by Ferret Link, damaged, or for another console address.
    Invalid,
}

impl State {
    /// Paid features (runtime branding, signed apps enrolling, auto-update) work.
    pub fn paid(self) -> bool {
        matches!(self, State::Valid | State::Grace)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: State,
    pub licence: Option<Licence>,
    /// Why it is Invalid.
    pub problem: String,
}

impl Status {
    pub fn free() -> Self {
        Status {
            state: State::Free,
            licence: None,
            problem: String::new(),
        }
    }
}

/// Check a licence's signature against `public`. Doesn't look at dates.
pub fn parse_with(text: &str, public: &[u8; 32]) -> Result<Licence, String> {
    let text: String = text.split_whitespace().collect();
    let mut parts = text.split('.');
    let (Some(PREFIX), Some(payload), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("That isn't a FerretLink licence.".into());
    };
    let payload = B64.decode(payload).map_err(|_| "The licence is damaged.")?;
    let sig = B64.decode(sig).map_err(|_| "The licence is damaged.")?;
    let sig = Signature::from_slice(&sig).map_err(|_| "The licence is damaged.")?;
    let vk = VerifyingKey::from_bytes(public).map_err(|_| "Bad licence key.")?;
    vk.verify(&payload, &sig)
        .map_err(|_| "The licence isn't signed by Ferret Link.")?;
    let l: Licence = serde_json::from_slice(&payload).map_err(|_| "The licence is damaged.")?;
    if l.v != 1 {
        return Err("This licence needs a newer FerretLink.".into());
    }
    Ok(l)
}

/// The host part of a URL or host name, lower case, without port.
pub fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or("");
    let host = if let Some(stripped) = host.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    host.to_ascii_lowercase()
}

/// Work out the status of `text` (None or blank: free) at time `now`, for a
/// console at `console_url` (None: not known, so the address isn't checked).
pub fn status_with(
    text: Option<&str>,
    console_url: Option<&str>,
    now: i64,
    public: &[u8; 32],
) -> Status {
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Status::free();
    };
    let invalid = |problem: String| Status {
        state: State::Invalid,
        licence: None,
        problem,
    };
    let l = match parse_with(text, public) {
        Ok(l) => l,
        Err(e) => return invalid(e),
    };
    if let Some(url) = console_url.filter(|u| !u.is_empty()) {
        let want = l.console.to_ascii_lowercase();
        if !want.is_empty() && host_of(url) != host_of(&want) {
            return invalid(format!(
                "This licence is for {}, not {}.",
                l.console,
                host_of(url)
            ));
        }
    }
    let state = if now <= l.expires {
        State::Valid
    } else if now <= l.expires + GRACE_SECS {
        State::Grace
    } else {
        State::Expired
    };
    Status {
        state,
        licence: Some(l),
        problem: String::new(),
    }
}

/// [`status_with`] using the built-in licence key.
pub fn status(text: Option<&str>, console_url: Option<&str>, now: i64) -> Status {
    status_with(text, console_url, now, &keys::LICENCE_PUBLIC)
}

/// Sign a licence (used by the `ferretlink-licence` tool).
pub fn sign(l: &Licence, key: &SigningKey) -> String {
    let payload = serde_json::to_vec(l).expect("licence serialises");
    let sig = key.sign(&payload);
    format!(
        "{PREFIX}.{}.{}",
        B64.encode(&payload),
        B64.encode(sig.to_bytes())
    )
}

// ---------------------------------------------------------------------------
// Update manifests

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// Platform key, e.g. `linux-x86_64`, `windows-x86_64`, `macos-aarch64`.
    pub platform: String,
    /// What it is: `service`, `console`, `client`.
    pub kind: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub v: u32,
    pub channel: String,
    pub version: String,
    pub released: i64,
    #[serde(default)]
    pub notes: String,
    pub artifacts: Vec<Artifact>,
}

#[derive(Serialize, Deserialize)]
struct Signed {
    payload: String,
    sig: String,
}

pub fn sign_manifest(m: &Manifest, key: &SigningKey) -> String {
    let payload = serde_json::to_vec(m).expect("manifest serialises");
    let sig = key.sign(&payload);
    serde_json::to_string_pretty(&Signed {
        payload: B64.encode(&payload),
        sig: B64.encode(sig.to_bytes()),
    })
    .expect("signed manifest serialises")
}

pub fn parse_manifest_with(text: &str, public: &[u8; 32]) -> Result<Manifest, String> {
    let s: Signed = serde_json::from_str(text).map_err(|_| "The update list is damaged.")?;
    let payload = B64
        .decode(s.payload.trim_end_matches('='))
        .map_err(|_| "The update list is damaged.")?;
    let sig = B64
        .decode(s.sig.trim_end_matches('='))
        .map_err(|_| "The update list is damaged.")?;
    let sig = Signature::from_slice(&sig).map_err(|_| "The update list is damaged.")?;
    VerifyingKey::from_bytes(public)
        .map_err(|_| "Bad update key.")?
        .verify(&payload, &sig)
        .map_err(|_| "The update list isn't signed by Ferret Link.")?;
    let m: Manifest = serde_json::from_slice(&payload).map_err(|_| "The update list is damaged.")?;
    if m.v != 1 {
        return Err("This update list needs a newer FerretLink.".into());
    }
    Ok(m)
}

pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    parse_manifest_with(text, &keys::UPDATE_PUBLIC)
}

/// `a` is a newer dotted version than `b` (numbers only; extra parts ignored).
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split('.')
            .map(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>())
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parse(a), parse(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn signing_key_from_file(text: &str) -> Result<SigningKey, String> {
    let bytes = B64
        .decode(text.trim())
        .map_err(|_| "That isn't a signing key file.")?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "That isn't a signing key file.")?;
    Ok(SigningKey::from_bytes(&arr))
}

pub fn generate_key() -> (String, [u8; 32]) {
    let key = SigningKey::generate(&mut rand_core::OsRng);
    (B64.encode(key.to_bytes()), key.verifying_key().to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (SigningKey, [u8; 32]) {
        let k = SigningKey::generate(&mut rand_core::OsRng);
        let p = k.verifying_key().to_bytes();
        (k, p)
    }

    fn lic(expires: i64) -> Licence {
        Licence {
            v: 1,
            id: "FL-TEST".into(),
            customer: "Test Ltd".into(),
            console: "support.test.example".into(),
            model: Model::Technician,
            seats: 3,
            custom_build: false,
            issued: 0,
            expires,
        }
    }

    #[test]
    fn states() {
        let (k, p) = pair();
        let text = sign(&lic(1000), &k);
        let at = |now, url| status_with(Some(&text), url, now, &p).state;
        assert_eq!(at(10, None), State::Valid);
        assert_eq!(at(1000 + 5, None), State::Grace);
        assert_eq!(at(1000 + GRACE_SECS + 1, None), State::Expired);
        assert_eq!(at(10, Some("https://support.test.example/admin/")), State::Valid);
        assert_eq!(at(10, Some("https://other.example")), State::Invalid);
        assert_eq!(status_with(None, None, 0, &p).state, State::Free);
        assert_eq!(status_with(Some("  "), None, 0, &p).state, State::Free);
    }

    #[test]
    fn tamper_and_wrong_key() {
        let (k, p) = pair();
        let (_, other) = pair();
        let text = sign(&lic(1000), &k);
        assert_eq!(status_with(Some(&text), None, 0, &other).state, State::Invalid);
        let mut bad = text.clone();
        bad.insert(12, 'A');
        assert_eq!(status_with(Some(&bad), None, 0, &p).state, State::Invalid);
        // Whitespace from copy and paste is fine.
        let wrapped = format!("{}\n{}", &text[..20], &text[20..]);
        assert_eq!(status_with(Some(&wrapped), None, 0, &p).state, State::Valid);
    }

    #[test]
    fn manifests() {
        let (k, p) = pair();
        let m = Manifest {
            v: 1,
            channel: "stable".into(),
            version: "0.2.0".into(),
            released: 5,
            notes: String::new(),
            artifacts: vec![],
        };
        let t = sign_manifest(&m, &k);
        assert_eq!(parse_manifest_with(&t, &p).unwrap(), m);
        let tampered = t.replace("payload\": \"", "payload\": \"AA");
        assert!(parse_manifest_with(&tampered, &p).is_err());
        assert!(parse_manifest_with(&t, &pair().1).is_err());
    }

    #[test]
    fn versions() {
        assert!(newer("0.1.0", "0.0.9"));
        assert!(newer("1.0", "0.9.9"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1", "0.1.1"));
        assert!(newer("v0.2.0", "0.1.9"));
    }

    #[test]
    fn hosts() {
        assert_eq!(host_of("https://Support.Test.Example:8443/admin"), "support.test.example");
        assert_eq!(host_of("wss://a.b/agent/ws"), "a.b");
        assert_eq!(host_of("a.b"), "a.b");
    }
}
