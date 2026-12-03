// Technicians (admins only), the audit log, and confirming ferretlink:// links.
// All untrusted text is set with textContent, never innerHTML.

let me = null;
let techs = [];
let auditEntries = [];

function onMe(m) {
  me = m;
  $("#me").textContent = m.username;
  // Global administrators get the FerretLink section; tenant-level user
  // management is under Organisation.
  $("#btn-fladmin").hidden = !(m.admin && !m.limited);
  // New tenants need access to the whole organisation.
  $("#org-add-tenant").hidden = !!m.limited;
  newAccess = accessPicker($("#tech-new-access"), true, []);
}

// ---------------------------------------------------------------------------
// Access (what part of the organisation someone can work on)

const ORG_KIND_LABEL = { tenant: "Tenant", company: "Company", site: "Site" };

/** Can I hand out this item? (It, or something above it, is in my scope.) */
function canGrant(kind, id, tenant, company) {
  if (!me || !me.limited) return true;
  const has = (k, i) => me.scopes.some((s) => s.kind === k && s.id === i);
  return has(kind, id) || (kind !== "tenant" && has("tenant", tenant)) || (kind === "site" && has("company", company));
}

function orgName(kind, id) {
  for (const t of org) {
    if (kind === "tenant" && t.id === id) return t.name;
    for (const c of t.companies) {
      if (kind === "company" && c.id === id) return `${t.name} › ${c.name}`;
      for (const s of c.sites) if (kind === "site" && s.id === id) return `${t.name} › ${c.name} › ${s.name}`;
    }
  }
  return `${ORG_KIND_LABEL[kind] || kind} ${id} (deleted)`;
}

function describeAccess(t) {
  if (!t.limited) return "Access: whole organisation";
  if (!t.scopes.length) return "Access: nothing (everything it had was deleted)";
  return "Access: " + t.scopes.map((s) => orgName(s.kind, s.id)).join("; ");
}

/**
 * Build an access picker in `box`: "Whole organisation" (only for admins
 * who have it themselves) or "Only these" with a tick list of the tree.
 * Returns () => scopes ([] means the whole organisation), or null if
 * "Only these" has nothing ticked.
 */
function accessPicker(box, wholeDefault, selected, labels = {}) {
  box.replaceChildren();
  const name = "acc" + Math.random().toString(36).slice(2);
  const mode = el("div", "access-mode");
  const radio = (value, text) => {
    const l = document.createElement("label");
    const r = document.createElement("input");
    r.type = "radio"; r.name = name; r.value = value;
    l.append(r, document.createTextNode(text));
    return [l, r];
  };
  const canWhole = !me || !me.limited;
  const [wl, wr] = radio("whole", labels.whole || "Whole organisation");
  const [ol, or] = radio("only", labels.only || "Only these:");
  if (canWhole) mode.append(wl);
  mode.append(ol);
  const tree = el("div", "access-tree");
  const boxes = [];
  const tick = (kind, id, text, lvl, tenant, company) => {
    if (!canGrant(kind, id, tenant, company)) {
      // Shown for context only.
      tree.append(el("div", `lvl-${lvl} kind`, text));
      return;
    }
    const l = document.createElement("label");
    l.className = `lvl-${lvl}`;
    const c = document.createElement("input");
    c.type = "checkbox";
    c.checked = selected.some((s) => s.kind === kind && s.id === id);
    boxes.push({ c, kind, id });
    l.append(c, document.createTextNode(text), el("span", "kind", ORG_KIND_LABEL[kind].toLowerCase()));
    tree.append(l);
  };
  for (const t of org) {
    tick("tenant", t.id, t.name, "tenant", t.id, 0);
    for (const c of t.companies) {
      tick("company", c.id, c.name, "company", t.id, c.id);
      for (const s of c.sites) tick("site", s.id, s.name, "site", t.id, c.id);
    }
  }
  if (!org.length) tree.append(el("div", "kind", "No tenants yet."));
  const whole = canWhole && wholeDefault && !selected.length;
  wr.checked = whole;
  or.checked = !whole;
  tree.hidden = whole;
  for (const r of [wr, or]) r.addEventListener("change", () => { tree.hidden = wr.checked; });
  box.append(mode, tree);
  return () => {
    if (canWhole && wr.checked) return [];
    const scopes = boxes.filter((b) => b.c.checked).map((b) => ({ kind: b.kind, id: b.id }));
    return scopes.length ? scopes : null;
  };
}
let newAccess = null;

function onAdminError(reason) {
  if ($("#techs").open) $("#techs-error").textContent = reason;
}

// ---------------------------------------------------------------------------
// Technicians

