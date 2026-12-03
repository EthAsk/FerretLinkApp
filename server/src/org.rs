//! Organisation tree (tenant > company > site > device), device credentials
//! and enrolment keys.
//!
//! Secrets and enrolment keys are stored only as SHA-256 hashes. Devices get
//! their ID from the server at enrolment, so an enrolment key can't be used to
//! take over an existing device.

use ferretlink_proto::{
    CompanyInfo, EnrolKeyInfo, OrgKind, Policy, SiteInfo, TenantInfo, MAX_NAME_LEN,
};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::{ct_eq, now, AppState};

/// Characters for enrolment keys: no 0/O, 1/I/L to avoid misreading.
pub(crate) const KEY_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

pub fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn random_from(alphabet: &[u8], n: usize) -> String {
    let mut out = String::with_capacity(n);
    let limit = 256 - 256 % alphabet.len();
    while out.len() < n {
        let mut b = [0u8; 64];
        getrandom::getrandom(&mut b).expect("system random number generator");
        for v in b {
            if usize::from(v) < limit && out.len() < n {
                out.push(char::from(alphabet[usize::from(v) % alphabet.len()]));
            }
        }
    }
    out
}

/// A new enrolment key: 20 characters (about 99 bits) in groups of five.
fn new_enrol_key() -> String {
    let raw = random_from(KEY_ALPHABET, 20);
    raw.as_bytes()
        .chunks(5)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("-")
}

/// Normalise a typed key: upper case, no spaces or dashes.
pub(crate) fn normalise_key(k: &str) -> String {
    k.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn clean_name(name: &str) -> Option<String> {
    let n: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_LEN)
        .collect();
    (!n.is_empty()).then_some(n)
}

impl AppState {
    pub fn init_org(db: &rusqlite::Connection) -> rusqlite::Result<()> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS company (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, tenant_id INTEGER NOT NULL, name TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS site (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, company_id INTEGER NOT NULL, name TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS enrol_key (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, site_id INTEGER NOT NULL,
                 key_hash TEXT NOT NULL UNIQUE, hint TEXT NOT NULL, created INTEGER NOT NULL,
                 expires INTEGER NOT NULL, uses_left INTEGER, revoked INTEGER NOT NULL DEFAULT 0);",
        )?;
        for (col, ty) in [("site_id", "INTEGER"), ("secret_hash", "TEXT")] {
            let _ = db.execute(&format!("ALTER TABLE devices ADD COLUMN {col} {ty}"), []);
        }
        // "Ask the user first" below the tenant: NULL follows the level above.
        for table in ["company", "site", "devices"] {
            let _ = db.execute(&format!("ALTER TABLE {table} ADD COLUMN require_consent INTEGER"), []);
        }
        Ok(())
    }

    // ---- organisation tree

