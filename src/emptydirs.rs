//! 空のフォルダを見つける（削除候補）。
//! Windows や mac が勝手に置く小さなファイル（desktop.ini など）だけのフォルダ、空のフォルダしか入っていないフォルダも空とみなす。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 中身とみなさないファイル
const JUNK: &[&str] = &["desktop.ini", "thumbs.db", ".ds_store", "ehthumbs.db"];

/// 作ったばかりのフォルダ（これからファイルを入れるところかもしれない）は候補にしない
const FRESH: Duration = Duration::from_secs(10 * 60);

const MAX_DEPTH: usize = 8;

/// フォルダが空か（中身とみなさないファイルと、空のフォルダしかない）
pub fn is_empty(dir: &Path) -> bool {
    fn walk(d: &Path, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let Ok(rd) = std::fs::read_dir(d) else { return false };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { return false };
            if ft.is_symlink() {
                return false;
            }
            if ft.is_dir() {
                if !walk(&e.path(), depth + 1) {
                    return false;
                }
            } else if !JUNK.contains(&e.file_name().to_string_lossy().to_lowercase().as_str()) {
                return false;
            }
        }
        true
    }
    walk(dir, 0)
}

fn fresh(dir: &Path) -> bool {
    std::fs::metadata(dir)
        .and_then(|m| m.created().or_else(|_| m.modified()))
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map_or(true, |age| age < FRESH)
}

/// root の中の空のフォルダ（root 自身は除く）。recurse なら下の階層も探す。
/// 空のフォルダの中の空のフォルダは、外側だけを返す。skip の中・隠しフォルダ・ひとまとまりのフォルダは見ない
pub fn find(root: &Path, recurse: bool, skip: &[PathBuf]) -> Vec<PathBuf> {
    let skip: Vec<String> = skip.iter().map(|p| key(p)).collect();
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let k = key(&p);
            if name.starts_with('.') || name.starts_with('$') || skip.iter().any(|s| k == *s || s.starts_with(&format!("{}\\", k))) {
                continue;
            }
            if is_empty(&p) {
                if !fresh(&p) {
                    out.push(p);
                }
            } else if recurse && depth < MAX_DEPTH && crate::bundle::bundle_kind(&p).is_none() {
                stack.push((p, depth + 1));
            }
        }
    }
    out.sort();
    out
}

fn key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_empty_folders() {
        let root = std::env::temp_dir().join(format!("autoname-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("空/中も空")).unwrap();
        std::fs::create_dir_all(root.join("iniだけ")).unwrap();
        std::fs::write(root.join("iniだけ/desktop.ini"), b"x").unwrap();
        std::fs::create_dir_all(root.join("中身あり/空の子")).unwrap();
        std::fs::write(root.join("中身あり/a.pdf"), b"x").unwrap();
        assert!(is_empty(&root.join("空")));
        assert!(!is_empty(&root.join("中身あり")));
        // 作ったばかりなので、候補にはならない
        assert!(find(&root, true, &[]).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
