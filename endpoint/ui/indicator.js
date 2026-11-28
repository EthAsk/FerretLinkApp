if (new URLSearchParams(location.search).get("backstage")) {
  document.querySelector(".text").textContent = "Support is working in the background";
  document.getElementById("stop").textContent = "Stop";
}
document.getElementById("stop").addEventListener("click", () => window.__TAURI__.core.invoke("stop_sharing"));
