//! autoname 常駐アプリ（Tauri）。
//! 画面は ui/（モックの HTML/CSS を流用）、処理は中核ライブラリ autoname と core.rs が受け持つ。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod alog;
mod core;
mod engine;
mod models;
mod search;
mod sys;
mod watch;
mod worker;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use autoname::rules::{self, Rule};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, WindowEvent};

use crate::core::{ApplyResult, Core, HistRow, RuleRow, Snapshot};
use crate::engine::EngineStatus;

type CoreState<'a> = tauri::State<'a, Arc<Core>>;

const TRAY_ICON: &[u8] = include_bytes!("../icons/tray.png");
const TRAY_ICON_PAUSED: &[u8] = include_bytes!("../icons/tray-paused.png");

fn err(e: anyhow::Error) -> String {
    format!("{:#}", e)
}

// ---------------------------------------------------------------- 画面からの命令

#[tauri::command]
fn get_state(core: CoreState) -> Snapshot {
    core.snapshot()
}

#[tauri::command]
fn set_settings(core: CoreState, patch: serde_json::Value) -> Result<(), String> {
    core.update_settings(patch).map_err(err)
}

#[tauri::command]
fn set_checked(core: CoreState, id: u64, checked: bool) {
    core.set_checked(id, checked)
}

#[tauri::command]
fn clear_checks(core: CoreState) {
    core.clear_checks()
}

#[tauri::command]
fn mark_seen(core: CoreState, id: u64) {
    core.mark_seen(id)
}

#[tauri::command]
fn set_suggestion(core: CoreState, id: u64, text: String) {
    core.set_suggestion(id, text)
}

#[tauri::command]
fn set_dest(core: CoreState, id: u64, dest: Option<String>) {
    core.set_dest(id, dest.map(PathBuf::from))
}

/// メイン画面を親にしたフォルダ選択（親がないと画面の後ろに隠れることがある）
fn folder_dialog(app: &AppHandle, title: &str) -> rfd::FileDialog {
    let d = rfd::FileDialog::new().set_title(title);
    match app.get_webview_window("main") {
        Some(w) => d.set_parent(&w),
        None => d,
    }
}

/// メイン画面を親にした「はい／いいえ」の確認。戻り値: はいを選んだか
fn ask(app: &AppHandle, text: impl Into<String>) -> bool {
    let mut d = rfd::MessageDialog::new().set_title("Refile Factory").set_description(text).set_buttons(rfd::MessageButtons::YesNo);
    if let Some(w) = app.get_webview_window("main") {
        d = d.set_parent(&w);
    }
    d.show() == rfd::MessageDialogResult::Yes
}

/// 振り分け先をフォルダ選択で決める
#[tauri::command(async)]
fn pick_dest(app: AppHandle, core: CoreState<'_>, id: u64) -> Option<String> {
    let start = dirs::document_dir().unwrap_or_default();
    let dir = folder_dialog(&app, "振り分け先フォルダを選ぶ").set_directory(start).pick_folder()?;
    core.set_dest(id, Some(dir.clone()));
    Some(rules::dest_label(&dir))
}

#[tauri::command(async)]
fn apply(core: CoreState<'_>, ids: Vec<u64>) -> ApplyResult {
    core.apply(&ids)
}

#[tauri::command]
fn skip(core: CoreState, id: u64) -> Result<String, String> {
    core.skip(id).map_err(err)
}

#[tauri::command]
fn analyze(core: CoreState, id: u64) {
    core.analyze(id)
}

#[tauri::command]
fn reanalyze(core: CoreState, ids: Vec<u64>) -> usize {
    core.reanalyze(&ids)
}

#[derive(Clone, serde::Serialize)]
struct PreviewData {
    /// "image" | "text" | "none"
    kind: &'static str,
    /// 縮小画像の data URI
    src: Option<String>,
    text: Option<String>,
}

/// 縮小画像の長辺（詳細ペインの幅の2倍強。高DPIでもぼけない）
const PREVIEW_PX: u32 = 560;

