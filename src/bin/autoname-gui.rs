// リリースビルドではコンソールウィンドウを出さない
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};

use autoname::llm::{self, Namer};
use autoname::naming::{Confidence, DateStyle};
use autoname::plan::{self, PlanOpts, Planned, Status};
use autoname::rules::{self, RuleSet};
use autoname::{extract, history};

// ------------------------------------------------------------------ 状態

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum BackendSel {
    Ollama,
    Claude,
    Candle,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Settings {
    /// 命名テンプレート。変数: {date} {title} {type} {org} {place} {orig}
    template: String,
    /// 監視フォルダに新しいファイルが入ったら自動で解析する
    watch_auto_analyze: bool,
    backend: BackendSel,
    claude_model: String,
    ollama_url: String,
    ollama_model: String,
    candle_model: String,
    use_vision: bool,
    vision_model: String,
    /// 0 = 無制限
    limit: usize,
    max_chars: usize,
    /// 整理ルールでフォルダへ振り分ける
    sort_enabled: bool,
    /// 移動先フォルダが無ければ作る
    sort_auto_create: bool,
    /// この確度(%)以上の提案に自動でチェックを付ける
    threshold: u8,
    /// 日付を 20261125 の形にする（既定は 2026-11-25）
    compact_date: bool,
}

fn settings_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("autoname").join("gui-settings.json")
}

impl Settings {
    fn load() -> Self {
        std::fs::read_to_string(settings_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn save(&self) {
        let p = settings_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, s);
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            template: autoname::naming::DEFAULT_TEMPLATE.into(),
            watch_auto_analyze: true,
            backend: BackendSel::Ollama,
            claude_model: "claude-opus-5-5".into(),
            ollama_url: "http://localhost:11434".into(),
            ollama_model: "qwen3.5:4b".into(),
            candle_model: "3b".into(),
            use_vision: true,
            vision_model: "qwen3.5:4b".into(),
            limit: 0,
            max_chars: 600,
            sort_enabled: true,
            sort_auto_create: true,
            threshold: 70,
            compact_date: false,
        }
    }
}

enum RowState {
    Pending,
    Working,
    Ready { via: &'static str, numbered: bool },
    Same,
    /// 読めない・確度が低いので元の名前のまま保持
    Hold(String),
    Skipped(String),
    Failed(String),
    Renamed,
}

struct Row {
    src: PathBuf,
    orig_name: String,
    ext: String,
    /// 新しい名前（拡張子なし）。表で編集できる
    stem: String,
    /// モデルが提案した名前（手直しの検出用）
    suggested: String,
    /// 本文の冒頭（手直しを学習するときの手がかり）
    snippet: String,
    /// 移動先フォルダ（仕分けしない場合は元のフォルダ）
    dir: PathBuf,
    /// 移動先の表示用（例: 書類 › 請求書 › 2026）。移動しないなら空
    dir_label: String,
    /// 振り分けに使った整理ルール
    rule: Option<String>,
    score: u8,
    confidence: Confidence,
    reasons: Vec<String>,
    selected: bool,
    state: RowState,
}

enum Msg {
    Log(String),
    Started(usize),
    Result(usize, Status),
    Progress(usize, usize),
    Done,
    Fatal(String),
    OllamaStatus(String),
    ClaudeStatus(String),
}

struct App {
    ctx: egui::Context,
    settings: Settings,
    rows: Vec<Row>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    running: bool,
    cancel: Arc<AtomicBool>,
    progress: (usize, usize),
    log: Vec<String>,
    show_log: bool,
    verbose: bool,
    confirm_apply: bool,
    ollama_status: String,
    /// 学習済み（手直しを記録した）件数
    learned: usize,
    // --- Claude API ---
    /// 入力中のAPIキー（保存したら即クリアする。ログ・設定には出さない）
    key_input: String,
    key_desc: String,
    claude_status: String,
    // --- フォルダ監視 ---
    watch_dir: Option<PathBuf>,
    watch_known: HashSet<String>,
    /// 前回の確認時のサイズ（コピー/ダウンロード中のファイルを避けるため、サイズが安定してから追加する）
    watch_pending: HashMap<String, u64>,
    last_poll: Instant,
}

const TEMPLATE_PRESETS: &[(&str, &str)] = &[
    ("既定: 日付_会社_場所_題名", autoname::naming::DEFAULT_TEMPLATE),
    ("題名のみ", "{title}"),
    ("日付_題名", "{date}_{title}"),
    ("日付_種類_題名", "{date}_{type}_{title}"),
    ("日付_会社_種類_題名", "{date}_{org}_{type}_{title}"),
    ("元の名前_題名", "{orig}_{title}"),
];

const TEMP_EXTS: &[&str] = &["crdownload", "part", "tmp", "download", "partial", "opdownload"];

fn list_files(dir: &std::path::Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect())
        .unwrap_or_default()
}

