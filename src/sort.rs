//! ファイルの安全な移動（改名・振り分け・元に戻すで共用）。
//! ファイルは削除しない。別ドライブへの移動はコピーして中身を確かめてから元を消す。

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

fn volume(p: &Path) -> Option<String> {
    match p.components().next()? {
        Component::Prefix(px) => Some(px.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    }
}

/// src を dst に移す（同じフォルダならただのリネーム）。dst のフォルダが無ければ作る。
/// 戻り値: 新しく作ったフォルダ（浅い順）。元に戻すときに空なら消すために記録する
pub fn move_file(src: &Path, dst: &Path) -> io::Result<Vec<PathBuf>> {
    let mut created = Vec::new();
    if let Some(dir) = dst.parent() {
        // 作る必要のあるフォルダを、深い方から集める
        let mut missing = Vec::new();
        let mut d = Some(dir);
        while let Some(x) = d {
            if x.as_os_str().is_empty() || x.exists() {
                break;
            }
            missing.push(x.to_path_buf());
            d = x.parent();
        }
        if !missing.is_empty() {
            fs::create_dir_all(dir)?;
            missing.reverse();
            created = missing;
        }
    }
    // 大文字小文字だけの変更（a.txt → A.txt）は同じファイルなので許す
    let same = src.to_string_lossy().to_lowercase() == dst.to_string_lossy().to_lowercase();
    if dst.exists() && !same {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("移動先に同名のファイルがあります: {}", dst.display())));
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(created),
        Err(e) if volume(src) != volume(dst) || e.kind() == io::ErrorKind::CrossesDevices => {
            // 別ドライブ: コピー → サイズ確認 → 元を削除
            let len = fs::metadata(src)?.len();
            fs::copy(src, dst)?;
            if fs::metadata(dst)?.len() != len {
                let _ = fs::remove_file(dst);
                return Err(io::Error::other("コピー後のサイズが一致しません（元のファイルは残しています）"));
            }
            fs::remove_file(src)?;
            Ok(created)
        }
        Err(e) => Err(e),
    }
}

/// 元に戻すときに、作ったフォルダのうち空になったものを深い方から消す
pub fn remove_empty_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for d in dirs.iter().rev() {
        if fs::remove_dir(d).is_ok() {
            removed.push(d.clone());
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_creates_and_cleans_dirs() {
        let base = std::env::temp_dir().join(format!("autoname-sort-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let src = base.join("a.txt");
        fs::write(&src, "hello").unwrap();
        let dst = base.join("請求書").join("2024").join("b.txt");
        let created = move_file(&src, &dst).unwrap();
        assert_eq!(created, vec![base.join("請求書"), base.join("請求書").join("2024")]);
        assert!(dst.exists() && !src.exists());
        // 同名があれば上書きしない
        fs::write(&src, "x").unwrap();
        assert!(move_file(&src, &dst).is_err());
        // 戻して空フォルダを片付ける
        fs::remove_file(&src).unwrap();
        move_file(&dst, &src).unwrap();
        assert_eq!(remove_empty_dirs(&created).len(), 2);
        assert!(!base.join("請求書").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