fn make_preview(path: &std::path::Path) -> PreviewData {
    use base64::Engine;
    use autoname::preview::{self, Preview};
    // 同じファイル（場所・更新時刻・サイズが同じ）は作り直さない
    static CACHE: Mutex<Vec<((PathBuf, Option<std::time::SystemTime>, u64), PreviewData)>> = Mutex::new(Vec::new());
    let meta = std::fs::metadata(path).ok();
    let key = (path.to_path_buf(), meta.as_ref().and_then(|m| m.modified().ok()), meta.as_ref().map_or(0, |m| m.len()));
    if let Some((_, p)) = CACHE.lock().unwrap().iter().find(|(k, _)| *k == key) {
        return p.clone();
    }
    let data = match preview::make(path, PREVIEW_PX) {
        Preview::Image { mime, bytes } => PreviewData {
            kind: "image",
            src: Some(format!("data:{};base64,{}", mime, base64::engine::general_purpose::STANDARD.encode(bytes))),
            text: None,
        },
        Preview::Text(t) => PreviewData { kind: "text", src: None, text: Some(t) },
        Preview::None => PreviewData { kind: "none", src: None, text: None },
    };
    if meta.is_some() {
        let mut c = CACHE.lock().unwrap();
        if c.len() >= 40 {
            c.remove(0);
        }
        c.push((key, data.clone()));
    }
    data
}

#[tauri::command]
async fn preview(core: tauri::State<'_, Arc<Core>>, id: u64) -> Result<PreviewData, String> {
    let path = core.item_path(id).ok_or("見つかりません")?;
    tauri::async_runtime::spawn_blocking(move || make_preview(&path)).await.map_err(|e| e.to_string())
}

/// 解析ログのフォルダをエクスプローラーで開く
#[tauri::command]
fn open_logs() -> Result<(), String> {
    let d = alog::dir();
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    std::process::Command::new("explorer.exe").arg(&d).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

/// フォルダをエクスプローラーで開く。まだ無いフォルダ（これから作る振り分け先）は、ある所までさかのぼって開く
#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let p = std::path::PathBuf::from(&path);
    // フォルダだけを開く（ファイルを渡されても実行しない）
    let dir = p.ancestors().find(|a| a.is_dir()).ok_or("フォルダが見つかりません")?;
    std::process::Command::new("explorer.exe").arg(dir).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

/// 一覧のファイルを既定のアプリで開く。実行ファイルは開かず、エクスプローラーで場所を表示する。
/// 戻り値: 場所の表示にしたなら true
#[tauri::command]
fn open_file(core: CoreState, id: u64) -> Result<bool, String> {
    let p = core.item_path(id).ok_or("一覧にありません")?;
    if autoname::shell::runs_when_opened(&p) {
        autoname::shell::reveal(&p).map_err(err)?;
        return Ok(true);
    }
    autoname::shell::open(&p).map_err(err)?;
    Ok(false)
}

/// 一覧のファイルを、開くアプリを選んで開く
#[tauri::command]
async fn open_file_with(core: CoreState<'_>, id: u64) -> Result<(), String> {
    let p = core.item_path(id).ok_or("一覧にありません")?;
    tauri::async_runtime::spawn_blocking(move || autoname::shell::open_with(&p)).await.map_err(|e| e.to_string())?.map_err(err)
}

#[derive(serde::Serialize)]
struct TrashResult {
    done: usize,
    failed: Vec<String>,
}

/// 一覧のファイルをごみ箱へ送る
#[tauri::command]
async fn trash_files(core: CoreState<'_>, ids: Vec<u64>) -> Result<TrashResult, String> {
    let core = core.inner().clone();
    let (done, failed) = tauri::async_runtime::spawn_blocking(move || core.trash(&ids)).await.map_err(|e| e.to_string())?;
    Ok(TrashResult { done, failed })
}

/// 削除候補の空のフォルダをごみ箱へ送る
#[tauri::command]
async fn trash_dirs(core: CoreState<'_>, paths: Vec<std::path::PathBuf>) -> Result<TrashResult, String> {
    let core = core.inner().clone();
    let (done, failed) = tauri::async_runtime::spawn_blocking(move || core.trash_dirs(&paths)).await.map_err(|e| e.to_string())?;
    Ok(TrashResult { done, failed })
}

/// 一覧のファイルの場所をエクスプローラーで表示する
#[tauri::command]
fn reveal_file(core: CoreState, id: u64) -> Result<(), String> {
    let p = core.item_path(id).ok_or("一覧にありません")?;
    autoname::shell::reveal(&p).map_err(err)
}

// ---------------------------------------------------------------- 全文検索

/// 監視フォルダのファイルを、本文と名前の言葉で探す
#[tauri::command]
async fn fulltext_search(core: CoreState<'_>, query: String) -> Result<search::Answer, String> {
    let c = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || c.search.query(&c, &query)).await.map_err(|e| e.to_string())
}

