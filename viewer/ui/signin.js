// Sign-in and first-time account setup, for the app and the web admin.
let appInfo = null;

async function loadAppInfo() {
  appInfo = await invoke("app_info");
  $("#si-server-fields").hidden = appInfo.web || appInfo.fixed_server;
  $("#si-server").value = appInfo.server || "";
  $("#si-ca").value = appInfo.ca_file || appInfo.suggested_ca || "";
  if (appInfo.username) $("#si-user").value = appInfo.username;
  applyRemembered();
  $("#btn-techs").title = "";
  if (appInfo.web) {
    for (const b of ["#btn-rdp", "#btn-vnc", "#btn-backstage"]) $(b).title += " (opens in FerretLink Console)";
  }
}

// "Remember this computer": while it's remembered for the username typed,
// only the authenticator code is asked for.
let usePassword = false;
function rememberedFor(user) {
  const r = appInfo && appInfo.remembered_user;
  return !usePassword && r && r === user.trim().toLowerCase() && appInfo.remembered_until * 1000 > Date.now();
}
function applyRemembered() {
  const on = rememberedFor($("#si-user").value);
  $("#si-pass-field").hidden = on;
  $("#si-pass").required = !on;
  $("#si-remember-field").hidden = on;
  $("#si-remembered").hidden = !on;
  if (on) {
    const until = new Date(appInfo.remembered_until * 1000).toLocaleDateString([], { day: "numeric", month: "long" });
    $("#si-remembered-text").textContent = `This computer is remembered until ${until}, so only your authenticator code is needed.`;
  }
}
$("#si-user").addEventListener("input", applyRemembered);
$("#si-use-password").addEventListener("click", () => { usePassword = true; applyRemembered(); $("#si-pass").focus(); });
$("#si-forget").addEventListener("click", async () => {
  try { await invoke("forget_computer"); } catch { /* still forget locally */ }
  appInfo.remembered_user = "";
  appInfo.remembered_until = 0;
  applyRemembered();
  $("#si-pass").focus();
});

function server() {
  return { server: $("#si-server").value.trim(), caFile: $("#si-ca").value.trim() };
}

function showSignIn(detail) {
  const box = $("#signin");
  const wasHidden = box.hidden;
  box.hidden = false;
  for (const d of document.querySelectorAll("dialog[open]")) d.close();
  const quiet = ["Sign in to continue", "Signed out", "Connecting…"];
  $("#si-note").textContent = detail && !quiet.includes(detail) ? detail : "";
  applyRemembered();
  if (wasHidden && !$("#si-form").hidden) {
    (!$("#si-user").value ? $("#si-user") : rememberedFor($("#si-user").value) ? $("#si-code") : $("#si-pass")).focus();
  }
}

function hideSignIn() {
  $("#signin").hidden = true;
}

function showForm(which) {
  $("#si-form").hidden = which !== "signin";
  $("#su-form").hidden = which !== "setup";
  $("#si-error").textContent = "";
  $("#su-error").textContent = "";
  if (which === "setup") {
    $("#su-step1").hidden = false;
    $("#su-step2").hidden = true;
    $("#su-submit").textContent = "Continue";
    $("#su-user").value = $("#si-user").value;
    ($("#su-user").value ? $("#su-setup") : $("#su-user")).focus();
  } else {
    ($("#si-user").value ? $("#si-pass") : $("#si-user")).focus();
  }
}

$("#si-to-setup").addEventListener("click", () => showForm("setup"));
$("#su-to-signin").addEventListener("click", () => showForm("signin"));

$("#si-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  $("#si-error").textContent = "";
  $("#si-submit").disabled = true;
  try {
    const remembered = rememberedFor($("#si-user").value);
    const r = await invoke("sign_in", {
      ...server(),
      username: $("#si-user").value.trim(),
      password: remembered ? "" : $("#si-pass").value,
      code: $("#si-code").value.replace(/\s/g, ""),
      remember: !remembered && $("#si-remember").checked,
    });
    if (r && r.remember_expires) {
      appInfo.remembered_user = $("#si-user").value.trim().toLowerCase();
      appInfo.remembered_until = r.remember_expires;
    }
    usePassword = false;
    $("#si-remember").checked = false;
    $("#si-pass").value = "";
    $("#si-code").value = "";
    $("#si-note").textContent = "";
  } catch (err) {
    $("#si-error").textContent = String(err);
    $("#si-code").value = "";
    if (String(err).includes("isn't remembered")) {
      appInfo.remembered_user = "";
      appInfo.remembered_until = 0;
      applyRemembered();
      $("#si-pass").focus();
    }
  } finally {
    $("#si-submit").disabled = false;
  }
});

$("#su-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  $("#su-error").textContent = "";
  const finishing = !$("#su-step2").hidden;
  const args = {
    ...server(),
    username: $("#su-user").value.trim(),
    setupCode: $("#su-setup").value.trim(),
    password: "",
    code: "",
  };
  if (finishing) {
    if ($("#su-pass").value.length < 12) { $("#su-error").textContent = "Choose a password of at least 12 characters."; return; }
    if ($("#su-pass").value !== $("#su-pass2").value) { $("#su-error").textContent = "The two passwords don't match."; return; }
    args.password = $("#su-pass").value;
    args.code = $("#su-code").value.replace(/\s/g, "");
  }
  $("#su-submit").disabled = true;
  try {
    const r = await invoke("setup_account", args);
    if (!finishing) {
      $("#su-qr").src = "data:image/svg+xml;base64," + btoa(r.qr_svg);
      $("#su-secret").textContent = r.secret.replace(/(.{4})/g, "$1 ").trim();
      $("#su-step1").hidden = true;
      $("#su-step2").hidden = false;
      $("#su-submit").textContent = "Finish setup";
      $("#su-pass").focus();
    } else if (r.done) {
      for (const f of ["#su-setup", "#su-pass", "#su-pass2", "#su-code"]) $(f).value = "";
      $("#si-user").value = args.username;
      showForm("signin");
      $("#si-note").textContent = "Your account is ready. Sign in with your new password and the next code your authenticator shows.";
    }
  } catch (err) {
    $("#su-error").textContent = String(err);
    $("#su-code").value = "";
  } finally {
    $("#su-submit").disabled = false;
  }
});

$("#btn-signout").addEventListener("click", async () => {
  try { await invoke("sign_out"); } catch (err) { $("#status").textContent = String(err); }
});

loadAppInfo().then(async () => {
  const s = await invoke("current_status");
  if (s.signed_out) showSignIn(s.detail);
});
