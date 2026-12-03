// First-run page: create the first administrator with the token from the server.
const $ = (s) => document.querySelector(s);
$("#form").addEventListener("submit", async (e) => {
  e.preventDefault();
  $("#error").textContent = "";
  $("#go").disabled = true;
  try {
    const r = await fetch("/first-run", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ token: $("#token").value.trim(), username: $("#username").value.trim() }),
    });
    const j = await r.json();
    if (!r.ok) throw new Error(j.reason || "That didn't work.");
    $("#code").textContent = j.code;
    $("#step1").hidden = true;
    $("#step2").hidden = false;
  } catch (err) {
    $("#error").textContent = err.message;
  } finally {
    $("#go").disabled = false;
  }
});