/// 索引づくりの進み具合
#[tauri::command]
fn fulltext_status(core: CoreState) -> search::Progress {
    core.search.progress()
}

/// 検索結果のパス（索引にあるものだけ。画面から任意のパスは開かない）
fn known_path(core: &Core, path: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(path);
    if !core.search.knows(&p) || !p.is_file() {
        return Err("ファイルが見つかりません（移動・削除された可能性があります）".into());
    }
    Ok(p)
}

/// 検索結果のファイルを既定のアプリで開く（実行ファイルは場所の表示だけ）。戻り値: 場所の表示にしたか
#[tauri::command]
fn open_path(core: CoreState, path: String) -> Result<bool, String> {
    let p = known_path(&core, &path)?;
    if autoname::shell::runs_when_opened(&p) {
        autoname::shell::reveal(&p).map_err(err)?;
        return Ok(true);
    }
    autoname::shell::open(&p).map_err(err)?;
    Ok(false)
}

#[tauri::command]
async fn open_path_with(core: CoreState<'_>, path: String) -> Result<(), String> {
    let p = known_path(&core, &path)?;
    tauri::async_runtime::spawn_blocking(move || autoname::shell::open_with(&p)).await.map_err(|e| e.to_string())?.map_err(err)
}

#[tauri::command]
fn reveal_path(core: CoreState, path: String) -> Result<(), String> {
    let p = known_path(&core, &path)?;
    autoname::shell::reveal(&p).map_err(err)
}

/// 設定画面に出す解析ログの件数（例: 記録 120 件・保持 8・失敗 2）
#[tauri::command]
async fn log_summary() -> String {
    tauri::async_runtime::spawn_blocking(alog::summary).await.unwrap_or_default()
}

#[tauri::command]
fn history(core: CoreState) -> Vec<HistRow> {
    core.history_rows()
}

#[tauri::command(async)]
fn undo(core: CoreState<'_>, id: u64) -> Result<String, String> {
    core.undo(id).map_err(err)
}

/// 監視フォルダを選んで加える。今あるファイルも整理対象に加えるか尋ねる。戻り値: 通知文
#[tauri::command(async)]
fn add_folder(app: AppHandle, core: CoreState<'_>) -> Result<Option<String>, String> {
    let Some(dir) = folder_dialog(&app, "監視するフォルダを選ぶ").pick_folder() else { return Ok(None) };
    let n = core.add_folder(dir.clone()).map_err(err)?;
    let name = core::folder_display_name(&dir);
    if n > 0 {
        if ask(&app, format!(
                "「{}」を監視フォルダに追加しました。\n\nいまこのフォルダにあるファイル（{} 件）も整理対象に加えますか？\n「いいえ」を選ぶと、これから入るファイルだけを見守ります。",
                name, n
            )) {
            let added = core.scan_folder(&dir);
            return Ok(Some(format!("「{}」を監視フォルダに追加し、{} 件を整理対象に加えました。", name, added)));
        }
    }
    Ok(Some(format!("「{}」を監視フォルダに追加しました。", name)))
}