function renderTechs() {
  const list = $("#tech-list");
  list.replaceChildren();
  for (const t of techs) {
    if (techsTenant !== null && t.limited && !t.scopes.some((x) => scopeInTenant(x, techsTenant))) continue;
    const globalHere = techsTenant !== null && !t.limited;
    const li = el("li", "tech-row");
    const name = el("span", "label", t.username);
    if (t.admin) name.append(el("span", "tag admin", "admin"));
    if (t.disabled) name.append(el("span", "tag off", "disabled"));
    if (!t.set_up) name.append(el("span", "tag", "not set up yet"));
    name.append(el("span", "meta", t.last_sign_in ? `last signed in ${fmt(t.last_sign_in)}` : "never signed in"));
    name.append(el("span", "access", describeAccess(t)));
    li.append(name);
    if (globalHere) {
      li.append(el("span", "meta", "global: managed under FerretLink"));
    } else if (me && t.username !== me.username) {
      const edit = el("div", "access-edit");
      edit.hidden = true;
      li.append(
        btn("Access…", "secondary", () => {
          if (!edit.hidden) { edit.hidden = true; return; }
          edit.hidden = false;
          const box = el("div", "access-box");
          const get = accessPicker(box, !t.limited, t.limited ? t.scopes : []);
          const save = btn("Save access", "", () => {
            const scopes = get();
            if (!scopes) { $("#techs-error").textContent = "Tick at least one tenant, company or site."; return; }
            $("#techs-error").textContent = "";
            send({ type: "set_tech_scopes", tech_id: t.id, scopes });
            edit.hidden = true;
          });
          edit.replaceChildren(box, save);
        }),
        confirmBtn("Reset", () => send({ type: "reset_tech", tech_id: t.id })),
        btn(t.disabled ? "Enable" : "Disable", "secondary", () => send({ type: "set_tech_disabled", tech_id: t.id, disabled: !t.disabled })),
        confirmBtn("Delete", () => send({ type: "delete_tech", tech_id: t.id })),
      );
      li.append(edit);
    } else {
      li.append(el("span", "meta", "you"));
    }
    list.append(li);
  }
}

function onTechs(list) {
  techs = list;
  if ($("#techs").open) renderTechs();
}

function onSetupCode(m) {
  $("#tech-code").hidden = false;
  $("#tech-code-for").textContent = `Give this setup code to ${m.username}. In FerretLink Console or the web admin they choose "Set up your account", enter it, choose a password and add an authenticator.`;
  $("#tech-code-value").textContent = m.code;
  $("#tech-code-expiry").textContent = `Works once, until ${fmt(m.expires)}. It won't be shown again.`;
}

// null = everyone (global administrators); a tenant id = just that tenant's people.
let techsTenant = null;

function openTechs(tenantId) {
  techsTenant = tenantId;
  $("#techs-error").textContent = "";
  $("#tech-code").hidden = true;
  const t = tenantId === null ? null : org.find((x) => x.id === tenantId);
  $("#techs-title").textContent = t ? `Technicians: ${t.name}` : "Technicians (everyone)";
  $("#tech-new-access").hidden = !!t;
  newAccess = t ? null : accessPicker($("#tech-new-access"), true, []);
  renderTechs();
  send({ type: "list_techs" });
  $("#techs").showModal();
}

/** Does this access item sit inside the tenant? */
function scopeInTenant(s, tenantId) {
  const t = org.find((x) => x.id === tenantId);
  if (!t) return false;
  if (s.kind === "tenant") return s.id === tenantId;
  return t.companies.some((c) => (s.kind === "company" ? c.id === s.id : c.sites.some((x) => x.id === s.id)));
}

$("#btn-fladmin").addEventListener("click", () => $("#fladmin").showModal());
$("#fladmin-close").addEventListener("click", () => $("#fladmin").close());
$("#btn-techs").addEventListener("click", () => { $("#fladmin").close(); openTechs(null); });
$("#techs-close").addEventListener("click", () => { $("#tech-code").hidden = true; $("#techs").close(); });
$("#tech-add").addEventListener("click", () => {
  const username = $("#tech-name").value.trim().toLowerCase();
  $("#techs-error").textContent = "";
  if (!username) { $("#techs-error").textContent = "Enter a username."; return; }
  const scopes = techsTenant !== null ? [{ kind: "tenant", id: techsTenant }] : newAccess ? newAccess() : [];
  if (!scopes) { $("#techs-error").textContent = "Tick at least one tenant, company or site this technician can work on."; return; }
  send({ type: "create_tech", username, admin: $("#tech-admin").checked, scopes });
  $("#tech-name").value = "";
  $("#tech-admin").checked = false;
  if (techsTenant === null) newAccess = accessPicker($("#tech-new-access"), true, []);
});
$("#tech-code-copy").addEventListener("click", async () => {
  try { await navigator.clipboard.writeText($("#tech-code-value").textContent); $("#tech-code-copy").textContent = "Copied"; }
  catch { $("#tech-code-copy").textContent = "Select and copy"; }
  setTimeout(() => { $("#tech-code-copy").textContent = "Copy"; }, 1500);
});

