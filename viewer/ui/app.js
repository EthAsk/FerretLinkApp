// All untrusted text is set with textContent, never innerHTML.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (s) => document.querySelector(s);

const devices = new Map();
const unread = new Map();
let current = null;
/** Organisation tree from the server: tenants > companies > sites. */
let org = [];
/** site id -> { tenant, company, site } */
const siteIndex = new Map();
let enrolKeys = [];

function indexOrg() {
  siteIndex.clear();
  for (const t of org) for (const c of t.companies) for (const site of c.sites) siteIndex.set(site.id, { tenant: t, company: c, site });
}
function placeOf(d) { return siteIndex.get(d.site_id); }
function placeLabel(p, withTenant = org.length > 1) {
  if (!p) return "No site";
  return (withTenant ? `${p.tenant.name} › ` : "") + `${p.company.name} › ${p.site.name}`;
}

const fmt = (ts) => ts ? new Date(ts * 1000).toLocaleString([], { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" }) : "";
const label = (d) => d.hostname || d.device_id;

function deviceRow(d) {
  const li = document.createElement("li");
  li.className = "device" + (d.device_id === current ? " active" : "");
  const dot = document.createElement("span");
  dot.className = "dot " + (d.online ? "on" : "off");
  const text = document.createElement("div");
  const name = document.createElement("div");
  name.className = "name";
  name.textContent = label(d);
  if (d.temporary) { const t = document.createElement("span"); t.className = "tag"; t.textContent = "one-time"; name.append(t); }
  const os = document.createElement("div");
  os.className = "os";
  os.textContent = d.online ? d.os : `${d.os} · last seen ${fmt(d.last_seen)}`;
  text.append(name, os);
  li.append(dot, text);
  const n = unread.get(d.device_id);
  if (n) {
    const b = document.createElement("span");
    b.className = "badge";
    b.textContent = n;
    li.append(b);
  }
  li.addEventListener("click", () => select(d.device_id));
  return li;
}

// Groups the user folded away, remembered between visits ("t:1", "c:4", "s:9").
const collapsed = new Set((() => { try { return JSON.parse(localStorage.getItem("fl_collapsed") || "[]"); } catch { return []; } })());
function saveCollapsed() { try { localStorage.setItem("fl_collapsed", JSON.stringify([...collapsed])); } catch { /* ignore */ } }

/** A fold-away heading. `key` identifies the group; while searching everything is open. */
function heading(text, cls, count, key) {
  const li = document.createElement("li");
  li.className = "group " + cls;
  if (key) {
    const open = !collapsed.has(key) || !!$("#search").value.trim();
    li.classList.add("fold");
    li.setAttribute("role", "button");
    li.tabIndex = 0;
    li.setAttribute("aria-expanded", String(open));
    const chev = document.createElement("span");
    chev.className = "chev";
    chev.textContent = open ? "▾" : "▸";
    li.append(chev);
    const toggle = () => {
      if (collapsed.has(key)) collapsed.delete(key); else collapsed.add(key);
      saveCollapsed();
      renderDevices();
    };
    li.addEventListener("click", toggle);
    li.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); toggle(); } });
  }
  li.append(document.createTextNode(text));
  if (count !== undefined) {
    const c = document.createElement("span");
    c.className = "count";
    c.textContent = `(${count})`;
    li.append(c);
  }
  return li;
}