    pub fn org(&self) -> Vec<TenantInfo> {
        let db = self.db.lock().unwrap();
        let mut tenants: Vec<TenantInfo> = db
            .prepare("SELECT id, name, vnc_password, require_consent, session_banner, allow_tools FROM tenant ORDER BY name")
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok(TenantInfo {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        vnc_password: r.get(2)?,
                        policy: Policy {
                            require_consent: r.get::<_, i64>(3)? != 0,
                            session_banner: r.get::<_, i64>(4)? != 0,
                            allow_tools: r.get::<_, i64>(5)? != 0,
                        },
                        companies: vec![],
                    })
                })?
                .collect()
            })
            .unwrap_or_default();
        type Row = (i64, i64, String, Option<bool>);
        let companies: Vec<Row> = db
            .prepare("SELECT id, tenant_id, name, require_consent FROM company ORDER BY name")
            .and_then(|mut s| {
                s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect()
            })
            .unwrap_or_default();
        let sites: Vec<Row> = db
            .prepare("SELECT id, company_id, name, require_consent FROM site ORDER BY name")
            .and_then(|mut s| {
                s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect()
            })
            .unwrap_or_default();
        for t in &mut tenants {
            for (cid, tid, cname, consent) in &companies {
                if *tid != t.id {
                    continue;
                }
                let sites = sites
                    .iter()
                    .filter(|(_, c, _, _)| c == cid)
                    .map(|(id, _, name, consent)| SiteInfo {
                        id: *id,
                        name: name.clone(),
                        require_consent: *consent,
                    })
                    .collect();
                t.companies.push(CompanyInfo {
                    id: *cid,
                    name: cname.clone(),
                    sites,
                    require_consent: *consent,
                });
            }
        }
        tenants
    }

    /// The tenant a site belongs to.
    pub fn site_tenant(&self, site_id: i64) -> Option<i64> {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT c.tenant_id FROM site s JOIN company c ON c.id = s.company_id WHERE s.id = ?1",
            [site_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// (policy, VNC password) for the tenant a device belongs to.
    pub fn device_tenant(&self, device_id: &str) -> Option<(Policy, String)> {
        let db = self.db.lock().unwrap();
        db.query_row(
            // The most specific "ask the user first" wins: device, site,
            // company, then the tenant.
            "SELECT COALESCE(d.require_consent, s.require_consent, c.require_consent, t.require_consent),
                    t.session_banner, t.vnc_password, t.allow_tools
               FROM devices d JOIN site s ON s.id = d.site_id
               JOIN company c ON c.id = s.company_id JOIN tenant t ON t.id = c.tenant_id
              WHERE d.device_id = ?1",
            [device_id],
            |r| {
                Ok((
                    Policy {
                        require_consent: r.get::<_, i64>(0)? != 0,
                        session_banner: r.get::<_, i64>(1)? != 0,
                        allow_tools: r.get::<_, i64>(3)? != 0,
                    },
                    r.get(2)?,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    /// "Ask the user first" for a company, site or device (None: as the
    /// level above).
    pub fn set_consent(&self, table: &str, id: &dyn rusqlite::ToSql, require: Option<bool>) -> Result<(), String> {
        let (table, key) = match table {
            "company" => ("company", "id"),
            "site" => ("site", "id"),
            "devices" => ("devices", "device_id"),
            _ => return Err("Unknown level.".into()),
        };
        let db = self.db.lock().unwrap();
        let n = db
            .execute(
                &format!("UPDATE {table} SET require_consent = ?1 WHERE {key} = ?2"),
                params![require, id],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("That no longer exists.".into());
        }
        Ok(())
    }

    pub fn set_policy(&self, tenant_id: i64, p: Policy) -> Result<(), String> {
        let db = self.db.lock().unwrap();
        let n = db
            .execute(
                "UPDATE tenant SET require_consent = ?1, session_banner = ?2, allow_tools = ?3
                  WHERE id = ?4",
                params![
                    p.require_consent,
                    p.session_banner,
                    p.allow_tools,
                    tenant_id
                ],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("That tenant no longer exists.".into());
        }
        Ok(())
    }

    pub fn create_org(&self, kind: OrgKind, parent_id: i64, name: &str) -> Result<i64, String> {
        let name = clean_name(name).ok_or("Enter a name.")?;
        let db = self.db.lock().unwrap();
        let exists = |sql: &str| -> bool {
            db.query_row(sql, [parent_id], |_| Ok(()))
                .optional()
                .ok()
                .flatten()
                .is_some()
        };
        let r = match kind {
            OrgKind::Tenant => db.execute(
                "INSERT INTO tenant(name, vnc_password) VALUES (?1, ?2)",
                params![name, crate::vnc_password()],
            ),
            OrgKind::Company => {
                if !exists("SELECT 1 FROM tenant WHERE id = ?1") {
                    return Err("That tenant no longer exists.".into());
                }
                db.execute(
                    "INSERT INTO company(tenant_id, name) VALUES (?1, ?2)",
                    params![parent_id, name],
                )
            }
            OrgKind::Site => {
                if !exists("SELECT 1 FROM company WHERE id = ?1") {
                    return Err("That company no longer exists.".into());
                }
                db.execute(
                    "INSERT INTO site(company_id, name) VALUES (?1, ?2)",
                    params![parent_id, name],
                )
            }
        };
        r.map_err(|e| e.to_string())?;
        Ok(db.last_insert_rowid())
    }

    pub fn rename_org(&self, kind: OrgKind, id: i64, name: &str) -> Result<(), String> {
        let name = clean_name(name).ok_or("Enter a name.")?;
        let table = table(kind);
        let db = self.db.lock().unwrap();
        db.execute(
            &format!("UPDATE {table} SET name = ?1 WHERE id = ?2"),
            params![name, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Delete a tenant, company or site, only if nothing is under it.
    pub fn delete_org(&self, kind: OrgKind, id: i64) -> Result<(), String> {
        let db = self.db.lock().unwrap();
        let count = |sql: &str| -> i64 { db.query_row(sql, [id], |r| r.get(0)).unwrap_or(1) };
        let busy = match kind {
            OrgKind::Tenant => count("SELECT COUNT(*) FROM company WHERE tenant_id = ?1") > 0,
            OrgKind::Company => count("SELECT COUNT(*) FROM site WHERE company_id = ?1") > 0,
            OrgKind::Site => {
                count("SELECT COUNT(*) FROM devices WHERE site_id = ?1 AND secret_hash IS NOT NULL")
                    > 0
            }
        };
        if busy {
            return Err(match kind {
                OrgKind::Tenant => "Delete or move its companies first.",
                OrgKind::Company => "Delete its sites first.",
                OrgKind::Site => "Move or remove its devices first.",
            }
            .into());
        }
        if kind == OrgKind::Tenant && count("SELECT COUNT(*) FROM tenant") <= 1 {
            return Err("You can't delete the last tenant.".into());
        }
        if kind == OrgKind::Site {
            let _ = db.execute("DELETE FROM enrol_key WHERE site_id = ?1", [id]);
        }
        db.execute(&format!("DELETE FROM {} WHERE id = ?1", table(kind)), [id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn move_device(&self, device_id: &str, site_id: i64) -> Result<(), String> {
        if self.site_tenant(site_id).is_none() {
            return Err("That site no longer exists.".into());
        }
        let db = self.db.lock().unwrap();
        let n = db
            .execute(
                "UPDATE devices SET site_id = ?1 WHERE device_id = ?2 AND secret_hash IS NOT NULL",
                params![site_id, device_id],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("That device no longer exists.".into());
        }
        Ok(())
    }

    /// Forget a device's credentials so it can never reconnect.
    pub fn remove_device(&self, device_id: &str) {
        let db = self.db.lock().unwrap();
        let _ = db.execute("DELETE FROM devices WHERE device_id = ?1", [device_id]);
    }

    // ---- device credentials

    /// Check a device's secret. Returns true if it matches.
    pub fn device_authorised(&self, device_id: &str, secret: &str) -> bool {
        if secret.is_empty() {
            return false;
        }
        let db = self.db.lock().unwrap();
        let stored: Option<String> = db
            .query_row(
                "SELECT secret_hash FROM devices WHERE device_id = ?1",
                [device_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten();
        let given = sha256_hex(secret);
        // Compare against a dummy when unknown so timing doesn't reveal device IDs.
        let expected = stored.unwrap_or_else(|| "0".repeat(64));
        ct_eq(given.as_bytes(), expected.as_bytes()) && expected != "0".repeat(64)
    }

    // ---- enrolment keys

    pub fn create_enrol_key(
        &self,
        site_id: i64,
        hours: u32,
        uses: Option<u32>,
    ) -> Result<(String, i64), String> {
        if self.site_tenant(site_id).is_none() {
            return Err("That site no longer exists.".into());
        }
        // 0 hours means the key never expires (for RMM, Group Policy and Intune
        // rollouts that run for months); revoke it in the Console when done.
        let expires = if hours == 0 {
            NEVER
        } else {
            now() + i64::from(hours.clamp(1, 24 * 3650)) * 3600
        };
        let key = new_enrol_key();
        let normal = normalise_key(&key);
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO enrol_key(site_id, key_hash, hint, created, expires, uses_left)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                site_id,
                sha256_hex(&normal),
                &key[..5],
                now(),
                expires,
                uses.map(|u| i64::from(u.max(1)))
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok((key, expires))
    }

    pub fn enrol_keys(&self) -> Vec<EnrolKeyInfo> {
        let db = self.db.lock().unwrap();
        db.prepare(
            "SELECT id, site_id, hint, created, expires, uses_left FROM enrol_key
              WHERE revoked = 0 AND expires > ?1 AND (uses_left IS NULL OR uses_left > 0)
              ORDER BY created DESC",
        )
        .and_then(|mut s| {
            s.query_map([now()], |r| {
                Ok(EnrolKeyInfo {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    hint: r.get(2)?,
                    created: r.get(3)?,
                    expires: r.get(4)?,
                    uses_left: r.get(5)?,
                })
            })?
            .collect()
        })
        .unwrap_or_default()
    }

    pub fn revoke_enrol_key(&self, key_id: i64) {
        let db = self.db.lock().unwrap();
        let _ = db.execute("UPDATE enrol_key SET revoked = 1 WHERE id = ?1", [key_id]);
    }

    /// Use an enrolment key: on success, register a new device in the key's
    /// site and return (device ID, secret, site ID).
    pub fn enrol(&self, key: &str, hostname: &str, os: &str) -> Option<(String, String, i64)> {
        let hash = sha256_hex(&normalise_key(key));
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().ok()?;
        let (key_id, site_id): (i64, i64) = tx
            .query_row(
                "SELECT id, site_id FROM enrol_key
                  WHERE key_hash = ?1 AND revoked = 0 AND expires > ?2
                    AND (uses_left IS NULL OR uses_left > 0)",
                params![hash, now()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()??;
        tx.execute(
            "UPDATE enrol_key SET uses_left = uses_left - 1 WHERE id = ?1 AND uses_left IS NOT NULL",
            [key_id],
        )
        .ok()?;
        let device_id = uuid::Uuid::new_v4().to_string();
        let mut raw = [0u8; 32];
        getrandom::getrandom(&mut raw).ok()?;
        let secret: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        tx.execute(
            "INSERT INTO devices(device_id, hostname, os, last_seen, site_id, secret_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![device_id, hostname, os, now(), site_id, sha256_hex(&secret)],
        )
        .ok()?;
        tx.commit().ok()?;
        Some((device_id, secret, site_id))
    }
}

/// Expiry stored for a key that never expires (31 December 9999).
pub const NEVER: i64 = 253_402_300_799;

fn table(kind: OrgKind) -> &'static str {
    match kind {
        OrgKind::Tenant => "tenant",
        OrgKind::Company => "company",
        OrgKind::Site => "site",
    }
}