#[tauri::command(async)]
fn remove_folder(app: AppHandle, core: CoreState<'_>, index: usize) -> bool {
    let name = core.settings().folders.get(index).map(|f| f.name.clone()).unwrap_or_default();
    if ask(&app, format!("「{}」を監視フォルダから外しますか？\nフォルダの中のファイルはそのまま残ります。", name)) {
        core.remove_folder(index);
        true
    } else {
        false
    }
}

/// 監視フォルダに今あるファイルを整理対象に加える
#[tauri::command(async)]
fn scan_folder(core: CoreState<'_>, index: usize) -> usize {
    let Some(f) = core.settings().folders.get(index).cloned() else { return 0 };
    core.scan_folder(&f.path)
}

#[tauri::command]
fn rules(core: CoreState) -> Vec<RuleRow> {
    core.rule_rows()
}

#[tauri::command]
fn set_rule_on(core: CoreState, index: usize, on: bool) -> Result<(), String> {
    core.set_rule_on(index, on).map_err(err)
}

#[tauri::command]
fn save_rule(core: CoreState, index: Option<usize>, rule: Rule) -> Result<(), String> {
    core.save_rule(index, rule).map_err(err)
}

#[tauri::command]
fn delete_rule(core: CoreState, index: usize) -> Result<(), String> {
    core.delete_rule(index).map_err(err)
}

#[tauri::command]
fn move_rule(core: CoreState, index: usize, up: bool) -> Result<(), String> {
    core.move_rule(index, up).map_err(err)
}

/// ルールの提案（数えただけのもの。すぐ返る）
#[tauri::command(async)]
fn rule_proposals(core: CoreState<'_>) -> Vec<autoname::suggest::Proposal> {
    core.proposals()
}

/// ルールの提案を LLM でまとめ直したもの（時間がかかる）
#[tauri::command(async)]
fn refine_proposals(core: CoreState<'_>) -> Vec<autoname::suggest::Proposal> {
    core.refine_proposals()
}

#[tauri::command]
fn accept_proposal(core: CoreState, kind: String, rule: Rule, target: Option<String>) -> Result<(), String> {
    core.accept_proposal(&kind, rule, target).map_err(err)
}

#[tauri::command]
fn dismiss_proposal(id: String) -> Result<(), String> {
    autoname::suggest::dismiss(&id).map_err(|e| e.to_string())
}

/// ルールの移動先の基準にできるフォルダ（記号, 表示名, 実際の場所）
#[tauri::command]
fn known_bases() -> Vec<(String, String, String)> {
    rules::known_folders()
        .into_iter()
        .filter_map(|(tok, p, label)| p.map(|p| (tok.to_string(), label.to_string(), p.display().to_string())))
        .collect()
}

#[tauri::command(async)]
fn pick_folder(app: AppHandle) -> Option<String> {
    folder_dialog(&app, "フォルダを選ぶ").pick_folder().map(|p| p.display().to_string())
}

/// 接続テスト。止まっていれば起動して、使えるようになるまで待つ
#[tauri::command(async)]
fn test_engine(core: CoreState<'_>) -> EngineStatus {
    if core.settings().engine == engine::OLLAMA {
        let st = core.refresh_engine();
        if !st.ok && engine::start_ollama() {
            std::thread::sleep(Duration::from_secs(3));
            return core.refresh_engine();
        }
        return st;
    }
    engine::clear_failure();
    let mut st = core.refresh_engine();
    let t = Instant::now();
    while (st.starting || engine::is_starting()) && t.elapsed() < Duration::from_secs(300) {
        std::thread::sleep(Duration::from_millis(500));
        st = core.engine_status();
    }
    core.refresh_engine()
}