function renderDevices() {
  const q = $("#search").value.trim().toLowerCase();
  const list = $("#devices");
  list.replaceChildren();
  const match = (d) => {
    if (!q) return true;
    const p = placeOf(d);
    const hay = [label(d), d.os, p?.tenant.name, p?.company.name, p?.site.name].join(" ").toLowerCase();
    return hay.includes(q);
  };
  const sortDevices = (a, b) => (b.online - a.online) || label(a).localeCompare(label(b));
  const all = [...devices.values()].filter(match);
  const showTenant = org.length > 1;
  const isOpen = (key) => !!q || !collapsed.has(key);
  for (const t of org) {
    const inTenant = all.filter((d) => placeOf(d)?.tenant.id === t.id);
    if (!inTenant.length) continue;
    if (showTenant) list.append(heading(t.name, "tenant", inTenant.length, `t:${t.id}`));
    if (showTenant && !isOpen(`t:${t.id}`)) continue;
    for (const c of t.companies) {
      const inCompany = inTenant.filter((d) => placeOf(d).company.id === c.id);
      if (!inCompany.length) continue;
      list.append(heading(c.name, "company", inCompany.length, `c:${c.id}`));
      if (!isOpen(`c:${c.id}`)) continue;
      for (const site of c.sites) {
        const inSite = inCompany.filter((d) => d.site_id === site.id).sort(sortDevices);
        if (!inSite.length) continue;
        list.append(heading(site.name, "site", inSite.length, `s:${site.id}`));
        if (!isOpen(`s:${site.id}`)) continue;
        for (const d of inSite) list.append(deviceRow(d));
      }
    }
  }
  const loose = all.filter((d) => !placeOf(d)).sort(sortDevices);
  if (loose.length) {
    list.append(heading("No site", "company", loose.length, "n:0"));
    if (isOpen("n:0")) for (const d of loose) list.append(deviceRow(d));
  }
  $("#empty-devices").hidden = devices.size > 0;
  $("#empty-devices").textContent = "No devices yet. Open Organisation (bottom right) to add a company and site, then create an enrolment key.";
}

function renderHeader() {
  const d = devices.get(current);
  $("#chat-title").textContent = d ? label(d) : "Select a device";
  $("#chat-sub").textContent = d ? `${placeLabel(placeOf(d), true)} · ${d.os} · ${d.online ? "online" : "offline"}` : "";
  $("#btn-device").disabled = !d;
  $("#btn-vnc").disabled = !(d && d.online);
  // FerretLink mode: Windows and macOS clients that have reported their key.
  $("#btn-native").disabled = !(d && d.online && d.identity && (d.os === "windows" || d.os === "macos"));
  $("#btn-rdp").disabled = !(d && d.online && d.os === "windows");
  // Backstage: a hidden desktop on Windows, a root shell on macOS (both
  // need the FerretLink service on the device).
  $("#btn-backstage").disabled = !(d && d.online && (d.os === "windows" || d.os === "macos" || d.os === "linux"));
  const mac = d && d.os === "macos";
  $("#btn-backstage").textContent = mac ? "Shell" : "Backstage";
  $("#btn-backstage").title = mac
    ? "Open a root shell on this Mac without disturbing the user (needs the FerretLink service)"
    : "Work on a hidden desktop without disturbing the user (Windows, needs the FerretLink service)";
  if (d) { setupCommandKinds(); renderToolList(); }
}

function select(id) {
  current = id;
  unread.delete(id);
  renderDevices();
  renderHeader();
  $("#log").replaceChildren();
  $("#composer").hidden = false;
  $("#tabs").hidden = false;
  invoke("get_history", { deviceId: id });
  onDeviceSelected(id);
  if (!$("#pane-chat").hidden) $("#text").focus();
}

function addLine(from, text, ts) {
  const row = document.createElement("div");
  row.className = "line " + from;
  const b = document.createElement("div");
  b.className = "bubble";
  b.textContent = text;
  const t = document.createElement("div");
  t.className = "ts";
  t.textContent = fmt(ts);
  row.append(b, t);
  const log = $("#log");
  log.append(row);
  log.scrollTop = log.scrollHeight;
}

function setStatus(s) {
  $("#status").textContent = s.detail;
  $("#status-dot").className = "dot " + (s.connected ? "on" : "off");
  $("#btn-signout").hidden = !!s.signed_out;
  if (s.signed_out) {
    showSignIn(s.detail);
    $("#me").textContent = "";
  } else {
    hideSignIn();
  }
  if (s.connected) invoke("list_devices");
}