fn key(p: &std::path::Path) -> String {
    p.to_string_lossy().to_lowercase()
}

// ------------------------------------------------------------------ 起動

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        centered: true,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 680.0])
            .with_min_inner_size([760.0, 420.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "autoname",
        options,
        Box::new(|cc| {
            setup_fonts(&cc.egui_ctx);
            let mut app = App::new(cc.egui_ctx.clone());
            // 引数: autoname-gui [--auto] <ファイル/フォルダ>...
            let mut auto = false;
            let mut paths = Vec::new();
            for a in std::env::args().skip(1) {
                if a == "--auto" {
                    auto = true;
                } else {
                    paths.push(a);
                }
            }
            if !paths.is_empty() {
                app.add_paths(paths);
                if auto {
                    app.start(false);
                }
            }
            Ok(Box::new(app))
        }),
    )
}

/// egui 標準フォントには日本語がないので、Windows の日本語フォントを読み込む
fn setup_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\YuGothR.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
        r"C:\Windows\Fonts\YuGothM.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("jp".into(), egui::FontData::from_owned(bytes));
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().insert(0, "jp".into());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

impl App {
    fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        let mut app = Self {
            ctx,
            settings: Settings::load(),
            rows: Vec::new(),
            tx,
            rx,
            running: false,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: (0, 0),
            log: Vec::new(),
            show_log: false,
            verbose: true,
            confirm_apply: false,
            ollama_status: "未確認".into(),
            learned: autoname::examples::count(),
            key_input: String::new(),
            key_desc: autoname::secrets::describe().to_string(),
            claude_status: String::new(),
            watch_dir: None,
            watch_known: HashSet::new(),
            watch_pending: HashMap::new(),
            last_poll: Instant::now(),
        };
        app.check_ollama();
        app
    }

    // ---------------------------------------------------------- Claude API キー

    fn refresh_key_state(&mut self) {
        self.key_desc = autoname::secrets::describe().to_string();
    }

    fn check_claude(&mut self) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.claude_status = "確認中...".into();
        std::thread::spawn(move || {
            let msg = match autoname::secrets::api_key() {
                None => "キー未設定".to_string(),
                Some((k, _)) => match llm::Claude::check_key(&k) {
                    Ok(()) => "接続OK（キー有効）".to_string(),
                    Err(e) => format!("{:#}", e),
                },
            };
            let _ = tx.send(Msg::ClaudeStatus(msg));
            ctx.request_repaint();
        });
    }

    // ---------------------------------------------------------- フォルダ監視

    fn start_watch(&mut self, dir: PathBuf) {
        // 監視開始時点で既にあるファイルは対象にしない（新しく入ったものだけ）
        self.watch_known = list_files(&dir).iter().map(|p| key(p)).collect();
        self.watch_pending.clear();
        self.log(format!("フォルダ監視を開始: {}（これから入るファイルが対象）", dir.display()));
        self.watch_dir = Some(dir);
        self.last_poll = Instant::now();
    }

    fn stop_watch(&mut self) {
        if self.watch_dir.take().is_some() {
            self.log("フォルダ監視を停止しました");
        }
    }

    fn poll_watch(&mut self) {
        let Some(dir) = self.watch_dir.clone() else { return };
        if self.last_poll.elapsed() < Duration::from_secs(3) {
            return;
        }
        self.last_poll = Instant::now();

        let mut ready: Vec<String> = Vec::new();
        for path in list_files(&dir) {
            let k = key(&path);
            if self.watch_known.contains(&k) {
                continue;
            }
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if TEMP_EXTS.contains(&ext.as_str()) || !extract::is_supported(&path) {
                continue; // 一時ファイル・未対応形式は、名前が変わったとき(新しい名前)に改めて拾う
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if size > 0 && self.watch_pending.get(&k) == Some(&size) {
                self.watch_pending.remove(&k);
                self.watch_known.insert(k);
                ready.push(path.to_string_lossy().into_owned());
            } else {
                self.watch_pending.insert(k, size);
            }
        }
        if !ready.is_empty() {
            self.log(format!("監視フォルダに新しいファイル {} 件を検出", ready.len()));
            self.add_paths(ready);
            if self.settings.watch_auto_analyze && !self.running {
                self.start(false);
            }
        }
    }

    fn log(&mut self, s: impl Into<String>) {
        self.log.push(s.into());
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }

    // ---------------------------------------------------------- ファイル追加

    fn add_paths(&mut self, paths: Vec<String>) {
        match plan::collect_files(&paths) {
            Ok(files) => {
                let exist: HashSet<String> = self.rows.iter().map(|r| r.src.to_string_lossy().to_lowercase()).collect();
                let (mut added, mut ignored) = (0, 0);
                for f in files {
                    if !extract::is_supported(&f) {
                        ignored += 1;
                        continue;
                    }
                    if exist.contains(&f.to_string_lossy().to_lowercase()) {
                        continue;
                    }
                    let orig_name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let ext = f.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
                    self.rows.push(Row {
                        src: f,
                        orig_name,
                        ext,
                        stem: String::new(),
                        suggested: String::new(),
                        snippet: String::new(),
                        dir: PathBuf::new(),
                        dir_label: String::new(),
                        rule: None,
                        score: 0,
                        confidence: Confidence::Low,
                        reasons: Vec::new(),
                        selected: false,
                        state: RowState::Pending,
                    });
                    added += 1;
                }
                self.log(format!("{} 件を追加（未対応形式 {} 件は除外）", added, ignored));
            }
            Err(e) => self.log(format!("追加に失敗: {:#}", e)),
        }
    }

    // ---------------------------------------------------------- 解析

    fn check_ollama(&mut self) {
        let s = self.settings.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.ollama_status = "確認中...".into();
        std::thread::spawn(move || {
            let url = s.ollama_url.trim_end_matches('/').to_string();
            let msg = match ureq::get(&format!("{}/api/tags", url)).timeout(std::time::Duration::from_secs(4)).call() {
                Err(_) => "未接続（Ollama が起動していません）".to_string(),
                Ok(r) => {
                    let v: serde_json::Value = r.into_json().unwrap_or_default();
                    let names: Vec<String> = v["models"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|m| m["name"].as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    let has = |m: &str| names.iter().any(|n| n == m || n.starts_with(&format!("{}:", m)) && !m.contains(':'));
                    let mut missing = Vec::new();
                    if !has(&s.ollama_model) {
                        missing.push(s.ollama_model.clone());
                    }
                    if s.use_vision && !has(&s.vision_model) {
                        missing.push(s.vision_model.clone());
                    }
                    if missing.is_empty() {
                        "接続OK（モデル取得済み）".to_string()
                    } else {
                        format!("接続OK／未取得: {}（ollama pull で取得）", missing.join(", "))
                    }
                }
            };
            let _ = tx.send(Msg::OllamaStatus(msg));
            ctx.request_repaint();
        });
    }

    fn start(&mut self, reanalyze_all: bool) {
        if self.running {
            return;
        }
        if reanalyze_all {
            for r in &mut self.rows {
                if !matches!(r.state, RowState::Renamed) {
                    r.state = RowState::Pending;
                }
            }
        }
        let mut targets: Vec<(usize, PathBuf)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!(r.state, RowState::Pending))
            .map(|(i, r)| (i, r.src.clone()))
            .collect();
        if self.settings.limit > 0 {
            targets.truncate(self.settings.limit);
        }
        // 画像は最後にまとめる（モデルの入れ替えを減らす）。表の並びは変わらない
        let paths: Vec<PathBuf> = targets.iter().map(|(_, p)| p.clone()).collect();
        targets = plan::processing_order(&paths).into_iter().map(|i| targets[i].clone()).collect();
        if targets.is_empty() {
            self.log("解析対象がありません（ファイルを追加してください）");
            return;
        }
        self.settings.save();
        self.learned = autoname::examples::count();
        self.running = true;
        self.cancel.store(false, Ordering::SeqCst);
        self.progress = (0, targets.len());
        spawn_worker(self.ctx.clone(), self.settings.clone(), targets, self.tx.clone(), self.cancel.clone(), self.verbose);
    }

    fn pump(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Log(s) => self.log(s),
                Msg::Started(i) => {
                    if let Some(r) = self.rows.get_mut(i) {
                        r.state = RowState::Working;
                    }
                }
                Msg::Progress(d, t) => self.progress = (d, t),
                Msg::Result(i, st) => {
                    if let Some(r) = self.rows.get_mut(i) {
                        match st {
                            Status::Rename(p) => {
                                let p = *p;
                                r.suggested = p.stem.clone();
                                r.snippet = p.snippet.clone();
                                r.stem = p.stem.clone();
                                r.dir = p.dst.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                                r.dir_label = p.dest.as_deref().map(rules::dest_label).unwrap_or_default();
                                r.rule = p.rule_id.clone();
                                // しきい値以上の確度だけ最初からチェックする
                                r.selected = p.score >= self.settings.threshold;
                                r.score = p.score;
                                r.confidence = p.level;
                                r.reasons = p.reasons.clone();
                                if p.moved() {
                                    r.reasons.push(format!("振り分け: {}", p.dest_reason));
                                }
                                r.state = RowState::Ready { via: p.via, numbered: p.numbered };
                            }
                            Status::Hold { reason, .. } => r.state = RowState::Hold(reason),
                            Status::Same => r.state = RowState::Same,
                            Status::Skipped(w) => r.state = RowState::Skipped(w),
                            Status::Failed(w) => r.state = RowState::Failed(w),
                        }
                    }
                }
                Msg::Done => {
                    self.running = false;
                    self.log("解析が完了しました");
                    // 監視中に解析待ちが溜まっていたら続けて処理する
                    let has_pending = self.rows.iter().any(|r| matches!(r.state, RowState::Pending));
                    if self.watch_dir.is_some() && self.settings.watch_auto_analyze && has_pending && !self.cancel.load(Ordering::SeqCst) {
                        self.start(false);
                    }
                }
                Msg::Fatal(e) => {
                    self.running = false;
                    for r in &mut self.rows {
                        if matches!(r.state, RowState::Working) {
                            r.state = RowState::Pending;
                        }
                    }
                    self.log(format!("エラー: {}", e));
                    self.show_log = true;
                }
                Msg::OllamaStatus(s) => self.ollama_status = s,
                Msg::ClaudeStatus(s) => self.claude_status = s,
            }
        }
    }

    // ---------------------------------------------------------- リネーム / 元に戻す

    fn selected_ready(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.selected
                    && matches!(r.state, RowState::Ready { .. })
                    && r.confidence > Confidence::Low
                    && !r.stem.trim().is_empty()
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn apply(&mut self) {
        let idxs = self.selected_ready();
        let items: Vec<Planned> = idxs
            .iter()
            .map(|&i| Planned {
                src: self.rows[i].src.clone(),
                dir: self.rows[i].dir.clone(),
                stem: self.rows[i].stem.clone(),
                rule: self.rows[i].rule.clone(),
                ext: None,
            })
            .collect();
        let plan::Applied { done, errors } = plan::apply_plan(&items);
        let created_dirs: usize = done.iter().map(|d| d.dirs.len()).sum();
        let mut learned = 0;
        for d in &done {
            let (old, new) = (&d.old, &d.new);
            if let Some(&i) = idxs.iter().find(|&&i| &self.rows[i].src == old) {
                let r = &mut self.rows[i];
                // 提案を手で直していたら、好みの例として記録する（次回以降のプロンプトに反映）
                if r.stem.trim() != r.suggested.trim() {
                    let orig = old.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let fin = new.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    if autoname::examples::record(&orig, &r.snippet, &fin).is_ok() {
                        learned += 1;
                    }
                }
                r.stem = new.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                r.src = new.clone();
                r.state = RowState::Renamed;
                r.selected = false;
            }
        }
        if created_dirs > 0 {
            self.log(format!("振り分け先のフォルダを {} 個作成しました", created_dirs));
        }
        self.log(format!("{} 件リネームしました", done.len()));
        if learned > 0 {
            self.log(format!("手直しした {} 件を好みの例として記録しました（次回以降の提案に反映）", learned));
        }
        for e in errors {
            self.log(format!("失敗: {}", e));
        }
        if let Err(e) = history::record_done(done) {
            self.log(format!("履歴の保存に失敗: {:#}", e));
        }
    }

    fn undo(&mut self) {
        match history::undo_last_batch() {
            Ok(msgs) => {
                for m in msgs {
                    self.log(m);
                }
                self.rows.clear();
                self.log("元に戻しました。一覧をクリアしたので、必要なら再度追加してください");
            }
            Err(e) => self.log(format!("元に戻せません: {:#}", e)),
        }
        self.show_log = true;
    }
}

