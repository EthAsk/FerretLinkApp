//! What part of the organisation a technician may see and work on.
//!
//! A technician (admin or not) is either unlimited, or limited to a list of
//! tenants, companies and sites, each with everything under it. A limited
//! account whose scopes have all been deleted sees nothing: being limited is
//! its own flag, so an empty list never turns into "everything".

use std::collections::HashSet;

use ferretlink_proto::{
    AuditEntry, DeviceInfo, EnrolKeyInfo, OrgKind, ScopeRef, TechInfo, TenantInfo, ToolInfo,
};
use rusqlite::{params, OptionalExtension};

use crate::AppState;

#[derive(Clone, Debug, Default)]
pub struct Access {
    pub limited: bool,
    pub scopes: Vec<ScopeRef>,
    /// Fully in scope (everything under them too).
    tenants: HashSet<i64>,
    companies: HashSet<i64>,
    sites: HashSet<i64>,
    /// Shown for context only (above something in scope).
    show_tenants: HashSet<i64>,
    show_companies: HashSet<i64>,
}

impl Access {
    pub fn unlimited() -> Self {
        Self::default()
    }

    /// Expand `scopes` against the organisation tree.
    pub fn new(limited: bool, scopes: Vec<ScopeRef>, org: &[TenantInfo]) -> Self {
        let mut a = Access {
            limited,
            scopes,
            ..Default::default()
        };
        if !limited {
            return a;
        }
        let has = |kind: OrgKind, id: i64| a.scopes.iter().any(|s| s.kind == kind && s.id == id);
        let (mut tenants, mut companies, mut sites) = (HashSet::new(), HashSet::new(), HashSet::new());
        let (mut show_t, mut show_c) = (HashSet::new(), HashSet::new());
        for t in org {
            let t_in = has(OrgKind::Tenant, t.id);
            if t_in {
                tenants.insert(t.id);
            }
            for c in &t.companies {
                let c_in = t_in || has(OrgKind::Company, c.id);
                if c_in {
                    companies.insert(c.id);
                    show_t.insert(t.id);
                }
                for s in &c.sites {
                    if c_in || has(OrgKind::Site, s.id) {
                        sites.insert(s.id);
                        show_t.insert(t.id);
                        show_c.insert(c.id);
                    }
                }
            }
            if t_in {
                show_t.insert(t.id);
            }
        }
        a.tenants = tenants;
        a.companies = companies;
        a.sites = sites;
        a.show_tenants = show_t;
        a.show_companies = show_c;
        a
    }

    pub fn tenant(&self, id: i64) -> bool {
        !self.limited || self.tenants.contains(&id)
    }
    pub fn company(&self, id: i64) -> bool {
        !self.limited || self.companies.contains(&id)
    }
    pub fn site(&self, id: i64) -> bool {
        !self.limited || self.sites.contains(&id)
    }
    /// The org item itself is in scope (to rename, delete, add under it).
    pub fn org_item(&self, kind: OrgKind, id: i64) -> bool {
        match kind {
            OrgKind::Tenant => self.tenant(id),
            OrgKind::Company => self.company(id),
            OrgKind::Site => self.site(id),
        }
    }

    pub fn device(&self, st: &AppState, device_id: &str) -> bool {
        !self.limited || st.device_site(device_id).is_some_and(|s| self.sites.contains(&s))
    }

    /// Everything `other` covers is inside this scope (for admins handing
    /// out access). Unlimited `other` fits only an unlimited admin.
    pub fn covers(&self, other_limited: bool, other: &[ScopeRef]) -> bool {
        if !self.limited {
            return true;
        }
        other_limited && other.iter().all(|s| self.org_item(s.kind, s.id))
    }

    pub fn devices(&self, list: Vec<DeviceInfo>) -> Vec<DeviceInfo> {
        if !self.limited {
            return list;
        }
        list.into_iter().filter(|d| self.sites.contains(&d.site_id)).collect()
    }

    pub fn enrol_keys(&self, list: Vec<EnrolKeyInfo>) -> Vec<EnrolKeyInfo> {
        if !self.limited {
            return list;
        }
        list.into_iter().filter(|k| self.sites.contains(&k.site_id)).collect()
    }

