// Commands & tools tab, and the shared toolbox.
// All untrusted text (names, output) is set with textContent, never innerHTML.

let tools = [];
/** Runs on the selected device: run id -> run. */
const runs = new Map();
/** Runs whose output the technician has opened. */
const openRuns = new Set();

const KIND_LABEL = { powershell: "PowerShell", batch: "Command Prompt", shell: "Shell", program: "Program" };
const PLACEHOLDER = {
  powershell: "e.g. Get-Service | Where-Object Status -eq 'Stopped'",
  batch: "e.g. ipconfig /all",
  shell: "e.g. df -h; uptime",
};
const MAX_TOOL_BYTES = 64 * 1024 * 1024;

function kindFits(kind, os) {
  if (kind === "program") return true;
  return os === "windows" ? kind === "powershell" || kind === "batch" : kind === "shell";
}
/** The tool is for every client, or for this device's tenant, company or site. */
function toolFitsDevice(t, d) {
  if (!t.scopes || !t.scopes.length) return true;
  const p = placeOf(d);
  if (!p) return false;
  return t.scopes.some((s) => (s.kind === "tenant" && s.id === p.tenant.id) || (s.kind === "company" && s.id === p.company.id) || (s.kind === "site" && s.id === p.site.id));
}
function fmtSize(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

// ---------------------------------------------------------------------------
// Tabs

function showTab(name) {
  for (const t of document.querySelectorAll("#tabs .tab")) t.classList.toggle("active", t.dataset.tab === name);
  $("#pane-chat").hidden = name !== "chat";
  $("#pane-tools").hidden = name !== "tools";
  $("#pane-files").hidden = name !== "files";
  if (name === "chat") $("#text").focus();
  if (name === "files") filesShown();
}
for (const t of document.querySelectorAll("#tabs .tab")) t.addEventListener("click", () => showTab(t.dataset.tab));

function onDeviceSelected(id) {
  runs.clear();
  openRuns.clear();
  $("#tool-error").textContent = "";
  setupCommandKinds();
  renderToolList();
  renderRuns();
  invoke("admin", { msg: { type: "get_runs", device_id: id } });
  filesDeviceChanged();
}

// ---------------------------------------------------------------------------
// Run a command

function setupCommandKinds() {
  const d = devices.get(current);
  if (!d) return;
  const sel = $("#cmd-kind");
  const kinds = d.os === "windows" ? ["powershell", "batch"] : ["shell"];
  const prev = sel.value;
  sel.replaceChildren();
  for (const k of kinds) {
    const o = document.createElement("option");
    o.value = k;
    o.textContent = KIND_LABEL[k];
    sel.append(o);
  }
  if (kinds.includes(prev)) sel.value = prev;
  $("#cmd-text").placeholder = PLACEHOLDER[sel.value];
  $("#cmd-as").textContent = "Ctrl+Enter to run.";
  $("#cmd-run").disabled = !d.online;
  describeRunAs();
}

const asUser = () => $("#run-as").value === "user";
function describeRunAs() {
  const d = devices.get(current);
  const win = d && d.os === "windows";
  $("#run-as-hint").textContent = asUser()
    ? "Runs as whoever is signed in, on their screen: any window appears for them, and the chat tells them. Needs someone signed in."
    : win
      ? "Runs as SYSTEM in the background with no window and no message to the user. It's still in the audit log."
      : "Runs in the background with no window and no message to the user. It's still in the audit log.";
}
$("#run-as").addEventListener("change", describeRunAs);

$("#cmd-kind").addEventListener("change", () => { $("#cmd-text").placeholder = PLACEHOLDER[$("#cmd-kind").value]; });
$("#cmd-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const script = $("#cmd-text").value;
  if (!current || !script.trim()) return;
  $("#tool-error").textContent = "";
  try {
    await invoke("admin", { msg: { type: "run_script", device_id: current, kind: $("#cmd-kind").value, script, as_user: asUser() } });
  } catch (err) { $("#tool-error").textContent = String(err); }
});
$("#cmd-text").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); $("#cmd-form").requestSubmit(); }
});

// ---------------------------------------------------------------------------
// Toolbox items for this device

function renderToolList() {
  const d = devices.get(current);
  const list = $("#tool-list");
  list.replaceChildren();
  const fit = d ? tools.filter((t) => kindFits(t.kind, d.os) && toolFitsDevice(t, d)) : [];
  for (const t of fit) {
    const li = el("li", "tool-row");
    const name = el("span", "label", t.name);
    name.append(el("span", "meta", `${KIND_LABEL[t.kind]} · ${fmtSize(t.size)}`));
    const run = btn("Run", "small-btn", async () => {
      $("#tool-error").textContent = "";
      try { await invoke("admin", { msg: { type: "run_tool", device_id: current, tool_id: t.id, as_user: asUser() } }); }
      catch (err) { $("#tool-error").textContent = String(err); }
    });
    run.disabled = !d.online;
    li.append(name, run);
    list.append(li);
  }
  $("#tool-empty").hidden = fit.length > 0;
}

// ---------------------------------------------------------------------------
// Recent runs

function runState(r) {
  if (r.finished == null && !r.output) return ["Running…", "running"];
  if (r.exit_code == null) return [r.finished == null ? "No result" : "Failed", "bad"];
  return [`Exit ${r.exit_code}`, r.exit_code === 0 ? "good" : "bad"];
}

