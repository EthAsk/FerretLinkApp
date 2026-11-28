// Embedded remote session window: RDP, VNC, or FerretLink (end-to-end encrypted H.264,
// decoded here with WebCodecs; backstage is always FerretLink). RDP/VNC frames arrive as
// raw RGBA rects; input is batched per animation frame.
// All untrusted text (names, output) is set with textContent, never innerHTML.
const { invoke, Channel } = window.__TAURI__.core;
const $ = (s) => document.querySelector(s);
const params = new URLSearchParams(location.search);
const deviceId = params.get("device");
const name = params.get("name") || "this computer";
const proto = ["vnc", "native", "backstage"].includes(params.get("proto")) ? params.get("proto") : "rdp";
const isVnc = proto !== "rdp"; // no sign-in: the user (or policy) allows it
const isNative = proto === "native" || proto === "backstage";
const identity = params.get("identity") || "";
const os = params.get("os") || "windows";
/** macOS and Linux backstage is a root shell, shown in a terminal instead of video. */
const isShell = proto === "backstage" && os !== "windows";
const wantScreen = params.get("screen") ? Number(params.get("screen")) : null;
const wantSession = params.get("session") ? Number(params.get("session")) : null;
const askTitle = isShell ? "Opening a root shell" : proto === "backstage" ? "Starting a background session" : "Asking to share the screen";
const askText = isShell
  ? "A terminal on that computer as root. The user doesn't see it."
  : proto === "backstage"
  ? "A hidden desktop on that computer, separate from the user's screen."
  : "The user will see a request to share their screen. The session starts when they allow it.";
$("#title").textContent = name;
$("#login-name").textContent = name;
document.title = `${name} — FerretLink Console`;
// Ctrl+Alt+Del and the Windows key menu mean nothing on a Mac or in a shell.
if (os !== "windows") $("#btn-cad").hidden = true;
if (isShell) $("#btn-keys").parentElement.hidden = true;

const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
};

const canvas = $("#screen");
const ctx = canvas.getContext("2d");
let size = null;
let queue = [];
let connected = false;

if (isVnc) canvas.style.cursor = "default";
// The server tells every technician window when a session couldn't start.
let failure = null;
window.__TAURI__.event.listen("msg", (e) => {
  const m = e.payload;
  if (m.type === "tunnel_error" && m.device_id === deviceId && m.port === ({ vnc: 5900, native: 5903, backstage: 5904, rdp: 3389 })[proto]) {
    failure = m.reason;
    if (!size) showError(`Couldn't start: ${m.reason}.`);
  }
  onChatMsg(m);
  onToolsMsg(m);
});

function setStatus(t) { $("#status").textContent = t; }
function showError(text) {
  if (isVnc) {
    $("#login").hidden = false;
    $("#login h1").textContent = "Screen sharing didn't start";
    $("#login p").textContent = text;
    $("#login-error").textContent = "";
    $("#login button").disabled = false;
    $("#login button").textContent = "Ask again";
  } else {
    $("#login-error").textContent = text;
    $("#login button").disabled = false;
  }
  setStatus("Not connected");
}

// ---------------------------------------------------------------------------
// Toolbar: pin, menus

let pinned = true;
try { pinned = localStorage.getItem("remote.pinned") !== "0"; } catch {}
let hideTimer = null;
function setPinned(on) {
  pinned = on;
  document.body.classList.toggle("pinned", on);
  $("#btn-pin").setAttribute("aria-pressed", String(on));
  $("#btn-pin").title = on
    ? "Toolbar pinned: click to let it hide (move to the top edge to bring it back)"
    : "Toolbar hides: click to keep it on show";
  try { localStorage.setItem("remote.pinned", on ? "1" : "0"); } catch {}
}
setPinned(pinned);
$("#btn-pin").addEventListener("click", () => setPinned(!pinned));
function reveal(on) {
  clearTimeout(hideTimer);
  if (on) document.body.classList.add("reveal");
  else hideTimer = setTimeout(() => {
    if (!document.querySelector(".menu:not([hidden])")) document.body.classList.remove("reveal");
  }, 500);
}
$("#reveal").addEventListener("mouseenter", () => reveal(true));
$("#bar").addEventListener("mouseenter", () => reveal(true));
$("#bar").addEventListener("mouseleave", () => reveal(false));