// ------------------------------------------------------------------ ワーカー

fn spawn_worker(
    ctx: egui::Context,
    s: Settings,
    targets: Vec<(usize, PathBuf)>,
    tx: Sender<Msg>,
    cancel: Arc<AtomicBool>,
    verbose: bool,
) {
    std::thread::spawn(move || {
        let send = |m: Msg| {
            let _ = tx.send(m);
            ctx.request_repaint();
        };
        let mut namer: Box<dyn Namer> = match s.backend {
            BackendSel::Ollama => {
                let vision = s.use_vision.then_some(s.vision_model.as_str());
                Box::new(llm::Ollama::new(&s.ollama_url, &s.ollama_model, vision, &s.template))
            }
            BackendSel::Claude => {
                let Some((key, _)) = autoname::secrets::api_key() else {
                    send(Msg::Fatal("APIキーが未設定です。設定の「Claude API」でキーを保存するか、環境変数 ANTHROPIC_API_KEY を設定してください".into()));
                    return;
                };
                send(Msg::Log(format!("Claude API を使用 ({}) ※文書の内容が Anthropic のサーバーに送信されます", s.claude_model)));
                Box::new(llm::Claude::new(&key, &s.claude_model, &s.template))
            }
            BackendSel::Candle => {
                send(Msg::Log(format!("モデルを準備中 (candle / {}) ※初回はダウンロードが発生します", s.candle_model)));
                match llm::Candle::load(&s.candle_model) {
                    Ok(c) => Box::new(c),
                    Err(e) => {
                        send(Msg::Fatal(format!("{:#}", e)));
                        return;
                    }
                }
            }
        };
        if verbose {
            for line in namer.describe() {
                send(Msg::Log(format!("[info] {}", line)));
            }
        }
        let rule_set = s.sort_enabled.then(RuleSet::load);
        if let Some(rs) = &rule_set {
            namer.set_type_choices(rs.type_choices());
            send(Msg::Log(format!("整理ルールで振り分け（有効 {} 件）", rs.enabled_count())));
        }
        let opts = PlanOpts {
            max_chars: s.max_chars,
            template: &s.template,
            date_style: if s.compact_date { DateStyle::Compact } else { DateStyle::Hyphen },
            rules: rule_set.as_ref(),
            auto_create: s.sort_auto_create,
            ..Default::default()
        };

        let total = targets.len();
        let mut taken = HashSet::new();
        for (n, (idx, src)) in targets.into_iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                send(Msg::Log("中止しました".into()));
                break;
            }
            send(Msg::Started(idx));
            send(Msg::Log(format!("[{}/{}] {}", n + 1, total, src.display())));
            let mut log = |l: String| {
                if verbose {
                    let _ = tx.send(Msg::Log(format!("  {}", l)));
                }
            };
            let st = plan::plan_one(&src, namer.as_mut(), &opts, &mut taken, &mut log);
            // Ollama に繋がらない等、全件で失敗する致命的エラーは早めに止める
            if let Status::Failed(w) = &st {
                if ["Ollamaへの接続に失敗", "APIキーが無効", "api.anthropic.com に接続できません", "レート制限"].iter().any(|k| w.contains(k)) {
                    send(Msg::Fatal(w.clone()));
                    return;
                }
            }
            send(Msg::Result(idx, st));
            send(Msg::Progress(n + 1, total));
        }
        send(Msg::Done);
    });
}

