// Files tab: browse a device's files, download and upload (app only; the web
// admin hands over to the app). All names are set with textContent.

const isWeb = !!window.__TAURI__.web;
const MAX_UPLOAD_BYTES = 2 * 1024 * 1024 * 1024;

/** The folder shown ("" = the drives), its parent, and its entries. */
let fPath = "";
let fParent = null;
let fEntries = [];
/** Which device the listing belongs to; null until loaded. */
let fDevice = null;
/** Transfers: id -> { name, dir: "down"|"up", done, total, state, saved, retry }. */
const transfers = new Map();

const fmtBytes = (n) => {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${Math.ceil(n / 1024)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(1)} GB`;
};
const newId = () => Math.random().toString(36).slice(2) + Date.now().toString(36);

function filesError(msg) { $("#f-error").textContent = msg || ""; }

function filesShown() {
  $("#f-web").hidden = !isWeb;
  $("#f-main").hidden = isWeb;
  if (isWeb) return;
  if (current && fDevice !== current) load("");
}

function filesDeviceChanged() {
  fDevice = null;
  fEntries = [];
  fPath = "";
  fParent = null;
  $("#f-list").replaceChildren();
  $("#f-note").textContent = "";
  filesError("");
  if (!isWeb) invoke("files_close").catch(() => {});
  if (!$("#pane-files").hidden) filesShown();
}

async function request(req) {
  return invoke("files_request", { deviceId: current, req });
}

async function load(path) {
  const d = devices.get(current);
  if (!d) return;
  filesError("");
  if (!d.online) { filesError("The device is offline."); return; }
  const device = current;
  $("#f-note").textContent = "Loading…";
  try {
    const r = await request({ op: "list", path });
    if (device !== current) return;
    fDevice = device;
    fPath = r.path;
    fParent = r.parent ?? null;
    fEntries = r.entries;
    $("#f-path").value = fPath;
    $("#f-note").textContent = r.more ? "This folder has more items than can be shown (the first 4,000 are listed)." : (fEntries.length ? "" : "This folder is empty.");
    renderFiles();
  } catch (err) {
    if (device !== current) return;
    $("#f-note").textContent = "";
    filesError(String(err));
  }
}

function renderFiles() {
  const tb = $("#f-list");
  tb.replaceChildren();
  const atTop = fPath === "";
  $("#f-up").disabled = fParent === null;
  $("#f-mkdir").disabled = atTop;
  $("#f-upload-btn").disabled = atTop;
  for (const e of fEntries) {
    const tr = el("tr");
    const name = el("td", "name");
    if (e.dir) {
      const a = el("a", "dir", e.name);
      a.href = "#";
      a.addEventListener("click", (ev) => { ev.preventDefault(); load(e.path); });
      name.append(a);
    } else {
      name.textContent = e.name;
    }
    name.title = e.path;
    tr.append(
      name,
      el("td", "num", e.dir ? "" : fmtBytes(e.size)),
      el("td", "when", e.modified ? fmt(e.modified) : ""),
    );
    const act = el("td", "act");
    if (!atTop) {
      if (!e.dir) act.append(btn("Download", "small-btn", () => download(e)));
      act.append(btn("Rename", "secondary", () => rename(tr, e)));
      act.append(confirmBtn("Delete", () => remove(e)));
    }
    tr.append(act);
    tr.addEventListener("dblclick", () => { if (e.dir) load(e.path); else download(e); });
    tb.append(tr);
  }
}

/** Inline editor in a row's name cell. */
function editName(cell, initial, onSave, onCancel) {
  const input = el("input");
  input.value = initial;
  input.maxLength = 255;
  const save = () => { const v = input.value.trim(); if (v) onSave(v); };
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); save(); }
    if (e.key === "Escape") { e.preventDefault(); onCancel(); }
  });
  cell.replaceChildren(input);
  input.focus();
  const dot = initial.lastIndexOf(".");
  input.setSelectionRange(0, dot > 0 ? dot : initial.length);
}

function rename(tr, e) {
  editName(tr.querySelector("td.name"), e.name, async (name) => {
    try { await request({ op: "rename", path: e.path, name }); load(fPath); }
    catch (err) { filesError(String(err)); renderFiles(); }
  }, renderFiles);
}

async function remove(e) {
  try { await request({ op: "delete", path: e.path }); load(fPath); }
  catch (err) { filesError(String(err)); }
}

$("#f-mkdir").addEventListener("click", () => {
  const tr = el("tr");
  const cell = el("td", "name");
  tr.append(cell, el("td"), el("td"), el("td"));
  $("#f-list").prepend(tr);
  editName(cell, "New folder", async (name) => {
    try { await request({ op: "mkdir", dir: fPath, name }); load(fPath); }
    catch (err) { filesError(String(err)); renderFiles(); }
  }, renderFiles);
});

// ---------------------------------------------------------------------------
// Transfers

function renderTransfers() {
  const ul = $("#f-transfers");
  ul.replaceChildren();
  for (const [id, t] of transfers) {
    const li = el("li");
    li.append(el("span", "label", `${t.dir === "down" ? "↓" : "↑"} ${t.name}`));
    if (t.state === "busy") {
      const p = el("progress");
      p.max = t.total || 1;
      p.value = t.done;
      li.append(p, el("span", "hint", t.total ? `${fmtBytes(t.done)} of ${fmtBytes(t.total)}` : ""));
    } else if (t.state === "done") {
      li.append(el("span", "pill good", t.dir === "down" ? "Saved to Downloads" : "Uploaded"));
      if (t.saved) li.append(btn("Show", "secondary", () => invoke("files_reveal", { path: t.saved }).catch((e) => filesError(String(e)))));
      li.append(btn("✕", "secondary", () => { transfers.delete(id); renderTransfers(); }));
    } else if (t.state === "exists") {
      li.append(el("span", "pill", "Already there"));
      li.append(btn("Replace", "small-btn", () => { transfers.delete(id); t.retry(); }));
      li.append(btn("Skip", "secondary", () => { transfers.delete(id); renderTransfers(); }));
    } else {
      li.append(el("span", "pill bad", t.error || "Failed"));
      li.append(btn("✕", "secondary", () => { transfers.delete(id); renderTransfers(); }));
    }
    ul.append(li);
  }
}

if (!isWeb) {
  listen("file_progress", ({ payload }) => {
    const t = transfers.get(payload.id);
    if (!t || t.state !== "busy") return;
    t.done = payload.done;
    t.total = payload.total;
    renderTransfers();
  });
}

async function download(e) {
  const id = newId();
  transfers.set(id, { name: e.name, dir: "down", done: 0, total: e.size, state: "busy" });
  renderTransfers();
  try {
    const saved = await invoke("files_download", { deviceId: current, path: e.path, id });
    Object.assign(transfers.get(id), { state: "done", saved });
  } catch (err) {
    Object.assign(transfers.get(id), { state: "failed", error: String(err) });
  }
  renderTransfers();
}

async function upload(file, overwrite = false) {
  const device = current, dir = fPath;
  const id = newId();
  if (file.size > MAX_UPLOAD_BYTES) {
    transfers.set(id, { name: file.name, dir: "up", state: "failed", error: "Over 2 GB" });
    renderTransfers();
    return;
  }
  transfers.set(id, { name: file.name, dir: "up", done: 0, total: file.size, state: "busy" });
  renderTransfers();
  try {
    const body = new Uint8Array(await file.arrayBuffer());
    const enc = encodeURIComponent;
    const r = await invoke("files_upload", body, { headers: {
      "x-device": enc(device), "x-dir": enc(dir), "x-name": enc(file.name), "x-id": enc(id), "x-overwrite": overwrite ? "1" : "0",
    } });
    if (r.exists) {
      Object.assign(transfers.get(id), { state: "exists", retry: () => upload(file, true) });
    } else {
      Object.assign(transfers.get(id), { state: "done" });
      if (current === device && fPath === dir) load(dir);
    }
  } catch (err) {
    Object.assign(transfers.get(id), { state: "failed", error: String(err) });
  }
  renderTransfers();
}

$("#f-upload-btn").addEventListener("click", () => $("#f-upload").click());
$("#f-upload").addEventListener("change", () => {
  for (const f of $("#f-upload").files) upload(f);
  $("#f-upload").value = "";
});
const drop = $("#f-drop");
drop.addEventListener("dragover", (e) => { if (fPath && !isWeb) { e.preventDefault(); drop.classList.add("drop"); } });
drop.addEventListener("dragleave", () => drop.classList.remove("drop"));
drop.addEventListener("drop", (e) => {
  drop.classList.remove("drop");
  if (!fPath || isWeb) return;
  e.preventDefault();
  for (const f of e.dataTransfer.files) upload(f);
});

// ---------------------------------------------------------------------------
// Navigation

$("#f-up").addEventListener("click", () => { if (fParent !== null) load(fParent); });
$("#f-refresh").addEventListener("click", () => load(fPath));
$("#f-go").addEventListener("click", () => load($("#f-path").value.trim()));
$("#f-path").addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); load($("#f-path").value.trim()); } });
$("#pane-files").addEventListener("keydown", (e) => {
  if (e.key === "Backspace" && e.target.tagName !== "INPUT" && fParent !== null) { e.preventDefault(); load(fParent); }
});
$("#f-open-app").addEventListener("click", () => {
  const d = devices.get(current);
  if (!d) return;
  const q = new URLSearchParams({ device: d.device_id, name: label(d), proto: "files" });
  location.href = `ferretlink://connect?${q}`;
});
