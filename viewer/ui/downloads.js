// Downloads: the technician apps the server offers (web console only; the app
// itself is what you'd be downloading). Text is set with textContent only.

const DL_NAMES = [
  [/macos.*(aarch64|arm64)|macos$/i, "macOS (Apple silicon)"],
  [/macos.*(x86_64|intel)/i, "macOS (Intel)"],
  [/windows.*aarch64/i, "Windows (ARM)"],
  [/windows.*x86_64/i, "Windows (64-bit)"],
  [/linux.*aarch64/i, "Linux (ARM)"],
  [/linux.*x86_64/i, "Linux (64-bit)"],
];

function dlLabel(name) {
  const base = name.replace(/\.(zip|tar\.gz|dmg|pkg|exe|msi|deb)$/i, "");
  for (const [re, text] of DL_NAMES) if (re.test(base)) return `FerretLink Console for ${text}`;
  return name;
}

if (window.__TAURI__ && window.__TAURI__.web) {
  $("#btn-downloads").hidden = false;
}

$("#btn-downloads").addEventListener("click", async () => {
  const list = $("#dl-list");
  list.replaceChildren();
  $("#dl-empty").hidden = true;
  $("#downloads").showModal();
  let files = [];
  try { files = await (await fetch("/tech/apps", { cache: "no-store" })).json(); } catch { /* none */ }
  if (!Array.isArray(files) || !files.length) { $("#dl-empty").hidden = false; return; }
  // Put the one for this computer first.
  const mine = /Win/.test(navigator.platform) ? /windows/i : /Mac/.test(navigator.platform) ? /macos/i : /linux/i;
  files.sort((a, b) => mine.test(b.name) - mine.test(a.name) || a.name.localeCompare(b.name));
  for (const f of files) {
    const li = document.createElement("li");
    const a = document.createElement("a");
    a.href = `/tech/app/${encodeURIComponent(f.name)}`;
    a.textContent = dlLabel(f.name);
    const size = document.createElement("span");
    size.className = "hint";
    size.textContent = ` ${(f.size / 1048576).toFixed(1)} MB`;
    li.append(a, size);
    list.append(li);
  }
});
$("#dl-close").addEventListener("click", () => $("#downloads").close());
