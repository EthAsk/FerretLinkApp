// Organisation (tenant > company > site), enrolment keys and device management.
// Shares globals with app.js: org, siteIndex, enrolKeys, devices, current, label, placeLabel.
// All names are set with textContent, never innerHTML.

const send = (msg) => invoke("admin", { msg }).catch((err) => onServerError(String(err)));
const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
};
const btn = (text, cls, onClick) => {
  const b = el("button", cls || "secondary", text);
  b.type = "button";
  b.addEventListener("click", onClick);
  return b;
};

/** A button that needs a second click to confirm. */
function confirmBtn(text, onConfirm) {
  const b = btn(text, "secondary", () => {
    if (b.dataset.armed) { onConfirm(); return; }
    b.dataset.armed = "1";
    b.textContent = "Click again to confirm";
    setTimeout(() => { delete b.dataset.armed; b.textContent = text; }, 4000);
  });
  return b;
}

function onServerError(reason) {
  $("#status").textContent = reason;
  for (const id of ["#org-error", "#device-error"]) $(id).textContent = reason;
}

// ---------------------------------------------------------------------------
// Organisation tree

/** Inline name editor replacing `row`'s content. */
function nameEditor(row, initial, placeholder, onSave) {
  const input = el("input");
  input.value = initial;
  input.placeholder = placeholder;
  input.maxLength = 80;
  const save = () => { const v = input.value.trim(); if (v) onSave(v); };
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); save(); }
    if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); renderOrg(); }
  });
  row.replaceChildren(input, btn("Save", "", save), btn("Cancel", "secondary", renderOrg));
  input.focus();
  input.select();
}

function addRow(parent, cls, placeholder, onSave) {
  const row = el("div", "org-row " + cls);
  parent.append(row);
  nameEditor(row, "", placeholder, onSave);
}

function deviceCount(pred) {
  return [...devices.values()].filter(pred).length;
}

// ---------------------------------------------------------------------------
// "Ask the user first": set on the tenant, overridable per company, site and
// device (the most specific setting wins).

const ASK_TEXT = (b) => (b ? "ask the user" : "unattended");

/** A picker for one level: inherit (showing what that means), ask, or not. */
function consentSelect(own, inherited, inheritFrom, onChange) {
  const s = document.createElement("select");
  s.className = "consent";
  s.title = "Screen sharing: ask the user first, or connect unattended";
  for (const [v, text] of [["", `As ${inheritFrom} (${ASK_TEXT(inherited)})`], ["yes", "Ask the user"], ["no", "Unattended"]]) {
    const o = el("option", "", text);
    o.value = v;
    o.selected = v === (own === true ? "yes" : own === false ? "no" : "");
    s.append(o);
  }
  s.addEventListener("change", () => onChange(s.value === "yes" ? true : s.value === "no" ? false : null));
  return s;
}
const consentOf = (own, inherited) => (own === true || own === false ? own : inherited);

/** Whether a device's sessions ask the user, and where that comes from. */
function deviceConsent(d) {
  const p = placeOf(d);
  if (!p) return { site: true, effective: d.require_consent !== false };
  const company = consentOf(p.company.require_consent, p.tenant.policy.require_consent);
  const site = consentOf(p.site.require_consent, company);
  return { site, effective: consentOf(d.require_consent, site) };
}

