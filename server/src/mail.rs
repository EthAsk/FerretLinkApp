//! Outgoing email through Microsoft 365 (Graph), for messages the server sends
//! on a technician's behalf, such as an installer share link. The server signs
//! in as an app that may send as one mailbox only; nothing here reads mail.
//!
//! Settings, from the environment (server.env):
//!   FERRETLINK_MAIL_TENANT, FERRETLINK_MAIL_CLIENT_ID, FERRETLINK_MAIL_CLIENT_SECRET
//!   FERRETLINK_MAIL_MAILBOX  the mailbox the app may send as (its primary address)
//!   FERRETLINK_MAIL_FROM     the address shown to the reader (defaults to the mailbox);
//!                            it can be another address of that mailbox
//! With any of the first four missing, mail is off and the Console hides it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Settings {
    tenant: String,
    client_id: String,
    secret: String,
    mailbox: String,
    from: String,
}

fn settings() -> Option<Settings> {
    let get = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let mailbox = get("FERRETLINK_MAIL_MAILBOX")?;
    Some(Settings {
        tenant: get("FERRETLINK_MAIL_TENANT")?,
        client_id: get("FERRETLINK_MAIL_CLIENT_ID")?,
        secret: get("FERRETLINK_MAIL_CLIENT_SECRET")?,
        from: get("FERRETLINK_MAIL_FROM").unwrap_or_else(|| mailbox.clone()),
        mailbox,
    })
}

pub fn enabled() -> bool {
    settings().is_some()
}

/// A plain address: one @, no spaces, quotes, brackets or control characters.
pub fn valid_address(a: &str) -> bool {
    let Some((local, domain)) = a.split_once('@') else { return false };
    a.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
        && !domain.contains('@')
        && a.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'-' | b'_' | b'+'))
}

fn agent(secs: u64) -> Result<ureq::Agent, String> {
    let tls = native_tls::TlsConnector::new().map_err(|e| format!("TLS isn't available: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(secs))
        .tls_connector(std::sync::Arc::new(tls))
        .build())
}

/// Access token, kept in memory only.
static TOKEN: Mutex<Option<(String, Instant)>> = Mutex::new(None);

fn token(s: &Settings) -> Result<String, String> {
    if let Some((t, until)) = TOKEN.lock().unwrap().as_ref() {
        if Instant::now() < *until {
            return Ok(t.clone());
        }
    }
    let url = format!("https://login.microsoftonline.com/{}/oauth2/v2.0/token", s.tenant);
    let resp = agent(20)?
        .post(&url)
        .send_form(&[
            ("grant_type", "client_credentials"),
            ("client_id", &s.client_id),
            ("client_secret", &s.secret),
            ("scope", "https://graph.microsoft.com/.default"),
        ])
        .map_err(|e| match e {
            ureq::Error::Status(code, r) => format!("Microsoft sign-in refused ({code}): {}", error_text(&r.into_string().unwrap_or_default())),
            e => format!("couldn't reach Microsoft: {e}"),
        })?;
    let v: serde_json::Value = serde_json::from_str(&resp.into_string().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let t = v["access_token"].as_str().ok_or("Microsoft sent no access token")?.to_string();
    let secs = v["expires_in"].as_u64().unwrap_or(600).saturating_sub(120).max(60);
    *TOKEN.lock().unwrap() = Some((t.clone(), Instant::now() + Duration::from_secs(secs)));
    Ok(t)
}

/// Microsoft's error text without echoing anything long or odd.
fn error_text(body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let msg = v["error_description"]
        .as_str()
        .or_else(|| v["error"]["message"].as_str())
        .or_else(|| v["error"].as_str())
        .unwrap_or("no detail");
    msg.lines().next().unwrap_or("").chars().take(200).collect()
}

/// Send a plain-text message. Blocking: call from `spawn_blocking`.
pub fn send_blocking(to: &str, subject: &str, body: &str) -> Result<(), String> {
    let s = settings().ok_or("Email isn't set up on this server.")?;
    if !valid_address(to) {
        return Err("That doesn't look like an email address.".into());
    }
    if subject.chars().any(char::is_control) {
        return Err("Bad subject.".into());
    }
    let t = token(&s)?;
    let url = format!("https://graph.microsoft.com/v1.0/users/{}/sendMail", s.mailbox);
    let msg = serde_json::json!({
        "message": {
            "subject": subject,
            "body": { "contentType": "Text", "content": body },
            "toRecipients": [{ "emailAddress": { "address": to } }],
            "from": { "emailAddress": { "address": s.from } },
        },
        "saveToSentItems": false,
    });
    agent(30)?
        .post(&url)
        .set("authorization", &format!("Bearer {t}"))
        .set("content-type", "application/json")
        .send_string(&msg.to_string())
        .map(|_| ())
        .map_err(|e| match e {
            ureq::Error::Status(401, _) => {
                *TOKEN.lock().unwrap() = None;
                "Microsoft refused the token. Try again.".to_string()
            }
            ureq::Error::Status(code, r) => format!("Microsoft refused the message ({code}): {}", error_text(&r.into_string().unwrap_or_default())),
            e => format!("couldn't reach Microsoft: {e}"),
        })
}

/// Sends per technician per hour, so a stolen session can't spam.
pub struct Limit(Mutex<std::collections::HashMap<String, Vec<Instant>>>);

impl Default for Limit {
    fn default() -> Self {
        Self(Mutex::new(Default::default()))
    }
}

impl Limit {
    pub fn allow(&self, who: &str) -> bool {
        let mut m = self.0.lock().unwrap();
        let v = m.entry(who.to_string()).or_default();
        v.retain(|t| t.elapsed() < Duration::from_secs(3600));
        if v.len() >= 20 {
            return false;
        }
        v.push(Instant::now());
        true
    }
}