function closeMenus(except) {
  for (const m of document.querySelectorAll(".menu")) if (m !== except) m.hidden = true;
}
function menu(button, panel) {
  button.addEventListener("click", (e) => {
    e.stopPropagation();
    const open = panel.hidden;
    closeMenus(panel);
    panel.hidden = !open;
  });
  panel.addEventListener("click", (e) => e.stopPropagation());
}
menu($("#btn-keys"), $("#menu-keys"));
menu($("#btn-screens"), $("#menu-screens"));
menu($("#btn-sessions"), $("#menu-sessions"));
menu($("#btn-clip"), $("#menu-clip"));
menu($("#btn-view"), $("#menu-view"));
document.addEventListener("click", () => { closeMenus(); if (!pinned) reveal(false); });

function setConnected(on) {
  connected = on;
  for (const b of document.querySelectorAll(".needs-conn, #menu-keys button")) b.disabled = !on;
}
setConnected(false);

// ---------------------------------------------------------------------------
// Keys

// PC/AT set-1 scancodes for KeyboardEvent.code; extended keys carry 0xE000.
const SC = {
  Escape: 0x01, Digit1: 0x02, Digit2: 0x03, Digit3: 0x04, Digit4: 0x05, Digit5: 0x06, Digit6: 0x07,
  Digit7: 0x08, Digit8: 0x09, Digit9: 0x0a, Digit0: 0x0b, Minus: 0x0c, Equal: 0x0d, Backspace: 0x0e,
  Tab: 0x0f, KeyQ: 0x10, KeyW: 0x11, KeyE: 0x12, KeyR: 0x13, KeyT: 0x14, KeyY: 0x15, KeyU: 0x16,
  KeyI: 0x17, KeyO: 0x18, KeyP: 0x19, BracketLeft: 0x1a, BracketRight: 0x1b, Enter: 0x1c,
  ControlLeft: 0x1d, KeyA: 0x1e, KeyS: 0x1f, KeyD: 0x20, KeyF: 0x21, KeyG: 0x22, KeyH: 0x23,
  KeyJ: 0x24, KeyK: 0x25, KeyL: 0x26, Semicolon: 0x27, Quote: 0x28, Backquote: 0x29,
  ShiftLeft: 0x2a, Backslash: 0x2b, KeyZ: 0x2c, KeyX: 0x2d, KeyC: 0x2e, KeyV: 0x2f, KeyB: 0x30,
  KeyN: 0x31, KeyM: 0x32, Comma: 0x33, Period: 0x34, Slash: 0x35, ShiftRight: 0x36,
  NumpadMultiply: 0x37, AltLeft: 0x38, Space: 0x39, CapsLock: 0x3a,
  F1: 0x3b, F2: 0x3c, F3: 0x3d, F4: 0x3e, F5: 0x3f, F6: 0x40, F7: 0x41, F8: 0x42, F9: 0x43, F10: 0x44,
  NumLock: 0x45, ScrollLock: 0x46, Numpad7: 0x47, Numpad8: 0x48, Numpad9: 0x49, NumpadSubtract: 0x4a,
  Numpad4: 0x4b, Numpad5: 0x4c, Numpad6: 0x4d, NumpadAdd: 0x4e, Numpad1: 0x4f, Numpad2: 0x50,
  Numpad3: 0x51, Numpad0: 0x52, NumpadDecimal: 0x53, IntlBackslash: 0x56, F11: 0x57, F12: 0x58,
  NumpadEnter: 0xe01c, ControlRight: 0xe01d, NumpadDivide: 0xe035, PrintScreen: 0xe037,
  AltRight: 0xe038, Home: 0xe047, ArrowUp: 0xe048, PageUp: 0xe049, ArrowLeft: 0xe04b,
  ArrowRight: 0xe04d, End: 0xe04f, ArrowDown: 0xe050, PageDown: 0xe051, Insert: 0xe052,
  Delete: 0xe053, MetaLeft: 0xe05b, MetaRight: 0xe05c, ContextMenu: 0xe05d,
};