/// モデルをダウンロードする（終わるまで裏で続ける。進み具合は "changed" で知らせる）
#[tauri::command(async)]
fn download_model(core: CoreState<'_>, id: String) -> Result<(), String> {
    let m = models::get(&id).ok_or("知らないモデルです")?;
    let need = m.model.size + m.mmproj.size;
    if let Some(free) = sys::free_bytes(&models::dir()) {
        if free < need + 512 * 1024 * 1024 {
            return Err(format!("ディスクの空きが足りません（必要 {} / 空き {}）", sys::human(need), sys::human(free)));
        }
    }
    let c = core.inner().clone();
    std::thread::spawn(move || {
        let last = Mutex::new(Instant::now() - Duration::from_secs(1));
        let tick = || {
            let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
            if l.elapsed() >= Duration::from_millis(500) {
                *l = Instant::now();
                if let Some(app) = c.app.get() {
                    let _ = app.emit("changed", ());
                }
            }
        };
        let r = models::download(&id, &tick);
        if r.is_ok() {
            // 入れたモデルにそのまま切り替えて起動する（高機能版も1クリックで使えるように）
            engine::clear_failure();
            let _ = c.update_settings(serde_json::json!({ "engine": engine::BUILTIN, "localModel": id }));
        }
        c.refresh_engine();
        if let (Ok(()), Some(app)) = (&r, c.app.get()) {
            use tauri_plugin_notification::NotificationExt;
            let name = models::get(&id).map(|m| m.name).unwrap_or_default();
            let _ = app.notification().builder().title("モデルのダウンロードが終わりました").body(format!("{} に切り替えました", name)).show();
        }
    });
    Ok(())
}

#[tauri::command]
fn cancel_download() {
    models::cancel();
}

#[tauri::command(async)]
fn delete_model(app: AppHandle, core: CoreState<'_>, id: String) -> Result<bool, String> {
    let m = models::get(&id).ok_or("知らないモデルです")?;
    let in_use = core.settings().engine != engine::OLLAMA && core.settings().local_model == id;
    let mut text = format!("{} を削除しますか？\nディスクの空きが {} 増えます。あとでまたダウンロードできます。", m.name, sys::human(m.model.size + m.mmproj.size));
    if in_use {
        text.push_str("\n\nいま使っているモデルです。削除すると、別のモデルを入れるまで解析できなくなります。");
    }
    if !ask(&app, text) {
        return Ok(false);
    }
    if in_use {
        engine::stop_builtin();
    }
    models::delete(&id).map_err(err)?;
    core.refresh_engine();
    Ok(true)
}

#[tauri::command]
fn set_title(window: tauri::WebviewWindow, title: String) {
    let _ = window.set_title(&title);
}

#[tauri::command]
fn open_main(app: AppHandle, view: Option<String>) {
    hide_tray_panel(&app);
    show_main(&app, view.as_deref());
}

#[tauri::command]
fn hide_tray(app: AppHandle) {
    hide_tray_panel(&app);
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

// ---------------------------------------------------------------- ウィンドウとトレイ

fn show_main(app: &AppHandle, view: Option<&str>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        if let Some(v) = view {
            let _ = w.emit("navigate", v);
        }
    }
}

static TRAY_HIDDEN_AT: Mutex<Option<Instant>> = Mutex::new(None);

fn hide_tray_panel(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("tray") {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
            *TRAY_HIDDEN_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
    }
}

/// トレイアイコンの近くに小さなパネルを出す（もう一度押すと閉じる）
fn toggle_tray_panel(app: &AppHandle, pos: PhysicalPosition<f64>) {
    let Some(w) = app.get_webview_window("tray") else { return };
    // アイコンを押した瞬間にパネルがフォーカスを失って閉じるので、その直後は開き直さない
    let just_hidden = TRAY_HIDDEN_AT.lock().unwrap_or_else(|e| e.into_inner()).map_or(false, |t| t.elapsed() < Duration::from_millis(350));
    if w.is_visible().unwrap_or(false) || just_hidden {
        hide_tray_panel(app);
        return;
    }
    let size = w.outer_size().unwrap_or(tauri::PhysicalSize::new(320, 236));
    let (w_, h_) = (size.width as i32, size.height as i32);
    let (px, py) = (pos.x as i32, pos.y as i32);
    let mut x = px - w_ / 2;
    let mut y = py - h_ - 14;
    if let Ok(Some(m)) = app.monitor_from_point(pos.x, pos.y) {
        let (mx, my) = (m.position().x, m.position().y);
        let (mw, mh) = (m.size().width as i32, m.size().height as i32);
        x = x.clamp(mx + 8, mx + mw - w_ - 8);
        if y < my + 8 {
            // タスクバーが上にある場合は下に出す
            y = py + 14;
        }
        y = y.clamp(my + 8, my + mh - h_ - 8);
    }
    let _ = w.set_position(PhysicalPosition::new(x, y));
    let _ = w.show();
    let _ = w.set_focus();
    let _ = w.emit("changed", ());
}

