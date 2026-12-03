// The install page behind a share link: pick the right download for this computer.
// All text from the server is set with textContent, never innerHTML.
const $ = (s) => document.querySelector(s);
const token = location.pathname.split("/").filter(Boolean)[1] || "";
const NAMES = { "windows-x86_64": "Windows", "windows-aarch64": "Windows (ARM)", "macos": "Mac", "linux-x86_64": "Linux", "linux-aarch64": "Linux (ARM)" };
const STEPS = {
  windows: ["Open the downloaded file and choose <b>Extract all</b>.", "Open the extracted folder and double-click <b>Install FerretLink</b>.", "Choose <b>Yes</b> when Windows asks for permission."],
  macos: ["Open Terminal.", "Type <b>sudo sh </b> (with a space after it), drag the downloaded file into the window, and press Return.", "Enter your Mac password when asked."],
  linux: ["Open a terminal in the folder with the download.", "Run <b>sudo sh install-ferretlink-linux.sh</b>."],
};

fetch("/branding.json", { cache: "no-store" }).then((r) => r.json()).then((b) => {
  const root = document.documentElement.style;
  if (/^#[0-9a-fA-F]{6}$/.test(b.colour || "")) {
    const n = parseInt(b.colour.slice(1), 16);
    root.setProperty("--accent", b.colour);
    root.setProperty("--accent-ink", 0.299 * (n >> 16) + 0.587 * ((n >> 8) & 255) + 0.114 * (n & 255) > 160 ? "#1a1510" : "#ffffff");
  }
  if (b.logo) $("#logo").src = b.logo;
  if (b.name) { $("#title").textContent = `${b.name}: install support software`; document.title = $("#title").textContent; }
  $("#support-text").textContent = b.support || "";
  $("#powered").hidden = !b.powered_by;
}).catch(() => {});

const osOf = (p) => p.split("-")[0];
const mine = /Win/.test(navigator.platform) ? "windows" : /Mac/.test(navigator.platform) ? "macos" : "linux";

function link(p, primary) {
  const a = document.createElement("a");
  a.className = "dl";
  if (!primary) a.style.opacity = "0.85";
  a.href = `/install/${encodeURIComponent(token)}/dl/${encodeURIComponent(p)}`;
  a.textContent = `Download for ${NAMES[p] || p}`;
  return a;
}

fetch(`/install/${encodeURIComponent(token)}/info`, { cache: "no-store" }).then(async (r) => {
  const j = await r.json();
  if (!r.ok) throw new Error(j.reason || "This link isn't valid any more.");
  if (!j.platforms.length) throw new Error("No installer is available yet. Ask your IT support.");
  $("#for").textContent = j.label ? `For: ${j.label}` : "";
  $("#step-download").hidden = false;
  const first = j.platforms.filter((p) => osOf(p) === mine);
  const rest = j.platforms.filter((p) => osOf(p) !== mine);
  const box = $("#downloads");
  for (const p of (first.length ? first : j.platforms)) box.append(link(p, true));
  const steps = $("#steps");
  for (const t of STEPS[first.length ? mine : "windows"]) {
    const li = document.createElement("li");
    // The steps are our own fixed text (bold markers only), not server data.
    for (const part of t.split(/(<b>.*?<\/b>)/)) {
      if (part.startsWith("<b>")) { const b = document.createElement("b"); b.textContent = part.slice(3, -4); li.append(b); }
      else li.append(document.createTextNode(part));
    }
    steps.append(li);
  }
  $("#warning").textContent = "Your computer may warn that the program isn't commonly downloaded. Only continue if your IT support asked you to.";
  if (first.length && rest.length) {
    $("#others").hidden = false;
    for (const p of rest) $("#more").append(link(p, false));
  }
}).catch((e) => { $("#error").textContent = e.message; });
