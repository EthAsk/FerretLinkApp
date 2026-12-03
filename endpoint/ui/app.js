// All untrusted text is set with textContent, never innerHTML.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (s) => document.querySelector(s);
const fmt = (ts) => ts ? new Date(ts * 1000).toLocaleString([], { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" }) : "";

function addLine(l) {
  $(".placeholder")?.remove();
  const row = document.createElement("div");
  row.className = "line " + l.from;
  const who = document.createElement("div");
  who.className = "who";
  who.textContent = l.from === "tech" ? "Support" : "You";
  const b = document.createElement("div");
  b.className = "bubble";
  b.textContent = l.text;
  const t = document.createElement("div");
  t.className = "ts";
  t.textContent = fmt(l.ts);
  row.append(who, b, t);
  const log = $("#log");
  log.append(row);
  log.scrollTop = log.scrollHeight;
}

function addNotice(text) {
  $(".placeholder")?.remove();
  const n = document.createElement("div");
  n.className = "notice";
  n.textContent = text;
  const log = $("#log");
  log.append(n);
  log.scrollTop = log.scrollHeight;
}

function replaceAll(lines) {
  if (!lines.length) return;
  $("#log").replaceChildren();
  lines.forEach(addLine);
}

function setStatus(s) {
  $("#enrol").hidden = s.enrolled;
  $("#composer").hidden = !s.enrolled;
  $("#status").textContent = s.detail;
  $("#status-dot").className = "dot " + (s.connected ? "on" : "off");
}

let shareRequest = null;
async function answer(allow) {
  const id = shareRequest;
  $("#share-request").hidden = true;
  shareRequest = null;
  if (id) {
    try { await invoke("answer_share", { tunnelId: id, allow }); }
    catch (err) { addNotice(String(err)); }
  }
}
$("#share-allow").addEventListener("click", () => answer(true));
$("#share-deny").addEventListener("click", () => answer(false));
$("#share-stop").addEventListener("click", () => invoke("stop_sharing"));

// macOS permissions: shown while any is missing; checked again every few
// seconds while showing, and when a session starts.
let permTimer = null, askedScreen = false;
async function checkPermissions() {
  let p;
  try { p = await invoke("permissions"); } catch { return; }
  const missing = p.applies && !(p.screen && p.accessibility);
  for (const n of document.querySelectorAll(".perm-app")) n.textContent = p.name || "FerretLink Client";
  $("#perms").hidden = !missing;
  $("#perm-screen").classList.toggle("granted", p.screen);
  $("#perm-accessibility").classList.toggle("granted", p.accessibility);
  $("#perm-reopen").hidden = !(askedScreen && !p.screen);
  if (missing && !permTimer) permTimer = setInterval(checkPermissions, 2000);
  if (!missing && permTimer) { clearInterval(permTimer); permTimer = null; }
}
for (const b of document.querySelectorAll("[data-ask]")) {
  b.addEventListener("click", async () => {
    if (b.dataset.ask === "screen") askedScreen = true;
    await invoke("ask_permission", { kind: b.dataset.ask });
    checkPermissions();
  });
}
$("#perm-relaunch").addEventListener("click", () => invoke("relaunch"));

async function init() {
  await listen("share_request", (e) => {
    shareRequest = e.payload.id;
    $("#share-request strong").textContent = e.payload.backstage
      ? "Your support technician would like to start a background session on this computer."
      : "Your support technician would like to see and control your screen.";
    $("#share-request .small").textContent = e.payload.backstage
      ? "It runs separately from your screen, so you can keep working. Only allow this if you're expecting it."
      : "Only allow this if you're expecting it. You can stop sharing at any time.";
    $("#share-request").hidden = false;
    checkPermissions();
  });
  await listen("share_closed", (e) => { if (shareRequest === e.payload) { shareRequest = null; $("#share-request").hidden = true; } });
  await listen("sharing", (e) => { $("#sharing").hidden = !e.payload; if (e.payload) checkPermissions(); });
  await listen("status", (e) => setStatus(e.payload));
  await listen("chat", (e) => addLine(e.payload));
  await listen("history", (e) => replaceAll(e.payload));
  await listen("notice", (e) => addNotice(e.payload));
  await listen("branding", (e) => applyBranding(e.payload));
  setStatus(await invoke("current_status"));
  if (await invoke("is_runner")) {
    $("#runner-bar").hidden = false;
    // A one-time session only lasts while it's open: no "any time".
    const ph = document.querySelector("#log .placeholder");
    if (ph) ph.textContent = "Your technician can message you here during this support session. You can reply here too.";
  }
  replaceAll(await invoke("get_log"));
  checkPermissions();
}

$("#enrol").addEventListener("submit", async (e) => {
  e.preventDefault();
  const btn = $("#enrol button");
  btn.disabled = true;
  $("#enrol-error").textContent = "";
  try { await invoke("enrol", { key: $("#enrol-key").value }); $("#enrol-key").value = ""; }
  catch (err) { $("#enrol-error").textContent = String(err); }
  finally { btn.disabled = false; }
});

$("#composer").addEventListener("submit", async (e) => {
  e.preventDefault();
  const text = $("#text").value.trim();
  if (!text) return;
  try { await invoke("send_chat", { text }); $("#text").value = ""; }
  catch (err) { $("#status").textContent = String(err); }
});
$("#text").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); $("#composer").requestSubmit(); }
});
init();

$("#runner-end").addEventListener("click", () => invoke("end_session"));

/** White label: the licensed server's name, colour and logo (empty: Ferret Link's own). */
function applyBranding(b) {
  const root = document.documentElement.style;
  if (/^#[0-9a-fA-F]{6}$/.test(b.colour || "")) {
    const n = parseInt(b.colour.slice(1), 16);
    root.setProperty("--accent", b.colour);
    root.setProperty("--accent-ink", 0.299 * (n >> 16) + 0.587 * ((n >> 8) & 255) + 0.114 * (n & 255) > 160 ? "#1a1510" : "#ffffff");
  } else {
    root.removeProperty("--accent");
    root.removeProperty("--accent-ink");
  }
  const logo = document.querySelector(".logo");
  if (logo) {
    if (!logo.dataset.stock) logo.dataset.stock = logo.getAttribute("src");
    logo.src = b.logo || logo.dataset.stock;
  }
  document.querySelector(".title").textContent = b.name ? `${b.name} support chat` : "Support chat";
  document.title = b.name || "FerretLink Client";
  if (b.support) {
    let box = document.querySelector("#brand-support");
    if (!box) { box = document.createElement("div"); box.id = "brand-support"; box.className = "small"; box.style.padding = "6px 16px"; document.querySelector("header").after(box); }
    box.textContent = b.support;
  } else {
    document.querySelector("#brand-support")?.remove();
  }
}