static TRAY_PAUSED: AtomicU8 = AtomicU8::new(2);

/// トレイのツールチップとアイコン（一時停止中は黄色）を更新する
pub fn update_tray(app: &AppHandle, tooltip: &str, paused: bool) {
    let Some(tray) = app.tray_by_id("main") else { return };
    let _ = tray.set_tooltip(Some(tooltip));
    if TRAY_PAUSED.swap(paused as u8, Ordering::SeqCst) != paused as u8 {
        if let Ok(img) = Image::from_bytes(if paused { TRAY_ICON_PAUSED } else { TRAY_ICON }) {
            let _ = tray.set_icon(Some(img));
        }
    }
}

fn toggle_pause(app: &AppHandle) {
    let core = app.state::<Arc<Core>>();
    let p = !core.settings().paused;
    let _ = core.update_settings(serde_json::json!({ "paused": p }));
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "整理対象を開く", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "一時停止／再開", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Refile Factory を終了", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &pause, &sep, &quit])?;
    #[allow(deprecated)]
    TrayIconBuilder::with_id("main")
        .icon(Image::from_bytes(TRAY_ICON)?)
        .tooltip("Refile Factory")
        .menu(&menu)
        .menu_on_left_click(false)
        .on_menu_event(|app, ev| match ev.id().as_ref() {
            "open" => show_main(app, Some("queue")),
            "pause" => toggle_pause(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, position, .. } = ev {
                toggle_tray_panel(tray.app_handle(), position);
            }
        })
        .build(app)?;
    Ok(())
}

/// 開発中のビルド（target フォルダの中）か。自動起動の登録はしない
fn is_dev_build() -> bool {
    std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase().contains("\\target\\")).unwrap_or(true)
}

/// Windows 起動時に常駐する（--hidden で起動し、トレイにだけ出る）
pub fn set_autostart(app: Option<&AppHandle>, on: bool) {
    let Some(app) = app else { return };
    if is_dev_build() {
        return;
    }
    // 旧名（autoname）で登録した自動起動は消す（新しい名前で登録し直す）
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("reg.exe")
            .args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "autoname", "/f"])
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    use tauri_plugin_autostart::ManagerExt;
    let l = app.autolaunch();
    let _ = if on { l.enable() } else { l.disable() };
}

/// エンジンの状態を見守る。内蔵エンジンは裏で起動し、Ollama は止まっていれば起動してみる
fn engine_loop(core: Arc<Core>) {
    let st = core.refresh_engine();
    if core.settings().engine == engine::OLLAMA && !st.ok && engine::start_ollama() {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_secs(2));
            if core.refresh_engine().ok {
                break;
            }
        }
    }
    loop {
        std::thread::sleep(Duration::from_secs(20));
        let before = core.lock().engine.clone();
        let after = core.engine_status();
        if before.ok != after.ok || before.model_installed != after.model_installed || before.starting != after.starting {
            // 落ちていたら（失敗の記録がなければ）起動し直す
            core.refresh_engine();
        }
    }
}

/// 開発版なら、リポジトリの場所（target の上で testdata のあるフォルダ）
fn dev_repo_root() -> Option<std::path::PathBuf> {
    if !is_dev_build() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    exe.ancestors().find(|p| p.join("testdata").is_dir() && p.join("Cargo.toml").is_file()).map(|p| p.to_path_buf())
}

