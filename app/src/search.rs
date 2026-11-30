//! 全文検索: 監視フォルダのファイルの本文を裏で読み取って索引にし、画面からの問い合わせに答える。
//! 索引はこの PC の中（data_dir の fulltext.json）にだけ置く。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use autoname::fulltext::{self, Hit, Index};
use autoname::plan;
use serde::Serialize;

use crate::core::{path_key, Core};

/// たどるサブフォルダの深さと、索引に入れるファイル数の上限
const MAX_DEPTH: usize = 12;
const MAX_FILES: usize = 30_000;

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// 読み終えたファイル数
    pub done: usize,
    /// 監視フォルダの中のファイル数
    pub total: usize,
    /// いま読み取り中か
    pub busy: bool,
}

pub struct Search {
    index: Mutex<Index>,
    /// フォルダの中身や設定が変わった（見直しが要る）
    dirty: AtomicBool,
    progress: Mutex<Progress>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HitRow {
    #[serde(flatten)]
    pub hit: Hit,
    /// 置き場所（例: ダウンロード › 書類）
    pub place: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub hits: Vec<HitRow>,
    /// 上限で切ったか
    pub more: bool,
    pub progress: Progress,
}

fn index_file() -> PathBuf {
    autoname::data_dir().join("fulltext.json")
}

impl Search {
    pub fn new() -> Self {
        Self { index: Mutex::new(Index::default()), dirty: AtomicBool::new(true), progress: Mutex::new(Progress::default()) }
    }

    fn ix(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn progress(&self) -> Progress {
        self.progress.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set_progress(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.progress.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// 索引にあるファイルか（画面から渡されたパスを開く前に確かめる）
    pub fn knows(&self, p: &Path) -> bool {
        self.ix().contains(p)
    }

    pub fn query(&self, core: &Core, q: &str) -> Answer {
        let hits = self.ix().search(q);
        let folders = core.settings().folders;
        let more = hits.len() >= fulltext::MAX_HITS;
        let hits = hits
            .into_iter()
            .filter(|h| h.path.is_file())
            .map(|hit| {
                let parent = hit.path.parent().unwrap_or(Path::new(""));
                let place = folders
                    .iter()
                    .filter_map(|f| parent.strip_prefix(&f.path).ok().map(|rel| (f, rel)))
                    .max_by_key(|(f, _)| f.path.as_os_str().len())
                    .map(|(f, rel)| {
                        let mut s = f.name.clone();
                        for c in rel.components() {
                            s.push_str(" › ");
                            s.push_str(&c.as_os_str().to_string_lossy());
                        }
                        s
                    })
                    .unwrap_or_else(|| parent.display().to_string());
                HitRow { hit, place }
            })
            .collect();
        Answer { hits, more, progress: self.progress() }
    }

    /// 裏で回し続ける: 変化があれば（なくても数分ごとに）監視フォルダを見直し、新しい・変わったファイルを読む
    pub fn index_loop(&self, core: Arc<Core>) {
        let file = index_file();
        *self.ix() = Index::load(&file);
        let mut last = Instant::now() - Duration::from_secs(3600);
        loop {
            if self.dirty.swap(false, Ordering::Relaxed) || last.elapsed() > Duration::from_secs(300) {
                last = Instant::now();
                self.pass(&core, &file);
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    }

    fn pass(&self, core: &Core, file: &Path) {
        let folders: Vec<PathBuf> = core.settings().folders.iter().filter(|f| f.on).map(|f| f.path.clone()).collect();
        let files = walk(&folders);
        let keep: HashSet<String> = files.iter().map(|(p, _, _)| p.to_string_lossy().to_lowercase()).collect();
        let mut todo: Vec<(PathBuf, u64, u64)> = {
            let mut ix = self.ix();
            ix.retain(&keep);
            files.iter().filter(|(p, s, m)| !ix.is_fresh(p, *s, *m)).cloned().collect()
        };
        // 新しいファイルから読む
        todo.sort_by(|a, b| b.2.cmp(&a.2));
        let total = files.len();
        self.set_progress(|p| *p = Progress { done: total - todo.len(), total, busy: !todo.is_empty() });
        let mut saved_at = Instant::now();
        for (path, size, mtime) in todo {
            // 名前の解析をしている間は、そちらを先にする
            while core.lock().current.is_some() {
                std::thread::sleep(Duration::from_millis(500));
            }
            // 読んでいる間に変わった・消えたものは、次の見直しで拾う
            let text = if fulltext::stamp(&path) == Some((size, mtime)) { fulltext::text_for(&path) } else { continue };
            self.ix().put(path, size, mtime, text);
            self.set_progress(|p| p.done += 1);
            if saved_at.elapsed() > Duration::from_secs(30) {
                let _ = self.ix().save(file);
                saved_at = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.ix().save(file);
        self.set_progress(|p| {
            p.busy = false;
            p.done = p.total;
        });
    }
}

/// 監視フォルダの中のファイル（サブフォルダも）。隠しフォルダ・ひとまとまりで使うフォルダ（ドライバーなど）には入らない。
/// 戻り値: (パス, 大きさ, 更新日時)
fn walk(folders: &[PathBuf]) -> Vec<(PathBuf, u64, u64)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<(PathBuf, usize)> = folders.iter().map(|f| (f.clone(), 0)).collect();
    while let Some((d, depth)) = stack.pop() {
        if !seen.insert(path_key(&d)) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if ft.is_file() {
                if crate::watch::is_temp(&p) || plan::excluded(&p, None).is_some() {
                    continue;
                }
                if let Some((s, m)) = fulltext::stamp(&p) {
                    out.push((p, s, m));
                }
            } else if ft.is_dir()
                && depth < MAX_DEPTH
                && !name.starts_with('.')
                && !name.starts_with('$')
                && autoname::bundle::bundle_kind(&p).is_none()
            {
                stack.push((p, depth + 1));
            }
        }
        if out.len() >= MAX_FILES {
            break;
        }
    }
    out.truncate(MAX_FILES);
    out
}
