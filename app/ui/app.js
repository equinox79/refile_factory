/* autoname メイン画面。描画はモック（autoname-ui-mock.html）の実装を土台にし、
   データと操作は Rust 側（invoke）に任せる。状態が変わると Rust から "changed" が届く。 */
(function () {
  "use strict";

  var T = window.__TAURI__;
  var invoke = T ? T.core.invoke : window.__PREVIEW_INVOKE__;
  var listen = T ? T.event.listen : function () {};

  var ARROW = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><path d="M4 12h15m-6-7 7 7-7 7"/></svg>';
  var FOLDER_SVG = '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M3 5.5A1.5 1.5 0 0 1 4.5 4h5l2 2.5h8A1.5 1.5 0 0 1 21 8v10.5a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 18.5v-13Z"/></svg>';
  var SPARKLE_MINI = '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M12 2.5 13.9 8.6 20 10.5l-6.1 1.9L12 18.5l-1.9-6.1L4 10.5l6.1-1.9L12 2.5Z"/></svg>';
  function destIco() {
    return '<span class="f-ico">' + FOLDER_SVG + '<span class="q-badge dest" title="整理先 — きれいに振り分け">' + SPARKLE_MINI + "</span></span>";
  }
  function plainFolderIco() { return '<span class="f-ico">' + FOLDER_SVG + "</span>"; }

  var NO_MOVE = "移動しない（元のフォルダ）";
  var ORG_KINDS = ["医療機関", "官公庁・自治体", "学校", "企業", "個人"];
  var RECOMMENDED_MODELS = [
    { id: "qwen3.5:4b", label: "Qwen3.5-4B · Q4（標準）" },
    { id: "qwen3.5:9b", label: "Qwen3.5-9B · Q4（高機能）" }
  ];

  var S = null; // Rust から受け取った状態
  var ui = { view: "queue", filter: "all", search: "", folderFilter: "all", activeId: null, rules: [], history: [], bases: [] };

  var $ = function (id) { return document.getElementById(id); };
  var queueList = $("queueList"), detailPanel = $("detailPanel"), histList = $("histList"), folderList = $("folderList");
  var toastTimer = null;

  function toast(msg) {
    var t = $("toast");
    t.textContent = msg;
    t.classList.add("show");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(function () { t.classList.remove("show"); }, 3600);
  }
  function baseName(p) { return String(p || "").replace(/[\\\/]+$/, "").split(/[\\\/]/).pop(); }
  function parentName(p) { var a = String(p || "").replace(/[\\\/]+$/, "").split(/[\\\/]/); a.pop(); return a.pop() || ""; }
  function esc(s) {
    return String(s == null ? "" : s).replace(/[&<>"']/g, function (c) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c];
    });
  }
  function call(cmd, args) {
    return Promise.resolve(invoke(cmd, args || {})).catch(function (e) {
      toast(String(e));
      throw e;
    });
  }
  function key(p) { return String(p || "").toLowerCase().replace(/[\\\/]+$/, ""); }
  function human(bytes) {
    if (bytes < 1024) return bytes + " B";
    if (bytes < 1024 * 1024) return Math.round(bytes / 1024) + " KB";
    if (bytes < 1024 * 1024 * 1024) return (bytes / 1024 / 1024).toFixed(1) + " MB";
    return (bytes / 1024 / 1024 / 1024).toFixed(1) + " GB";
  }
  function pad(n) { return ("0" + n).slice(-2); }
  function fmtWhen(unix) {
    var d = new Date(unix * 1000), now = new Date();
    var hm = pad(d.getHours()) + ":" + pad(d.getMinutes());
    var day = function (x) { return new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime(); };
    var diff = Math.round((day(now) - day(d)) / 86400000);
    if (diff === 0) return "今日 " + hm;
    if (diff === 1) return "昨日 " + hm;
    return (d.getMonth() + 1) + "/" + d.getDate() + " " + hm;
  }

  /* ---------------- 一覧の判定（モックと同じ考え方） ---------------- */
  function isReady(item) { return item.status === "ready"; }
  function isHold(item) { return !isReady(item); }
  function dispDest(item) {
    if (!S.settings.autoSort || !isReady(item) || !item.dest) return null;
    return item.destLabel;
  }
  function needsReview(item) { return isReady(item) && item.conf < S.settings.threshold; }
  function confInfo(item) {
    if (!isReady(item)) return { cls: "none", label: "—" };
    if (item.conf >= 85) return { cls: "high", label: "高" };
    if (item.conf >= 60) return { cls: "mid", label: "中" };
    return { cls: "low", label: "低" };
  }
  function confBarClass(conf) { return conf >= 85 ? "" : (conf >= 60 ? "mid" : "low"); }
  function findItem(id) {
    for (var i = 0; i < S.items.length; i++) if (S.items[i].id === id) return S.items[i];
    return null;
  }
  function folderLabel() {
    if (ui.folderFilter === "all") return "整理対象";
    var f = S.settings.folders.filter(function (x) { return key(x.path) === ui.folderFilter; })[0];
    return f ? f.name : "整理対象";
  }
  function inScope(item) { return ui.folderFilter === "all" || item.folderKey === ui.folderFilter; }

  function visibleItems() {
    return S.items.filter(function (item) {
      if (!inScope(item)) return false;
      if (ui.filter === "review" && !needsReview(item)) return false;
      if (ui.filter === "high" && !(isReady(item) && item.conf >= 85)) return false;
      if (ui.filter === "hold" && !(item.status === "hold" || item.status === "failed")) return false;
      if (ui.search) {
        var hay = (item.name + " " + (item.suggestion || "") + " " + (item.read || "")).toLowerCase();
        if (hay.indexOf(ui.search.toLowerCase()) === -1) return false;
      }
      return true;
    });
  }

  /* ---------------- 左ペイン ---------------- */
  function renderFolders() {
    var fresh = S.items.filter(function (q) { return q.fresh && q.status !== "analyzing"; }).length;
    var navFresh = $("navQueueFresh");
    if (fresh > 0) { navFresh.textContent = "新規 " + fresh; navFresh.hidden = false; } else { navFresh.hidden = true; }
    $("navQueueCount").textContent = S.items.length;
    folderList.innerHTML = S.settings.folders.map(function (f, i) {
      var k = key(f.path);
      var n = S.items.filter(function (q) { return q.folderKey === k; }).length;
      var fr = S.items.filter(function (q) { return q.folderKey === k && q.fresh && q.status !== "analyzing"; }).length;
      var freshHtml = f.on && fr > 0 ? '<span class="f-new">新規 ' + fr + "</span>" : "";
      var active = ui.view === "queue" && ui.folderFilter === k ? " active" : "";
      return "<li>" +
        '<button type="button" class="folder-row' + active + '" data-folderfilter="' + esc(k) + '" data-index="' + i + '" title="' + esc(f.path) + '">' + plainFolderIco() +
          '<span class="f-name">' + esc(f.name) + "</span>" + freshHtml +
          '<span class="f-count">' + n + "</span>" +
        "</button>" +
        '<label class="switch" title="' + esc(f.name) + 'の監視ON/OFF"><input type="checkbox" data-folder="' + i + '"' + (f.on ? " checked" : "") + ' /><span class="track"></span></label>' +
      "</li>";
    }).join("") || '<li style="padding:2px 8px; font-size:11.5px; color:var(--muted);">「＋ 追加」でフォルダを選びます</li>';
    var onCount = S.settings.folders.filter(function (f) { return f.on; }).length;
    $("sbFolders").textContent = onCount;
    $("crumbFolder").textContent = folderLabel();
    renderDestList();
  }

  function renderDestList() {
    var el = $("destList");
    var counts = {}, order = [];
    ui.destPaths = {};
    S.items.forEach(function (q) {
      var d = dispDest(q);
      if (!d) return;
      if (!counts[d]) { counts[d] = 0; order.push(d); }
      counts[d]++;
      if (q.dest && !ui.destPaths[d]) ui.destPaths[d] = q.dest;
    });
    if (!order.length) { el.innerHTML = '<li style="padding:2px 8px; font-size:11.5px; color:var(--muted);">移動予定はありません</li>'; return; }
    el.innerHTML = order.map(function (d) {
      return '<li><span class="folder-row" style="cursor:default;" data-destlabel="' + esc(d) + '" title="右クリックでエクスプローラーで開く">' + plainFolderIco() +
        '<span class="f-name">' + esc(d) + '</span><span class="f-count">' + counts[d] + "</span></span></li>";
    }).join("");
  }

  function renderEngine() {
    var e = S.engine, s = S.settings, brief = $("engineBrief"), txt, cls;
    var builtin = s.engine !== "ollama";
    if (!e.checked) { txt = "確認中"; cls = "wait"; }
    else if (e.starting) { txt = "起動中"; cls = "wait"; }
    else if (e.ok && e.modelInstalled) { txt = builtin ? "動作中" : "接続OK"; cls = ""; }
    else if (!e.modelInstalled && (builtin || e.ok)) { txt = "モデルなし"; cls = "bad"; }
    else { txt = builtin ? "停止中" : "未接続"; cls = "bad"; }
    brief.className = "engine-brief" + (cls ? " " + cls : "");
    $("engineBriefText").textContent = txt;
    $("engineBackend").textContent = (e.backend || (builtin ? "内蔵エンジン" : "Ollama")) + (e.device ? "（" + e.device + "）" : "");
    var conn = $("engineConn");
    conn.textContent = txt;
    conn.className = cls === "" ? "ok" : (cls === "bad" ? "bad" : "");
    $("engineModel").textContent = builtin ? shortModel(e.model) : modelLabel(s.model) + (e.ok && !e.modelInstalled ? "（未導入）" : "");
    $("engineOcr").textContent = { ja: "日本語", en: "英語", auto: "Windowsの設定" }[s.ocrLang] || "日本語";
    var msg = $("engineMsg");
    if (e.checked && !e.starting && !(e.ok && e.modelInstalled)) {
      msg.hidden = false;
      msg.textContent = e.message + (e.modelInstalled || !builtin ? "。設定の「接続テスト」で起動を試せます。" : "");
    } else {
      msg.hidden = true;
    }
    renderSetupBanner();
  }
  function shortModel(name) { return String(name || "—").replace(/^.*（(.*)）$/, "$1"); }
  function modelLabel(id) {
    var r = RECOMMENDED_MODELS.filter(function (m) { return m.id === id; })[0];
    return r ? r.label.replace(/（.*）/, "") : id;
  }

  /* ---------------- 内蔵エンジンのモデル ---------------- */
  function fmtDur(sec) {
    if (!isFinite(sec) || sec <= 0) return "";
    if (sec < 60) return "残り 1分未満";
    if (sec < 3600) return "残り " + Math.ceil(sec / 60) + "分";
    return "残り " + Math.floor(sec / 3600) + "時間" + Math.ceil((sec % 3600) / 60) + "分";
  }
  function progText(p) {
    if (p.stage === "verify") return "ファイルを確かめています…";
    var t = human(p.done) + " / " + human(p.total);
    if (p.speed > 0) t += " · " + human(p.speed) + "/秒 · " + fmtDur((p.total - p.done) / p.speed);
    return t;
  }
  function progPct(p) { return p.total ? Math.min(100, p.done / p.total * 100).toFixed(1) + "%" : "0%"; }
  function anyDownloading() { return (S.models || []).filter(function (m) { return m.progress; })[0]; }

  function renderModels() {
    var s = S.settings, busy = anyDownloading();
    $("gpuLine").textContent = S.gpu ? "このPCのGPU: " + S.gpu : "GPUは見つかりませんでした（CPUで動きます）";
    $("modelList").innerHTML = (S.models || []).map(function (m) {
      var using = m.installed && m.id === s.localModel;
      var tags = (m.recommended ? '<span class="tag-rec">このPCにおすすめ</span>' : "") +
        (using ? '<span class="tag-ok">使用中</span>' : (m.installed ? '<span class="tag-ok">導入済み</span>' : ""));
      var act;
      if (m.progress) act = '<button type="button" class="btn small" data-mcancel="1">中止</button>';
      else if (m.installed) act = (using ? "" : '<button type="button" class="btn small primary" data-muse="' + esc(m.id) + '">使う</button>') +
        '<button type="button" class="btn small" data-mdel="' + esc(m.id) + '">削除</button>';
      else act = '<button type="button" class="btn small' + (m.recommended ? " primary" : "") + '" data-mdl="' + esc(m.id) + '"' + (busy ? " disabled" : "") + ">ダウンロード</button>";
      var prog = m.progress ? '<div class="m-prog"><div class="bar' + (m.progress.stage === "verify" ? " verify" : "") + '"><i style="width:' + progPct(m.progress) + '"></i></div><span>' + esc(progText(m.progress)) + "</span></div>" : "";
      var err = m.error ? '<div class="m-err">' + esc(m.error) + "</div>" : "";
      return '<div class="model-row' + (using ? " selected" : "") + '">' +
        '<span class="m-name">' + esc(m.name) + tags + "</span>" +
        '<span class="m-act">' + act + "</span>" +
        '<span class="m-sub">' + esc(m.desc) + " · " + human(m.size) + "</span>" + prog + err + "</div>";
    }).join("");
  }

  function renderSetupBanner() {
    var b = $("setupBanner"), s = S.settings, models = S.models || [];
    var has = models.some(function (m) { return m.installed; });
    if (s.engine === "ollama" || has || !models.length) { b.hidden = true; return; }
    b.hidden = false;
    var rec = models.filter(function (m) { return m.recommended; })[0] || models[0];
    var dl = anyDownloading();
    $("setupTitle").textContent = dl ? "モデルをダウンロードしています" : "はじめに、読み取り用のモデルを入れてください（1回だけ）";
    $("setupSub").textContent = dl
      ? dl.name + " — 終わると自動で解析を始めます。閉じてもトレイで続きます。"
      : rec.name + "・" + human(rec.size) + "。このPCの中だけで動き、ファイルの内容を外部に送ることはありません。";
    $("setupProg").hidden = !dl;
    if (dl) {
      $("setupBar").style.width = progPct(dl.progress);
      $("setupBar").parentNode.className = "bar" + (dl.progress.stage === "verify" ? " verify" : "");
      $("setupProgText").textContent = progText(dl.progress);
    }
    var err = models.filter(function (m) { return m.error; })[0];
    if (!dl && err) $("setupSub").textContent = err.error;
    $("setupBtn").textContent = err && !dl ? "続きからダウンロード" : "ダウンロード（" + human(rec.size) + "）";
    $("setupBtn").setAttribute("data-mdl", (err && err.id) || rec.id);
    $("setupMore").textContent = dl ? "中止" : "選ぶ…";
  }

  function downloadModel(id) {
    var m = (S.models || []).filter(function (x) { return x.id === id; })[0];
    call("download_model", { id: id }).then(function () {
      toast((m ? m.name : "モデル") + " のダウンロードを始めました。終わると自動で切り替わります。");
      refresh();
    });
  }
  function onModelClick(e) {
    var t = e.target.closest("button");
    if (!t) return;
    if (t.hasAttribute("data-mdl")) downloadModel(t.getAttribute("data-mdl"));
    else if (t.hasAttribute("data-mcancel")) call("cancel_download");
    else if (t.hasAttribute("data-muse")) setSetting({ localModel: t.getAttribute("data-muse") }, "モデルを切り替えました。読み込みが終わると次の解析から使います。");
    else if (t.hasAttribute("data-mdel")) call("delete_model", { id: t.getAttribute("data-mdel") }).then(function (ok) { if (ok) toast("モデルを削除しました。"); });
  }
  /* ---------------- 整理対象 ---------------- */
  // 解析は1件ずつ。いま解析中の行（S.current）以外の analyzing は順番待ち
  function isCurrent(item) { return item.status === "analyzing" && S.current === item.id; }

  // 種類アイコンのクラス名。古い保存データの "app" は画面全体のクラス名と重なるので読み替える
  function iconKey(item) { return item.typeKey === "app" ? "inst" : item.typeKey; }
  function rowHtml(item) {
    var nameCell = '<span class="cell cell-name"><span class="ficon ' + esc(iconKey(item)) + '">' + esc(item.typeLabel) + "</span>" + esc(item.name) + "</span>";
    var sizeKind = '<span class="cell cell-size">' + human(item.size) + "</span>" + '<span class="cell cell-kind">' + esc(item.kind) + "</span>";
    if (item.status === "analyzing" || item.status === "pending") {
      var now = isCurrent(item);
      var label = item.status === "pending"
        ? '<span class="cell-read wait">解析待ち（詳細から「解析する」）</span>'
        : now
          ? '<span class="analyzing"><span class="spinner"></span>' +
            (S.engine && S.engine.starting ? "推論エンジンを起動しています…" : "解析中… 内容を読み取り、名前を考えています") + "</span>"
          : '<span class="cell-read queued">順番待ち</span>';
      return '<div class="filerow' + (item.id === ui.activeId ? " selected" : "") + '" role="listitem" data-id="' + item.id + '">' +
        "<span></span>" + nameCell +
        '<span class="cell col-read">' + label + "</span>" +
        '<span class="cell col-new cell-new none">…</span>' +
        '<span class="cell col-dest"><span class="cell-dest none">' + (now ? "判定中…" : "—") + "</span></span>" +
        '<span class="cell"><span class="conf none">—</span></span>' + sizeKind +
      "</div>";
    }
    var hold = isHold(item);
    var ci = confInfo(item);
    var readHtml = item.status === "failed"
      ? '<span class="cell-read fail">解析できませんでした（もう一度解析できます）</span>'
      : hold ? '<span class="cell-read holdread">内容を読み取れず、元の名を保持</span>'
      : '<span class="cell-read">' + esc(item.read || "") + "</span>";
    if (item.dupOf) readHtml = '<span class="cell-read dupread"><b class="dup-badge">重複</b>「' + esc(baseName(item.dupOf)) + "」と同じ中身</span>";
    var newHtml = hold ? '<span class="cell-new none">—</span>' : '<span class="cell-new">' + esc(item.suggestion) + "</span>";
    var dest = dispDest(item);
    var destHtml = dest ? '<span class="cell-dest">' + destIco() + esc(dest) + "</span>" : '<span class="cell-dest none">移動しない</span>';
    return '<div class="filerow' + (item.id === ui.activeId ? " selected" : "") + (hold ? " hold" : "") + (item.fresh ? " fresh" : "") + '" role="listitem" data-id="' + item.id + '">' +
      '<input type="checkbox" data-check="' + item.id + '"' + (item.checked ? " checked" : "") + (hold ? " disabled" : "") + ' aria-label="' + esc(item.name) + 'を改名対象に含める" />' +
      nameCell +
      '<span class="cell col-read">' + readHtml + "</span>" +
      '<span class="cell col-new">' + newHtml + "</span>" +
      '<span class="cell col-dest">' + destHtml + "</span>" +
      '<span class="cell"><span class="conf ' + ci.cls + '"><i></i>' + ci.label + "</span></span>" +
      sizeKind +
      (hold
        ? '<span class="cell-new-m" style="color:var(--muted); font-weight:400;">元の名前のまま保持・移動なし</span>'
        : '<span class="cell-new-m">→ ' + esc(item.suggestion) + (dest ? " ・ " + esc(dest) + " へ移動" : " ・ 移動なし") + "</span>") +
    "</div>";
  }

  function renderQueue() {
    var items = visibleItems();
    if (ui.activeId != null && !findItem(ui.activeId)) ui.activeId = null;
    if (ui.activeId == null && items.length) {
      // 解析中の行ではなく、最初に確認できる行を選ぶ
      var first = items.filter(function (q) { return q.status !== "analyzing"; })[0] || items[0];
      ui.activeId = first.id;
    }
    if (!items.length) {
      var empty = S.items.length
        ? "条件に合うファイルはありません。"
        : (S.settings.folders.some(function (f) { return f.on; })
          ? "監視フォルダに新しいファイルが入ると、ここに1行ずつ並びます。いまあるファイルを整理するときは、左の監視フォルダを右クリックしてください。"
          : "左の「監視フォルダ」の「＋ 追加」で、見守るフォルダを選んでください。");
      queueList.innerHTML = '<div class="empty-note">' + esc(empty) + "</div>";
    } else {
      queueList.innerHTML = items.map(rowHtml).join("");
    }
    updateCounts();
    renderTidy();
    renderDetail();
  }

  /* ---------------- 片付けの候補（重複・空のフォルダ） ---------------- */
  function tidyCands() {
    return {
      dups: S.items.filter(function (q) { return q.dupOf && inScope(q); }),
      dirs: (S.emptyDirs || []).filter(function (d) { return ui.folderFilter === "all" || key(d).indexOf(ui.folderFilter + "\\") === 0; }),
    };
  }
  function renderTidy() {
    var c = tidyCands(), parts = [];
    if (c.dups.length) parts.push("中身が同じファイル <b>" + c.dups.length + " 件</b>");
    if (c.dirs.length) parts.push("空のフォルダ <b>" + c.dirs.length + " 個</b>");
    $("tidyBanner").hidden = !parts.length;
    $("tidyText").innerHTML = "削除の候補があります：" + parts.join("・");
  }
  function openTidy() {
    var c = tidyCands();
    if (!c.dups.length && !c.dirs.length) return;
    var html = "";
    if (c.dups.length) {
      html += "<h4>中身が同じファイル（もう一方を残します）</h4><div class='t-list'>" + c.dups.map(function (q) {
        return '<label><input type="checkbox" data-tdup="' + q.id + '" checked /><span><b>' + esc(q.name) + "</b><small>「" + esc(baseName(q.dupOf)) + "」（" + esc(parentName(q.dupOf)) + "）と同じ</small></span></label>";
      }).join("") + "</div>";
    }
    if (c.dirs.length) {
      html += "<h4>空のフォルダ</h4><div class='t-list'>" + c.dirs.map(function (d, i) {
        return '<label><input type="checkbox" data-tdir="' + i + '" checked /><span><b>' + esc(baseName(d)) + "</b><small>" + esc(d) + "</small></span></label>";
      }).join("") + "</div>";
    }
    var o = $("overlay");
    o.innerHTML =
      '<div class="modal-back"><div class="modal" role="dialog" aria-label="削除の候補">' +
        "<h3>削除の候補</h3>" +
        '<p class="pad-sub">チェックしたものをごみ箱へ送ります。ごみ箱から元に戻せます。</p>' + html +
        '<div class="m-actions"><button type="button" class="btn" id="tdCancel">キャンセル</button><button type="button" class="btn danger" id="tdOk">ごみ箱へ送る</button></div>' +
      "</div></div>";
    function close() { o.innerHTML = ""; document.removeEventListener("keydown", onKey, true); }
    function onKey(e) { if (e.key === "Escape") close(); }
    document.addEventListener("keydown", onKey, true);
    $("tdCancel").addEventListener("click", close);
    o.querySelector(".modal-back").addEventListener("mousedown", function (e) { if (e.target === e.currentTarget) close(); });
    $("tdOk").addEventListener("click", function () {
      var ids = [].map.call(o.querySelectorAll("[data-tdup]:checked"), function (x) { return Number(x.getAttribute("data-tdup")); });
      var dirs = [].map.call(o.querySelectorAll("[data-tdir]:checked"), function (x) { return c.dirs[Number(x.getAttribute("data-tdir"))]; });
      close();
      if (!ids.length && !dirs.length) return;
      Promise.all([
        ids.length ? call("trash_files", { ids: ids }) : { done: 0, failed: [] },
        dirs.length ? call("trash_dirs", { paths: dirs }) : { done: 0, failed: [] },
      ]).then(function (r) {
        var msg = [];
        if (r[0].done) msg.push("ファイル " + r[0].done + " 件");
        if (r[1].done) msg.push("フォルダ " + r[1].done + " 個");
        var failed = r[0].failed.concat(r[1].failed);
        toast((msg.length ? msg.join("と") + "をごみ箱へ送りました。" : "") +
          (failed.length ? " 送れなかったもの: " + failed.slice(0, 3).join("、") + (failed.length > 3 ? " ほか" : "") : ""));
      }, function () {});
    });
  }
  $("tidyBtn").addEventListener("click", openTidy);

  function destOptions(item) {
    var opts = [], seen = {};
    function add(path, label) {
      var k = key(path);
      if (seen[k]) return;
      seen[k] = 1;
      opts.push({ value: path, label: label });
    }
    if (item.dest) add(item.dest, item.destLabel);
    // ルールに合わなかったときは、いちばん近い整理先が先頭に来る（初期値は「移動しない」）
    (item.candidates || []).forEach(function (c) { add(c.path, c.label); });
    opts.push({ value: "__none", label: NO_MOVE });
    opts.push({ value: "__pick", label: "フォルダを選ぶ…" });
    return opts;
  }

  // ---- ファイルの中身のプレビュー（縮小画像か本文の冒頭）。作るのは本体側、ここでは覚えておくだけ
  var previews = {};       // key → {kind, src, text}
  var previewOrder = [];
  function previewKey(item) { return item.id + "|" + item.name + "|" + item.size; }

  function previewInner(item, p) {
    if (p && p.kind === "image") {
      return '<img class="d-thumb" src="' + esc(p.src) + '" alt="' + esc(item.name) + ' のプレビュー" draggable="false" />';
    }
    if (p && p.kind === "text") return '<pre class="d-text">' + esc(p.text) + "</pre>";
    // まだ届いていない／出せないときは種類アイコン
    return '<div class="d-icon ' + esc(iconKey(item)) + '">' + esc(item.typeLabel) + "</div>" +
      (p ? "" : '<span class="d-preview-wait">読み込み中…</span>');
  }

  function previewHtml(item) {
    var p = previews[previewKey(item)];
    var cls = p ? (p.kind === "none" ? "none" : p.kind) : "wait";
    return '<div class="d-preview ' + cls + '" id="dPreview">' + previewInner(item, p) + "</div>";
  }

  function loadPreview(item) {
    var k = previewKey(item);
    if (previews[k]) return;
    if (previews[k] === null) return; // 取りに行っている最中
    previews[k] = null;
    // 失敗しても知らせない（アイコン表示のまま）
    Promise.resolve(invoke("preview", { id: item.id })).catch(function () { return null; }).then(function (p) {
      p = p || { kind: "none" };
      previews[k] = p;
      previewOrder.push(k);
      if (previewOrder.length > 60) delete previews[previewOrder.shift()];
      var cur = ui.activeId != null ? findItem(ui.activeId) : null;
      var el = $("dPreview");
      if (cur && previewKey(cur) === k && el) {
        el.className = "d-preview " + (p.kind === "none" ? "none" : p.kind);
        el.innerHTML = previewInner(cur, p);
      }
    });
  }

  function renderDetail() {
    var item = ui.activeId != null ? findItem(ui.activeId) : null;
    var ae = document.activeElement;
    // 提案名を打ち込んでいる最中は作り直さない
    if (item && ae && ae.id === "suggestInput" && Number(ae.getAttribute("data-id")) === item.id) return;
    if (!item) {
      detailPanel.innerHTML = "<h3>プレビュー</h3><p class='d-note' style='margin-top:0;'>一覧で行を選ぶと、ファイルの中身と提案の根拠がここに表示されます。</p>";
      return;
    }
    var rows = (item.extracted || []).map(function (pair) {
      return "<dt>" + esc(pair[0]) + "</dt><dd>" + esc(pair[1]) + "</dd>";
    }).join("");
    var head =
      "<h3>プレビュー</h3>" +
      previewHtml(item) +
      '<div class="d-name">' + esc(item.name) + "</div>" +
      '<div class="d-meta">' + esc(item.folder) + " · " + esc(item.kind) + " · " + human(item.size) + " · " + esc(fmtWhen(item.detected)) + " に検出</div>";

    if (item.status === "analyzing") {
      detailPanel.innerHTML = head + "<p class='d-note'>" + (isCurrent(item)
        ? "解析中です。内容を読み取り、名前を考えています…"
        : "順番待ちです。解析は1件ずつ順に行います。") + "</p>";
      loadPreview(item);
      return;
    }

    if (item.status === "pending" || item.status === "failed") {
      detailPanel.innerHTML = head +
        "<h4>読み取った内容</h4>" +
        '<p class="d-note" style="margin-top:0;">' + esc(item.status === "pending" ? "まだ解析していません（「新しいファイルを自動で解析」がOFF）。" : item.note) + "</p>" +
        '<div class="d-actions"><button type="button" class="btn primary" id="dAnalyzeBtn">' + (item.status === "pending" ? "解析する" : "もう一度解析") + '</button><button type="button" class="btn" id="dSkipBtn">このまま残す</button></div>';
      loadPreview(item);
      $("dAnalyzeBtn").addEventListener("click", function () { call("analyze", { id: item.id }); });
      $("dSkipBtn").addEventListener("click", function () { skipItem(item); });
      return;
    }

    var hold = isHold(item);
    var confBlock = hold ? "" :
      '<h4>確度</h4><div class="confbar-row"><div class="conf-bar"><i class="' + confBarClass(item.conf) + '" style="width:' + item.conf + '%"></i></div><b>' + item.conf + "%</b></div>";
    var suggestBlock = hold
      ? '<h4>提案名</h4><p class="d-note" style="margin-top:0;">提案はありません。元の名前のまま残します。</p>'
      : '<h4>提案名（手直しできます）</h4><input class="suggest-input" id="suggestInput" data-id="' + item.id + '" value="' + esc(item.suggestion) + '" aria-label="提案名" spellcheck="false" />' +
        (item.edited ? '<p class="d-note">手直し済みです。命名ルールを変えても、この名前のまま使います。</p>' : "");
    var destBlock;
    if (hold) {
      destBlock = '<h4>振り分け先フォルダ</h4><p class="d-note" style="margin-top:0;">判定できないファイルは移動もしません。元のフォルダに残ります。</p>';
    } else if (!S.settings.autoSort) {
      destBlock = '<h4>振り分け先フォルダ</h4><p class="d-note" style="margin-top:0;">「フォルダへ自動整理」がOFFのため、移動は行いません（改名のみ）。</p>';
    } else {
      var opts = destOptions(item);
      var cur = item.dest ? key(item.dest) : "__none";
      destBlock = '<h4>振り分け先フォルダ（変更できます）</h4>' +
        '<select class="dest-select" id="destSelect" aria-label="振り分け先フォルダ">' +
        opts.map(function (o, i) {
          var sel = (o.value === "__none" ? cur === "__none" : key(o.value) === cur) ? " selected" : "";
          return '<option value="' + i + '"' + sel + ">" + esc(o.label) + "</option>";
        }).join("") + "</select>" +
        (item.dest
          ? '<p class="d-note">振り分けの理由：' + esc(item.destReason) + "</p><p class=\"d-note\">適用すると、改名と同時にこのフォルダへ移動します。</p>"
          : '<p class="d-note">' + esc(item.destReason || "どの整理ルールにも当てはまらないため、移動しません") + "。必要なら上の一覧から移動先を選べます。</p>");
    }
    var dupBlock = item.dupOf
      ? '<div class="d-dup"><b>重複しています</b><p>中身が「' + esc(baseName(item.dupOf)) + "」（" + esc(parentName(item.dupOf)) + "）とまったく同じです。こちらは要らなければ削除できます。</p>" +
        '<button type="button" class="btn danger small" id="dDupTrash">このファイルを削除（ごみ箱へ）</button></div>'
      : "";
    detailPanel.innerHTML = head + dupBlock +
      "<h4>読み取った内容</h4>" +
      (rows ? '<dl class="extracted">' + rows + "</dl>" : "") +
      '<p class="d-note">' + esc(item.note) + "</p>" +
      confBlock + suggestBlock + destBlock +
      '<div class="d-actions">' +
        (hold
          ? '<button type="button" class="btn" id="dSkipBtn">このまま残す</button>'
          : '<button type="button" class="btn primary" id="dApplyBtn">' + (dispDest(item) ? "改名して移動" : "改名") + '</button><button type="button" class="btn" id="dSkipBtn">スキップ</button>') +
        '<button type="button" class="btn" id="dReanalyzeBtn">もう一度解析</button>' +
      "</div>";
    loadPreview(item);

    var ds = $("destSelect");
    if (ds) {
      var opts2 = destOptions(item);
      ds.addEventListener("change", function () {
        var o = opts2[Number(ds.value)];
        if (o.value === "__pick") {
          call("pick_dest", { id: item.id }).then(function (label) {
            if (label) toast("振り分け先を「" + label + "」に変更しました。"); else renderDetail();
          });
        } else if (o.value === "__none") {
          call("set_dest", { id: item.id, dest: null }).then(function () { toast("このファイルは移動しない設定にしました。"); });
        } else {
          call("set_dest", { id: item.id, dest: o.value }).then(function () { toast("振り分け先を「" + o.label + "」に変更しました。"); });
        }
      });
    }
    var si = $("suggestInput");
    if (si) {
      si.addEventListener("input", function () {
        item.suggestion = si.value;
        var rowEl = queueList.querySelector('[data-id="' + item.id + '"]');
        if (rowEl) {
          var c = rowEl.querySelector(".col-new .cell-new");
          if (c) c.textContent = si.value;
          var m = rowEl.querySelector(".cell-new-m");
          if (m) m.textContent = "→ " + si.value;
        }
      });
      si.addEventListener("change", function () { call("set_suggestion", { id: item.id, text: si.value }); });
      si.addEventListener("keydown", function (e) { if (e.key === "Enter") si.blur(); });
    }
    var ap = $("dApplyBtn");
    if (ap) ap.addEventListener("click", function () {
      var si2 = $("suggestInput");
      var save = si2 ? call("set_suggestion", { id: item.id, text: si2.value }) : Promise.resolve();
      save.then(function () { applyItems([item.id]); });
    });
    var sk = $("dSkipBtn");
    if (sk) sk.addEventListener("click", function () { skipItem(item); });
    var dt = $("dDupTrash");
    if (dt) dt.addEventListener("click", function () { trashItems([item.id]); });
    var ra = $("dReanalyzeBtn");
    if (ra) ra.addEventListener("click", function () { call("analyze", { id: item.id }); });
  }

  function updateCounts() {
    var all = S.items.filter(function (q) { return q.status !== "analyzing"; });
    var scope = all.filter(inScope);
    var suggest = scope.filter(isReady).length;
    var checked = scope.filter(function (q) { return q.checked && isReady(q); });
    var move = checked.filter(function (q) { return !!dispDest(q); });
    var hold = scope.filter(function (q) { return q.status === "hold" || q.status === "failed"; }).length;
    $("sbSuggest").textContent = suggest;
    $("sbChecked").textContent = checked.length;
    $("sbMove").textContent = move.length;
    $("sbHold").textContent = hold;
    $("sbDone").textContent = S.doneToday;
    $("sbFree").textContent = S.freeSpace;
    $("applyLabel").textContent = checked.length > 0 ? "適用 · " + checked.length : "適用";
    $("applyBtn").disabled = checked.length === 0;
  }

  function applyItems(ids) {
    $("applyBtn").disabled = true;
    call("apply", { ids: ids }).then(function (r) {
      if (r.errors && r.errors.length) {
        toast(r.done + "件を改名しました。" + r.errors.length + "件は失敗しました：" + r.errors[0]);
      } else if (r.moved > 0) {
        toast(r.done + "件を改名し、うち" + r.moved + "件をフォルダへ移動しました。履歴からいつでも元に戻せます。");
      } else {
        toast(r.done + "件を改名しました。履歴からいつでも元に戻せます。");
      }
      if (ui.view === "history") loadHistory();
    });
  }

  function skipItem(item) {
    call("skip", { id: item.id }).then(function (name) {
      toast("「" + name + "」は元の名前のまま残しました。");
      if (ui.view === "history") loadHistory();
    });
  }

  /* ---------------- 整理ルール ---------------- */
  function loadRules() {
    loadProposals();
    return call("rules").then(function (r) { ui.rules = r; renderRules(); });
  }

  /* ---------------- ルールの提案 ---------------- */
  // 数えただけの提案をすぐ出し、そのあと LLM で似た種別をまとめたものに差し替える
  var propSeq = 0;
  function loadProposals() {
    var seq = ++propSeq;
    return call("rule_proposals").then(function (p) {
      if (seq !== propSeq) return;
      ui.proposals = p;
      ui.refining = p.filter(function (x) { return x.refinable; }).length > 0;
      renderProposals();
      if (!ui.refining) return;
      return call("refine_proposals").then(function (q) {
        if (seq !== propSeq) return;
        ui.proposals = q; ui.refining = false; renderProposals();
      }, function () { if (seq === propSeq) { ui.refining = false; renderProposals(); } });
    });
  }
  var PROP_OK = { "new": "ルールを追加", addType: "種別を足す", dest: "行き先を変える", disable: "無効にする" };
  function renderProposals() {
    var el = $("proposals"), ps = ui.proposals || [];
    el.hidden = !ps.length;
    if (!ps.length) { el.innerHTML = ""; return; }
    el.innerHTML =
      '<div class="prop-head">' + SPARKLE_MINI.replace("<svg", '<svg width="14" height="14"') + "ルールの提案（" + ps.length + "件）" +
        (ui.refining ? '<span class="prop-status">似た種別をまとめています…</span>' : "") + "</div>" +
      ps.map(function (p, i) {
        return '<div class="prop-card">' +
          '<div class="prop-title">' + esc(p.title) + "</div>" +
          '<div class="prop-why">' + esc(p.why) + "</div>" +
          (p.kind === "disable" ? "" : '<div class="prop-rule">' + esc(p.cond) + " → " + esc(p.destLabel) + (p.rule.note ? "（" + esc(p.rule.note) + "）" : "") + "</div>") +
          (p.examples.length ? '<div class="prop-ex">例: ' + esc(p.examples.join("、")) + "</div>" : "") +
          '<div class="prop-actions">' +
            '<button type="button" class="btn small primary" data-propok="' + i + '">' + PROP_OK[p.kind] + "</button>" +
            (p.kind === "disable" ? "" : '<button type="button" class="btn small" data-propedit="' + i + '">編集してから…</button>') +
            '<button type="button" class="link-btn" data-propno="' + i + '">今後出さない</button>' +
          "</div></div>";
      }).join("");
  }
  function ruleIndexById(id) {
    for (var i = 0; i < ui.rules.length; i++) if (ui.rules[i].rule.id === id) return i;
    return null;
  }
  $("proposals").addEventListener("click", function (e) {
    var b, p;
    if ((b = e.target.closest("[data-propok]"))) {
      p = ui.proposals[Number(b.getAttribute("data-propok"))];
      call("accept_proposal", { kind: p.kind, rule: p.rule, target: p.target }).then(function () {
        toast(p.kind === "disable" ? "ルールを無効にしました。" : p.kind === "new" ? "ルールを追加しました。" : "ルールを直しました。");
        loadRules();
      });
    } else if ((b = e.target.closest("[data-propedit]"))) {
      p = ui.proposals[Number(b.getAttribute("data-propedit"))];
      openRuleEditor(p.target ? ruleIndexById(p.target) : null, p.rule);
    } else if ((b = e.target.closest("[data-propno]"))) {
      p = ui.proposals[Number(b.getAttribute("data-propno"))];
      call("dismiss_proposal", { id: p.id }).then(function () { toast("この提案は今後出しません。"); loadProposals(); });
    }
  });
  function renderRules() {
    var el = $("ruleList");
    if (!ui.rules.length) { el.innerHTML = '<div class="empty-note">ルールがありません。「＋ ルールを追加」で作れます。</div>'; return; }
    el.innerHTML = ui.rules.map(function (r, i) {
      return '<div class="rule-row' + (r.on ? "" : " off") + '" data-ruleindex="' + i + '">' +
        '<label class="switch" title="ルールのON/OFF"><input type="checkbox" data-rule="' + i + '"' + (r.on ? " checked" : "") + ' /><span class="track"></span></label>' +
        '<span class="rule-cond">' + esc(r.cond) + '<span class="r-sub">' + esc(r.sub) + "</span></span>" +
        '<span class="rule-arrow">' + ARROW + "</span>" +
        '<span class="rule-dest">' + destIco() + esc(r.dest) + "</span>" +
        '<span class="rule-count">今月 ' + r.count + "件</span>" +
        '<span class="rule-tools">' +
          '<button type="button" data-ruleup="' + i + '" title="上へ"' + (i === 0 ? " disabled" : "") + ">↑</button>" +
          '<button type="button" data-ruledown="' + i + '" title="下へ"' + (i === ui.rules.length - 1 ? " disabled" : "") + ">↓</button>" +
          '<button type="button" data-ruleedit="' + i + '">編集</button>' +
        "</span>" +
      "</div>";
    }).join("");
  }

  // preset: 提案から開くときの中身（保存先は index のまま）
  function openRuleEditor(index, preset) {
    var r = preset || (index == null ? { types: [], org_kinds: [], keywords: [], filename: [], images_only: false, note: "", dest: "{documents}/", on: true } : ui.rules[index].rule);
    var base = "custom", sub = r.dest || "";
    ui.bases.forEach(function (b) { if (sub.indexOf(b[0]) === 0) { base = b[0]; sub = sub.slice(b[0].length).replace(/^[\/\\]+/, ""); } });
    var baseOpts = ui.bases.map(function (b) { return '<option value="' + esc(b[0]) + '"' + (base === b[0] ? " selected" : "") + ">" + esc(b[1]) + "</option>"; }).join("") +
      '<option value="custom"' + (base === "custom" ? " selected" : "") + ">その他の場所</option>";
    var kinds = ORG_KINDS.map(function (k) {
      return '<label><input type="checkbox" data-kind="' + esc(k) + '"' + (r.org_kinds.indexOf(k) >= 0 ? " checked" : "") + " />" + esc(k) + "</label>";
    }).join("");
    var o = $("overlay");
    o.innerHTML =
      '<div class="modal-back"><div class="modal" role="dialog" aria-label="整理ルールの編集">' +
        "<h3>" + (index == null ? "ルールを追加" : "ルールを編集") + "</h3>" +
        '<p class="pad-sub">条件はどれか1つに合えば一致します（「画像だけ」は追加の絞り込み）。</p>' +
        '<div class="field"><label>種別がこのどれか</label><input type="text" id="rTypes" value="' + esc(r.types.join("、")) + '" placeholder="例：請求書、納品書" /><div class="hint">読点（、）かカンマで区切ります。言い換え（例：保守契約書 → 契約書）も一致します。</div></div>' +
        '<div class="field"><label>発行元の種類</label><div class="kinds">' + kinds + "</div></div>" +
        '<div class="field"><label>キーワードを含む</label><input type="text" id="rKeywords" value="' + esc(r.keywords.join("、")) + '" placeholder="例：管理組合、修繕" /><div class="hint">題名・要約・発行元・本文の冒頭・ファイル名から探します。</div></div>' +
        '<div class="field"><label>ファイル名に含む</label><input type="text" id="rFilename" value="' + esc(r.filename.join("、")) + '" placeholder="例：スクリーンショット" /></div>' +
        '<div class="field"><label style="display:inline-flex; gap:6px; align-items:center;"><input type="checkbox" id="rImages"' + (r.images_only ? " checked" : "") + " />画像ファイルだけを対象にする</label></div>" +
        '<div class="field"><label>補足説明（一覧に表示）</label><input type="text" id="rNote" value="' + esc(r.note) + '" /></div>' +
        '<div class="field"><label>移動先</label><div class="dest-pick"><select id="rBase">' + baseOpts + '</select><input type="text" id="rSub" value="' + esc(sub) + '" placeholder="例：請求書/{year}" /><button type="button" class="btn small" id="rPick">選ぶ…</button></div>' +
          '<div class="hint">{year}（年）{month}（月）{type}（種別）{org}（発行元）を使うと、内容に合わせてフォルダを分けます。</div></div>' +
        '<div class="m-err" id="rErr"></div>' +
        '<div class="m-actions">' + (index == null ? "" : '<button type="button" class="btn danger left" id="rDelete">このルールを削除</button>') +
          '<button type="button" class="btn" id="rCancel">キャンセル</button><button type="button" class="btn primary" id="rSave">保存</button></div>' +
      "</div></div>";
    function list(id) { return $(id).value.split(/[、,，\n]+/).map(function (s) { return s.trim(); }).filter(Boolean); }
    function close() { o.innerHTML = ""; }
    $("rCancel").addEventListener("click", close);
    o.querySelector(".modal-back").addEventListener("mousedown", function (e) { if (e.target === e.currentTarget) close(); });
    $("rPick").addEventListener("click", function () {
      call("pick_folder").then(function (p) {
        if (!p) return;
        var matched = false;
        ui.bases.forEach(function (b) {
          if (!matched && key(p).indexOf(key(b[2])) === 0) {
            $("rBase").value = b[0];
            $("rSub").value = p.slice(b[2].length).replace(/^[\/\\]+/, "").replace(/\\/g, "/");
            matched = true;
          }
        });
        if (!matched) { $("rBase").value = "custom"; $("rSub").value = p; }
      });
    });
    var del = $("rDelete");
    if (del) del.addEventListener("click", function () {
      if (!del.dataset.armed) { del.dataset.armed = "1"; del.textContent = "もう一度押すと削除します"; return; }
      call("delete_rule", { index: index }).then(function () { close(); toast("ルールを削除しました。"); loadRules(); });
    });
    $("rSave").addEventListener("click", function () {
      var b = $("rBase").value, s = $("rSub").value.trim().replace(/\\/g, "/").replace(/\s*›\s*/g, "/").replace(/^\/+/, "");
      var dest = b === "custom" ? s : b + (s ? "/" + s : "");
      var rule = {
        id: r.id || "", on: r.on !== false,
        types: list("rTypes"), keywords: list("rKeywords"), filename: list("rFilename"),
        org_kinds: Array.prototype.map.call(o.querySelectorAll("[data-kind]:checked"), function (x) { return x.getAttribute("data-kind"); }),
        images_only: $("rImages").checked, note: $("rNote").value.trim(), dest: dest
      };
      Promise.resolve(invoke("save_rule", { index: index == null ? null : index, rule: rule })).then(function () {
        close();
        toast(index == null ? "ルールを追加しました。" : "ルールを保存しました。");
        loadRules();
      }).catch(function (e) { $("rErr").textContent = String(e); });
    });
  }

  /* ---------------- 履歴 ---------------- */
  function loadHistory() {
    return call("history").then(function (h) { ui.history = h; renderHistory(); });
  }
  function renderHistory() {
    if (!ui.history.length) { histList.innerHTML = '<div class="empty-note">まだ履歴はありません。</div>'; return; }
    histList.innerHTML = ui.history.map(function (h) {
      var tag = h.state === "done" ? '<span class="hist-tag done">改名済み</span>'
        : h.state === "skip" ? '<span class="hist-tag skip">スキップ</span>'
        : '<span class="hist-tag undone">元に戻し済み</span>';
      var names = h.state === "skip" || !h.newName
        ? '<span style="font-weight:600;color:var(--ink);">' + esc(h.oldName) + "</span>"
        : '<span class="old-name">' + esc(h.oldName) + "</span>" + ARROW + '<span class="new-name">' + esc(h.newName) + "</span>";
      var undoBtn = h.state === "done" ? '<button type="button" class="btn small" data-undo="' + h.id + '">元に戻す</button>' : "";
      var destChip = h.state === "done" && h.dest ? '<span class="hist-dest">' + esc(h.dest) + " へ移動</span>" : "";
      return '<div class="hist-row">' + tag +
        '<div class="hist-names">' + names + "</div>" + destChip +
        '<span class="hist-meta">' + esc(h.folder) + " · " + esc(fmtWhen(h.when)) + "</span>" + undoBtn +
      "</div>";
    }).join("");
  }

  /* ---------------- 設定 ---------------- */
  var logSummaryAt = 0;
  function refreshLogSummary() {
    if (Date.now() - logSummaryAt < 10000) return;
    logSummaryAt = Date.now();
    Promise.resolve(invoke("log_summary")).then(function (t) { $("logSummary").textContent = t || ""; }, function () {});
  }

  function renderSettings() {
    var s = S.settings;
    refreshLogSummary();
    document.querySelectorAll("[data-setting]").forEach(function (el) { el.checked = !!s[el.getAttribute("data-setting")]; });
    var sel = $("templateSel");
    sel.innerHTML = S.formats.map(function (f, i) { return '<option value="' + i + '"' + (i === s.nameFormat ? " selected" : "") + ">" + esc(f.label) + "</option>"; }).join("");
    $("templatePreview").textContent = (S.formats[s.nameFormat] || S.formats[0]).preview;
    if (document.activeElement !== $("thresholdRange")) {
      $("thresholdRange").value = s.threshold;
      $("thresholdVal").textContent = s.threshold;
    }
    $("engineSel").value = s.engine === "ollama" ? "ollama" : "builtin";
    $("builtinBox").hidden = s.engine === "ollama";
    $("ollamaBox").hidden = s.engine !== "ollama";
    renderModels();
    var models = RECOMMENDED_MODELS.map(function (m) { return { id: m.id, label: m.label }; });
    if (s.engine === "ollama") (S.engine.models || []).forEach(function (m) {
      if (!models.some(function (x) { return x.id === m || x.id + ":latest" === m; })) models.push({ id: m, label: m });
    });
    if (!models.some(function (x) { return x.id === s.model; })) models.push({ id: s.model, label: s.model });
    var installed = function (id) {
      return (S.engine.models || []).some(function (m) { return m === id || m === id + ":latest"; });
    };
    $("modelSel").innerHTML = models.map(function (m) {
      var note = S.engine.ok && !installed(m.id) ? "（未導入）" : "";
      return '<option value="' + esc(m.id) + '"' + (m.id === s.model ? " selected" : "") + ">" + esc(m.label + note) + "</option>";
    }).join("");
    $("ocrSel").value = s.ocrLang;
    $("aboutLine").textContent = "Refile Factory " + S.version + " · 設定と履歴はこのPCの中（%LOCALAPPDATA%\\autoname）に保存されます。";
  }
  function setSetting(patch, msg) {
    return call("set_settings", { patch: patch }).then(function () { if (msg) toast(msg); });
  }

  /* ---------------- 画面の切り替え ---------------- */
  function viewLabel(v) {
    return v === "queue" ? (ui.folderFilter === "all" ? "整理対象" : "整理対象 · " + folderLabel())
      : v === "search" ? "全文検索" : v === "rules" ? "整理ルール" : v === "history" ? "履歴・元に戻す" : "設定";
  }
  function showView(v) {
    ui.view = v;
    document.querySelectorAll(".nav button").forEach(function (b) {
      var bv = b.getAttribute("data-view");
      b.classList.toggle("active", bv === v && (v !== "queue" || ui.folderFilter === "all"));
    });
    ["queue", "search", "rules", "history", "settings"].forEach(function (name) { $("view-" + name).hidden = name !== v; });
    var title = "Refile Factory — " + viewLabel(v);
    document.title = title;
    if (T) invoke("set_title", { title: title });
    if (v === "rules") loadRules();
    if (v === "history") loadHistory();
    if (v === "search") ftEnter();
    if (S) renderFolders();
  }

  function renderAll() {
    if (!S) return;
    renderFolders();
    renderEngine();
    var p = S.settings.paused;
    $("watchState").textContent = p ? "一時停止中" : "監視中";
    $("liveDot").classList.toggle("paused", p);
    $("pauseBtn").textContent = p ? "再開" : "一時停止";
    $("navRuleCount").textContent = S.rulesOn;
    renderQueue();
    renderSettings();
  }

  var refreshTimer = null;
  function refresh() {
    clearTimeout(refreshTimer);
    refreshTimer = setTimeout(function () {
      Promise.resolve(invoke("get_state")).then(function (s) { S = s; renderAll(); });
    }, 60);
  }

  /* ---------------- 操作 ---------------- */
  document.querySelectorAll(".nav button").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var v = btn.getAttribute("data-view");
      if (v === "queue") { ui.folderFilter = "all"; ui.activeId = null; }
      showView(v);
      if (v === "queue") renderQueue();
    });
  });

  document.querySelectorAll(".chip").forEach(function (chip) {
    chip.addEventListener("click", function () {
      ui.filter = chip.getAttribute("data-filter");
      document.querySelectorAll(".chip").forEach(function (c) { c.classList.toggle("active", c === chip); });
      ui.activeId = null;
      renderQueue();
    });
  });

  $("searchInput").addEventListener("input", function (e) { ui.search = e.target.value; ui.activeId = null; renderQueue(); });

  queueList.addEventListener("click", function (e) {
    var row = e.target.closest(".filerow");
    if (!row) return;
    var id = Number(row.getAttribute("data-id"));
    var chk = e.target.closest("[data-check]");
    if (chk) {
      var it = findItem(id);
      if (it) it.checked = chk.checked;
      ui.activeId = id;
      renderQueue();
      call("set_checked", { id: id, checked: chk.checked });
      return;
    }
    // ダブルクリック: 行はクリックのたびに描き直すので、dblclick ではなく間隔で判定する
    if (!e.target.closest("input, select, button")) {
      var now = Date.now();
      if (lastClick.id === id && now - lastClick.at < 450) {
        lastClick = { id: null, at: 0 };
        openItem(id);
        return;
      }
      lastClick = { id: id, at: now };
    }
    ui.activeId = id;
    renderQueue();
    var item = findItem(id);
    if (item && item.fresh && item.status !== "analyzing") call("mark_seen", { id: id });
  });
  var lastClick = { id: null, at: 0 };

  $("applyBtn").addEventListener("click", function () {
    var ids = S.items.filter(function (q) { return q.checked && isReady(q) && inScope(q); }).map(function (q) { return q.id; });
    if (ids.length) applyItems(ids);
  });

  $("trashBtn").addEventListener("click", function () {
    var ids = S.items.filter(function (q) { return q.checked && inScope(q); }).map(function (q) { return q.id; });
    if (!ids.length) { toast("削除するファイルにチェックを入れてください。"); return; }
    trashItems(ids);
  });

  $("reanalyzeBtn").addEventListener("click", function () {
    // 手直ししたもの（名前・移動先）は残す。1件ずつなら詳細の「もう一度解析」で
    var vis = visibleItems().filter(function (q) { return q.status !== "analyzing"; });
    // 重複（中身が同じものが別にある）は解析しない
    vis = vis.filter(function (q) { return !q.dupOf; });
    var ids = vis.filter(function (q) { return !q.edited && !q.destManual; }).map(function (q) { return q.id; });
    var kept = vis.length - ids.length;
    if (!ids.length) { toast(kept ? "手直ししたものだけなので、解析し直しませんでした。" : "解析し直すファイルがありません。"); return; }
    call("reanalyze", { ids: ids }).then(function (n) {
      toast(n + " 件を解析し直しています。" + (kept ? "手直しした " + kept + " 件はそのままです。" : ""));
    });
  });

  $("clearBtn").addEventListener("click", function () {
    call("clear_checks").then(function () { toast("すべてのチェックを外しました。提案そのものは残っています。"); });
  });

  $("pauseBtn").addEventListener("click", function () {
    var p = !S.settings.paused;
    setSetting({ paused: p }, p ? "監視を一時停止しました。" : "監視を再開しました。");
  });

  folderList.addEventListener("click", function (e) {
    if (e.target.closest(".switch")) return;
    var rowBtn = e.target.closest("[data-folderfilter]");
    if (!rowBtn) return;
    ui.folderFilter = rowBtn.getAttribute("data-folderfilter");
    ui.activeId = null;
    showView("queue");
    renderQueue();
  });

  folderList.addEventListener("change", function (e) {
    var input = e.target.closest("[data-folder]");
    if (!input) return;
    var i = Number(input.getAttribute("data-folder"));
    var folders = S.settings.folders.map(function (f, j) { return j === i ? Object.assign({}, f, { on: input.checked }) : f; });
    setSetting({ folders: folders }, "「" + folders[i].name + "」の監視を" + (input.checked ? "開始" : "停止") + "しました。");
  });

  // 一覧の行: ダブルクリックで既定のアプリで開く（実行ファイルは場所の表示だけ）
  function openItem(id) {
    call("open_file", { id: id }).then(function (revealed) {
      if (revealed) toast("実行ファイルは開かず、エクスプローラーで場所を表示しました。");
    }, function () {});
  }

  // ごみ箱へ送る（確かめてから）。ids: 一覧の id
  function trashItems(ids) {
    var items = ids.map(findItem).filter(Boolean);
    if (!items.length) return;
    var names = items.slice(0, 5).map(function (q) { return "<li>" + esc(q.name) + "</li>"; }).join("") +
      (items.length > 5 ? "<li>ほか " + (items.length - 5) + " 件</li>" : "");
    var o = $("overlay");
    o.innerHTML =
      '<div class="modal-back"><div class="modal small" role="dialog" aria-label="ごみ箱へ送る">' +
        "<h3>" + (items.length === 1 ? "このファイルを削除しますか？" : items.length + " 件のファイルを削除しますか？") + "</h3>" +
        '<ul class="m-files">' + names + "</ul>" +
        '<p class="pad-sub">ごみ箱へ送ります。ごみ箱から元に戻せます（ごみ箱に入らない大きさのものは、Windows が完全に削除してよいか聞きます）。</p>' +
        '<div class="m-actions"><button type="button" class="btn" id="tCancel">キャンセル</button><button type="button" class="btn danger" id="tOk">ごみ箱へ送る</button></div>' +
      "</div></div>";
    function close() { o.innerHTML = ""; document.removeEventListener("keydown", onKey, true); }
    function onKey(e) { if (e.key === "Escape") close(); }
    document.addEventListener("keydown", onKey, true);
    $("tCancel").addEventListener("click", close);
    o.querySelector(".modal-back").addEventListener("mousedown", function (e) { if (e.target === e.currentTarget) close(); });
    $("tOk").focus();
    $("tOk").addEventListener("click", function () {
      close();
      call("trash_files", { ids: items.map(function (q) { return q.id; }) }).then(function (r) {
        var msg = r.done ? r.done + " 件をごみ箱へ送りました。" : "";
        if (r.failed.length) msg += (msg ? " " : "") + "送れなかったもの: " + r.failed.slice(0, 3).join("、") + (r.failed.length > 3 ? " ほか" : "");
        toast(msg || "削除しませんでした。");
      }, function () {});
    });
  }

  // 一覧の行の右クリック: 開く・プログラムから開く・場所を表示・削除
  queueList.addEventListener("contextmenu", function (e) {
    var row = e.target.closest(".filerow");
    if (!row || e.target.closest("input")) return;
    e.preventDefault();
    var id = Number(row.getAttribute("data-id"));
    if (ui.activeId !== id) { ui.activeId = id; renderQueue(); }
    var o = $("overlay");
    var x = Math.min(e.clientX, window.innerWidth - 240), y = Math.min(e.clientY, window.innerHeight - 150);
    o.innerHTML = '<div class="ctx" style="left:' + x + "px; top:" + y + 'px;">' +
      '<button type="button" id="ctxFileOpen"><b>開く</b></button>' +
      '<button type="button" id="ctxFileWith">プログラムから開く…</button>' +
      '<button type="button" id="ctxFileReveal">エクスプローラーで場所を表示</button>' +
      '<div class="ctx-sep"></div>' +
      '<button type="button" class="danger" id="ctxFileTrash">削除（ごみ箱へ）</button></div>';
    function close() { o.innerHTML = ""; document.removeEventListener("mousedown", outside, true); }
    function outside(ev) { if (!ev.target.closest(".ctx")) close(); }
    setTimeout(function () { document.addEventListener("mousedown", outside, true); }, 0);
    $("ctxFileOpen").addEventListener("click", function () { close(); openItem(id); });
    $("ctxFileWith").addEventListener("click", function () { close(); call("open_file_with", { id: id }).catch(function () {}); });
    $("ctxFileReveal").addEventListener("click", function () { close(); call("reveal_file", { id: id }).catch(function () {}); });
    $("ctxFileTrash").addEventListener("click", function () { close(); trashItems([id]); });
  });

  /* ---------------- 全文検索 ---------------- */
  var ft = { q: "", hits: [], active: null, timer: null, poll: null, seq: 0, prog: null, lastClick: { path: null, at: 0 } };

  function ftStatusText(p, n, more) {
    var s = "";
    if (p && p.busy) s = "ファイルを読み取り中… " + p.done.toLocaleString() + " / " + p.total.toLocaleString() + " 件";
    else if (p && p.total) s = p.total.toLocaleString() + " 件のファイルから探します";
    if (ft.q.trim()) s = (more ? "上位 " + n + " 件" : n + " 件") + "見つかりました" + (s ? " · " + s : "");
    return s;
  }

  function ftRun() {
    var q = ft.q;
    var my = ++ft.seq;
    if (!q.trim()) {
      ft.hits = []; ft.active = null;
      ftRender(false);
      call("fulltext_status").then(function (p) { if (my === ft.seq) { ft.prog = p; $("ftStatus").textContent = ftStatusText(p, 0, false); } }, function () {});
      return;
    }
    Promise.resolve(invoke("fulltext_search", { query: q })).then(function (r) {
      if (my !== ft.seq) return;
      ft.prog = r.progress;
      ft.hits = r.hits;
      if (!ft.hits.some(function (h) { return h.path === ft.active; })) ft.active = null;
      ftRender(r.more);
    }, function (e) { toast(String(e)); });
  }

  function ftRender(more) {
    $("ftHint").hidden = !!ft.q.trim();
    $("ftStatus").textContent = ftStatusText(ft.prog, ft.hits.length, more);
    var list = $("ftList");
    if (ft.q.trim() && !ft.hits.length) {
      list.innerHTML = '<p class="ft-empty">見つかりませんでした。' + (ft.prog && ft.prog.busy ? "まだ読み取っていないファイルもあります。" : "") + "</p>";
      return;
    }
    list.innerHTML = ft.hits.map(function (h) {
      var snip = (h.snippet || []).map(function (p) { return p.hit ? "<mark>" + esc(p.t) + "</mark>" : esc(p.t); }).join("");
      return '<div class="ft-row' + (h.path === ft.active ? " active" : "") + '" role="listitem" data-path="' + esc(h.path) + '" title="' + esc(h.path) + '">' +
        '<div class="ft-top"><b class="ft-name">' + esc(h.name) + "</b>" +
          '<span class="ft-place">' + esc(h.place) + "</span>" +
          '<span class="ft-meta">' + (h.count ? h.count + (h.count >= 99 ? "+" : "") + " か所 · " : "") + fmtWhen(h.mtime) + " · " + human(h.size) + "</span></div>" +
        (snip ? '<div class="ft-snip">' + snip + "</div>" : "") +
      "</div>";
    }).join("");
  }

  function ftEnter() {
    ftRun();
    clearInterval(ft.poll);
    // 読み取り中は、進み具合と結果をときどき新しくする
    ft.poll = setInterval(function () {
      if (ui.view !== "search") { clearInterval(ft.poll); return; }
      if (ft.prog && !ft.prog.busy && ft.q.trim()) return;
      ftRun();
    }, 3000);
    setTimeout(function () { $("ftInput").focus(); }, 0);
  }

  $("ftInput").addEventListener("input", function (e) {
    ft.q = e.target.value;
    clearTimeout(ft.timer);
    ft.timer = setTimeout(ftRun, 250);
  });

  function ftOpen(path) {
    call("open_path", { path: path }).then(function (revealed) {
      if (revealed) toast("実行ファイルは開かず、エクスプローラーで場所を表示しました。");
    }, function () {});
  }
  function ftSelect(path) {
    ft.active = path;
    $("ftList").querySelectorAll(".ft-row").forEach(function (r) { r.classList.toggle("active", r.getAttribute("data-path") === path); });
  }

  $("ftList").addEventListener("click", function (e) {
    var row = e.target.closest(".ft-row");
    if (!row) return;
    var path = row.getAttribute("data-path");
    var now = Date.now();
    if (ft.lastClick.path === path && now - ft.lastClick.at < 450) {
      ft.lastClick = { path: null, at: 0 };
      ftOpen(path);
      return;
    }
    ft.lastClick = { path: path, at: now };
    ftSelect(path);
  });

  $("ftList").addEventListener("contextmenu", function (e) {
    var row = e.target.closest(".ft-row");
    if (!row) return;
    e.preventDefault();
    var path = row.getAttribute("data-path");
    ftSelect(path);
    var o = $("overlay");
    var x = Math.min(e.clientX, window.innerWidth - 240), y = Math.min(e.clientY, window.innerHeight - 120);
    o.innerHTML = '<div class="ctx" style="left:' + x + "px; top:" + y + 'px;">' +
      '<button type="button" id="ctxFtOpen"><b>開く</b></button>' +
      '<button type="button" id="ctxFtWith">プログラムから開く…</button>' +
      '<button type="button" id="ctxFtReveal">エクスプローラーで場所を表示</button></div>';
    function close() { o.innerHTML = ""; document.removeEventListener("mousedown", outside, true); }
    function outside(ev) { if (!ev.target.closest(".ctx")) close(); }
    setTimeout(function () { document.addEventListener("mousedown", outside, true); }, 0);
    $("ctxFtOpen").addEventListener("click", function () { close(); ftOpen(path); });
    $("ctxFtWith").addEventListener("click", function () { close(); call("open_path_with", { path: path }).catch(function () {}); });
    $("ctxFtReveal").addEventListener("click", function () { close(); call("reveal_path", { path: path }).catch(function () {}); });
  });

  // 整理先の右クリック: エクスプローラーで開く（まだ無いフォルダは、ある所まで）
  $("destList").addEventListener("contextmenu", function (e) {
    var row = e.target.closest("[data-destlabel]");
    if (!row) return;
    e.preventDefault();
    var p = ui.destPaths && ui.destPaths[row.getAttribute("data-destlabel")];
    if (!p) return;
    var o = $("overlay");
    o.innerHTML = '<div class="ctx" style="left:' + e.clientX + "px; top:" + e.clientY + 'px;">' +
      '<button type="button" id="ctxOpen">エクスプローラーで開く</button></div>';
    function close() { o.innerHTML = ""; document.removeEventListener("mousedown", outside, true); }
    function outside(ev) { if (!ev.target.closest(".ctx")) close(); }
    setTimeout(function () { document.addEventListener("mousedown", outside, true); }, 0);
    $("ctxOpen").addEventListener("click", function () { close(); call("open_folder", { path: p }); });
  });

  // 監視フォルダの右クリックメニュー
  folderList.addEventListener("contextmenu", function (e) {
    var rowBtn = e.target.closest("[data-index]");
    if (!rowBtn) return;
    e.preventDefault();
    var i = Number(rowBtn.getAttribute("data-index"));
    var o = $("overlay");
    o.innerHTML = '<div class="ctx" style="left:' + e.clientX + "px; top:" + e.clientY + 'px;">' +
      '<button type="button" id="ctxOpen">エクスプローラーで開く</button>' +
      '<button type="button" id="ctxScan">いまあるファイルを整理対象に加える</button>' +
      '<button type="button" class="danger" id="ctxRemove">監視フォルダから外す</button></div>';
    function close() { o.innerHTML = ""; document.removeEventListener("mousedown", outside, true); }
    function outside(ev) { if (!ev.target.closest(".ctx")) close(); }
    setTimeout(function () { document.addEventListener("mousedown", outside, true); }, 0);
    $("ctxOpen").addEventListener("click", function () {
      close();
      call("open_folder", { path: S.settings.folders[i].path });
    });
    $("ctxScan").addEventListener("click", function () {
      close();
      call("scan_folder", { index: i }).then(function (n) { toast(n > 0 ? n + "件を整理対象に加えました。順に解析します。" : "新しく加えるファイルはありませんでした。"); });
    });
    $("ctxRemove").addEventListener("click", function () {
      close();
      call("remove_folder", { index: i }).then(function (done) { if (done) toast("監視フォルダから外しました。"); });
    });
  });

  $("addFolderBtn").addEventListener("click", function () {
    call("add_folder").then(function (msg) { if (msg) toast(msg); });
  });

  $("destSettingsBtn").addEventListener("click", function () {
    showView("settings");
    var card = $("autoSortCard");
    card.scrollIntoView({ behavior: "smooth", block: "nearest" });
    setTimeout(function () {
      card.classList.remove("highlight");
      void card.offsetWidth;
      card.classList.add("highlight");
      card.focus({ preventScroll: true });
      setTimeout(function () { card.classList.remove("highlight"); }, 1900);
    }, 80);
  });
  $("openRulesBtn").addEventListener("click", function () { showView("rules"); });

  histList.addEventListener("click", function (e) {
    var btn = e.target.closest("[data-undo]");
    if (!btn) return;
    btn.disabled = true;
    call("undo", { id: Number(btn.getAttribute("data-undo")) }).then(function (name) {
      toast("「" + name + "」を元の名前と場所に戻しました。整理対象に戻っています。");
      loadHistory();
    }, function () { btn.disabled = false; });
  });

  $("ruleList").addEventListener("change", function (e) {
    var input = e.target.closest("[data-rule]");
    if (!input) return;
    var i = Number(input.getAttribute("data-rule"));
    call("set_rule_on", { index: i, on: input.checked }).then(function () {
      toast("ルール「" + ui.rules[i].cond + "」を" + (input.checked ? "有効" : "無効") + "にしました。");
      loadRules();
    });
  });
  $("ruleList").addEventListener("click", function (e) {
    var b;
    if ((b = e.target.closest("[data-ruleup]"))) call("move_rule", { index: Number(b.getAttribute("data-ruleup")), up: true }).then(loadRules);
    else if ((b = e.target.closest("[data-ruledown]"))) call("move_rule", { index: Number(b.getAttribute("data-ruledown")), up: false }).then(loadRules);
    else if ((b = e.target.closest("[data-ruleedit]"))) openRuleEditor(Number(b.getAttribute("data-ruleedit")));
  });
  $("ruleList").addEventListener("dblclick", function (e) {
    if (e.target.closest(".switch") || e.target.closest(".rule-tools")) return;
    var row = e.target.closest("[data-ruleindex]");
    if (row) openRuleEditor(Number(row.getAttribute("data-ruleindex")));
  });
  $("addRuleBtn").addEventListener("click", function () { openRuleEditor(null); });

  // 設定のトグル（data-setting="項目名"）
  var SETTING_MSG = {
    datePrefix: ["日付プレフィックスをONにしました。提案名に日付が付きます。", "日付プレフィックスをOFFにしました。提案名から日付が外れます。"],
    autoSort: ["フォルダへ自動整理をONにしました。適用時に改名と同時に移動します。", "フォルダへ自動整理をOFFにしました。改名のみ行います。"],
    resident: ["Windows起動時に常駐します。", "Windows起動時には起動しません。"],
    autoAnalyze: ["新しいファイルを自動で解析します。", "新しいファイルは解析待ちとして並べます（詳細から解析できます）。"],
    analysisLog: ["解析ログを残します（この PC の中だけ）。", "解析ログを残しません（これまでのログはそのまま残ります）。"]
  };
  $("openLogsBtn").addEventListener("click", function () { call("open_logs"); });
  document.querySelectorAll("[data-setting]").forEach(function (el) {
    el.addEventListener("change", function () {
      var k = el.getAttribute("data-setting"), patch = {};
      patch[k] = el.checked;
      var m = SETTING_MSG[k];
      setSetting(patch, m ? m[el.checked ? 0 : 1] : null);
    });
  });
  $("templateSel").addEventListener("change", function (e) { setSetting({ nameFormat: Number(e.target.value) }, "命名の形式を変えました。提案名を作り直しました（手直し済みのものはそのまま）。"); });
  $("thresholdRange").addEventListener("input", function (e) { $("thresholdVal").textContent = e.target.value; });
  $("thresholdRange").addEventListener("change", function (e) { setSetting({ threshold: Number(e.target.value) }, "確度 " + e.target.value + "% 以上に自動でチェックを付け直しました。"); });
  $("modelSel").addEventListener("change", function (e) { setSetting({ model: e.target.value }, "モデルを切り替えました。次の解析から使います。"); });
  $("ocrSel").addEventListener("change", function (e) { setSetting({ ocrLang: e.target.value }); });
  $("engineSel").addEventListener("change", function (e) {
    setSetting({ engine: e.target.value }, e.target.value === "ollama" ? "Ollama を使います。" : "内蔵エンジンを使います。");
  });
  $("modelList").addEventListener("click", onModelClick);
  $("setupBtn").addEventListener("click", onModelClick);
  $("setupMore").addEventListener("click", function () {
    if (anyDownloading()) { call("cancel_download"); return; }
    showView("settings");
    var card = $("engineSel").closest(".set-card");
    if (card) card.scrollIntoView({ behavior: "smooth", block: "start" });
  });
  $("testConnBtn").addEventListener("click", function () {
    var r = $("testConnResult");
    r.className = "conn-result";
    r.textContent = S && S.settings.engine !== "ollama" ? "起動を確かめています…（初回は少しかかります）" : "接続中…";
    call("test_engine").then(function (st) {
      if (st.ok && st.modelInstalled) {
        r.className = "conn-result ok";
        r.textContent = (st.kind === "builtin" ? "動作OK" + (st.device ? "（" + st.device + "）" : "") : "接続OK（応答 " + (st.latencyMs / 1000).toFixed(2) + "秒）") + (st.vision ? "・画像も読めます" : "");
      } else {
        r.className = "conn-result bad";
        r.textContent = st.message;
      }
    });
  });

  listen("changed", refresh);
  listen("navigate", function (e) {
    var v = e.payload || "queue";
    if (v === "queue") { ui.folderFilter = "all"; }
    showView(v);
    if (S) renderQueue();
  });

  /* ---------------- 幅の変更（左右のペイン・一覧の列）。この PC の画面に覚えておく ---------------- */
  var LAYOUT_KEY = "autoname.layout";
  var layout = {};
  try { layout = JSON.parse(localStorage.getItem(LAYOUT_KEY) || "{}") || {}; } catch (e) { layout = {}; }
  // 列: 0 チェック / 1 名前 / 2 読み取り内容 / 3 提案名（残りの幅を使う）/ 4 振り分け先 / 5 確度 / 6 サイズ / 7 種類
  var COL_MIN = [30, 100, 80, 100, 80, 44, 48, 50];
  function colsTemplate(c) {
    return c.map(function (w, i) { return i === 3 ? "minmax(" + COL_MIN[3] + "px, 1fr)" : Math.round(w) + "px"; }).join(" ");
  }
  // 覚えた列幅が一覧の幅に収まらないとき（ペインを広げた・ウィンドウを狭めた）は、各列を最小幅まで比例して縮めて表示する
  function fitCols(c) {
    var lw = document.querySelector(".listwrap");
    var avail = (lw ? lw.clientWidth : 0) - 16 - 7 * 8 - COL_MIN[3];
    var fixed = 0, slack = 0;
    c.forEach(function (w, i) { if (i !== 3) { fixed += w; slack += Math.max(0, w - COL_MIN[i]); } });
    if (avail <= 0 || fixed <= avail || slack <= 0) return c;
    var k = Math.min(1, (fixed - avail) / slack);
    return c.map(function (w, i) { return i === 3 ? w : w - Math.max(0, w - COL_MIN[i]) * k; });
  }
  function applyLayout() {
    var st = document.documentElement.style;
    if (layout.side) st.setProperty("--side-w", layout.side + "px"); else st.removeProperty("--side-w");
    if (layout.detail) st.setProperty("--detail-w", layout.detail + "px"); else st.removeProperty("--detail-w");
    if (layout.cols && layout.cols.length === 8) st.setProperty("--cols", colsTemplate(fitCols(layout.cols))); else st.removeProperty("--cols");
  }
  window.addEventListener("resize", applyLayout);
  function saveLayout() {
    try { localStorage.setItem(LAYOUT_KEY, JSON.stringify(layout)); } catch (e) { /* 保存できなくても使える */ }
  }
  function clamp(v, lo, hi) { return Math.max(lo, Math.min(hi, v)); }

  // ドラッグの共通処理。onMove(dx) で幅を変え、離したら保存
  function startDrag(e, handle, onMove) {
    if (e.button !== 0) return;
    e.preventDefault();
    var x0 = e.clientX;
    handle.classList.add("drag");
    document.body.classList.add("resizing");
    function move(ev) { onMove(ev.clientX - x0); applyLayout(); }
    function up() {
      handle.classList.remove("drag");
      document.body.classList.remove("resizing");
      document.removeEventListener("pointermove", move);
      document.removeEventListener("pointerup", up);
      saveLayout();
    }
    document.addEventListener("pointermove", move);
    document.addEventListener("pointerup", up);
  }

  document.querySelectorAll(".splitter").forEach(function (h) {
    var which = h.getAttribute("data-split");
    h.addEventListener("pointerdown", function (e) {
      if (which === "side") {
        var w0 = document.querySelector(".sidebar").getBoundingClientRect().width;
        startDrag(e, h, function (dx) { layout.side = Math.round(clamp(w0 + dx, 160, 420)); });
      } else {
        var d0 = detailPanel.getBoundingClientRect().width;
        startDrag(e, h, function (dx) { layout.detail = Math.round(clamp(d0 - dx, 220, Math.max(240, Math.min(720, window.innerWidth * 0.55)))); });
      }
    });
    h.addEventListener("dblclick", function () { delete layout[which]; applyLayout(); saveLayout(); });
  });

  document.querySelectorAll(".col-grip").forEach(function (g) {
    var n = Number(g.getAttribute("data-col"));
    g.addEventListener("pointerdown", function (e) {
      // いまの見た目の幅をそのまま px にしてから、この列だけ変える。提案名の列が残りを使う
      var spans = document.querySelectorAll(".filehead > span");
      var c0 = Array.prototype.map.call(spans, function (s) { return s.getBoundingClientRect().width; });
      if (c0.length !== 8) return;
      var room = c0[3] - COL_MIN[3]; // 提案名の列から借りられる幅
      startDrag(e, g, function (dx) {
        var c = c0.slice();
        c[n] = clamp(c0[n] + dx, COL_MIN[n], c0[n] + room);
        layout.cols = c;
      });
    });
    g.addEventListener("click", function (e) { e.stopPropagation(); });
    g.addEventListener("dblclick", function (e) { e.stopPropagation(); delete layout.cols; applyLayout(); saveLayout(); });
  });
  applyLayout();

  call("known_bases").then(function (b) { ui.bases = b || []; });
  Promise.resolve(invoke("get_state")).then(function (s) { S = s; showView("queue"); renderAll(); });
})();
