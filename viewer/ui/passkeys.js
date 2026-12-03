// Passkeys: web console only, and only at the server's public address.
(async () => {
  if (!window.__TAURI__.web || !window.PublicKeyCredential) return;
  const { invoke } = window.__TAURI__.core;
  const info = await invoke("passkey_info");
  if (!info || !info.enabled) return;

  $("#si-passkey").hidden = false;
  $("#pk-section").hidden = false;

  $("#si-passkey").addEventListener("click", async () => {
    $("#si-error").textContent = "";
    const username = $("#si-user").value.trim();
    if (!username) { $("#si-error").textContent = "Enter your username, then choose Sign in with a passkey."; $("#si-user").focus(); return; }
    $("#si-passkey").disabled = true;
    try {
      await invoke("passkey_sign_in", { username });
      $("#si-pass").value = "";
      $("#si-code").value = "";
      $("#si-note").textContent = "";
    } catch (err) {
      $("#si-error").textContent = String(err);
    } finally {
      $("#si-passkey").disabled = false;
    }
  });

  const when = (t) => t ? new Date(t * 1000).toLocaleDateString([], { day: "numeric", month: "short", year: "numeric" }) : "never";
  async function refresh() {
    const list = $("#pk-list");
    list.replaceChildren();
    let keys = [];
    try { keys = await invoke("passkey_list"); } catch (err) { $("#pk-error").textContent = String(err); }
    for (const k of keys) {
      const li = document.createElement("li");
      li.className = "pk-row";
      const text = document.createElement("span");
      text.textContent = `${k.name} · added ${when(k.created)} · last used ${when(k.last_used)}`;
      const del = document.createElement("button");
      del.type = "button";
      del.className = "secondary";
      del.textContent = "Remove";
      del.addEventListener("click", async () => {
        if (!confirm(`Remove the passkey "${k.name}"?`)) return;
        try { await invoke("passkey_delete", { id: k.id }); } catch (err) { $("#pk-error").textContent = String(err); }
        refresh();
      });
      li.append(text, del);
      list.append(li);
    }
    $("#pk-empty").hidden = keys.length > 0;
  }

  // Called by the Account dialog each time it opens.
  window.refreshPasskeys = () => { $("#pk-error").textContent = ""; refresh(); };
  $("#pk-add").addEventListener("submit", async (e) => {
    e.preventDefault();
    $("#pk-error").textContent = "";
    if (!$("#pk-code").value.trim()) { $("#pk-error").textContent = "Enter your authenticator code."; return; }
    $("#pk-add-btn").disabled = true;
    try {
      await invoke("passkey_add", { name: $("#pk-name").value.trim(), code: $("#pk-code").value.replace(/\s/g, "") });
      $("#pk-name").value = "";
      refresh();
    } catch (err) {
      $("#pk-error").textContent = String(err);
    } finally {
      $("#pk-code").value = "";
      $("#pk-add-btn").disabled = false;
    }
  });
})();