/// 開発版を初めて動かすとき、本番の設定（監視フォルダ以外）とルールを写して始める
fn seed_dev_data() {
    let dev = autoname::data_dir();
    let main = autoname::shared_data_dir();
    if dev.join("settings.json").exists() {
        return;
    }
    let _ = std::fs::create_dir_all(&dev);
    if let Some(mut v) = std::fs::read_to_string(main.join("settings.json")).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) {
        if let Some(o) = v.as_object_mut() {
            // 監視フォルダは開発版の既定（testdata/real）にする。常駐・自動起動もしない
            o.remove("folders");
            o.insert("resident".into(), serde_json::Value::Bool(false));
            // testdata/real は種類ごとのサブフォルダに分けてあるので、中まで見る
            o.insert("subfolders".into(), serde_json::Value::Bool(true));
        }
        let _ = std::fs::write(dev.join("settings.json"), v.to_string());
    }
    let _ = std::fs::copy(main.join("rules.json"), dev.join("rules.json"));
}

fn main() {
    if let Some(root) = dev_repo_root() {
        autoname::set_dev_root(root);
        seed_dev_data();
    }
    let (core, job_rx, ev_rx) = Core::new();
    let core = Arc::new(core);
    let hidden = std::env::args().any(|a| a == "--hidden");
    let setup_core = core.clone();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app, None)))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .plugin(tauri_plugin_notification::init())
        .manage(core)
        .invoke_handler(tauri::generate_handler![
            get_state,
            set_settings,
            set_checked,
            clear_checks,
            mark_seen,
            set_suggestion,
            set_dest,
            pick_dest,
            apply,
            skip,
            analyze,
            reanalyze,
            preview,
            open_logs,
            open_folder,
            open_file,
            open_file_with,
            reveal_file,
            trash_files,
            trash_dirs,
            fulltext_search,
            fulltext_status,
            open_path,
            open_path_with,
            reveal_path,
            log_summary,
            history,
            undo,
            add_folder,
            remove_folder,
            scan_folder,
            rules,
            set_rule_on,
            save_rule,
            delete_rule,
            move_rule,
            rule_proposals,
            refine_proposals,
            accept_proposal,
            dismiss_proposal,
            known_bases,
            pick_folder,
            test_engine,
            download_model,
            cancel_download,
            delete_model,
            set_title,
            open_main,
            hide_tray,
            quit,
        ])
        .setup(move |app| {
            let core = setup_core;
            let _ = core.app.set(app.handle().clone());
            if let Ok(r) = app.path().resource_dir() {
                engine::set_resource_dir(r);
            }
            build_tray(app)?;
            {
                let c = core.clone();
                std::thread::spawn(move || worker::run(c, job_rx));
            }
            {
                let c = core.clone();
                std::thread::spawn(move || watch::settle_loop(c, ev_rx));
            }
            {
                let c = core.clone();
                std::thread::spawn(move || c.tidy_loop());
            }
            {
                let c = core.clone();
                std::thread::spawn(move || c.search.index_loop(c.clone()));
            }
            watch::reconfigure(&core);
            {
                let c = core.clone();
                std::thread::spawn(move || engine_loop(c));
            }
            set_autostart(Some(app.handle()), core.settings().resident);
            if !hidden {
                show_main(app.handle(), None);
            }
            core.changed();
            Ok(())
        })
        .on_window_event(|w, e| match e {
            // メイン画面を閉じてもトレイに常駐する（終了はトレイのメニューから）
            WindowEvent::CloseRequested { api, .. } if w.label() == "main" => {
                api.prevent_close();
                let _ = w.hide();
            }
            WindowEvent::Focused(false) if w.label() == "tray" => {
                hide_tray_panel(w.app_handle());
            }
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("Refile Factory を起動できませんでした")
        .run(|_app, event| match event {
            // ウィンドウを閉じただけでは終了しない
            tauri::RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
            tauri::RunEvent::Exit => engine::stop_builtin(),
            _ => {}
        });
}