const KS = {
  Backspace: 0xff08, Tab: 0xff09, Enter: 0xff0d, NumpadEnter: 0xff8d, Escape: 0xff1b, Delete: 0xffff,
  Home: 0xff50, ArrowLeft: 0xff51, ArrowUp: 0xff52, ArrowRight: 0xff53, ArrowDown: 0xff54,
  PageUp: 0xff55, PageDown: 0xff56, End: 0xff57, Insert: 0xff63, ContextMenu: 0xff67,
  ShiftLeft: 0xffe1, ShiftRight: 0xffe2, ControlLeft: 0xffe3, ControlRight: 0xffe4, CapsLock: 0xffe5,
  AltLeft: 0xffe9, AltRight: 0xffea, MetaLeft: 0xffeb, MetaRight: 0xffec,
  F1: 0xffbe, F2: 0xffbf, F3: 0xffc0, F4: 0xffc1, F5: 0xffc2, F6: 0xffc3, F7: 0xffc4, F8: 0xffc5,
  F9: 0xffc6, F10: 0xffc7, F11: 0xffc8, F12: 0xffc9,
};
const downKs = {};
function keysym(e) {
  if (KS[e.code]) return KS[e.code];
  if (e.key && [...e.key].length === 1) {
    const cp = e.key.codePointAt(0);
    return cp < 0x100 ? cp : 0x01000000 + cp;
  }
  return 0;
}

function send(ev) {
  if (!connected) return;
  if (ev.t === "move" && queue.length && queue[queue.length - 1].t === "move") queue[queue.length - 1] = ev;
  else queue.push(ev);
}
function flush() {
  if (queue.length) { const events = queue; queue = []; invoke("remote_input", { events }); }
  requestAnimationFrame(flush);
}
requestAnimationFrame(flush);

// Where the picture actually is inside the canvas box (it's scaled to fit).
function toRemote(e) {
  const r = canvas.getBoundingClientRect();
  const scale = Math.min(r.width / size.width, r.height / size.height);
  const ox = (r.width - size.width * scale) / 2, oy = (r.height - size.height * scale) / 2;
  const x = Math.round((e.clientX - r.left - ox) / scale);
  const y = Math.round((e.clientY - r.top - oy) / scale);
  return { x: Math.max(0, Math.min(size.width - 1, x)), y: Math.max(0, Math.min(size.height - 1, y)) };
}

canvas.addEventListener("mousemove", (e) => send({ t: "move", ...toRemote(e) }));
canvas.addEventListener("mousedown", (e) => { canvas.focus({ preventScroll: true }); send({ t: "move", ...toRemote(e) }); send({ t: "button", b: e.button, down: true }); e.preventDefault(); });
canvas.addEventListener("mouseup", (e) => { send({ t: "button", b: e.button, down: false }); e.preventDefault(); });
canvas.addEventListener("contextmenu", (e) => e.preventDefault());
canvas.addEventListener("wheel", (e) => {
  e.preventDefault();
  const vertical = Math.abs(e.deltaY) >= Math.abs(e.deltaX);
  const delta = vertical ? -e.deltaY : e.deltaX;
  const u = Math.max(-255, Math.min(255, Math.round(delta)));
  if (u) send({ t: "wheel", v: vertical, u });
}, { passive: false });
function key(e, down) {
  const sc = SC[e.code] ?? 0;
  // Release with the same keysym it was pressed with (Shift may have changed e.key).
  let ks = down ? keysym(e) : (downKs[e.code] ?? keysym(e));
  if (down) downKs[e.code] = ks; else delete downKs[e.code];
  if (!sc && !ks) return;
  e.preventDefault();
  send({ t: "key", sc, ks, down });
}
canvas.addEventListener("keydown", (e) => key(e, true));
canvas.addEventListener("keyup", (e) => key(e, false));

// Chords the technician's own computer would otherwise keep. [scancode, keysym]
const NAMED = {
  ctrl: [0x1d, 0xffe3], alt: [0x38, 0xffe9], shift: [0x2a, 0xffe1], win: [0xe05b, 0xffeb],
  del: [0xe053, 0xffff], esc: [0x01, 0xff1b], tab: [0x0f, 0xff09], f4: [0x3e, 0xffc1],
  prtsc: [0xe037, 0xff61], r: [0x13, 0x72], e: [0x12, 0x65], d: [0x20, 0x64],
};
function chord(names) {
  const keys = names.map((n) => NAMED[n]);
  for (const [sc, ks] of keys) send({ t: "key", sc, ks, down: true });
  for (const [sc, ks] of [...keys].reverse()) send({ t: "key", sc, ks, down: false });
  canvas.focus({ preventScroll: true });
}
$("#btn-cad").addEventListener("click", () => chord(["ctrl", "alt", "del"]));
for (const b of document.querySelectorAll("#menu-keys [data-keys]")) {
  b.addEventListener("click", () => { chord(b.dataset.keys.split(" ")); closeMenus(); });
}
// Held modifiers: pressed on the remote until clicked again (or disconnect).
const held = new Set();
function setHeld(n, on) {
  const [sc, ks] = NAMED[n];
  if (on === held.has(n)) return;
  if (on) held.add(n); else held.delete(n);
  send({ t: "key", sc, ks, down: on });
  const b = document.querySelector(`#menu-keys [data-hold="${n}"]`);
  if (b) b.setAttribute("aria-pressed", String(on));
  $("#btn-keys").textContent = held.size ? `Keys (${[...held].join("+")}) ▾` : "Keys ▾";
}
for (const b of document.querySelectorAll("#menu-keys [data-hold]")) {
  b.setAttribute("aria-pressed", "false");
  b.addEventListener("click", () => { setHeld(b.dataset.hold, !held.has(b.dataset.hold)); canvas.focus({ preventScroll: true }); });
}
function releaseHeld() { for (const n of [...held]) setHeld(n, false); }
window.addEventListener("blur", () => { send({ t: "release_all" }); releaseHeld(); });

