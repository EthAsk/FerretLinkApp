// Licence page (admins with the whole organisation) and white-label branding.
// All untrusted text is set with textContent, never innerHTML.

let licenceInfo = null;
let brandingNow = { name: "", colour: "", logo: "", support: "" };
let logoData = "";

/** Black or white, whichever reads better on this colour. */
function inkFor(hex) {
  const n = parseInt(hex.slice(1), 16);
  const [r, g, b] = [n >> 16, (n >> 8) & 255, n & 255];
  return 0.299 * r + 0.587 * g + 0.114 * b > 160 ? "#1a1510" : "#ffffff";
}

function applyBranding(b) {
  brandingNow = b;
  const name = b.name || "FerretLink";
  const root = document.documentElement.style;
  if (/^#[0-9a-fA-F]{6}$/.test(b.colour || "")) {
    root.setProperty("--accent", b.colour);
    root.setProperty("--me", b.colour);
    root.setProperty("--accent-ink", inkFor(b.colour));
  } else {
    root.removeProperty("--accent");
    root.removeProperty("--me");
    root.removeProperty("--accent-ink");
  }
  document.querySelectorAll(".logo").forEach((img) => {
    if (!img.dataset.stock) img.dataset.stock = img.getAttribute("src");
    img.src = b.logo || img.dataset.stock;
  });
  const side = document.querySelector("aside header");
  if (side) side.lastChild.textContent = name;
  const sign = document.querySelector(".signin-brand");
  if (sign) sign.lastChild.textContent = b.name ? `${name} Console` : "FerretLink Console";
  document.title = b.name ? `${name} Console` : "FerretLink Console";
}

// Brand the sign-in page of the web console before anyone is signed in.
if (window.__TAURI__ && window.__TAURI__.web) {
  fetch("/branding.json", { cache: "no-store" })
    .then((r) => r.json())
    .then((b) => applyBranding(b))
    .catch(() => {});
}

const STATE_TEXT = {
  free: "Free edition. No licence is installed.",
  valid: "Licensed.",
  grace: "Expired recently. Everything still works for 30 days after the expiry date; renew to keep branding and signed apps enrolling.",
  expired: "Expired. Branding is back to Ferret Link and signed apps won't enrol new devices. Existing devices keep working.",
  invalid: "This licence can't be used.",
};

function onLicence(m) {
  licenceInfo = m.licence;
  applyBranding(m.branding);
  const full = !!(licenceInfo && licenceInfo.state);
  $("#btn-licence").hidden = !full;
  if ($("#licence").open) renderLicence();
}

function renderLicence() {
  const l = licenceInfo;
  if (!l) return;
  const fmtDate = (ts) => new Date(ts * 1000).toLocaleDateString([], { day: "numeric", month: "long", year: "numeric" });
  $("#lic-state").textContent = STATE_TEXT[l.state] || l.state;
  $("#lic-state").className = l.state === "valid" ? "hint" : l.state === "free" ? "hint" : "warn";
  $("#lic-problem").textContent = l.problem || "";
  const rows = $("#lic-details");
  rows.replaceChildren();
  if (l.customer) {
    const per = l.model === "technician" ? "technicians" : "sessions at once";
    const used = l.model === "technician" ? `${l.used} technician accounts that can sign in` : `${l.used} at the busiest moment in the last 30 days`;
    for (const [k, v] of [
      ["Licensed to", l.customer],
      ["Reference", l.id],
      ["Licence", `${l.seats} ${per}`],
      ["In use", used + (l.used > l.seats ? " (over the licence: please add seats)" : "")],
      ["Expires", fmtDate(l.expires)],
      ["Custom build", l.custom_build ? "Included" : "Not included"],
    ]) {
      const li = document.createElement("li");
      const b = document.createElement("strong");
      b.textContent = k + ": ";
      li.append(b, document.createTextNode(v));
      rows.append(li);
    }
  }
  const paid = l.state === "valid" || l.state === "grace";
  for (const id of ["#br-name", "#br-colour", "#br-support", "#br-logo", "#br-save", "#br-clear-logo"]) $(id).disabled = !paid;
  $("#br-locked").hidden = paid;
}

function fillBranding() {
  $("#br-name").value = brandingNow.name || "";
  $("#br-colour").value = /^#[0-9a-fA-F]{6}$/.test(brandingNow.colour || "") ? brandingNow.colour : "#b5651d";
  $("#br-support").value = brandingNow.support || "";
  logoData = brandingNow.logo || "";
  $("#br-logo-preview").src = logoData || "logo.png";
}

$("#btn-licence").addEventListener("click", () => {
  $("#lic-error").textContent = "";
  $("#lic-text").value = "";
  renderLicence();
  fillBranding();
  $("#licence").showModal();
});
$("#licence-close").addEventListener("click", () => $("#licence").close());

$("#lic-install").addEventListener("click", () => {
  $("#lic-error").textContent = "";
  const text = $("#lic-text").value.trim();
  if (!text) { $("#lic-error").textContent = "Paste the licence you were sent."; return; }
  invoke("admin", { msg: { type: "set_licence", text } }).then(() => { $("#lic-text").value = ""; }).catch((e) => { $("#lic-error").textContent = String(e); });
});
$("#lic-remove").addEventListener("click", () => {
  if (!confirm("Remove the licence? Branding goes back to Ferret Link and signed apps stop enrolling new devices.")) return;
  invoke("admin", { msg: { type: "set_licence", text: "" } }).catch((e) => { $("#lic-error").textContent = String(e); });
});

$("#br-logo").addEventListener("change", (e) => {
  const f = e.target.files[0];
  if (!f) return;
  $("#lic-error").textContent = "";
  if (f.size > 100 * 1024) { $("#lic-error").textContent = "Pick a smaller image (100 KB at most)."; e.target.value = ""; return; }
  const r = new FileReader();
  r.onload = () => { logoData = String(r.result); $("#br-logo-preview").src = logoData; };
  r.readAsDataURL(f);
});
$("#br-clear-logo").addEventListener("click", () => { logoData = ""; $("#br-logo").value = ""; $("#br-logo-preview").src = "logo.png"; });
$("#br-save").addEventListener("click", () => {
  $("#lic-error").textContent = "";
  const branding = { name: $("#br-name").value.trim(), colour: $("#br-colour").value, logo: logoData, support: $("#br-support").value.trim() };
  invoke("admin", { msg: { type: "set_branding", branding } }).catch((e) => { $("#lic-error").textContent = String(e); });
});

function onLicenceError(reason) {
  if ($("#licence").open) $("#lic-error").textContent = reason;
}
