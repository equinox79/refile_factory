//! アプリの状態（設定・整理対象の一覧・元に戻すための控え）と、その操作。
//! 画面（ui/）からの命令はすべてここを通る。変更したら `changed()` で保存と画面への通知を行う。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use autoname::naming::{self, DateStyle, Fields, NAME_FORMATS};
use autoname::plan::{self, Planned, Proposal};
use autoname::rules::{self, MatchInput, Rule, RuleSet};
use autoname::{extract, history};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::engine::EngineStatus;

// ---------------------------------------------------------------- 設定

/// このPCのGPU（最初に一度だけ調べる）
pub fn gpu() -> crate::sys::Gpu {
    static G: OnceLock<crate::sys::Gpu> = OnceLock::new();
    G.get_or_init(|| crate::sys::best_gpu().unwrap_or_default()).clone()
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Folder {
    pub name: String,
    pub path: PathBuf,
    pub on: bool,
}

impl Default for Folder {
    fn default() -> Self {
        Self { name: String::new(), path: PathBuf::new(), on: true }
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub folders: Vec<Folder>,
    pub paused: bool,
    // 命名ルール
    pub date_prefix: bool,
    pub name_format: usize,
    pub threshold: u8,
    // 監視と動作
    pub resident: bool,
    pub auto_analyze: bool,
    pub subfolders: bool,
    pub wait_download: bool,
    // 自動整理
    pub auto_sort: bool,
    pub auto_mkdir: bool,
    // ローカルエンジン（"builtin" = 同梱の推論エンジン / "ollama"）
    pub engine: String,
    /// 同梱エンジンで使うモデル（models::CATALOG の id）
    pub local_model: String,
    pub ollama_url: String,
    pub model: String,
    pub ocr_lang: String,
    // 対象外
    pub skip_conforming: bool,
    pub size_limit: bool,
    pub size_limit_mb: u64,
    /// 解析ログ（logs\analysis.jsonl）を残す。この PC の中だけに保存する
    pub analysis_log: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            folders: default_folders(),
            paused: false,
            date_prefix: true,
            name_format: 0,
            threshold: 70,
            resident: true,
            auto_analyze: true,
            subfolders: false,
            wait_download: true,
            auto_sort: true,
            auto_mkdir: true,
            engine: crate::engine::BUILTIN.into(),
            local_model: crate::models::recommended(crate::core::gpu().vram_mb).into(),
            ollama_url: "http://localhost:11434".into(),
            model: "qwen3.5:4b".into(),
            ocr_lang: "ja".into(),
            skip_conforming: true,
            size_limit: true,
            size_limit_mb: 200,
            analysis_log: true,
        }
    }
}

fn default_folders() -> Vec<Folder> {
    // 開発版は本物のダウンロードではなく、リポジトリのテスト用ファイルを見る
    if let Some(root) = autoname::dev_root() {
        return vec![Folder { name: "テストデータ".into(), path: root.join("testdata").join("real"), on: true }];
    }
    let mut v = Vec::new();
    if let Some(p) = dirs::download_dir() {
        v.push(Folder { name: folder_display_name(&p), path: p, on: true });
    }
    if let Some(p) = dirs::desktop_dir() {
        v.push(Folder { name: folder_display_name(&p), path: p, on: false });
    }
    v
}

impl Settings {
    fn path() -> PathBuf {
        autoname::data_dir().join("settings.json")
    }

    pub fn load() -> Self {
        let Some(v) = fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else {
            return Self::default();
        };
        let mut s: Self = serde_json::from_value(v.clone()).unwrap_or_default();
        // エンジンの選択がない古い設定は Ollama で使っていたもの。そのまま Ollama で続ける
        if v.get("engine").is_none() {
            s.engine = crate::engine::OLLAMA.into();
        }
        if crate::models::get(&s.local_model).is_none() {
            s.local_model = crate::models::STANDARD.into();
        }
        s
    }

    fn save(&self) {
        let _ = write_atomic(&Self::path(), &serde_json::to_string_pretty(self).unwrap_or_default());
    }

    /// 命名テンプレート（日付プレフィックスが OFF なら日付を抜く）
    pub fn template(&self) -> String {
        let t = NAME_FORMATS.get(self.name_format).unwrap_or(&NAME_FORMATS[0]).1;
        if self.date_prefix {
            t.to_string()
        } else {
            t.replace("{date}_", "").replace("_{date}", "").replace("{date}", "")
        }
    }

    pub fn max_bytes(&self) -> Option<u64> {
        self.size_limit.then(|| self.size_limit_mb * 1024 * 1024)
    }
}

fn write_atomic(p: &Path, s: &str) -> Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, s)?;
    fs::rename(&tmp, p)?;
    Ok(())
}