$("#btn-disconnect").addEventListener("click", () => {
  cancelReconnect();
  userClosed = true;
  invoke("remote_disconnect");
});

// ---------------------------------------------------------------------------
// Clipboard, size, quality

// Clipboard and quality are part of FerretLink sessions (not the shell).
$("#wrap-clip").hidden = !isNative || isShell;
$("#view-quality").hidden = !isNative || isShell;
if (isShell) $("#btn-view").parentElement.hidden = true;

for (const [id, cmd] of [["#clip-send", "native_clipboard_send"], ["#clip-get", "native_clipboard_get"]]) {
  $(id).addEventListener("click", async () => {
    closeMenus();
    try { await invoke(cmd); } catch (err) { setStatus(String(err)); }
    canvas.focus({ preventScroll: true });
  });
}

function stored(key, fallback) { try { return localStorage.getItem(key) ?? fallback; } catch { return fallback; } }
function store(key, value) { try { localStorage.setItem(key, value); } catch {} }
function press(selector, value, attr) {
  for (const b of document.querySelectorAll(selector)) b.setAttribute("aria-pressed", String(b.dataset[attr] === value));
}

function setSize(mode) {
  $("#stage").classList.toggle("actual", mode === "actual");
  press("[data-size]", mode, "size");
  store("remote.size", mode);
}
for (const b of document.querySelectorAll("[data-size]")) b.addEventListener("click", () => setSize(b.dataset.size));
setSize(stored("remote.size", "fit") === "actual" ? "actual" : "fit");

let quality = ["0", "1", "2"].includes(stored("remote.quality", "1")) ? stored("remote.quality", "1") : "1";
function setQuality(q) {
  quality = q;
  press("[data-quality]", q, "quality");
  store("remote.quality", q);
  if (connected && isNative && !isShell) invoke("native_quality", { quality: Number(q) }).catch(() => {});
}
for (const b of document.querySelectorAll("[data-quality]")) b.addEventListener("click", () => setQuality(b.dataset.quality));
setQuality(quality);

// ---------------------------------------------------------------------------
// Reconnecting. Off unless the technician turns it on for this window, and it
// never carries on after the person at the computer says no.

const RETRY_SECONDS = [3, 5, 10, 15, 20, 30];
const RECONNECT_FOR = 15 * 60 * 1000;
let autoReconnect = false, userClosed = false, stoppedThere = false;
let retryTimer = null, retries = 0, retryingSince = 0;

$("#view-reconnect").addEventListener("click", () => {
  autoReconnect = !autoReconnect;
  $("#view-reconnect").setAttribute("aria-pressed", String(autoReconnect));
  if (!autoReconnect) cancelReconnect();
});

