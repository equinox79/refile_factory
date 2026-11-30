/* トレイ常駐パネル */
(function () {
  "use strict";
  var T = window.__TAURI__;
  if (!T) return;
  var invoke = T.core.invoke;
  var $ = function (id) { return document.getElementById(id); };
  var S = null;
  function render() {
    var p = S.settings.paused;
    var all = S.items.filter(function (q) { return q.status !== "analyzing"; });
    var move = all.filter(function (q) { return q.status === "ready" && q.checked && q.dest && S.settings.autoSort; });
    $("trayState").textContent = p ? "一時停止中" : "監視中";
    $("trayStateBox").classList.toggle("paused", p);
    $("trayDot").className = p ? "dot paused" : "dot";
    $("trayPauseBtn").textContent = p ? "再開" : "一時停止";
    $("trayPending").textContent = all.length;
    $("trayMove").textContent = move.length;
    $("trayFolders").textContent = S.settings.folders.filter(function (f) { return f.on; }).length;
    $("trayDone").textContent = S.doneToday;
  }
  function refresh() { invoke("get_state").then(function (s) { S = s; render(); }); }
  $("trayPauseBtn").addEventListener("click", function () {
    invoke("set_settings", { patch: { paused: !S.settings.paused } });
  });
  $("trayOpenBtn").addEventListener("click", function () { invoke("open_main", { view: "queue" }); });
  document.addEventListener("keydown", function (e) { if (e.key === "Escape") invoke("hide_tray"); });
  T.event.listen("changed", refresh);
  refresh();
})();