    /// The tree cut down to what's in scope, plus the tenants and companies
    /// above it. (The tenant's screen-sharing password stays: VNC sessions
    /// to its devices in scope need it, and tunnels are checked against the
    /// scope on the server anyway.)
    pub fn org(&self, tenants: Vec<TenantInfo>) -> Vec<TenantInfo> {
        if !self.limited {
            return tenants;
        }
        tenants
            .into_iter()
            .filter(|t| self.show_tenants.contains(&t.id))
            .map(|mut t| {
                t.companies.retain(|c| self.show_companies.contains(&c.id) || self.companies.contains(&c.id));
                for c in &mut t.companies {
                    if !self.companies.contains(&c.id) {
                        c.sites.retain(|s| self.sites.contains(&s.id));
                    }
                }
                t
            })
            .collect()
    }

    /// Audit entries about devices in scope, and the technician's own.
    pub fn audit(&self, st: &AppState, me: &str, list: Vec<AuditEntry>) -> Vec<AuditEntry> {
        if !self.limited {
            return list;
        }
        let devices: HashSet<String> = self
            .devices(st.devices())
            .into_iter()
            .map(|d| d.device_id)
            .collect();
        list.into_iter()
            .filter(|e| e.actor == me || devices.contains(&e.subject))
            .collect()
    }

    /// Toolbox items for every client, or for at least one site in scope.
    pub fn tools(&self, list: Vec<ToolInfo>, org: &[TenantInfo]) -> Vec<ToolInfo> {
        if !self.limited {
            return list;
        }
        list.into_iter()
            .filter(|t| {
                t.scopes.is_empty()
                    || Access::new(true, t.scopes.clone(), org)
                        .sites
                        .iter()
                        .any(|s| self.sites.contains(s))
            })
            .collect()
    }

    /// Technicians a (limited) admin may see and manage: those entirely
    /// inside their scope.
    pub fn techs(&self, list: Vec<TechInfo>) -> Vec<TechInfo> {
        if !self.limited {
            return list;
        }
        list.into_iter()
            .filter(|t| self.covers(t.limited, &t.scopes))
            .collect()
    }
}

fn kind_str(k: OrgKind) -> &'static str {
    match k {
        OrgKind::Tenant => "tenant",
        OrgKind::Company => "company",
        OrgKind::Site => "site",
    }
}

fn kind_from(s: &str) -> Option<OrgKind> {
    match s {
        "tenant" => Some(OrgKind::Tenant),
        "company" => Some(OrgKind::Company),
        "site" => Some(OrgKind::Site),
        _ => None,
    }
}

pub fn init(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS tech_scope (
             tech_id INTEGER NOT NULL,
             kind TEXT NOT NULL,
             org_id INTEGER NOT NULL,
             PRIMARY KEY (tech_id, kind, org_id));",
    )?;
    // Added after the first release of the tech table.
    let _ = db.execute(
        "ALTER TABLE tech ADD COLUMN limited INTEGER NOT NULL DEFAULT 0",
        [],
    );
    Ok(())
}