function cancelReconnect() {
  clearTimeout(retryTimer);
  retryTimer = null;
  retries = 0;
  retryingSince = 0;
}
const refused = () => /the user (declined|didn't respond)/.test(failure || "");

// Returns true if another attempt is on its way.
function scheduleReconnect() {
  if (!autoReconnect || userClosed || stoppedThere || refused() || isShell) return false;
  // RDP needs the password again, which isn't kept.
  if (!isVnc) return false;
  retryingSince ||= Date.now();
  if (Date.now() - retryingSince > RECONNECT_FOR) return false;
  const wait = RETRY_SECONDS[Math.min(retries++, RETRY_SECONDS.length - 1)];
  clearTimeout(retryTimer);
  setStatus(`Connection lost. Trying again in ${wait} s…`);
  retryTimer = setTimeout(() => { retryTimer = null; connect(); }, wait * 1000);
  return true;
}

// ---------------------------------------------------------------------------
// Chat with the person at the computer

const seenLines = new Set();
function addChatLine(from, text, ts) {
  const id = `${from}|${ts}|${text}`;
  if (seenLines.has(id)) return;
  seenLines.add(id);
  const line = el("div", `line${from === "tech" ? " mine" : ""}`, text);
  line.title = new Date(ts * 1000).toLocaleString();
  $("#chat-lines").append(line);
  $("#chat-lines").scrollTop = $("#chat-lines").scrollHeight;
}
function onChatMsg(m) {
  if (m.device_id !== deviceId) return;
  if (m.type === "history") {
    seenLines.clear();
    $("#chat-lines").replaceChildren();
    for (const l of m.messages) addChatLine(l.from, l.text, l.ts);
  } else if (m.type === "chat") {
    addChatLine(m.from, m.text, m.ts);
    if (m.from === "agent" && $("#chat").hidden) $("#btn-chat").classList.add("unread");
  }
}
function toggleChat(on) {
  $("#chat").hidden = !on;
  $("#btn-chat").setAttribute("aria-pressed", String(on));
  if (on) {
    $("#btn-chat").classList.remove("unread");
    invoke("get_history", { deviceId }).catch(() => {});
    $("#chat-text").focus();
  } else canvas.focus({ preventScroll: true });
}
// Backstage is private: no chat there, so nothing reaches the user by mistake.
$("#btn-chat").hidden = proto === "backstage";
$("#btn-chat").addEventListener("click", () => toggleChat($("#chat").hidden));
$("#chat-close").addEventListener("click", () => toggleChat(false));
$("#chat-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const text = $("#chat-text").value.trim();
  if (!text) return;
  $("#chat-error").textContent = "";
  try { await invoke("send_chat", { deviceId, text }); $("#chat-text").value = ""; }
  catch (err) { $("#chat-error").textContent = String(err); }
});

// ---------------------------------------------------------------------------
// Screens and sessions (FerretLink sessions)

let screens = [], currentScreen = 0, sessions = [], currentSession = null;

function openWindow(screen, session) {
  const label = screen == null ? name : `${name} (screen ${screen + 1})`;
  return invoke("open_remote_window", {
    deviceId, name: label, proto: "native", identity, os,
    screen, session: session ?? wantSession,
  }).catch((err) => setStatus(String(err)));
}

function renderScreens() {
  const many = screens.length > 1;
  $("#wrap-screens").hidden = !many;
  if (!many) return;
  $("#btn-screens").textContent = `Screen ${currentScreen + 1} of ${screens.length} ▾`;
  const m = $("#menu-screens");
  m.replaceChildren(el("div", "menu-head", "Show in this window"));
  screens.forEach((s, i) => {
    const row = el("div", `item${i === currentScreen ? " current" : ""}`);
    row.append(el("span", "", `Screen ${i + 1}${s.primary ? " (main)" : ""} · ${s.w}×${s.h}`));
    row.addEventListener("click", () => { invoke("native_select_screen", { index: i }); closeMenus(); });
    const pop = el("button", "secondary", "New window");
    pop.title = "Open this screen in a window of its own (drag it to another monitor)";
    pop.addEventListener("click", (e) => { e.stopPropagation(); openWindow(i); closeMenus(); });
    row.append(pop);
    m.append(row);
  });
  const all = el("button", "", "Open the other screens in their own windows");
  all.addEventListener("click", () => {
    screens.forEach((_, i) => { if (i !== currentScreen) openWindow(i); });
    closeMenus();
  });
  m.append(all);
}

function renderSessions() {
  const show = proto === "native" && sessions.length > 1;
  $("#wrap-sessions").hidden = !show;
  if (!show) return;
  const cur = sessions.find((s) => s.id === currentSession);
  $("#btn-sessions").textContent = cur ? `${cur.user.split("\\").pop()} ▾` : "Session ▾";
  const m = $("#menu-sessions");
  m.replaceChildren(el("div", "menu-head", "Signed-in sessions"));
  for (const s of sessions) {
    const row = el("div", `item${s.id === currentSession ? " current" : ""}`);
    const where = s.console ? "at the computer" : s.active ? "remote desktop" : "disconnected";
    row.append(el("span", "", `${s.user} · ${where}`));
    if (s.id !== currentSession) {
      row.addEventListener("click", () => switchSession(s.id, s.console));
      const pop = el("button", "secondary", "New window");
      pop.addEventListener("click", (e) => { e.stopPropagation(); openWindow(null, s.console ? null : s.id); closeMenus(); });
      row.append(pop);
    }
    m.append(row);
  }
  m.append(el("div", "note", "Someone connected to their own remote desktop session can't be asked yet, so it opens only when they're disconnected, or with \"Ask the user first\" off."));
}