function renderOrg() {
  const tree = $("#org-tree");
  tree.replaceChildren();
  $("#org-error").textContent = "";
  for (const t of org) {
    const tRow = el("div", "org-row tenant");
    const tLabel = el("span", "label", t.name);
    tLabel.append(el("span", "meta", "Tenant"));
    tRow.append(
      tLabel,
      btn("Settings", "secondary", () => openPolicy(t)),
      btn("Rename", "secondary", () => nameEditor(tRow, t.name, "Tenant name", (name) => send({ type: "rename_org", kind: "tenant", id: t.id, name }))),
      confirmBtn("Delete", () => send({ type: "delete_org", kind: "tenant", id: t.id })),
    );
    tree.append(tRow);
    const tBox = el("div");
    tree.append(tBox);
    for (const c of t.companies) {
      const cRow = el("div", "org-row company");
      const cLabel = el("span", "label", c.name);
      cLabel.append(el("span", "meta", `${c.sites.length} site${c.sites.length === 1 ? "" : "s"}`));
      const cConsent = consentOf(c.require_consent, t.policy.require_consent);
      cRow.append(
        cLabel,
        consentSelect(c.require_consent, t.policy.require_consent, "tenant", (require) => send({ type: "set_consent", org: { kind: "company", id: c.id }, require })),
        btn("+ Site", "secondary", () => addRow(cBox, "site", "Site name, e.g. Head office", (name) => send({ type: "create_org", kind: "site", parent_id: c.id, name }))),
        btn("Rename", "secondary", () => nameEditor(cRow, c.name, "Company name", (name) => send({ type: "rename_org", kind: "company", id: c.id, name }))),
        confirmBtn("Delete", () => send({ type: "delete_org", kind: "company", id: c.id })),
      );
      tBox.append(cRow);
      const cBox = el("div");
      tBox.append(cBox);
      for (const site of c.sites) {
        const n = deviceCount((d) => d.site_id === site.id);
        const keys = enrolKeys.filter((k) => k.site_id === site.id).length;
        const sRow = el("div", "org-row site");
        const sLabel = el("span", "label", site.name);
        sLabel.append(el("span", "meta", `${n} device${n === 1 ? "" : "s"}${keys ? ` · ${keys} key${keys === 1 ? "" : "s"}` : ""}`));
        sRow.append(
          sLabel,
          consentSelect(site.require_consent, cConsent, "company", (require) => send({ type: "set_consent", org: { kind: "site", id: site.id }, require })),
          btn("Enrol devices", "", () => openEnrol(site.id)),
          btn("Rename", "secondary", () => nameEditor(sRow, site.name, "Site name", (name) => send({ type: "rename_org", kind: "site", id: site.id, name }))),
          confirmBtn("Delete", () => send({ type: "delete_org", kind: "site", id: site.id })),
        );
        cBox.append(sRow);
      }
    }
    const addCompany = el("div", "org-row company");
    addCompany.append(btn("+ Company", "secondary small-btn", () => addRow(tBox, "company", "Company name", (name) => send({ type: "create_org", kind: "company", parent_id: t.id, name }))));
    tBox.append(addCompany);
  }
}

$("#btn-org").addEventListener("click", () => { renderOrg(); $("#org").showModal(); });
$("#org-close").addEventListener("click", () => $("#org").close());
$("#org-add-tenant").addEventListener("click", () => addRow($("#org-tree"), "tenant", "Tenant (firm) name", (name) => send({ type: "create_org", kind: "tenant", parent_id: 0, name })));

function onOrgChanged() {
  if ($("#org").open) renderOrg();
  if ($("#enrol").open) renderEnrol();
  if ($("#device").open) renderDevice();
}

// ---------------------------------------------------------------------------
// Tenant screen-sharing policy

let policyTenant = null;
function warnIfSilent() {
  $("#pol-warn").hidden = $("#pol-consent").checked || $("#pol-banner").checked;
}
function openPolicy(t) {
  policyTenant = t.id;
  $("#pol-tenant").textContent = t.name;
  $("#pol-consent").checked = t.policy.require_consent;
  $("#pol-banner").checked = t.policy.session_banner;
  $("#pol-tools").checked = t.policy.allow_tools !== false;
  warnIfSilent();
  $("#policy").showModal();
}
$("#pol-consent").addEventListener("change", warnIfSilent);
$("#pol-banner").addEventListener("change", warnIfSilent);
$("#policy").addEventListener("close", () => {
  if ($("#policy").returnValue !== "save" || policyTenant === null) return;
  send({
    type: "set_policy",
    tenant_id: policyTenant,
    policy: { require_consent: $("#pol-consent").checked, session_banner: $("#pol-banner").checked, allow_tools: $("#pol-tools").checked },
  });
  $("#status").textContent = "Settings saved.";
});

// ---------------------------------------------------------------------------
// Enrolment keys