async function init() {
  await listen("status", (e) => setStatus(e.payload));
  await listen("msg", ({ payload: m }) => {
    switch (m.type) {
      case "devices":
        devices.clear();
        for (const d of m.devices) devices.set(d.device_id, d);
        if (current && !devices.has(current)) { current = null; $("#log").replaceChildren(); $("#composer").hidden = true; $("#tabs").hidden = true; }
        renderDevices(); renderHeader();
        if ($("#device").open) renderDevice();
        break;
      case "presence":
        devices.set(m.device.device_id, m.device);
        renderDevices();
        if (m.device.device_id === current) renderHeader();
        break;
      case "history":
        if (m.device_id === current) {
          $("#log").replaceChildren();
          for (const l of m.messages) addLine(l.from, l.text, l.ts);
        }
        break;
      case "org":
        org = m.tenants;
        indexOrg();
        renderDevices(); renderHeader();
        onOrgChanged();
        renderToolList();
        if ($("#toolbox").open) renderToolbox();
        break;
      case "enrol_keys":
        enrolKeys = m.keys;
        onKeysChanged();
        break;
      case "enrol_key_created":
        onKeyCreated(m);
        break;
      case "error":
        onServerError(m.reason);
        onToolError(m.reason);
        onAdminError(m.reason);
        onLicenceError(m.reason);
        onOneTimeError(m.reason);
        break;
      case "me":
        onMe(m);
        break;
      case "one_time":
        onOneTime(m.codes);
        break;
      case "one_time_created":
        onOneTimeCreated(m);
        break;
      case "licence_state":
        onLicence(m);
        break;
      case "techs":
        onTechs(m.techs);
        break;
      case "tech_setup_code":
        onSetupCode(m);
        break;
      case "audit":
        onAudit(m.entries);
        break;
      case "tools":
        onTools(m.tools);
        break;
      case "runs":
        onRuns(m);
        break;
      case "run_started":
        onRunStarted(m);
        break;
      case "run_result":
        onRunResult(m);
        break;
      case "tunnel_error":
        if (m.device_id === current) {
          const what = m.port === 3389 ? "Remote desktop" : m.port === 5900 ? "VNC" : `Port ${m.port}`;
          $("#status").textContent = `${what} unavailable: ${m.reason}`;
        }
        break;
      case "chat":
        if (m.device_id === current) addLine(m.from, m.text, m.ts);
        else if (m.from === "agent") { unread.set(m.device_id, (unread.get(m.device_id) || 0) + 1); renderDevices(); }
        break;
    }
  });
  setStatus(await invoke("current_status"));
}

$("#search").addEventListener("input", renderDevices);
$("#btn-rdp").addEventListener("click", () => {
  const d = devices.get(current);
  if (d) invoke("open_remote_window", { deviceId: d.device_id, os: d.os, name: label(d), proto: "rdp" }).catch((err) => { $("#status").textContent = String(err); });
});
$("#btn-vnc").addEventListener("click", () => {
  const d = devices.get(current);
  if (d) invoke("open_remote_window", { deviceId: d.device_id, os: d.os, name: label(d), proto: "vnc" }).catch((err) => { $("#status").textContent = String(err); });
});
$("#btn-native").addEventListener("click", () => {
  const d = devices.get(current);
  if (d) invoke("open_remote_window", { deviceId: d.device_id, os: d.os, name: label(d), proto: "native", identity: d.identity || "" }).catch((err) => { $("#status").textContent = String(err); });
});
$("#btn-backstage").addEventListener("click", () => {
  const d = devices.get(current);
  if (d) invoke("open_remote_window", { deviceId: d.device_id, os: d.os, name: `${label(d)} (${d.os === "windows" ? "backstage" : "shell"})`, proto: "backstage", identity: d.identity || "" }).catch((err) => { $("#status").textContent = String(err); });
});
$("#composer").addEventListener("submit", async (e) => {
  e.preventDefault();
  const text = $("#text").value.trim();
  if (!text || !current) return;
  try { await invoke("send_chat", { deviceId: current, text }); $("#text").value = ""; }
  catch (err) { $("#status").textContent = String(err); }
});
$("#text").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); $("#composer").requestSubmit(); }
});
// After every page script has loaded (sign-in and admin helpers live in later files).
document.addEventListener("DOMContentLoaded", init);