// Show another session here: end this one and start again on that session.
async function switchSession(id, console) {
  closeMenus();
  await invoke("remote_disconnect").catch(() => {});
  const q = new URLSearchParams(location.search);
  if (console) q.delete("session"); else q.set("session", String(id));
  q.delete("screen");
  location.search = q.toString();
}

// ---------------------------------------------------------------------------
// Video

// FerretLink video: H.264 (Annex B) chunks into a WebCodecs decoder.
let decoder = null, decoderConfig = null, needKey = true, fingerprint = "";
function makeDecoder() {
  if (decoder && decoder.state !== "closed") { try { decoder.close(); } catch {} }
  decoder = new VideoDecoder({
    output: (frame) => { ctx.drawImage(frame, 0, 0); frame.close(); },
    error: () => { needKey = true; invoke("native_keyframe"); setTimeout(makeDecoder, 0); },
  });
  decoder.configure(decoderConfig);
  needKey = true;
}
function nativeInit(m) {
  if (typeof VideoDecoder === "undefined") { setStatus("This system can't decode video (WebCodecs is missing)."); return; }
  decoderConfig = { codec: m.codec, codedWidth: m.width, codedHeight: m.height, optimizeForLatency: true, hardwareAcceleration: "prefer-hardware" };
  fingerprint = m.fingerprint || fingerprint;
  onEvent({ type: "connected", width: m.width, height: m.height });
  makeDecoder();
}
function nativeVideo(bytes) {
  if (!decoder || decoder.state !== "configured") return;
  const key = bytes[0] === 1;
  if (needKey && !key) return; // wait for a picture the decoder can start from
  needKey = false;
  const dv = new DataView(bytes.buffer, bytes.byteOffset + 1, 8);
  const ts = Number(dv.getBigUint64(0, true));
  // Don't let a backlog build up: drop to the next key frame instead.
  if (decoder.decodeQueueSize > 8 && !key) { needKey = true; invoke("native_keyframe"); return; }
  decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp: ts, data: bytes.subarray(9) }));
}

function statusLine() {
  if (!size || !connected) return;
  const scr = screens.length > 1 ? ` · screen ${currentScreen + 1}` : "";
  setStatus(isNative
    ? `Connected (FerretLink) · ${size.width}×${size.height}${scr} · end-to-end encrypted · device key ${fingerprint}`
    : isVnc
    ? `Connected (VNC) · ${size.width}×${size.height}`
    : `Connected (RDP) · ${size.width}×${size.height} · end-to-end encrypted`);
}

function onEvent(msg) {
  if (msg instanceof ArrayBuffer || ArrayBuffer.isView(msg) || Array.isArray(msg)) {
    const bytes = msg instanceof ArrayBuffer ? new Uint8Array(msg)
      : ArrayBuffer.isView(msg) ? new Uint8Array(msg.buffer, msg.byteOffset, msg.byteLength)
      : Uint8Array.from(msg);
    if (isShell) { if (term && bytes[0] === 2) term.write(bytes.subarray(1)); return; }
    if (isNative) { nativeVideo(bytes); return; }
    const dv = new DataView(bytes.buffer, bytes.byteOffset, 8);
    const x = dv.getUint16(0, true), y = dv.getUint16(2, true), w = dv.getUint16(4, true), h = dv.getUint16(6, true);
    const px = new Uint8ClampedArray(bytes.buffer, bytes.byteOffset + 8, w * h * 4);
    ctx.putImageData(new ImageData(px, w, h), x, y);
    return;
  }
  const m = typeof msg === "string" ? JSON.parse(msg) : msg;
  if (m.type === "native_init") { nativeInit(m); return; }
  if (m.type === "native_ready") { fingerprint = m.fingerprint || ""; if (isShell) startShell(); return; }
  if (m.type === "notice") { setStatus(m.text); return; }
  if (m.type === "stopped") { stoppedThere = true; cancelReconnect(); return; }
  if (m.type === "screens") { screens = m.list; currentScreen = m.current; renderScreens(); statusLine(); return; }
  if (m.type === "sessions") { sessions = m.list; currentSession = m.current; renderSessions(); return; }
  if (m.type === "connected") {
    cancelReconnect();
    // A reconnected session starts at normal quality: ask again.
    if (!connected && isNative && quality !== "1") invoke("native_quality", { quality: Number(quality) }).catch(() => {});
    if (size && size.width === m.width && size.height === m.height && connected) return;
    size = { width: m.width, height: m.height };
    canvas.width = m.width; canvas.height = m.height;
    ctx.fillStyle = "#000"; ctx.fillRect(0, 0, m.width, m.height);
    $("#login").hidden = true; canvas.hidden = false; canvas.focus({ preventScroll: true });
    setConnected(true);
    statusLine();
  } else if (m.type === "closed") {
    releaseHeld();
    setConnected(false);
    if (decoder && decoder.state !== "closed") { try { decoder.close(); } catch {} }
    if (stoppedThere) { setStatus("The person at the computer ended the session."); return; }
    if ((size || retryingSince) && scheduleReconnect()) return;
    if (size) { setStatus(failure ? `Ended: ${failure}` : m.reason); }
    else showError(failure ? `Couldn't start: ${failure}.` : m.reason);
  }
}