/// 監視フォルダの表示名（ダウンロード・ドキュメントなどは日本語名、それ以外はフォルダ名）
pub fn folder_display_name(p: &Path) -> String {
    for (_, kp, label) in rules::known_folders() {
        if kp.as_deref().map_or(false, |kp| same_path(kp, p)) {
            return label.to_string();
        }
    }
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

pub fn path_key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase().trim_end_matches(['\\', '/']).to_string()
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------- 整理対象

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum ItemStatus {
    /// 解析待ち（自動解析が OFF のときなど）
    #[default]
    Pending,
    Analyzing,
    /// 提案あり
    Ready,
    /// 読めない・確度が低いので元の名前のまま保持
    Hold,
    /// 解析に失敗（エンジン未接続など。もう一度解析できる）
    Failed,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct DestOpt {
    pub path: PathBuf,
    pub label: String,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Item {
    pub id: u64,
    pub path: PathBuf,
    /// 現在のファイル名
    pub name: String,
    /// 検出元の監視フォルダ（表示名とキー）
    pub folder: String,
    pub folder_key: String,
    pub size: u64,
    /// 検出時刻（UNIX 秒）
    pub detected: u64,
    /// 種類アイコン（pdf / xlsx / docx / pptx / img / zip / txt / other）、チップ表記、表示名
    pub type_key: String,
    pub type_label: String,
    pub kind: String,
    pub status: ItemStatus,
    /// 読み取り内容の要約。読めない場合は None
    pub read: Option<String>,
    /// 提案名（拡張子つき）。保持なら None
    pub suggestion: Option<String>,
    /// 提案名を手直ししたか（設定変更で作り直さない）
    pub edited: bool,
    pub fields: Option<Fields>,
    pub orig_stem: String,
    pub snippet: String,
    /// 振り分け先。None なら移動しない
    pub dest: Option<PathBuf>,
    pub dest_label: Option<String>,
    pub dest_reason: String,
    pub dest_manual: bool,
    pub rule_id: Option<String>,
    /// 振り分け先の候補（近い順）
    pub candidates: Vec<DestOpt>,
    /// 確度 0–100。保持は 0
    pub conf: u8,
    pub checked: bool,
    /// 読み取った項目（項目名, 値）
    pub extracted: Vec<(String, String)>,
    /// 読み取りの根拠・注記
    pub note: String,
    /// 新しく検出して、まだ見ていない
    pub fresh: bool,
    /// 監視で検出したもの（通知の対象）
    pub auto: bool,
    /// 中身と違う拡張子を直すときの新しい拡張子（None なら元のまま）
    pub new_ext: Option<String>,
    /// 中身がまったく同じで、残す方のファイル（これは重複。削除候補）
    pub dup_of: Option<PathBuf>,
    /// 重複とわかったので解析しなかった（重複でなくなったら解析する）
    pub dup_skipped: bool,
}

/// 改名後の拡張子（直すならその拡張子、そうでなければ元の拡張子）
fn item_ext(it: &Item) -> String {
    it.new_ext.clone().unwrap_or_else(|| ext_of(&it.path))
}

/// 拡張子から種類の表示を決める
fn kind_of(path: &Path) -> (String, String, String) {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let up = ext.to_uppercase();
    let (k, l, n): (&str, String, String) = match ext.as_str() {
        "pdf" => ("pdf", "PDF".into(), "PDF 文書".into()),
        "xlsx" | "xls" | "xlsm" | "xltx" | "csv" | "tsv" => ("xlsx", "XLS".into(), if ext == "csv" { "CSV ファイル".into() } else { "Excel ワークシート".into() }),
        "docx" | "doc" | "docm" | "dotx" | "rtf" => ("docx", "DOC".into(), "Word 文書".into()),
        "pptx" | "ppt" | "pptm" | "potx" => ("pptx", "PPT".into(), "PowerPoint プレゼンテーション".into()),
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" => {
            ("img", if ext == "jpeg" { "JPG".into() } else { up.clone() }, format!("{} 画像", if ext == "jpeg" { "JPEG" } else { &up }))
        }
        e if autoname::archive::ARCHIVE_EXTS.contains(&e) => ("zip", up.chars().take(4).collect(), "圧縮ファイル".into()),
        e if autoname::media::VIDEO_EXTS.contains(&e) => ("video", up.chars().take(4).collect(), format!("{} 動画", up)),
        e if autoname::media::AUDIO_EXTS.contains(&e) => ("audio", up.chars().take(4).collect(), format!("{} 音声", up)),
        e if autoname::installer::EXTS.contains(&e) => {
            // "app" は画面全体のレイアウトのクラス名と重なるので使わない
            ("inst", up.chars().take(4).collect(), if ext == "exe" { "アプリケーション".into() } else { format!("{} インストーラー", up) })
        }
        "txt" | "md" | "markdown" => ("txt", "TXT".into(), "テキスト文書".into()),
        "html" | "htm" => ("txt", "HTML".into(), "HTML 文書".into()),
        e if autoname::extract::TEXT_EXTS.contains(&e) => ("txt", up.chars().take(4).collect(), format!("{} ファイル", up)),
        "" => ("other", "—".into(), "ファイル".into()),
        _ => ("other", up.chars().take(4).collect(), format!("{} ファイル", up)),
    };
    (k.into(), l, n)
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_string()
}

fn with_ext(stem: &str, ext: &str) -> String {
    if ext.is_empty() {
        stem.to_string()
    } else {
        format!("{}.{}", stem, ext)
    }
}

/// 提案名（拡張子つき・手直しあり）から拡張子なしの名前を取り出す。拡張子は元のものを維持する
fn stem_of_suggestion(s: &str, ext: &str) -> String {
    let s = s.trim();
    if !ext.is_empty() {
        let dot = format!(".{}", ext.to_lowercase());
        if s.to_lowercase().ends_with(&dot) {
            return s[..s.len() - dot.len()].to_string();
        }
    }
    s.to_string()
}

fn note_text(via: &str, reasons: &[String]) -> String {
    let how = match via {
        "インストーラー情報" => return "インストーラーです。名前は変えずに、インストーラーのフォルダへまとめます。".into(),
        "OCR" => "OCR（文字認識）で読み取りました。",
        "OCR（拡大）" => "1回目は読み取れなかったので、絵や文字のある範囲を拡大して OCR で読み取りました。",
        "画像モデル" => "画像をそのまま読み取りました。",
        "画像モデル（拡大）" => "1回目は読み取れなかったので、絵や文字のある範囲を拡大して画像を読み取りました。",
        _ => "本文を読み取りました。",
    };
    if reasons.is_empty() {
        format!("{}日付・発行元・種別がそろっています。", how)
    } else {
        format!("{}確度を下げた理由：{}。", how, reasons.join("・"))
    }
}

// ---------------------------------------------------------------- 状態

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    items: Vec<Item>,
    /// 履歴の id → 適用前の控え（元に戻したとき一覧へ戻す）
    snapshots: HashMap<u64, Item>,
    next_id: u64,
}

fn queue_path() -> PathBuf {
    autoname::data_dir().join("queue.json")
}

pub struct Inner {
    pub settings: Settings,
    pub items: Vec<Item>,
    snapshots: HashMap<u64, Item>,
    next_id: u64,
    pub engine: EngineStatus,
    pub rules: RuleSet,
    /// いまワーカーが解析している行（解析は1件ずつ。ほかの Analyzing は順番待ち）
    pub current: Option<u64>,
    /// 監視フォルダの中の空のフォルダ（削除候補）
    pub empty_dirs: Vec<PathBuf>,
}

pub struct Core {
    inner: Mutex<Inner>,
    jobs: Mutex<mpsc::Sender<u64>>,
    /// 自分で改名・移動したパス（監視で拾い直さない）
    recent: Mutex<HashMap<String, Instant>>,
    pub app: OnceLock<AppHandle>,
    pub watcher: Mutex<Option<notify::RecommendedWatcher>>,
    /// 監視のイベントの送り先（watch::settle_loop が受け取る）
    pub fs_events: Mutex<mpsc::Sender<notify::Event>>,
    last_notify: Mutex<Option<Instant>>,
    /// ルール提案を LLM でまとめた答え（問い合わせ文, 答え）。同じ材料なら聞き直さない
    refined: Mutex<Option<(String, String)>>,
    /// 重複・空のフォルダを探し直す必要がある
    tidy_dirty: AtomicBool,
    dup_cache: Mutex<autoname::dupes::Cache>,
    /// 全文検索の索引
    pub search: crate::search::Search,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatOpt {
    pub label: String,
    pub preview: String,
}

/// 画面に渡す全体の状態
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub settings: Settings,
    pub items: Vec<Item>,
    pub engine: EngineStatus,
    pub done_today: usize,
    pub free_space: String,
    pub rules_on: usize,
    pub formats: Vec<FormatOpt>,
    pub version: String,
    /// 同梱エンジン用のモデル（ダウンロードの進み具合も）
    pub models: Vec<crate::models::ModelRow>,
    /// 画面に出すGPU（例: NVIDIA GeForce RTX 5050 · 8 GB）
    pub gpu: String,
    /// モデルの置き場所の空き容量
    pub models_free: u64,
    /// いま解析している行（ほかの analyzing の行は順番待ち）
    pub current: Option<u64>,
    pub empty_dirs: Vec<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistRow {
    pub id: u64,
    pub state: String,
    pub old_name: String,
    pub new_name: Option<String>,
    pub folder: String,
    pub dest: Option<String>,
    pub when: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleRow {
    pub index: usize,
    pub on: bool,
    pub cond: String,
    pub sub: String,
    pub dest: String,
    pub count: usize,
    pub rule: Rule,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApplyResult {
    pub done: usize,
    pub moved: usize,
    pub errors: Vec<String>,
}

impl Core {
    /// 戻り値: (状態, 解析の依頼の受け口, 監視イベントの受け口)
    pub fn new() -> (Self, mpsc::Receiver<u64>, mpsc::Receiver<notify::Event>) {
        let (tx, rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let saved: Saved = fs::read_to_string(queue_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let settings = Settings::load();
        autoname::ocr::set_language(&settings.ocr_lang);
        // もう無いファイルは外す。解析途中で終わったものは解析待ちに戻す
        let mut items: Vec<Item> = saved.items.into_iter().filter(|it| it.path.is_file()).collect();
        for it in &mut items {
            if it.status == ItemStatus::Analyzing {
                it.status = ItemStatus::Pending;
            }
        }
        let next_id = saved.next_id.max(items.iter().map(|i| i.id).max().unwrap_or(0) + 1).max(1);
        let core = Self {
            inner: Mutex::new(Inner {
                settings,
                items,
                snapshots: saved.snapshots,
                next_id,
                engine: EngineStatus::default(),
                rules: RuleSet::load(),
                current: None,
                empty_dirs: Vec::new(),
            }),
            jobs: Mutex::new(tx),
            recent: Mutex::new(HashMap::new()),
            app: OnceLock::new(),
            watcher: Mutex::new(None),
            fs_events: Mutex::new(ev_tx),
            last_notify: Mutex::new(None),
            refined: Mutex::new(None),
            tidy_dirty: AtomicBool::new(true),
            dup_cache: Mutex::new(Default::default()),
            search: crate::search::Search::new(),
        };
        (core, rx, ev_rx)
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn settings(&self) -> Settings {
        self.lock().settings.clone()
    }

    /// 保存して、画面とトレイに知らせる
    pub fn changed(&self) {
        self.tidy_dirty.store(true, Ordering::Relaxed);
        self.search.mark_dirty();
        let (tooltip, paused) = {
            let i = self.lock();
            let saved = Saved { items: i.items.clone(), snapshots: i.snapshots.clone(), next_id: i.next_id };
            let _ = write_atomic(&queue_path(), &serde_json::to_string(&saved).unwrap_or_default());
            let pending = i.items.iter().filter(|x| x.status != ItemStatus::Analyzing).count();
            let state = if i.settings.paused { "一時停止中" } else { "監視中" };
            (format!("Refile Factory — {}・未処理 {} 件", state, pending), i.settings.paused)
        };
        if let Some(app) = self.app.get() {
            let _ = app.emit("changed", ());
            crate::update_tray(app, &tooltip, paused);
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let i = self.lock();
        let drive = i.settings.folders.iter().find(|f| f.on).map(|f| f.path.clone()).or_else(dirs::home_dir).unwrap_or_default();
        let sample = Fields {
            title: "健康診断結果".into(),
            doc_type: "健康診断結果".into(),
            date: "20261125".into(),
            org: "さくら内科クリニック".into(),
            summary: "健康診断の結果通知".into(),
            ..Default::default()
        };
        let formats = NAME_FORMATS
            .iter()
            .map(|(label, t)| {
                let t = if i.settings.date_prefix {
                    t.to_string()
                } else {
                    t.replace("{date}_", "").replace("_{date}", "").replace("{date}", "")
                };
                let mut f = sample.clone();
                // 「日付_内容の要約」は要約を題名にした例にする
                if !t.contains("{org}") {
                    f.title = sample.summary.clone();
                }
                let stem = naming::sanitize(&naming::render(&t, &f, "scan_001", DateStyle::Hyphen)).unwrap_or_default();
                FormatOpt { label: label.to_string(), preview: format!("{}.pdf", stem) }
            })
            .collect();
        Snapshot {
            settings: i.settings.clone(),
            items: i.items.clone(),
            engine: i.engine.clone(),
            done_today: history::renamed_today(),
            free_space: crate::sys::free_space_label(&drive),
            rules_on: i.rules.enabled_count(),
            formats,
            version: env!("CARGO_PKG_VERSION").into(),
            models: crate::models::rows(gpu().vram_mb),
            gpu: {
                let g = gpu();
                if g.name.is_empty() { String::new() } else { format!("{} · {}", g.name, crate::sys::human(g.vram_mb * 1024 * 1024)) }
            },
            models_free: crate::sys::free_bytes(&crate::models::dir()).unwrap_or(0),
            current: i.current,
            empty_dirs: i.empty_dirs.clone(),
        }
    }

    /// ワーカーがこの行の解析を始めた／終えた（None）
    pub fn set_current(&self, id: Option<u64>) {
        self.lock().current = id;
        self.changed();
    }

    // ------------------------------------------------ 検出と解析

    /// 自分で書いたパスとして覚える（監視で拾い直さない）
    pub fn mark_recent(&self, p: &Path) {
        let mut r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        r.retain(|_, t| t.elapsed() < Duration::from_secs(60));
        r.insert(path_key(p), Instant::now());
    }

    pub fn is_recent(&self, p: &Path) -> bool {
        let r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        r.get(&path_key(p)).map_or(false, |t| t.elapsed() < Duration::from_secs(60))
    }

    /// このパスを含む監視フォルダ（いちばん深いもの）
    fn folder_for(settings: &Settings, p: &Path) -> Option<Folder> {
        let k = path_key(p);
        settings
            .folders
            .iter()
            .filter(|f| k.starts_with(&format!("{}\\", path_key(&f.path))))
            .max_by_key(|f| path_key(&f.path).len())
            .cloned()
    }

    /// 整理対象に1件加える（すでにあれば何もしない）。auto = 監視で見つけた
    pub fn add_file(&self, path: &Path, auto: bool) -> Option<u64> {
        if !path.is_file() || self.is_recent(path) {
            return None;
        }
        let (id, analyze, size) = {
            let mut i = self.lock();
            let s = &i.settings;
            if plan::excluded(path, s.max_bytes()).is_some() {
                return None;
            }
            let stem = path.file_stem().and_then(|x| x.to_str()).unwrap_or("");
            if s.skip_conforming && naming::is_conforming_name(stem) {
                return None;
            }
            let key = path_key(path);
            if i.items.iter().any(|x| path_key(&x.path) == key) {
                return None;
            }
            // ひとまとまりで使うフォルダの中のファイルは扱わない（監視で見つけたとき）
            if let Some(f) = Self::folder_for(s, path) {
                if autoname::bundle::enclosing_bundle(&f.path, path).is_some() {
                    return None;
                }
            }
            let folder = Self::folder_for(s, path).unwrap_or_else(|| {
                let d = path.parent().unwrap_or(Path::new("")).to_path_buf();
                Folder { name: folder_display_name(&d), path: d, on: false }
            });
            let analyze = s.auto_analyze;
            let (type_key, type_label, kind) = kind_of(path);
            let id = i.next_id;
            i.next_id += 1;
            let item = Item {
                id,
                path: path.to_path_buf(),
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                folder: folder.name.clone(),
                folder_key: path_key(&folder.path),
                size: fs::metadata(path).map(|m| m.len()).unwrap_or(0),
                detected: now(),
                type_key,
                type_label,
                kind,
                status: if analyze { ItemStatus::Analyzing } else { ItemStatus::Pending },
                orig_stem: stem.to_string(),
                fresh: true,
                auto,
                ..Default::default()
            };
            let size = item.size;
            i.items.insert(0, item);
            (id, analyze, size)
        };
        // 中身が同じものがすでに一覧にあれば、解析せずに重複として扱う
        self.check_dups_now(size);
        if analyze {
            self.queue_job(id);
        }
        self.changed();
        Some(id)
    }

    fn queue_job(&self, id: u64) {
        let _ = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).send(id);
    }

    /// 解析を（やり直し）依頼する
    pub fn analyze(&self, id: u64) {
        {
            let mut i = self.lock();
            let Some(it) = i.items.iter_mut().find(|x| x.id == id) else { return };
            it.status = ItemStatus::Analyzing;
            it.dup_skipped = false;
        }
        self.queue_job(id);
        self.changed();
    }

    /// 指定したものをまとめて解析し直す（解析中のものはそのまま）。戻り値: 依頼した件数
    pub fn reanalyze(&self, ids: &[u64]) -> usize {
        let ids: Vec<u64> = {
            let mut i = self.lock();
            let mut v = Vec::new();
            for it in i.items.iter_mut().filter(|x| ids.contains(&x.id) && x.status != ItemStatus::Analyzing) {
                it.status = ItemStatus::Analyzing;
                it.dup_skipped = false;
                v.push(it.id);
            }
            v
        };
        for &id in &ids {
            self.queue_job(id);
        }
        self.changed();
        ids.len()
    }

    /// 解析待ち（自動解析が ON のとき）と、失敗したもの（include_failed）を解析し直す
    pub fn analyze_waiting(&self, include_failed: bool) {
        let ids: Vec<u64> = {
            let i = self.lock();
            let pending = i.settings.auto_analyze;
            i.items
                .iter()
                .filter(|x| (pending && x.status == ItemStatus::Pending) || (include_failed && x.status == ItemStatus::Failed))
                .map(|x| x.id)
                .collect()
        };
        for id in ids {
            self.analyze(id);
        }
    }

    /// 解析の材料（ワーカー用）。解析中でなければ None
    pub fn job_input(&self, id: u64) -> Option<(PathBuf, Settings, RuleSet, bool, HashSet<String>)> {
        let i = self.lock();
        let it = i.items.iter().find(|x| x.id == id && x.status == ItemStatus::Analyzing)?;
        // 他の提案と同じ名前にならないよう、予定の行き先を渡す
        let taken: HashSet<String> = i
            .items
            .iter()
            .filter(|x| x.id != id && x.status == ItemStatus::Ready)
            .filter_map(|x| {
                let dir = x.dest.clone().unwrap_or_else(|| x.path.parent().unwrap_or(Path::new("")).to_path_buf());
                x.suggestion.as_ref().map(|s| path_key(&dir.join(s)))
            })
            .collect();
        Some((it.path.clone(), i.settings.clone(), i.rules.clone(), i.engine.vision, taken))
    }

    /// 解析結果を一覧に反映する
    pub fn finish_job(&self, id: u64, st: plan::Status) {
        let mut notify: Option<(String, String)> = None;
        {
            let mut i = self.lock();
            let threshold = i.settings.threshold;
            let Some(pos) = i.items.iter().position(|x| x.id == id) else { return };
            let it = &mut i.items[pos];
            match st {
                plan::Status::Rename(p) => {
                    fill_ready(it, &p, threshold);
                    if it.auto {
                        notify = Some((it.name.clone(), format!("→ {}", it.suggestion.clone().unwrap_or_default())));
                    }
                }
                plan::Status::Hold { reason, summary } => {
                    it.status = ItemStatus::Hold;
                    it.read = None;
                    it.suggestion = None;
                    it.conf = 0;
                    it.checked = false;
                    it.dest = None;
                    it.dest_label = None;
                    it.extracted = vec![("種類".into(), it.kind.clone())];
                    if !summary.is_empty() {
                        it.extracted.push(("内容".into(), summary));
                    }
                    it.note = format!("{}。推測で命名せず、元の名前のまま残します。", reason.trim_end_matches('。'));
                    if it.auto {
                        notify = Some((it.name.clone(), "内容を読み取れないため、元の名前のまま保持します".into()));
                    }
                }
                plan::Status::Failed(msg) => {
                    it.status = ItemStatus::Failed;
                    it.read = None;
                    it.suggestion = None;
                    it.checked = false;
                    it.note = format!("解析できませんでした：{}", msg);
                }
                // 対象外・変更不要なら一覧から外す
                plan::Status::Same | plan::Status::Skipped(_) => {
                    i.items.remove(pos);
                }
            }
        }
        if let Some((title, body)) = notify {
            self.notify(&title, &body);
        }
        self.changed();
    }

    /// 新しいファイルの通知（画面を見ているときと、続けざまのときは出さない）
    fn notify(&self, name: &str, body: &str) {
        let Some(app) = self.app.get() else { return };
        if let Some(w) = app.get_webview_window("main") {
            if w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false) {
                return;
            }
        }
        {
            let mut last = self.last_notify.lock().unwrap_or_else(|e| e.into_inner());
            if last.map_or(false, |t| t.elapsed() < Duration::from_secs(6)) {
                return;
            }
            *last = Some(Instant::now());
        }
        use tauri_plugin_notification::NotificationExt;
        let _ = app.notification().builder().title(format!("新しいファイル：{}", name)).body(body).show();
    }

    // ------------------------------------------------ 一覧の操作

    fn edit_item(&self, id: u64, f: impl FnOnce(&mut Item, &Settings)) {
        {
            let mut i = self.lock();
            let s = i.settings.clone();
            if let Some(it) = i.items.iter_mut().find(|x| x.id == id) {
                f(it, &s);
            }
        }
        self.changed();
    }

    pub fn set_checked(&self, id: u64, checked: bool) {
        self.edit_item(id, |it, _| it.checked = checked && it.status == ItemStatus::Ready);
    }

    pub fn clear_checks(&self) {
        {
            let mut i = self.lock();
            for it in &mut i.items {
                it.checked = false;
            }
        }
        self.changed();
    }

    /// 行の現在のファイルの場所（プレビュー用）
    pub fn item_path(&self, id: u64) -> Option<PathBuf> {
        self.lock().items.iter().find(|x| x.id == id).map(|x| x.path.clone())
    }

    pub fn mark_seen(&self, id: u64) {
        let was = self.lock().items.iter().any(|x| x.id == id && x.fresh);
        if was {
            self.edit_item(id, |it, _| it.fresh = false);
        }
    }

    pub fn set_suggestion(&self, id: u64, text: String) {
        self.edit_item(id, |it, _| {
            if it.status == ItemStatus::Ready && !text.trim().is_empty() {
                it.suggestion = Some(text.trim().to_string());
                it.edited = true;
            }
        });
    }

    /// 振り分け先を手で変える（None = 移動しない）
    pub fn set_dest(&self, id: u64, dest: Option<PathBuf>) {
        self.edit_item(id, |it, _| {
            let src_dir = it.path.parent().map(Path::to_path_buf).unwrap_or_default();
            it.dest = dest.filter(|d| !same_path(d, &src_dir));
            it.dest_label = it.dest.as_deref().map(rules::dest_label);
            it.dest_reason = if it.dest.is_some() { "手動で変更".into() } else { "移動しない（手動で変更）".into() };
            it.dest_manual = true;
            it.rule_id = None;
            if let Some(d) = &it.dest {
                if !it.candidates.iter().any(|c| same_path(&c.path, d)) {
                    it.candidates.insert(0, DestOpt { path: d.clone(), label: rules::dest_label(d) });
                }
            }
        });
    }

    /// チェックしたもの（または指定）を改名・移動する
    pub fn apply(&self, ids: &[u64]) -> ApplyResult {
        let mut res = ApplyResult::default();
        let (planned, snaps): (Vec<Planned>, Vec<Item>) = {
            let i = self.lock();
            let s = &i.settings;
            i.items
                .iter()
                .filter(|x| ids.contains(&x.id) && x.status == ItemStatus::Ready && x.suggestion.is_some())
                .map(|x| {
                    let ext = item_ext(x);
                    let stem = stem_of_suggestion(x.suggestion.as_deref().unwrap_or(""), &ext);
                    let src_dir = x.path.parent().map(Path::to_path_buf).unwrap_or_default();
                    let dest = if s.auto_sort { x.dest.clone() } else { None };
                    let rule = if dest.is_some() { x.rule_id.clone() } else { None };
                    (Planned { src: x.path.clone(), dir: dest.unwrap_or(src_dir), stem, rule, ext: x.new_ext.clone() }, x.clone())
                })
                .unzip()
        };
        if planned.is_empty() {
            return res;
        }
        let applied = plan::apply_plan(&planned);
        res.errors = applied.errors;
        let pairs: Vec<(PathBuf, PathBuf)> = applied.done.iter().map(|d| (d.old.clone(), d.new.clone())).collect();
        if self.lock().settings.analysis_log {
            for (old, new) in &pairs {
                if let Some(x) = snaps.iter().find(|x| path_key(&x.path) == path_key(old)) {
                    crate::alog::applied(old, new, x.suggestion.as_deref(), x.edited, x.dest_manual);
                }
            }
        }
        for (old, new) in &pairs {
            self.mark_recent(new);
            // ルールの提案の材料（解析ログの設定とは別に、手元に残す）
            if let Some(x) = snaps.iter().find(|x| path_key(&x.path) == path_key(old)) {
                let _ = autoname::suggest::record(autoname::suggest::Record {
                    when: now(),
                    file: new.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    is_image: extract::is_image(new),
                    fields: x.fields.clone().unwrap_or_default(),
                    rule: x.rule_id.clone(),
                    dir: new.parent().map(Path::to_path_buf).unwrap_or_default(),
                    src_dir: old.parent().map(Path::to_path_buf).unwrap_or_default(),
                    manual: x.dest_manual,
                });
            }
        }
        res.done = pairs.len();
        res.moved = pairs.iter().filter(|(o, n)| !same_path(o.parent().unwrap_or(o), n.parent().unwrap_or(n))).count();
        let batch = match history::record_done(applied.done) {
            Ok(b) => b,
            Err(e) => {
                res.errors.push(format!("履歴を保存できません: {:#}", e));
                0
            }
        };
        let entries: Vec<(u64, PathBuf)> =
            history::load().into_iter().filter(|e| e.batch == batch && e.state == history::State::Done).map(|e| (e.id, e.old)).collect();
        {
            let mut i = self.lock();
            for (old, _) in &pairs {
                let key = path_key(old);
                if let Some(snap) = snaps.iter().find(|x| path_key(&x.path) == key) {
                    if let Some((hid, _)) = entries.iter().find(|(_, o)| path_key(o) == key) {
                        i.snapshots.insert(*hid, snap.clone());
                    }
                }
                i.items.retain(|x| path_key(&x.path) != key);
            }
            // 控えは直近のものだけ残す
            if i.snapshots.len() > 2000 {
                let mut keys: Vec<u64> = i.snapshots.keys().copied().collect();
                keys.sort();
                for k in &keys[..keys.len() - 2000] {
                    i.snapshots.remove(k);
                }
            }
        }
        self.changed();
        res
    }

    /// 元の名前のまま残す（履歴に「スキップ」）
    /// ごみ箱へ送り、一覧から外す（解析中のものも）。戻り値: (送った件数, 送れなかったものの名前と理由)
    pub fn trash(&self, ids: &[u64]) -> (usize, Vec<String>) {
        let targets: Vec<(u64, PathBuf, String)> = self
            .lock()
            .items
            .iter()
            .filter(|x| ids.contains(&x.id))
            .map(|x| (x.id, x.path.clone(), x.name.clone()))
            .collect();
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for (id, path, name) in targets {
            match autoname::shell::trash(&path) {
                Ok(()) => done.push(id),
                Err(e) => failed.push(format!("{}（{}）", name, e)),
            }
        }
        if !done.is_empty() {
            self.lock().items.retain(|x| !done.contains(&x.id));
            self.changed();
        }
        (done.len(), failed)
    }

    pub fn skip(&self, id: u64) -> Result<String> {
        let it = {
            let mut i = self.lock();
            let pos = i.items.iter().position(|x| x.id == id).context("見つかりません")?;
            i.items.remove(pos)
        };
        history::record_skip(vec![it.path.clone()])?;
        if self.lock().settings.analysis_log {
            crate::alog::skipped(&it.path, &format!("{:?}", it.status));
        }
        self.changed();
        Ok(it.name)
    }

    /// 履歴から1件元に戻す。ファイルは整理対象へ未チェックで戻る
    pub fn undo(&self, hid: u64) -> Result<String> {
        let applied = history::load().into_iter().find(|e| e.id == hid).and_then(|e| e.new);
        let restored = history::undo(hid)?;
        if let Some(p) = applied {
            autoname::suggest::forget(&p);
        }
        self.mark_recent(&restored);
        let snap = self.lock().snapshots.remove(&hid);
        match snap {
            Some(mut it) => {
                it.path = restored.clone();
                it.name = restored.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                it.checked = false;
                it.fresh = false;
                it.auto = false;
                {
                    let mut i = self.lock();
                    let key = path_key(&restored);
                    i.items.retain(|x| path_key(&x.path) != key);
                    i.items.insert(0, it);
                }
                self.changed();
            }
            None => {
                // 控えがない（古い履歴）なら解析し直す
                self.recent.lock().unwrap_or_else(|e| e.into_inner()).remove(&path_key(&restored));
                self.add_file(&restored, false);
                self.mark_recent(&restored);
            }
        }
        Ok(restored.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
    }

    pub fn history_rows(&self) -> Vec<HistRow> {
        history::load()
            .into_iter()
            .rev()
            .take(500)
            .map(|e| {
                let moved = e.moved();
                HistRow {
                    id: e.id,
                    state: match e.state {
                        history::State::Done => "done",
                        history::State::Skip => "skip",
                        history::State::Undone => "undone",
                    }
                    .into(),
                    old_name: e.old.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    new_name: e.new.as_ref().and_then(|n| n.file_name()).map(|n| n.to_string_lossy().into_owned()),
                    folder: e.old.parent().map(folder_display_name).unwrap_or_default(),
                    dest: if moved { e.new.as_ref().and_then(|n| n.parent()).map(rules::dest_label) } else { None },
                    when: e.when,
                }
            })
            .collect()
    }

    // ------------------------------------------------ 設定

    /// 設定を変える（画面から一部の項目だけ送られてくる）
    pub fn update_settings(&self, patch: serde_json::Value) -> Result<()> {
        let (old, new) = {
            let mut i = self.lock();
            let old = i.settings.clone();
            let mut v = serde_json::to_value(&old)?;
            if let (Some(o), Some(p)) = (v.as_object_mut(), patch.as_object()) {
                for (k, val) in p {
                    o.insert(k.clone(), val.clone());
                }
            }
            let mut new: Settings = serde_json::from_value(v).context("設定の値が不正です")?;
            new.threshold = new.threshold.clamp(50, 95);
            new.name_format = new.name_format.min(NAME_FORMATS.len() - 1);
            i.settings = new.clone();
            (old, new)
        };
        new.save();
        if old.ocr_lang != new.ocr_lang {
            autoname::ocr::set_language(&new.ocr_lang);
        }
        if old.threshold != new.threshold {
            let mut i = self.lock();
            for it in i.items.iter_mut().filter(|x| x.status == ItemStatus::Ready) {
                it.checked = it.conf >= new.threshold;
            }
        }
        if old.name_format != new.name_format || old.date_prefix != new.date_prefix {
            self.rerender();
        }
        if old.auto_mkdir != new.auto_mkdir {
            self.redecide();
        }
        let watch_changed = old.subfolders != new.subfolders
            || old.paused != new.paused
            || old.folders.iter().map(|f| (path_key(&f.path), f.on)).collect::<Vec<_>>()
                != new.folders.iter().map(|f| (path_key(&f.path), f.on)).collect::<Vec<_>>();
        if watch_changed {
            crate::watch::reconfigure(self);
        }
        if old.resident != new.resident {
            crate::set_autostart(self.app.get(), new.resident);
        }
        if old.engine != new.engine || old.local_model != new.local_model {
            // 使わなくなった内蔵エンジンは止めて、メモリを空ける
            crate::engine::stop_builtin();
            crate::engine::clear_failure();
        }
        if old.engine != new.engine || old.local_model != new.local_model || old.model != new.model || old.ollama_url != new.ollama_url {
            self.refresh_engine();
        }
        if !old.auto_analyze && new.auto_analyze {
            self.analyze_waiting(false);
        }
        self.changed();
        Ok(())
    }

    /// 提案名を今の命名形式で作り直す（手直ししたものはそのまま）
    fn rerender(&self) {
        let mut i = self.lock();
        let t = i.settings.template();
        for it in i.items.iter_mut().filter(|x| x.status == ItemStatus::Ready && !x.edited) {
            if let Some(f) = &it.fields {
                if let Some(stem) = naming::sanitize(&naming::render(&t, f, &it.orig_stem, DateStyle::Hyphen)) {
                    it.suggestion = Some(with_ext(&stem, &item_ext(it)));
                }
            }
        }
    }

    /// 振り分け先を今の整理ルールで決め直す（手で変えたものはそのまま）
    fn redecide(&self) {
        let mut i = self.lock();
        let rules = i.rules.clone();
        let auto_mkdir = i.settings.auto_mkdir;
        for it in i.items.iter_mut().filter(|x| x.status == ItemStatus::Ready && !x.dest_manual) {
            let Some(f) = it.fields.clone() else { continue };
            let m = MatchInput { fields: &f, text: &it.snippet, file_name: &it.name, is_image: extract::is_image(&it.path) };
            let d = rules.decide(&m, auto_mkdir);
            let src_dir = it.path.parent().map(Path::to_path_buf).unwrap_or_default();
            set_decision(it, d.dest.filter(|p| !same_path(p, &src_dir)), d.reason, d.rule_id, d.candidates);
        }
    }

    // ------------------------------------------------ 監視フォルダ

    /// 監視フォルダを加える。戻り値: 今あるファイルの数（整理対象に加えるか聞くため）
    pub fn add_folder(&self, path: PathBuf) -> Result<usize> {
        {
            let mut i = self.lock();
            if i.settings.folders.iter().any(|f| same_path(&f.path, &path)) {
                bail!("「{}」はすでに監視フォルダです", folder_display_name(&path));
            }
            i.settings.folders.push(Folder { name: folder_display_name(&path), path: path.clone(), on: true });
            i.settings.save();
        }
        crate::watch::reconfigure(self);
        self.changed();
        Ok(self.folder_files(&path).len())
    }

    pub fn remove_folder(&self, index: usize) {
        {
            let mut i = self.lock();
            if index < i.settings.folders.len() {
                i.settings.folders.remove(index);
                i.settings.save();
            }
        }
        crate::watch::reconfigure(self);
        self.changed();
    }

    /// 監視フォルダに今あるファイル。「サブフォルダも監視」なら中もたどる。
    /// ただし整理ルールの移動先（例: ダウンロード › インストーラー）は、整理し終えたものなので見ない
    fn folder_files(&self, path: &Path) -> Vec<PathBuf> {
        let (recurse, skip) = {
            let i = self.lock();
            (i.settings.subfolders, dest_skips(&i.rules))
        };
        list_files(path, recurse, &skip)
    }

    // ------------------------------------------------ 片付けの候補（重複・空のフォルダ）

    /// 変化があったら、重複と空のフォルダを探し直す（裏のスレッドで回し続ける）
    pub fn tidy_loop(&self) {
        let mut last = Instant::now() - Duration::from_secs(3600);
        loop {
            std::thread::sleep(Duration::from_secs(3));
            // 変化がなくても、エクスプローラーでの削除などに追いつくため1分ごとに
            if self.tidy_dirty.swap(false, Ordering::Relaxed) || last.elapsed() > Duration::from_secs(60) {
                last = Instant::now();
                self.tidy_pass();
            }
        }
    }

    fn tidy_pass(&self) {
        let (paths, folders, recurse, skip) = {
            let i = self.lock();
            let paths: Vec<PathBuf> = i.items.iter().map(|x| x.path.clone()).collect();
            let folders: Vec<PathBuf> = i.settings.folders.iter().filter(|f| f.on).map(|f| f.path.clone()).collect();
            (paths, folders, i.settings.subfolders, dest_skips(&i.rules))
        };
        // 重複: 残す方のパス（キーはパス）
        let groups = {
            let mut cache = self.dup_cache.lock().unwrap_or_else(|e| e.into_inner());
            autoname::dupes::find(&paths, &mut cache)
        };
        let mut empties: Vec<PathBuf> = folders.iter().flat_map(|f| autoname::emptydirs::find(f, recurse, &skip)).collect();
        empties.sort();
        empties.dedup();
        let diff = {
            let mut i = self.lock();
            let mut diff = self.apply_dups(&mut i, &groups, None);
            if i.empty_dirs != empties {
                i.empty_dirs = empties;
                diff = true;
            }
            diff
        };
        if diff {
            self.changed();
        }
    }

    /// 重複の結果を一覧に反映する。only が Some なら、そのパスの行だけを見直す（ほかの行の重複はそのまま）。
    /// 重複とわかった行は、まだ解析していなければ解析せずに「重複」として残す（削除候補）。
    /// 重複でなくなった行で、解析を飛ばしていたものは解析し直す。戻り値: 変わったか
    fn apply_dups(&self, i: &mut Inner, groups: &[Vec<PathBuf>], only: Option<&HashSet<String>>) -> bool {
        let mut keep_of: HashMap<String, PathBuf> = HashMap::new();
        for g in groups {
            for p in &g[1..] {
                keep_of.insert(path_key(p), g[0].clone());
            }
        }
        let current = i.current;
        let mut requeue = Vec::new();
        let mut diff = false;
        for it in i.items.iter_mut() {
            let k = path_key(&it.path);
            if only.map_or(false, |o| !o.contains(&k)) {
                continue;
            }
            let new = keep_of.get(&k).cloned();
            if it.dup_of == new {
                continue;
            }
            diff = true;
            match &new {
                Some(keep) => {
                    // うっかり改名・移動しないようチェックを外す。まだ解析していなければ解析しない
                    it.checked = false;
                    let waiting = matches!(it.status, ItemStatus::Pending | ItemStatus::Analyzing) && current != Some(it.id);
                    if waiting {
                        it.status = ItemStatus::Hold;
                        it.dup_skipped = true;
                        it.read = None;
                        it.suggestion = None;
                        it.conf = 0;
                        it.dest = None;
                        it.dest_label = None;
                        it.extracted = vec![("種類".into(), it.kind.clone())];
                        it.note = format!(
                            "中身が「{}」とまったく同じなので、解析しません。要らなければ削除できます。",
                            keep.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                        );
                    }
                }
                None if it.dup_skipped => {
                    // 残す方になった（もう一方を消した など）ので、解析する
                    it.dup_skipped = false;
                    it.status = ItemStatus::Analyzing;
                    requeue.push(it.id);
                }
                None => {}
            }
            it.dup_of = new;
        }
        for id in requeue {
            self.queue_job(id);
        }
        diff
    }

    /// 一覧に加えたファイルと同じ大きさのものがあれば、その場で中身を比べる（解析の前に重複を外すため）
    fn check_dups_now(&self, size: u64) {
        if size == 0 {
            return;
        }
        let paths: Vec<PathBuf> = self.lock().items.iter().filter(|x| x.size == size).map(|x| x.path.clone()).collect();
        if paths.len() < 2 {
            return;
        }
        let groups = {
            let mut cache = self.dup_cache.lock().unwrap_or_else(|e| e.into_inner());
            autoname::dupes::find(&paths, &mut cache)
        };
        let only: HashSet<String> = paths.iter().map(|p| path_key(p)).collect();
        let mut i = self.lock();
        self.apply_dups(&mut i, &groups, Some(&only));
    }

    /// 削除候補の空のフォルダをごみ箱へ送る（いまの候補にあるものだけ）。戻り値: (送った数, 送れなかったもの)
    pub fn trash_dirs(&self, dirs: &[PathBuf]) -> (usize, Vec<String>) {
        let targets: Vec<PathBuf> = {
            let i = self.lock();
            dirs.iter().filter(|d| i.empty_dirs.iter().any(|e| same_path(e, d))).cloned().collect()
        };
        let mut done = 0;
        let mut failed = Vec::new();
        for d in &targets {
            match autoname::shell::trash_empty_dir(d) {
                Ok(()) => done += 1,
                Err(e) => failed.push(format!("{}（{}）", d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), e)),
            }
        }
        {
            let mut i = self.lock();
            i.empty_dirs.retain(|e| e.is_dir());
        }
        self.changed();
        (done, failed)
    }

    /// 監視フォルダに今あるファイルを整理対象に加える。戻り値: 加えた数
    pub fn scan_folder(&self, path: &Path) -> usize {
        let files = self.folder_files(path);
        let order = plan::processing_order(&files);
        let mut n = 0;
        for idx in order {
            if self.add_file(&files[idx], false).is_some() {
                n += 1;
            }
        }
        n
    }

    // ------------------------------------------------ 整理ルール

    pub fn rule_rows(&self) -> Vec<RuleRow> {
        let rules = self.lock().rules.clone();
        rules
            .rules
            .iter()
            .enumerate()
            .map(|(index, r)| RuleRow {
                index,
                on: r.on,
                cond: r.describe(),
                sub: r.note.clone(),
                dest: rules::dest_display(&r.dest),
                count: history::rule_count_this_month(&r.id),
                rule: r.clone(),
            })
            .collect()
    }

    fn edit_rules(&self, f: impl FnOnce(&mut RuleSet) -> Result<()>) -> Result<()> {
        {
            let mut i = self.lock();
            f(&mut i.rules)?;
            i.rules.save()?;
        }
        self.redecide();
        self.changed();
        Ok(())
    }

    pub fn set_rule_on(&self, index: usize, on: bool) -> Result<()> {
        self.edit_rules(|rs| {
            rs.rules.get_mut(index).context("ルールが見つかりません")?.on = on;
            Ok(())
        })
    }

    /// ルールを保存する（index が None なら追加。無効ルールより上の末尾に入れる）
    pub fn save_rule(&self, index: Option<usize>, mut rule: Rule) -> Result<()> {
        let clean = |v: &mut Vec<String>| {
            *v = v.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        };
        clean(&mut rule.types);
        clean(&mut rule.org_kinds);
        clean(&mut rule.keywords);
        clean(&mut rule.filename);
        if rule.types.is_empty() && rule.org_kinds.is_empty() && rule.keywords.is_empty() && rule.filename.is_empty() {
            bail!("条件（種別・発行元の種類・キーワード・ファイル名）を1つ以上入れてください");
        }
        if rule.dest.trim().is_empty() {
            bail!("移動先を入れてください");
        }
        self.edit_rules(|rs| {
            match index {
                Some(ix) => {
                    let r = rs.rules.get_mut(ix).context("ルールが見つかりません")?;
                    rule.id = r.id.clone();
                    *r = rule;
                }
                None => {
                    rule.id = format!("user-{}", now());
                    let pos = rs.rules.iter().rposition(|r| r.on).map_or(rs.rules.len(), |p| p + 1);
                    rs.rules.insert(pos, rule);
                }
            }
            Ok(())
        })
    }

    pub fn delete_rule(&self, index: usize) -> Result<()> {
        self.edit_rules(|rs| {
            if index >= rs.rules.len() {
                bail!("ルールが見つかりません");
            }
            rs.rules.remove(index);
            Ok(())
        })
    }

    pub fn move_rule(&self, index: usize, up: bool) -> Result<()> {
        self.edit_rules(|rs| {
            let to = if up { index.checked_sub(1) } else { Some(index + 1) };
            if let Some(to) = to.filter(|t| *t < rs.rules.len()) {
                rs.rules.swap(index, to);
            }
            Ok(())
        })
    }

    // ------------------------------------------------ ルールの提案

    /// 記録から作った提案（数えるだけ。すぐ返る）。前に LLM でまとめた答えが同じ材料のものなら、それも反映する
    pub fn proposals(&self) -> Vec<autoname::suggest::Proposal> {
        use autoname::suggest;
        let rs = self.lock().rules.clone();
        let ps = suggest::propose(&suggest::load(), &rs, &suggest::dismissed());
        if let Some((_, user)) = suggest::refine_prompt(&ps, &rs) {
            if let Some((q, a)) = self.refined.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                if q == user {
                    return suggest::refine_apply(ps, &a);
                }
            }
        }
        ps
    }

    /// 似た種別の提案を LLM でまとめ、ルール名・フォルダ名を付ける（数秒〜数十秒）。エンジンが使えなければ数えただけのもの
    pub fn refine_proposals(&self) -> Vec<autoname::suggest::Proposal> {
        use autoname::suggest;
        let rs = self.lock().rules.clone();
        let ps = suggest::propose(&suggest::load(), &rs, &suggest::dismissed());
        let Some((system, user)) = suggest::refine_prompt(&ps, &rs) else { return ps };
        if let Some((q, a)) = self.refined.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            if q == user {
                return suggest::refine_apply(ps, &a);
            }
        }
        let s = self.settings();
        let eng = self.engine_status();
        if !eng.ready() {
            return ps;
        }
        let (url, model) = if s.engine == crate::engine::OLLAMA {
            (s.ollama_url.clone(), s.model.clone())
        } else {
            match crate::engine::builtin_url(&s.local_model) {
                Some(u) => (u, eng.model.clone()),
                None => return ps,
            }
        };
        match autoname::llm::chat_json(&url, &model, &system, &user, 600) {
            Ok(a) => {
                *self.refined.lock().unwrap_or_else(|e| e.into_inner()) = Some((user, a.clone()));
                suggest::refine_apply(ps, &a)
            }
            Err(_) => ps,
        }
    }

    /// 提案を受け入れる（ルールを足す・直す・無効にする）
    pub fn accept_proposal(&self, kind: &str, rule: Rule, target: Option<String>) -> Result<()> {
        let index = match &target {
            Some(id) => Some(self.lock().rules.rules.iter().position(|r| &r.id == id).context("対象のルールが見つかりません（消されたかもしれません）")?),
            None => None,
        };
        match (kind, index) {
            ("disable", Some(ix)) => self.set_rule_on(ix, false),
            ("new", _) => self.save_rule(None, rule),
            (_, Some(ix)) => self.save_rule(Some(ix), rule),
            _ => bail!("提案の内容が正しくありません"),
        }
    }

    // ------------------------------------------------ エンジン

    /// 今の設定のエンジンの状態（起動などはしない）
    pub fn engine_status(&self) -> EngineStatus {
        let s = self.settings();
        if s.engine == crate::engine::OLLAMA {
            crate::engine::ollama_status(&s.ollama_url, &s.model)
        } else {
            crate::engine::builtin_status(&s.local_model)
        }
    }

    pub fn refresh_engine(&self) -> EngineStatus {
        let s = self.settings();
        if s.engine != crate::engine::OLLAMA && crate::engine::should_autostart(&s.local_model) {
            // 内蔵エンジンは裏で起動し、終わったらもう一度状態を確かめる
            let app = self.app.get().cloned();
            crate::engine::start_builtin(&s.local_model, move || {
                if let Some(app) = app {
                    use tauri::Manager;
                    app.state::<std::sync::Arc<Core>>().refresh_engine();
                }
            });
        }
        let st = self.engine_status();
        let became_ok = {
            let mut i = self.lock();
            let was_ok = i.engine.ready();
            i.engine = st.clone();
            !was_ok && st.ready()
        };
        if became_ok {
            // つながったら、エンジン未接続で失敗していたものを解析し直す
            self.analyze_waiting(true);
        }
        self.changed();
        st
    }
}

fn set_decision(it: &mut Item, dest: Option<PathBuf>, reason: String, rule_id: Option<String>, cands: Vec<PathBuf>) {
    it.dest_label = dest.as_deref().map(rules::dest_label);
    it.candidates = cands.into_iter().map(|p| DestOpt { label: rules::dest_label(&p), path: p }).collect();
    if let Some(d) = &dest {
        if !it.candidates.iter().any(|c| same_path(&c.path, d)) {
            it.candidates.insert(0, DestOpt { path: d.clone(), label: rules::dest_label(d) });
        }
    }
    it.dest = dest;
    it.dest_reason = reason;
    it.rule_id = rule_id;
    it.dest_manual = false;
}

fn fill_ready(it: &mut Item, p: &Proposal, threshold: u8) {
    it.status = ItemStatus::Ready;
    it.read = Some(p.read_summary());
    it.fields = Some(p.fields.clone());
    it.snippet = p.snippet.clone();
    it.new_ext = p.ext.clone();
    it.suggestion = Some(with_ext(&p.stem, &item_ext(it)));
    it.edited = false;
    it.conf = p.score;
    it.checked = p.score >= threshold;
    it.extracted = p.extracted().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    it.note = note_text(p.via, &p.reasons);
    set_decision(it, p.dest.clone(), p.dest_reason.clone(), p.rule_id.clone(), p.candidates.clone());
}

/// フォルダ直下のファイル（一時ファイル・隠しファイルを除く）
/// サブフォルダをたどる深さと、一度に拾うファイル数の上限
const MAX_DEPTH: usize = 8;
const MAX_FILES: usize = 5000;

/// 整理ルールの移動先の、{year} などの変数より前の部分（例: {documents}/請求書/{year} → ドキュメント\請求書）。
/// 整理し終えたものが入るので、監視・空のフォルダ探しでは見ない
fn dest_skips(rules: &RuleSet) -> Vec<PathBuf> {
    let empty = Fields::default();
    rules
        .rules
        .iter()
        .filter(|r| r.on)
        .map(|r| {
            let d = r.dest.trim().replace('\\', "/");
            let start = if d.starts_with('{') { d.find('}').map_or(0, |p| p + 1) } else { 0 };
            let fixed = match d[start..].find('{') {
                Some(p) => d[..start + p].rsplit_once('/').map_or(&d[..start], |(a, _)| a).to_string(),
                None => d.clone(),
            };
            rules::resolve_dest(&fixed, &empty)
        })
        .collect()
}

/// フォルダにあるファイル。recurse ならサブフォルダも。
/// skip（整理ルールの移動先など）の中と、隠しフォルダ（.git など）は見ない
pub fn list_files(dir: &Path, recurse: bool, skip: &[PathBuf]) -> Vec<PathBuf> {
    let skip: Vec<String> = skip.iter().map(|p| path_key(p)).filter(|k| !k.is_empty() && *k != path_key(dir)).collect();
    let mut v = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_file() {
                v.push(p);
            } else if ft.is_dir() && recurse && depth < MAX_DEPTH {
                let hidden = p.file_name().and_then(|n| n.to_str()).map_or(false, |n| n.starts_with('.'));
                let k = path_key(&p);
                // ひとまとまりで使うフォルダ（ドライバー・保存した Web ページの部品・展開したアプリなど）には入らない
                if !hidden && !skip.iter().any(|s| k == *s || k.starts_with(&format!("{}\\", s))) && autoname::bundle::bundle_kind(&p).is_none() {
                    stack.push((p, depth + 1));
                }
            }
        }
        if v.len() >= MAX_FILES {
            break;
        }
    }
    v.retain(|p| !crate::watch::is_temp(p) && plan::excluded(p, None).is_none());
    v.sort();
    v.truncate(MAX_FILES);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestion_keeps_original_extension() {
        assert_eq!(stem_of_suggestion("2026-11-25_請求書.pdf", "pdf"), "2026-11-25_請求書");
        assert_eq!(stem_of_suggestion("2026-11-25_請求書.PDF", "pdf"), "2026-11-25_請求書");
        // 拡張子を消して手直しした場合も元の拡張子のまま
        assert_eq!(stem_of_suggestion("請求書", "pdf"), "請求書");
    }

    #[test]
    fn template_without_date() {
        let s = Settings { date_prefix: false, ..Default::default() };
        assert!(!s.template().contains("{date}"));
        assert!(!s.template().starts_with('_'));
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_of(Path::new("a.PDF")).0, "pdf");
        assert_eq!(kind_of(Path::new("a.jpeg")).1, "JPG");
        assert_eq!(kind_of(Path::new("a.zip")).2, "圧縮ファイル");
    }
}