// ------------------------------------------------------------------ UI

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.settings.save();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump();
        self.poll_watch();
        if self.watch_dir.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        // ドラッグ&ドロップ
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw.dropped_files.iter().filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned())).collect()
        });
        if !dropped.is_empty() {
            self.add_paths(dropped);
        }
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("ファイルを追加").clicked() {
                    if let Some(files) = rfd::FileDialog::new().pick_files() {
                        self.add_paths(files.iter().map(|p| p.to_string_lossy().into_owned()).collect());
                    }
                }
                if ui.button("フォルダを追加").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.add_paths(vec![dir.to_string_lossy().into_owned()]);
                    }
                }
                if ui.add_enabled(!self.running, egui::Button::new("一覧をクリア")).clicked() {
                    self.rows.clear();
                }
                ui.separator();
                ui.label(format!("{} 件", self.rows.len()));
            });
            ui.add_space(2.0);
            egui::CollapsingHeader::new("設定").show(ui, |ui| {
                ui.add_enabled_ui(!self.running, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("バックエンド:");
                        ui.radio_value(&mut self.settings.backend, BackendSel::Ollama, "Ollama（手元のGPU・外部送信なし）");
                        ui.radio_value(&mut self.settings.backend, BackendSel::Claude, "Claude API（高精度・外部送信あり）");
                        ui.radio_value(&mut self.settings.backend, BackendSel::Candle, "組み込み candle（CPU・遅い）");
                    });
                    if self.settings.backend == BackendSel::Claude {
                        ui.horizontal(|ui| {
                            ui.label("モデル:");
                            let cur = llm::CLAUDE_MODELS
                                .iter()
                                .find(|(id, _)| *id == self.settings.claude_model)
                                .map(|(_, l)| l.to_string())
                                .unwrap_or_else(|| self.settings.claude_model.clone());
                            egui::ComboBox::from_id_salt("claude_model").selected_text(cur).width(330.0).show_ui(ui, |ui| {
                                for (id, label) in llm::CLAUDE_MODELS {
                                    ui.selectable_value(&mut self.settings.claude_model, id.to_string(), *label);
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            ui.label(format!("APIキー: {}", self.key_desc));
                            if ui.button("接続確認").clicked() {
                                self.check_claude();
                            }
                            ui.label(&self.claude_status);
                        });
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.key_input)
                                    .password(true)
                                    .hint_text("sk-ant-...（キーをここに貼り付けて「保存」）")
                                    .desired_width(300.0),
                            );
                            if ui.add_enabled(!self.key_input.trim().is_empty(), egui::Button::new("保存")).clicked() {
                                match autoname::secrets::save_key(&self.key_input) {
                                    Ok(()) => {
                                        self.key_input.clear();
                                        self.log("APIキーを資格情報マネージャーに保存しました");
                                        self.refresh_key_state();
                                        self.check_claude();
                                    }
                                    Err(e) => self.log(format!("キーの保存に失敗: {:#}", e)),
                                }
                            }
                            if ui.button("保存済みキーを削除").clicked() {
                                match autoname::secrets::delete_key() {
                                    Ok(()) => self.log("保存済みのAPIキーを削除しました"),
                                    Err(e) => self.log(format!("{:#}", e)),
                                }
                                self.refresh_key_state();
                            }
                        });
                        ui.label(
                            RichText::new("※ 環境変数 ANTHROPIC_API_KEY があればそちらを優先します。キーは設定ファイルやログには保存しません。")
                                .small()
                                .weak(),
                        );
                        ui.label(
                            RichText::new("⚠ 文書の本文・画像・撮影情報(GPS由来の地名を含む)が Anthropic のサーバーに送信されます。機密文書や私的な写真には Ollama を使ってください。")
                                .small()
                                .color(Color32::from_rgb(220, 150, 60)),
                        );
                    } else if self.settings.backend == BackendSel::Ollama {
                        ui.horizontal(|ui| {
                            ui.label("URL:");
                            ui.add(egui::TextEdit::singleline(&mut self.settings.ollama_url).desired_width(200.0));
                            ui.label("モデル:");
                            ui.add(egui::TextEdit::singleline(&mut self.settings.ollama_model).desired_width(130.0));
                            ui.checkbox(&mut self.settings.use_vision, "スキャン/画像は画像モデルで読む:");
                            ui.add_enabled(self.settings.use_vision, egui::TextEdit::singleline(&mut self.settings.vision_model).desired_width(130.0));
                        });
                        ui.horizontal(|ui| {
                            ui.label(format!("Ollama: {}", self.ollama_status));
                            if ui.button("再確認").clicked() {
                                self.check_ollama();
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.label("モデル:");
                            egui::ComboBox::from_id_salt("candle_model")
                                .selected_text(self.settings.candle_model.clone())
                                .show_ui(ui, |ui| {
                                    for m in ["0.5b", "1.5b", "3b"] {
                                        ui.selectable_value(&mut self.settings.candle_model, m.to_string(), m);
                                    }
                                });
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label("処理件数の上限 (0=無制限):");
                        ui.add(egui::DragValue::new(&mut self.settings.limit).range(0..=10000));
                        ui.label("本文の最大文字数:");
                        ui.add(egui::DragValue::new(&mut self.settings.max_chars).range(100..=3000).speed(10));
                        ui.checkbox(&mut self.verbose, "詳細ログ (-v)");
                    });
                    ui.horizontal(|ui| {
                        ui.label("命名テンプレート:");
                        egui::ComboBox::from_id_salt("tpl").selected_text("プリセット").show_ui(ui, |ui| {
                            for (label, t) in TEMPLATE_PRESETS {
                                if ui.selectable_label(self.settings.template == *t, *label).clicked() {
                                    self.settings.template = t.to_string();
                                }
                            }
                        });
                        ui.add(egui::TextEdit::singleline(&mut self.settings.template).desired_width(300.0));
                    });
                    ui.label(RichText::new(autoname::naming::TEMPLATE_HELP).small().weak());
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.settings.sort_enabled, "整理ルールで振り分ける")
                            .on_hover_text(format!("ルール定義: {}", RuleSet::path().display()));
                        ui.add_enabled(
                            self.settings.sort_enabled,
                            egui::Checkbox::new(&mut self.settings.sort_auto_create, "移動先フォルダを自動で作成"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("自動でチェックする確度:");
                        ui.add(egui::DragValue::new(&mut self.settings.threshold).range(0..=100).suffix("%"));
                        ui.checkbox(&mut self.settings.compact_date, "日付を 20261125 形式にする");
                    });
                    ui.horizontal(|ui| {
                        ui.label(format!("学習済みの手直し: {} 件（名前を直してリネームすると、似た文書の次回の提案に反映）", self.learned));
                        if ui.add_enabled(self.learned > 0, egui::Button::new("クリア")).clicked() {
                            autoname::examples::clear();
                            self.learned = 0;
                        }
                    });
                });
                // フォルダ監視（解析中でも停止できるよう、無効化の外に置く）
                ui.horizontal(|ui| {
                    ui.label("フォルダ監視:");
                    match self.watch_dir.clone() {
                        None => {
                            if ui.button("監視するフォルダを選ぶ").clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    self.start_watch(dir);
                                }
                            }
                        }
                        Some(dir) => {
                            ui.label(RichText::new(format!("監視中: {}", dir.display())).color(Color32::from_rgb(90, 160, 90)));
                            if ui.button("停止").clicked() {
                                self.stop_watch();
                            }
                        }
                    }
                    ui.checkbox(&mut self.settings.watch_auto_analyze, "新しいファイルを自動で解析（リネームは手動）");
                });
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("bottom").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if self.running {
                    if ui.button("中止").clicked() {
                        self.cancel.store(true, Ordering::SeqCst);
                    }
                    let (d, t) = self.progress;
                    ui.add(egui::ProgressBar::new(if t == 0 { 0.0 } else { d as f32 / t as f32 }).text(format!("{} / {}", d, t)).desired_width(260.0));
                } else {
                    let has_pending = self.rows.iter().any(|r| matches!(r.state, RowState::Pending));
                    if ui.add_enabled(has_pending, egui::Button::new(RichText::new("解析開始").strong())).clicked() {
                        self.start(false);
                    }
                    if ui.add_enabled(!self.rows.is_empty(), egui::Button::new("全て再解析")).clicked() {
                        self.start(true);
                    }
                }
                ui.separator();
                let n = self.selected_ready().len();
                if ui.add_enabled(!self.running && n > 0, egui::Button::new(RichText::new(format!("選択した {} 件をリネーム", n)).strong())).clicked() {
                    self.confirm_apply = true;
                }
                if ui.add_enabled(!self.running, egui::Button::new("直前の操作を元に戻す")).clicked() {
                    self.undo();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.toggle_value(&mut self.show_log, "ログ");
                });
            });
            ui.add_space(4.0);
        });

        if self.show_log {
            egui::TopBottomPanel::bottom("log").resizable(true).default_height(150.0).show(ctx, |ui| {
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(RichText::new(l).monospace().size(12.0));
                    }
                });
            });
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.rows.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("ここにファイルやフォルダをドラッグ&ドロップ\n（対応: pdf / docx / xlsx / pptx / txt / md / html / png / jpg ほか。スキャンPDF・画像はOCR）").size(18.0).weak());
                });
                return;
            }
            let row_h = 26.0;
            let n = self.rows.len();
            let running = self.running;
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::exact(28.0))
                .column(Column::initial(300.0).at_least(120.0).clip(true))
                .column(Column::remainder().at_least(240.0).clip(true))
                .column(Column::initial(190.0).at_least(110.0).clip(true))
                .header(22.0, |mut h| {
                    h.col(|_| {});
                    h.col(|ui| {
                        ui.strong("現在のファイル名");
                    });
                    h.col(|ui| {
                        ui.strong("→ 新しいファイル名（クリックで編集）");
                    });
                    h.col(|ui| {
                        ui.strong("状態");
                    });
                })
                .body(|body| {
                    body.rows(row_h, n, |mut row| {
                        let r = &mut self.rows[row.index()];
                        let ready = matches!(r.state, RowState::Ready { .. });
                        row.col(|ui| {
                            if ready {
                                // 確信度「低」は改名しない（チェックできない）
                                let ok = r.confidence > Confidence::Low;
                                ui.add_enabled(!running && ok, egui::Checkbox::without_text(&mut r.selected));
                            }
                        });
                        row.col(|ui| {
                            ui.label(&r.orig_name).on_hover_text(r.src.display().to_string());
                        });
                        row.col(|ui| match &r.state {
                            RowState::Ready { .. } => {
                                if !r.dir_label.is_empty() {
                                    ui.label(RichText::new(format!("{}\\", r.dir_label)).color(Color32::from_rgb(200, 160, 80)))
                                        .on_hover_text(format!("移動先: {}", r.dir.display()));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if !r.ext.is_empty() {
                                        ui.label(RichText::new(format!(".{}", r.ext)).weak());
                                    }
                                    ui.add_enabled(!running, egui::TextEdit::singleline(&mut r.stem).desired_width(ui.available_width()));
                                });
                            }
                            RowState::Renamed => {
                                ui.label(RichText::new(format!("{}{}", r.stem, if r.ext.is_empty() { String::new() } else { format!(".{}", r.ext) })).color(Color32::from_rgb(90, 160, 90)));
                            }
                            _ => {
                                ui.label("-");
                            }
                        });
                        row.col(|ui| match &r.state {
                            RowState::Pending => {
                                ui.label(RichText::new("待機").weak());
                            }
                            RowState::Working => {
                                ui.spinner();
                                ui.label("処理中...");
                            }
                            RowState::Ready { via, numbered } => {
                                let color = match r.confidence {
                                    Confidence::High => Color32::from_rgb(90, 160, 90),
                                    Confidence::Medium => Color32::from_rgb(220, 170, 60),
                                    Confidence::Low => Color32::from_rgb(220, 80, 80),
                                };
                                let mut hover = format!("確度: {} {}%", r.confidence.label(), r.score);
                                for why in &r.reasons {
                                    hover.push_str(&format!("\n・{}", why));
                                }
                                if let Some(rule) = &r.rule {
                                    hover.push_str(&format!("\n整理ルール: {}", rule));
                                }
                                ui.label(RichText::new(format!("{} {}%", r.confidence.label(), r.score)).color(color).strong()).on_hover_text(hover);
                                let t = if *numbered { format!("{}・連番", via) } else { via.to_string() };
                                ui.label(RichText::new(t).color(Color32::from_rgb(90, 140, 220)));
                            }
                            RowState::Same => {
                                ui.label("変更なし");
                            }
                            RowState::Skipped(w) => {
                                ui.label(RichText::new("スキップ").color(Color32::GRAY)).on_hover_text(w);
                            }
                            RowState::Hold(w) => {
                                ui.label(RichText::new("保留").color(Color32::GRAY)).on_hover_text(format!("{}\n（自動では改名しません）", w));
                            }
                            RowState::Failed(w) => {
                                ui.label(RichText::new("エラー").color(Color32::from_rgb(220, 80, 80))).on_hover_text(w);
                            }
                            RowState::Renamed => {
                                ui.label(RichText::new("完了").color(Color32::from_rgb(90, 160, 90)));
                            }
                        });
                    });
                });
        });

        if hovering {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop")));
            painter.rect_filled(screen, 0.0, Color32::from_black_alpha(160));
            painter.text(screen.center(), egui::Align2::CENTER_CENTER, "ドロップして追加", egui::FontId::proportional(32.0), Color32::WHITE);
        }

        if self.confirm_apply {
            let n = self.selected_ready().len();
            egui::Window::new("確認").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                let verb = if self.settings.sort_enabled { "リネーム・仕分け" } else { "リネーム" };
                ui.label(format!("{} 件のファイルを{}します。よろしいですか？\n（後で「直前の操作を元に戻す」で戻せます）", n, verb));
                ui.horizontal(|ui| {
                    if ui.button("リネームする").clicked() {
                        self.confirm_apply = false;
                        self.apply();
                    }
                    if ui.button("キャンセル").clicked() {
                        self.confirm_apply = false;
                    }
                });
            });
        }
    }
}
