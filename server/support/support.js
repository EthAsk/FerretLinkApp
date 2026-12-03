// The support page: enter a code, then download the one-time support tool.
// All text from the server is set with textContent, never innerHTML.
const $ = (s) => document.querySelector(s);
const NAMES = { windows: "Windows", macos: "Mac", linux: "Linux" };

fetch("/branding.json", { cache: "no-store" }).then((r) => r.json()).then((b) => {
  const root = document.documentElement.style;
  if (/^#[0-9a-fA-F]{6}$/.test(b.colour || "")) {
    const n = parseInt(b.colour.slice(1), 16);
    root.setProperty("--accent", b.colour);
    root.setProperty("--accent-ink", 0.299 * (n >> 16) + 0.587 * ((n >> 8) & 255) + 0.114 * (n & 255) > 160 ? "#1a1510" : "#ffffff");
  }
  if (b.logo) $("#logo").src = b.logo;
  if (b.name) { $("#title").textContent = `${b.name}: get support`; document.title = `${b.name}: get support`; }
  $("#support-text").textContent = b.support || "";
  $("#powered").hidden = !b.powered_by;
}).catch(() => {});

let code = "";
$("#code-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  $("#error").textContent = "";
  code = $("#code").value.replace(/\D/g, "");
  if (code.length !== 6) { $("#error").textContent = "The code is 6 digits."; return; }
  $("#code-go").disabled = true;
  try {
    const r = await fetch("/support/check", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ code }) });
    const j = await r.json();
    if (!r.ok) throw new Error(j.reason || "That didn't work.");
    $("#step-code").hidden = true;
    $("#step-download").hidden = false;
    $("#for").textContent = j.label ? `Support for: ${j.label}` : "";
    const box = $("#downloads");
    box.replaceChildren();
    if (!j.platforms.length) { $("#error").textContent = "No support tool is available on this server yet. Ask your technician."; return; }
    const mine = /Win/.test(navigator.platform) ? "windows" : /Mac/.test(navigator.platform) ? "macos" : "linux";
    j.platforms.sort((a, b) => (b.platform.startsWith(mine)) - (a.platform.startsWith(mine)));
    for (const p of j.platforms) {
      const f = document.createElement("form");
      f.method = "post"; f.action = "/support/download"; f.className = "dlform";
      for (const [k, v] of [["code", code], ["platform", p.platform]]) {
        const i = document.createElement("input"); i.type = "hidden"; i.name = k; i.value = v; f.append(i);
      }
      const b = document.createElement("button");
      const [os, arch] = p.platform.split("-");
      b.textContent = `Download for ${NAMES[os] || os}${j.platforms.filter((q) => q.platform.startsWith(os)).length > 1 ? ` (${arch})` : ""}`;
      f.append(b);
      box.append(f);
    }
    $("#run-name").textContent = mine === "macos" ? "FerretLink Support" : mine === "windows" ? "FerretLink Support.exe" : "ferretlink-support";
    $("#warning").textContent = "Your computer may warn that the program isn't commonly downloaded. Only continue if your technician asked you to.";
  } catch (err) {
    $("#error").textContent = err.message;
  } finally {
    $("#code-go").disabled = false;
  }
});