function renderRuns() {
  const list = $("#run-list");
  list.replaceChildren();
  const all = [...runs.entries()].sort((a, b) => b[1].started - a[1].started);
  for (const [id, r] of all) {
    const li = el("li");
    const det = document.createElement("details");
    det.className = "run";
    det.open = openRuns.has(id);
    det.addEventListener("toggle", () => { if (det.open) openRuns.add(id); else openRuns.delete(id); });
    const sum = document.createElement("summary");
    const [text, cls] = runState(r);
    sum.append(el("span", `pill ${cls}`, text), el("span", "label", r.name));
    if (r.as_user) sum.append(el("span", "pill", "user context"));
    if (r.backstage) sum.append(el("span", "pill", "backstage"));
    sum.append(el("span", "meta", fmt(r.started)));
    const pre = el("pre", "output", r.output ? r.output + (r.truncated ? "\n… (output cut off)" : "") : (r.finished == null ? "" : "(no output)"));
    det.append(sum, pre);
    li.append(det);
    list.append(li);
  }
  $("#run-empty").hidden = runs.size > 0;
}

function onRuns(m) {
  if (m.device_id !== current) return;
  runs.clear();
  for (const r of m.runs) runs.set(r.run_id, r);
  renderRuns();
}
function onRunStarted(m) {
  if (m.device_id !== current) return;
  runs.set(m.run_id, { name: m.name, started: m.ts, finished: null, exit_code: null, output: "", as_user: m.as_user, backstage: m.backstage });
  renderRuns();
}
function onRunResult(m) {
  if (m.device_id !== current) return;
  const r = runs.get(m.run_id) || { name: "Run", started: Date.now() / 1000 };
  Object.assign(r, { finished: Date.now() / 1000, exit_code: m.exit_code, output: m.output, truncated: m.truncated });
  runs.set(m.run_id, r);
  openRuns.add(m.run_id);
  renderRuns();
}
function onToolError(reason) {
  if (!$("#pane-tools").hidden) $("#tool-error").textContent = reason;
  if ($("#toolbox").open) $("#tb-error").textContent = reason;
}

// ---------------------------------------------------------------------------
// Toolbox management

function onTools(list) {
  tools = list;
  renderToolList();
  if ($("#toolbox").open) renderToolbox();
}

function renderToolbox() {
  const list = $("#tb-list");
  list.replaceChildren();
  // Only technicians with the whole organisation change the toolbox.
  const manage = !(me && me.limited);
  $("#tb-form").hidden = !manage;
  for (const t of tools) {
    const li = el("li", "tool-row");
    const name = el("span", "label", t.name);
    name.append(el("span", "meta", `${KIND_LABEL[t.kind]} · ${fmtSize(t.size)} · added ${fmt(t.created)}`));
    name.append(el("span", "access", t.scopes && t.scopes.length ? "For: " + t.scopes.map((s) => orgName(s.kind, s.id)).join("; ") : "For: every client"));
    name.title = `SHA-256 ${t.sha256}`;
    li.append(name);
    if (manage) {
      const edit = el("div", "access-edit");
      edit.hidden = true;
      li.append(
        btn("Clients…", "secondary", () => {
          if (!edit.hidden) { edit.hidden = true; return; }
          edit.hidden = false;
          const box = el("div", "access-box");
          const get = accessPicker(box, true, t.scopes || [], { whole: "Every client", only: "Only these clients:" });
          const save = btn("Save", "", () => {
            const scopes = get();
            if (!scopes) { $("#tb-error").textContent = "Tick at least one tenant, company or site, or choose Every client."; return; }
            $("#tb-error").textContent = "";
            invoke("admin", { msg: { type: "set_tool_scopes", tool_id: t.id, scopes } }).catch((err) => { $("#tb-error").textContent = String(err); });
            edit.hidden = true;
          });
          edit.replaceChildren(box, save);
        }),
        confirmBtn("Remove", () => invoke("admin", { msg: { type: "delete_tool", tool_id: t.id } })),
        edit,
      );
    }
    list.append(li);
  }
  if (!tools.length) list.append(el("li", "hint", "The toolbox is empty."));
}

function guessKind(filename) {
  const ext = filename.toLowerCase().split(".").pop();
  if (ext === "ps1") return "powershell";
  if (ext === "cmd" || ext === "bat") return "batch";
  if (ext === "sh") return "shell";
  return "program";
}

$("#btn-toolbox").addEventListener("click", () => { $("#tb-error").textContent = ""; renderToolbox(); $("#toolbox").showModal(); });
$("#toolbox-close").addEventListener("click", () => $("#toolbox").close());
$("#tb-file").addEventListener("change", () => {
  const f = $("#tb-file").files[0];
  $("#tb-add").disabled = !f;
  if (!f) return;
  $("#tb-name").value = f.name.replace(/\.[^.]+$/, "");
  $("#tb-kind").value = guessKind(f.name);
});
$("#tb-add").addEventListener("click", async () => {
  const f = $("#tb-file").files[0];
  const name = $("#tb-name").value.trim();
  $("#tb-error").textContent = "";
  if (!f || !name) { $("#tb-error").textContent = "Choose a file and give it a name."; return; }
  if (f.size > MAX_TOOL_BYTES) { $("#tb-error").textContent = "Tools must be under 64 MB."; return; }
  $("#tb-add").disabled = true;
  $("#tb-add").textContent = "Uploading…";
  try {
    const body = new Uint8Array(await f.arrayBuffer());
    await invoke("upload_tool", body, { headers: { "x-tool-name": encodeURIComponent(name), "x-tool-kind": $("#tb-kind").value } });
    $("#tb-file").value = "";
    $("#tb-name").value = "";
  } catch (err) {
    $("#tb-error").textContent = String(err);
  } finally {
    $("#tb-add").textContent = "Add";
    $("#tb-add").disabled = !$("#tb-file").files[0];
  }
});