async function connect() {
  failure = null;
  userClosed = false;
  stoppedThere = false;
  $("#login-error").textContent = "";
  $("#login button").disabled = true;
  if (isVnc) {
    $("#login h1").textContent = askTitle;
    $("#login p").textContent = askText;
    $("#login button").textContent = "Waiting…";
  }
  setStatus("Connecting…");
  const ch = new Channel();
  ch.onmessage = onEvent;
  const main = $("#stage").getBoundingClientRect();
  try {
    if (isNative) {
      await invoke("native_connect", {
        deviceId, backstage: proto === "backstage", identity, onEvent: ch,
        screen: wantScreen, session: wantSession,
      });
      if (!connected && !isShell) setStatus("Waiting for the session to start…");
      return;
    }
    await invoke("remote_connect", {
      deviceId,
      proto,
      username: $("#username").value.trim(),
      password: $("#password").value,
      domain: $("#domain").value.trim() || null,
      width: Math.round(main.width),
      height: Math.round(main.height),
      onEvent: ch,
    });
    $("#password").value = "";
    if (isVnc && !connected) setStatus("Waiting for the session to start…");
  } catch (err) {
    if (retryingSince && scheduleReconnect()) return;
    showError(String(err));
  }
}
$("#login").addEventListener("submit", (e) => { e.preventDefault(); connect(); });

// ---------------------------------------------------------------------------
// Shell sessions (macOS backstage)

let term = null;
function startShell() {
  if (term || typeof Terminal === "undefined") return;
  $("#login").hidden = true;
  const box = $("#term");
  box.hidden = false;
  term = new Terminal({
    cursorBlink: true,
    fontFamily: "Menlo, Monaco, 'SF Mono', monospace",
    fontSize: 13,
    scrollback: 5000,
    theme: { background: "#0b0d10" },
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(box);
  const sendSize = () => invoke("native_term_size", { cols: term.cols, rows: term.rows }).catch(() => {});
  term.onData((data) => invoke("native_term_input", { data }).catch(() => {}));
  term.onResize(sendSize);
  new ResizeObserver(() => { try { fit.fit(); } catch {} }).observe(box);
  fit.fit();
  sendSize();
  term.focus();
  setConnected(true);
  setStatus(`Root shell${fingerprint ? ` · device key ${fingerprint}` : ""} · the user doesn't see this`);
}

// ---------------------------------------------------------------------------
// Commands & tools drawer (same as the main window's tab, for this device)

const KIND_LABEL = { powershell: "PowerShell", batch: "Command Prompt", shell: "Shell", program: "Program" };
const kindFits = (kind) => kind === "program" || (os === "windows" ? kind === "powershell" || kind === "batch" : kind === "shell");
let tools = [];
const runs = new Map();
const openRuns = new Set();

for (const k of os === "windows" ? ["powershell", "batch"] : ["shell"]) {
  const o = el("option", "", KIND_LABEL[k]);
  o.value = k;
  $("#d-kind").append(o);
}
const asUser = () => $("#d-run-as").value === "user";

function toggleDrawer(on) {
  $("#drawer").hidden = !on;
  $("#btn-tools").setAttribute("aria-pressed", String(on));
  if (on) {
    refreshTools();
    invoke("admin", { msg: { type: "get_runs", device_id: deviceId } }).catch(() => {});
    $("#d-text").focus();
  }
}
$("#btn-tools").addEventListener("click", () => toggleDrawer($("#drawer").hidden));
$("#drawer-close").addEventListener("click", () => toggleDrawer(false));

async function run(msg) {
  $("#d-error").textContent = "";
  try { await invoke("admin", { msg }); } catch (err) { $("#d-error").textContent = String(err); }
}
$("#d-cmd").addEventListener("submit", (e) => {
  e.preventDefault();
  const script = $("#d-text").value;
  if (!script.trim()) return;
  run({ type: "run_script", device_id: deviceId, kind: $("#d-kind").value, script, as_user: asUser() });
});
$("#d-text").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); $("#d-cmd").requestSubmit(); }
});