impl AppState {
    /// (limited, scopes) for a technician.
    pub fn tech_scopes(&self, tech_id: i64) -> (bool, Vec<ScopeRef>) {
        let db = self.db.lock().unwrap();
        let limited: bool = db
            .query_row("SELECT limited FROM tech WHERE id = ?1", [tech_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            // A technician that's gone sees nothing.
            .unwrap_or(true);
        drop(db);
        (limited, self.scope_rows("tech_scope", "tech_id", tech_id))
    }

    /// Scopes stored for something in `table` (`tech_scope`, `tool_scope`).
    pub fn scope_rows(&self, table: &str, owner_col: &str, owner: i64) -> Vec<ScopeRef> {
        let db = self.db.lock().unwrap();
        let mut scopes = Vec::new();
        let sql = format!("SELECT kind, org_id FROM {table} WHERE {owner_col} = ?1 ORDER BY kind, org_id");
        if let Ok(mut q) = db.prepare(&sql) {
            if let Ok(rows) = q.query_map([owner], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
                for (k, id) in rows.flatten() {
                    if let Some(kind) = kind_from(&k) {
                        scopes.push(ScopeRef { kind, id });
                    }
                }
            }
        }
        scopes
    }

    /// Replace which clients a tool is for (empty: every client).
    pub fn set_tool_scopes(&self, tool_id: i64, scopes: &[ScopeRef]) -> Result<(), String> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(|e| e.to_string())?;
        let exists = tx
            .query_row("SELECT COUNT(*) FROM tool WHERE id = ?1", [tool_id], |r| r.get::<_, i64>(0))
            .is_ok_and(|n| n > 0);
        if !exists {
            return Err("That tool is no longer in the toolbox.".into());
        }
        tx.execute("DELETE FROM tool_scope WHERE tool_id = ?1", [tool_id])
            .map_err(|e| e.to_string())?;
        for s in scopes {
            tx.execute(
                "INSERT OR IGNORE INTO tool_scope(tool_id, kind, org_id) VALUES (?1, ?2, ?3)",
                params![tool_id, kind_str(s.kind), s.id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn set_tech_scopes(&self, tech_id: i64, limited: bool, scopes: &[ScopeRef]) -> Result<(), String> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(|e| e.to_string())?;
        let n = tx
            .execute("UPDATE tech SET limited = ?2 WHERE id = ?1", params![tech_id, limited])
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("That technician no longer exists.".into());
        }
        tx.execute("DELETE FROM tech_scope WHERE tech_id = ?1", [tech_id])
            .map_err(|e| e.to_string())?;
        if limited {
            for s in scopes {
                tx.execute(
                    "INSERT OR IGNORE INTO tech_scope(tech_id, kind, org_id) VALUES (?1, ?2, ?3)",
                    params![tech_id, kind_str(s.kind), s.id],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn access_for(&self, tech_id: i64) -> Access {
        let (limited, scopes) = self.tech_scopes(tech_id);
        if !limited {
            return Access::unlimited();
        }
        Access::new(true, scopes, &self.org())
    }

    /// The site a device is in.
    pub fn device_site(&self, device_id: &str) -> Option<i64> {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT site_id FROM devices WHERE device_id = ?1",
            [device_id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten()
    }

    /// Scopes that exist (to check what an admin hands out).
    pub fn scopes_exist(&self, scopes: &[ScopeRef]) -> bool {
        let all = Access::new(
            true,
            scopes.to_vec(),
            &self.org(),
        );
        scopes.iter().all(|s| all.org_item(s.kind, s.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferretlink_proto::{CompanyInfo, Policy, SiteInfo};

    fn tree() -> Vec<TenantInfo> {
        let site = |id| SiteInfo { id, name: format!("s{id}"), require_consent: None };
        vec![
            TenantInfo {
                id: 1,
                name: "t1".into(),
                policy: Policy::default(),
                vnc_password: "secret".into(),
                companies: vec![
                    CompanyInfo { id: 10, name: "c10".into(), sites: vec![site(100), site(101)], require_consent: None },
                    CompanyInfo { id: 11, name: "c11".into(), sites: vec![site(110)], require_consent: None },
                ],
            },
            TenantInfo {
                id: 2,
                name: "t2".into(),
                policy: Policy::default(),
                vnc_password: "other".into(),
                companies: vec![CompanyInfo { id: 20, name: "c20".into(), sites: vec![site(200)], require_consent: None }],
            },
        ]
    }

    #[test]
    fn unlimited_sees_everything() {
        let a = Access::unlimited();
        assert!(a.tenant(2) && a.site(200) && a.covers(false, &[]));
        assert_eq!(a.org(tree()).len(), 2);
    }

    #[test]
    fn tenant_scope_covers_its_tree_only() {
        let a = Access::new(true, vec![ScopeRef { kind: OrgKind::Tenant, id: 1 }], &tree());
        assert!(a.tenant(1) && a.company(11) && a.site(101));
        assert!(!a.tenant(2) && !a.site(200));
        let org = a.org(tree());
        assert_eq!(org.len(), 1);
        // May hand out access inside its tenant, never unlimited or outside.
        assert!(a.covers(true, &[ScopeRef { kind: OrgKind::Site, id: 110 }]));
        assert!(!a.covers(false, &[]));
        assert!(!a.covers(true, &[ScopeRef { kind: OrgKind::Site, id: 200 }]));
    }

    #[test]
    fn site_scope_shows_parents_without_secrets() {
        let a = Access::new(true, vec![ScopeRef { kind: OrgKind::Site, id: 101 }], &tree());
        assert!(a.site(101) && !a.site(100) && !a.company(10) && !a.tenant(1));
        let org = a.org(tree());
        assert_eq!(org.len(), 1);
        assert_eq!(org[0].companies.len(), 1);
        assert_eq!(org[0].companies[0].sites.len(), 1);
        assert_eq!(org[0].companies[0].sites[0].id, 101);
    }

    #[test]
    fn limited_with_nothing_left_sees_nothing() {
        let a = Access::new(true, vec![ScopeRef { kind: OrgKind::Site, id: 999 }], &tree());
        assert!(a.org(tree()).is_empty());
        assert!(!a.site(100) && !a.tenant(1));
        let none = Access::new(true, vec![], &tree());
        assert!(none.org(tree()).is_empty() && !none.site(100));
    }
}
