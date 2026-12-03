// One-time support sessions: make a code, see who's waiting, end sessions.
// All untrusted text is set with textContent, never innerHTML.

let oneTimes = [];

function supportAddress() {
  // The web console is at the support address already; the app uses its server setting.
  const host = (window.__TAURI__ && window.__TAURI__.web) ? location.host : ($("#si-server") && $("#si-server").value.trim()) || "your server";
  return `https://${host.replace(/^https?:\/\//, "").replace(/\/.*$/, "")}/support`;
}

function onOneTime(codes) {
  oneTimes = codes;
  if ($("#onetime").open) renderOneTime();
}

function renderOneTime() {
  const list = $("#ot-list");
  list.replaceChildren();
  const fmtTime = (ts) => new Date(ts * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  for (const c of oneTimes) {
    const li = document.createElement("li");
    li.className = "pk-row";
    const text = document.createElement("span");
    const place = siteIndex.get(c.site_id);
    const where = place ? placeLabel(place) : `site ${c.site_id}`;
    const d = c.device_id && devices.get(c.device_id);
    text.textContent = c.device_id
      ? `${c.label || "Unnamed"} · ${where} · in progress${d ? ` on ${label(d)} (${d.online ? "online" : "offline"})` : ""}`
      : `${c.label || "Unnamed"} · ${where} · waiting for the code to be used until ${fmtTime(c.expires)} · made by ${c.created_by}`;
    const b = document.createElement("button");
    b.type = "button"; b.className = "secondary small-btn";
    b.textContent = c.device_id ? "End session" : "Cancel";
    b.addEventListener("click", () => invoke("admin", { msg: { type: "end_one_time", id: c.id } }).catch((e) => { $("#ot-error").textContent = String(e); }));
    li.append(text, b);
    if (c.device_id && d) {
      const open = document.createElement("button");
      open.type = "button"; open.className = "small-btn";
      open.textContent = "Open";
      open.addEventListener("click", () => { $("#onetime").close(); select(d.device_id); });
      li.insertBefore(open, b);
    }
    list.append(li);
  }
  $("#ot-empty").hidden = oneTimes.length > 0;
}

function fillOneTimeSites() {
  const sel = $("#ot-site");
  sel.replaceChildren();
  for (const t of org) for (const c of t.companies) for (const s of c.sites) {
    const o = document.createElement("option");
    o.value = s.id;
    o.textContent = placeLabel({ tenant: t, company: c, site: s }, org.length > 1);
    sel.append(o);
  }
}

$("#btn-onetime").addEventListener("click", () => {
  $("#ot-error").textContent = "";
  $("#ot-new").hidden = true;
  fillOneTimeSites();
  if (!$("#ot-site").options.length) { $("#status").textContent = "Add a company and site in Organisation first."; return; }
  renderOneTime();
  invoke("admin", { msg: { type: "list_one_time" } }).catch(() => {});
  $("#onetime").showModal();
});
$("#onetime-close").addEventListener("click", () => $("#onetime").close());
$("#ot-create").addEventListener("click", () => {
  $("#ot-error").textContent = "";
  const site = Number($("#ot-site").value);
  if (!site) { $("#ot-error").textContent = "Choose a site."; return; }
  invoke("admin", { msg: { type: "create_one_time", site_id: site, label: $("#ot-label").value.trim() } }).catch((e) => { $("#ot-error").textContent = String(e); });
});

function onOneTimeCreated(m) {
  const code = m.code;
  $("#ot-code").textContent = `${code.slice(0, 3)} ${code.slice(3)}`;
  $("#ot-code").dataset.code = code;
  $("#ot-how").textContent = `Tell them to go to ${supportAddress()} and enter the code. It works once and runs out at ${new Date(m.expires * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}.`;
  $("#ot-new").hidden = false;
  $("#ot-label").value = "";
}
$("#ot-copy").addEventListener("click", () => {
  const code = $("#ot-code").dataset.code || "";
  const text = `Go to ${supportAddress()} and enter the code ${code}`;
  (navigator.clipboard ? navigator.clipboard.writeText(text) : Promise.reject()).catch(() => {});
});

function onOneTimeError(reason) {
  if ($("#onetime").open) $("#ot-error").textContent = reason;
}
