// Web admin only: stands in for the app's backend so the same pages work in a
// browser. Talks to /tech/ws with the session cookie (HttpOnly, never visible
// here). In the app, window.__TAURI__ exists and this does nothing.
(() => {
  if (window.__TAURI__) return;

  const handlers = {};
  const emit = (ev, payload) => (handlers[ev] || []).forEach((f) => f({ payload }));
  let ws = null;
  let opened = false;
  let retry = 1000;
  let signedIn = true;
  let status = { connected: false, detail: "Connecting…", signed_out: false };
  const setStatus = (s) => { status = s; emit("status", s); };
  const base = (p) => (location.protocol === "https:" ? "wss://" : "ws://") + location.host + p;

  async function checkSession() {
    try {
      const r = await fetch("/tech/session", { credentials: "same-origin", cache: "no-store" });
      if (r.status === 401) {
        signedIn = false;
        setStatus({ connected: false, detail: "Sign in to continue", signed_out: true });
        return;
      }
    } catch { /* server unreachable: keep trying */ }
    setStatus({ connected: false, detail: "Can't reach the server, retrying…", signed_out: false });
    setTimeout(connect, retry);
    retry = Math.min(retry * 2, 30000);
  }

  function connect() {
    if (!signedIn || ws) return;
    opened = false;
    ws = new WebSocket(base("/tech/ws"));
    ws.onopen = () => { opened = true; retry = 1000; setStatus({ connected: true, detail: "Connected", signed_out: false }); };
    ws.onmessage = (e) => { try { emit("msg", JSON.parse(e.data)); } catch { /* ignore */ } };
    ws.onclose = () => {
      ws = null;
      if (!signedIn) return;
      if (opened) {
        setStatus({ connected: false, detail: "Disconnected, reconnecting…", signed_out: false });
        setTimeout(connect, 500);
      } else {
        checkSession();
      }
    };
  }

  function send(msg) {
    if (!ws || ws.readyState !== WebSocket.OPEN) throw new Error("Not connected to the server");
    ws.send(JSON.stringify(msg));
  }

  async function postJson(path, body) {
    let r;
    try {
      r = await fetch(path, {
        method: "POST", credentials: "same-origin", cache: "no-store",
        headers: { "content-type": "application/json" }, body: JSON.stringify(body),
      });
    } catch { throw "Can't reach the server."; }
    const text = await r.text();
    let data = null;
    try { data = JSON.parse(text); } catch { /* not JSON */ }
    if (!r.ok) throw (data && data.reason) || `The server refused (HTTP ${r.status}).`;
    return data;
  }

  function uploadTool(body, headers) {
    return new Promise((resolve, reject) => {
      const meta = {
        name: decodeURIComponent(headers["x-tool-name"] || ""),
        kind: headers["x-tool-kind"],
        size: body.byteLength,
      };
      const sock = new WebSocket(base("/tech/tool"));
      let done = false;
      sock.onopen = () => {
        sock.send(JSON.stringify(meta));
        for (let i = 0; i < body.byteLength; i += 256 * 1024) sock.send(body.subarray(i, i + 256 * 1024));
      };
      sock.onmessage = (e) => {
        done = true;
        let m = null;
        try { m = JSON.parse(e.data); } catch { /* ignore */ }
        sock.close();
        if (m && m.type === "error") reject(m.reason); else resolve();
      };
      sock.onclose = () => { if (!done) reject("Upload failed: the server closed the connection."); };
    });
  }

  // WebAuthn: the server's JSON (binary as base64url) to the browser's
  // ArrayBuffers and back.
  const b64u = {
    dec: (s) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((s.length + 3) % 4)), (c) => c.charCodeAt(0)).buffer,
    enc: (b) => b ? btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "") : null,
  };
  async function webauthn(kind, options) {
    if (!window.PublicKeyCredential) throw "This browser doesn't support passkeys.";
    const pk = structuredClone(options.publicKey);
    pk.challenge = b64u.dec(pk.challenge);
    if (pk.user) pk.user.id = b64u.dec(pk.user.id);
    for (const list of [pk.excludeCredentials, pk.allowCredentials]) {
      for (const c of list || []) c.id = b64u.dec(c.id);
    }
    let cred;
    try {
      cred = kind === "create" ? await navigator.credentials.create({ publicKey: pk }) : await navigator.credentials.get({ publicKey: pk });
    } catch (e) {
      throw e && e.name === "NotAllowedError" ? "Cancelled, or the passkey wasn't available." : `Passkey error: ${e && e.message || e}`;
    }
    const r = cred.response;
    const response = kind === "create"
      ? { attestationObject: b64u.enc(r.attestationObject), clientDataJSON: b64u.enc(r.clientDataJSON),
          transports: r.getTransports ? r.getTransports() : undefined }
      : { authenticatorData: b64u.enc(r.authenticatorData), clientDataJSON: b64u.enc(r.clientDataJSON),
          signature: b64u.enc(r.signature), userHandle: b64u.enc(r.userHandle) };
    return { id: cred.id, rawId: b64u.enc(cred.rawId), type: cred.type, response, extensions: cred.getClientExtensionResults() };
  }

  async function invoke(cmd, args = {}, opts = {}) {
    switch (cmd) {
      case "current_status": return status;
      case "list_devices": return send({ type: "list_devices" });
      case "get_history": return send({ type: "get_history", device_id: args.deviceId });
      case "send_chat": {
        const text = (args.text || "").trim();
        if (!text) throw "Message is empty";
        return send({ type: "chat", device_id: args.deviceId, from: "tech", text, ts: 0 });
      }
      case "admin": return send(args.msg);
      case "upload_tool": return uploadTool(args, opts.headers || {});
      case "open_remote_window": {
        // Remote control runs in the FerretLink Console app; hand it over.
        const q = new URLSearchParams({ device: args.deviceId, name: args.name, proto: args.proto });
        location.href = `ferretlink://connect?${q}`;
        setStatus({ ...status, detail: "Opening FerretLink Console… (it needs to be installed and signed in)" });
        return;
      }
      case "app_info": {
        // Which user this browser remembers (not secret: the token itself is an HttpOnly cookie).
        let r = {};
        try { r = JSON.parse(localStorage.getItem("fl_remembered") || "{}"); } catch { /* none */ }
        return { web: true, server: location.host, ca_file: "", username: r.user || "", suggested_ca: "", fixed_server: true,
                 remembered_user: r.user || "", remembered_until: r.until || 0 };
      }
      case "forget_computer": {
        try { localStorage.removeItem("fl_remembered"); } catch { /* ignore */ }
        await fetch("/tech/forget", { method: "POST", credentials: "same-origin" });
        return;
      }
      case "sign_in": {
        let reply;
        try {
          reply = await postJson("/tech/login", { username: args.username, password: args.password, code: args.code, client: "web", remember: !!args.remember });
        } catch (err) {
          if (String(err).includes("isn't remembered")) { try { localStorage.removeItem("fl_remembered"); } catch { /* ignore */ } }
          throw err;
        }
        if (reply && reply.remember_expires) {
          try { localStorage.setItem("fl_remembered", JSON.stringify({ user: reply.username, until: reply.remember_expires })); } catch { /* ignore */ }
        }
        signedIn = true;
        setStatus({ connected: false, detail: "Connecting…", signed_out: false });
        connect();
        return reply;
      }
      case "passkey_info":
        try { return await (await fetch("/tech/passkey/info", { cache: "no-store" })).json(); } catch { return { enabled: false }; }
      case "passkey_list": return postJson("/tech/passkey/list", {});
      case "passkey_delete": return postJson("/tech/passkey/delete", { id: args.id });
      case "passkey_add": {
        const options = await postJson("/tech/passkey/register/start", { code: args.code });
        const credential = await webauthn("create", options);
        return postJson("/tech/passkey/register/finish", { name: args.name, credential });
      }
      case "passkey_sign_in": {
        const start = await postJson("/tech/passkey/login/start", { username: args.username });
        const credential = await webauthn("get", start.options);
        const reply = await postJson("/tech/passkey/login/finish", { id: start.id, credential });
        signedIn = true;
        setStatus({ connected: false, detail: "Connecting…", signed_out: false });
        connect();
        return reply;
      }
      case "setup_account":
        return postJson("/tech/setup", { username: args.username, setup_code: args.setupCode, password: args.password, code: args.code });
      case "change_password": return postJson("/tech/password", { current: args.current, code: args.code, new: args.new });
      case "sign_out": {
        signedIn = false;
        try { await fetch("/tech/logout", { method: "POST", credentials: "same-origin" }); } catch { /* ignore */ }
        if (ws) ws.close();
        setStatus({ connected: false, detail: "Signed out", signed_out: true });
        return;
      }
      default:
        throw "That isn't available in the web admin. Use the FerretLink Console app.";
    }
  }

  async function listen(ev, fn) {
    (handlers[ev] ||= []).push(fn);
    return () => { handlers[ev] = handlers[ev].filter((f) => f !== fn); };
  }

  window.__TAURI__ = { core: { invoke }, event: { listen }, web: true };
  connect();
})();
