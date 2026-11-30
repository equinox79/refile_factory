//! 監視フォルダの見守り。新しく入ったファイルを、書き込みが終わってから整理対象に加える。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecursiveMode, Watcher};

use crate::core::Core;

/// ダウンロード途中・一時ファイルの拡張子
const TEMP_EXTS: &[&str] = &["crdownload", "part", "partial", "download", "opdownload", "tmp", "temp", "!ut", "filepart", "aria2"];

pub fn is_temp(p: &Path) -> bool {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    TEMP_EXTS.contains(&ext.as_str()) || name.starts_with("~$") || name.starts_with(".~")
}

/// 設定に合わせて見守るフォルダを付け直す（一時停止中は何も見ない）
pub fn reconfigure(core: &Core) {
    let s = core.settings();
    let mut guard = core.watcher.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
    if s.paused {
        return;
    }
    let tx = core.fs_events.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Ok(mut w) = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            let _ = tx.send(ev);
        }
    }) else {
        return;
    };
    let mode = if s.subfolders { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
    for f in s.folders.iter().filter(|f| f.on && f.path.is_dir()) {
        let _ = w.watch(&f.path, mode);
    }
    *guard = Some(w);
}

/// イベントのうち「新しく入ったファイル」にあたるパス。
/// 利用者がその場で名前を変えただけ（一時ファイル以外からの改名）は新しいファイルとみなさない
fn new_paths(ev: &notify::Event, last_from: &mut Option<(PathBuf, Instant)>) -> Vec<PathBuf> {
    match ev.kind {
        EventKind::Create(_) => ev.paths.clone(),
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
            *last_from = ev.paths.first().map(|p| (p.clone(), Instant::now()));
            Vec::new()
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
            let from = last_from.take().filter(|(_, t)| t.elapsed() < Duration::from_secs(2)).map(|(p, _)| p);
            match from {
                Some(f) if !is_temp(&f) => Vec::new(),
                _ => ev.paths.clone(),
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => match ev.paths.as_slice() {
            [from, .., to] if is_temp(from) => vec![to.clone()],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// 監視イベントを受け取り、サイズが落ち着いてから整理対象に加える
pub fn settle_loop(core: Arc<Core>, rx: Receiver<notify::Event>) {
    // パス → (最初に見た時刻, 直前のサイズ, 最後にサイズが変わった時刻)
    let mut pending: HashMap<PathBuf, (Instant, u64, Instant)> = HashMap::new();
    let mut last_from = None;
    loop {
        let deadline = Instant::now() + Duration::from_millis(700);
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(ev) => {
                    for p in new_paths(&ev, &mut last_from) {
                        let now = Instant::now();
                        pending.entry(p).or_insert((now, u64::MAX, now));
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if pending.is_empty() {
            continue;
        }
        let s = core.settings();
        if s.paused {
            pending.clear();
            continue;
        }
        let settle = if s.wait_download { Duration::from_secs(2) } else { Duration::from_millis(500) };
        let mut ready = Vec::new();
        pending.retain(|p, (first, size, changed)| {
            if first.elapsed() > Duration::from_secs(30 * 60) || is_temp(p) || core.is_recent(p) {
                return false;
            }
            let Ok(meta) = fs::metadata(p) else { return false };
            if !meta.is_file() {
                return false;
            }
            if meta.len() != *size {
                *size = meta.len();
                *changed = Instant::now();
                return true;
            }
            // 書き込み中（ほかのアプリが開いたまま）なら待つ
            if changed.elapsed() < settle || fs::File::open(p).is_err() {
                return true;
            }
            ready.push(p.clone());
            false
        });
        // 画像は画像対応モデルを使うので後ろに回す
        let order = autoname::plan::processing_order(&ready);
        for i in order {
            core.add_file(&ready[i], true);
        }
    }
}