let enrolSite = null;
const when = (ts) => new Date(ts * 1000).toLocaleString([], { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

function openEnrol(siteId) {
  enrolSite = siteId;
  $("#enrol-new").hidden = true;
  $("#enrol-key").textContent = "";
  renderEnrol();
  send({ type: "list_enrol_keys" });
  $("#enrol").showModal();
}

function renderEnrol() {
  const p = siteIndex.get(enrolSite);
  if (!p) { $("#enrol").close(); return; }
  $("#enrol-site").textContent = placeLabel(p, true);
  const list = $("#enrol-keys");
  list.replaceChildren();
  const keys = enrolKeys.filter((k) => k.site_id === enrolSite);
  if (!keys.length) list.append(el("li", "", "None."));
  for (const k of keys) {
    const li = el("li");
    const uses = k.uses_left === null ? "unlimited" : `${k.uses_left} use${k.uses_left === 1 ? "" : "s"} left`;
    li.append(el("span", "", `${k.hint}-… · ${uses} · expires ${when(k.expires)}`));
    li.append(confirmBtn("Revoke", () => send({ type: "revoke_enrol_key", key_id: k.id })));
    list.append(li);
  }
}

function onKeysChanged() {
  if ($("#enrol").open) renderEnrol();
  if ($("#org").open) renderOrg();
}

function onKeyCreated(m) {
  if (m.site_id !== enrolSite) return;
  $("#enrol-key").textContent = m.key;
  $("#enrol-expiry").textContent = `Expires ${when(m.expires)}. Copy it now; it won't be shown again.`;
  $("#enrol-new").hidden = false;
}

$("#enrol-create").addEventListener("click", () => {
  const uses = $("#enrol-uses").value;
  send({
    type: "create_enrol_key",
    site_id: enrolSite,
    hours: Number($("#enrol-hours").value),
    uses: uses === "" ? null : Number(uses),
  });
});
$("#enrol-copy").addEventListener("click", async () => {
  try { await navigator.clipboard.writeText($("#enrol-key").textContent); $("#enrol-copy").textContent = "Copied"; }
  catch { window.getSelection().selectAllChildren($("#enrol-key")); $("#enrol-copy").textContent = "Press Ctrl/⌘+C"; }
  setTimeout(() => { $("#enrol-copy").textContent = "Copy"; }, 2000);
});
$("#enrol-close").addEventListener("click", () => $("#enrol").close());
// Don't leave a key on screen once the dialog is closed.
$("#enrol").addEventListener("close", () => { $("#enrol-key").textContent = ""; $("#enrol-new").hidden = true; });

// ---------------------------------------------------------------------------
// Device: move or remove

let deviceId = null;
function renderDevice() {
  const d = devices.get(deviceId);
  if (!d) { $("#device").close(); return; }
  $("#device-name").textContent = label(d);
  const sel = $("#device-site");
  sel.replaceChildren();
  for (const [id, p] of siteIndex) {
    const o = el("option", "", placeLabel(p, true));
    o.value = String(id);
    o.selected = id === d.site_id;
    sel.append(o);
  }
  $("#device-move").disabled = siteIndex.size === 0;
  const c = deviceConsent(d);
  $("#device-consent-box").replaceChildren(
    consentSelect(d.require_consent, c.site, "site", (require) => send({ type: "set_consent", device_id: d.device_id, require })),
  );
  // Pinned native key (app only).
  $("#device-key").hidden = !!window.__TAURI__.web;
  if (!window.__TAURI__.web) {
    invoke("native_trusted", { deviceId: d.device_id, identity: d.identity || "" }).then(({ trusted, record }) => {
      const rec = record ? `The server's record: ${record}.` : "The server has no key for it yet.";
      const warn = trusted && record && trusted !== record ? " These differ: don't connect until you know why." : "";
      $("#device-key-text").textContent = (trusted ? `This app trusts ${trusted}. ` : "Not trusted yet (it will be on the first FerretLink session). ") + rec + warn;
      $("#device-key-reset").disabled = !trusted;
    }).catch(() => {});
  }
}
$("#device-key-reset").addEventListener("click", async () => {
  try {
    await invoke("native_forget_key", { deviceId });
    renderDevice();
  } catch (err) { $("#device-error").textContent = String(err); }
});
$("#btn-device").addEventListener("click", () => {
  if (!current) return;
  deviceId = current;
  $("#device-error").textContent = "";
  renderDevice();
  $("#device").showModal();
});
$("#device-close").addEventListener("click", () => $("#device").close());
$("#device-move").addEventListener("click", () => {
  send({ type: "move_device", device_id: deviceId, site_id: Number($("#device-site").value) });
  $("#device").close();
});
{
  let armed = false;
  $("#device-remove").addEventListener("click", () => {
    if (!armed) {
      armed = true;
      $("#device-remove").textContent = "Click again to remove";
      setTimeout(() => { armed = false; $("#device-remove").textContent = "Remove device"; }, 4000);
      return;
    }
    armed = false;
    $("#device-remove").textContent = "Remove device";
    send({ type: "remove_device", device_id: deviceId });
    $("#device").close();
  });
}