// Only the tools meant for this device's client.
function refreshTools() {
  invoke("cached_tools", { deviceId }).then((t) => { tools = t; renderTools(); }).catch(() => {});
}

function renderTools() {
  const list = $("#d-tools");
  list.replaceChildren();
  const fit = tools.filter((t) => kindFits(t.kind));
  for (const t of fit) {
    const li = el("li", "tool");
    li.append(el("span", "", t.name));
    const b = el("button", "small", "Run");
    b.addEventListener("click", () => run({ type: "run_tool", device_id: deviceId, tool_id: t.id, as_user: asUser() }));
    li.append(b);
    list.append(li);
  }
  $("#d-tools-empty").hidden = fit.length > 0;
}

function runState(r) {
  if (r.finished == null && !r.output) return ["Running…", "running"];
  if (r.exit_code == null) return [r.finished == null ? "No result" : "Failed", "bad"];
  return [`Exit ${r.exit_code}`, r.exit_code === 0 ? "good" : "bad"];
}
function renderRuns() {
  const list = $("#d-runs");
  list.replaceChildren();
  const all = [...runs.entries()].sort((a, b) => b[1].started - a[1].started).slice(0, 20);
  for (const [id, r] of all) {
    const det = document.createElement("details");
    det.open = openRuns.has(id);
    det.addEventListener("toggle", () => { if (det.open) openRuns.add(id); else openRuns.delete(id); });
    const sum = document.createElement("summary");
    const [text, cls] = runState(r);
    sum.append(el("span", `pill ${cls}`, text), el("span", "label", r.name));
    if (r.as_user) sum.append(el("span", "pill", "user context"));
    const pre = el("pre", "", r.output ? r.output + (r.truncated ? "\n… (output cut off)" : "") : (r.finished == null ? "" : "(no output)"));
    det.append(sum, pre);
    const li = el("li");
    li.append(det);
    list.append(li);
  }
  $("#d-runs-empty").hidden = runs.size > 0;
}

function onToolsMsg(m) {
  switch (m.type) {
    case "tools": case "org": refreshTools(); break;
    case "runs":
      if (m.device_id !== deviceId) return;
      runs.clear();
      for (const r of m.runs) runs.set(r.run_id, r);
      renderRuns();
      break;
    case "run_started":
      if (m.device_id !== deviceId) return;
      runs.set(m.run_id, { name: m.name, started: m.ts, finished: null, exit_code: null, output: "", as_user: m.as_user });
      renderRuns();
      break;
    case "run_result": {
      if (m.device_id !== deviceId) return;
      const r = runs.get(m.run_id) || { name: "Run", started: Date.now() / 1000 };
      Object.assign(r, { finished: Date.now() / 1000, exit_code: m.exit_code, output: m.output, truncated: m.truncated });
      runs.set(m.run_id, r);
      openRuns.add(m.run_id);
      renderRuns();
      break;
    }
    case "error":
      if (!$("#drawer").hidden) $("#d-error").textContent = m.reason;
      break;
  }
}

// ---------------------------------------------------------------------------

if (isVnc) {
  // No sign-in: the user approves on their screen.
  for (const l of document.querySelectorAll("#login label")) l.hidden = true;
  $("#username").required = false;
  $("#password").required = false;
  $("#login h1").textContent = askTitle;
  $("#login p").textContent = askText;
  $("#login button").hidden = false;
  $("#login button").disabled = true;
  $("#login button").textContent = "Waiting…";
  connect();
} else {
  $("#username").focus();
}