// ---------------------------------------------------------------------------
// Audit log

function deviceName(id) {
  const d = devices.get(id);
  return d ? label(d) : id;
}

function renderAudit() {
  const q = $("#audit-filter").value.trim().toLowerCase();
  const body = $("#audit-table tbody");
  body.replaceChildren();
  for (const e of auditEntries) {
    const subject = deviceName(e.subject);
    if (q && ![e.actor, subject, e.event].join(" ").toLowerCase().includes(q)) continue;
    const tr = document.createElement("tr");
    const td = (text, cls) => { const c = document.createElement("td"); c.textContent = text; if (cls) c.className = cls; return c; };
    tr.append(td(fmt(e.ts)), td(e.actor || "—"), td(e.event), td(subject, "subject"));
    body.append(tr);
  }
}

function onAudit(entries) {
  auditEntries = entries;
  renderAudit();
}

$("#btn-audit").addEventListener("click", () => {
  auditEntries = [];
  renderAudit();
  send({ type: "get_audit" });
  $("#audit").showModal();
});
$("#audit-refresh").addEventListener("click", () => send({ type: "get_audit" }));
$("#audit-close").addEventListener("click", () => $("#audit").close());
$("#audit-filter").addEventListener("input", renderAudit);

// ---------------------------------------------------------------------------
// ferretlink:// links from the web admin (app only)

const PROTO_LABEL = { rdp: "Remote desktop", vnc: "Screen sharing (VNC)", native: "Screen sharing (FerretLink)", backstage: "Backstage" };
let pendingLink = null;

listen("deep_link", ({ payload: link }) => {
  if (link.proto === "files") {
    // Just browsing: no session to confirm.
    if (devices.has(link.device_id)) { select(link.device_id); showTab("files"); }
    else $("#status").textContent = "That device isn't in your list.";
    return;
  }
  pendingLink = link;
  const name = devices.get(link.device_id) ? label(devices.get(link.device_id)) : (link.name || link.device_id);
  $("#link-title").textContent = `${PROTO_LABEL[link.proto]} to ${name}?`;
  if (!$("#link-confirm").open) $("#link-confirm").showModal();
});
$("#link-confirm").addEventListener("close", () => {
  const link = pendingLink;
  pendingLink = null;
  if (!link || $("#link-confirm").returnValue !== "open") return;
  const d = devices.get(link.device_id);
  const name = d ? label(d) : (link.name || link.device_id);
  invoke("open_remote_window", {
    deviceId: link.device_id,
    name: link.proto === "backstage" ? `${name} (backstage)` : name,
    proto: link.proto,
    identity: (d && d.identity) || "",
    os: (d && d.os) || "",
  }).catch((err) => { $("#status").textContent = String(err); });
});

// ---------------------------------------------------------------------------
// My account: change password and passkeys

$("#btn-account").addEventListener("click", async () => {
  $("#pw-error").textContent = ""; $("#pw-ok").textContent = "";
  $("#pw-form").reset();
  const web = !!(window.__TAURI__ && window.__TAURI__.web);
  const pkReady = !$("#pk-section").hidden;
  $("#acct-pk-text").hidden = pkReady;
  if (pkReady && window.refreshPasskeys) window.refreshPasskeys();
  $("#acct-pk-text").textContent = pkReady
    ? ""
    : web
      ? "Passkeys work only at the server's public https address (not an IP address or a private name). Open the console there to add one."
      : "Passkeys are added in the web console, at your server's public https address (for example https://console.example.com/admin/). Open it in a browser, sign in, and choose Account.";
  $("#account").showModal();
});
$("#account-close").addEventListener("click", () => $("#account").close());
$("#pw-form").addEventListener("submit", (e) => {
  e.preventDefault();
  $("#pw-error").textContent = ""; $("#pw-ok").textContent = "";
  if ($("#pw-new").value !== $("#pw-new2").value) { $("#pw-error").textContent = "The two new passwords don't match."; return; }
  $("#pw-submit").disabled = true;
  invoke("change_password", { current: $("#pw-current").value, code: $("#pw-code").value.trim(), new: $("#pw-new").value })
    .then(() => { $("#pw-form").reset(); $("#pw-ok").textContent = "Password changed."; })
    .catch((err) => { $("#pw-error").textContent = String(err); })
    .finally(() => { $("#pw-submit").disabled = false; });
});
