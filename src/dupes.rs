//! 中身がまったく同じファイル（重複）を見つける。
//! 大きさ → 中身のハッシュで候補を絞り、最後にバイト単位で突き合わせて確かめる。

use std::collections::HashMap;
use std::fs::File;
use std::hash::Hasher;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// ハッシュの使い回し（パス・大きさ・更新日時が同じなら計算し直さない）
#[derive(Default)]
pub struct Cache {
    map: HashMap<(PathBuf, u64, Option<SystemTime>), u64>,
}

fn hash_file(path: &Path) -> std::io::Result<u64> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut r = BufReader::with_capacity(1 << 20, File::open(path)?);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.write(&buf[..n]);
    }
    Ok(h.finish())
}

/// 2つのファイルの中身がまったく同じか
pub fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (ma, mb) = (std::fs::metadata(a)?, std::fs::metadata(b)?);
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let (mut ra, mut rb) = (BufReader::with_capacity(1 << 20, File::open(a)?), BufReader::with_capacity(1 << 20, File::open(b)?));
    let (mut ba, mut bb) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = ra.read(&mut ba)?;
        if n == 0 {
            return Ok(true);
        }
        rb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

/// 残す方の順位（小さいほど残す）: 「(1)」「- コピー」などが付いていない → 古い → 名前が短い
fn keep_rank(p: &Path) -> (bool, Option<SystemTime>, usize) {
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let copy = crate::naming::strip_copy_suffix(&stem) != stem.trim_end()
        || stem.ends_with(" - コピー")
        || stem.ends_with(" - Copy")
        || stem.contains("のコピー");
    let mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
    (copy, mtime, stem.chars().count())
}

/// 中身が同じファイルのまとまり。各まとまりは残す方が先頭
pub fn find(paths: &[PathBuf], cache: &mut Cache) -> Vec<Vec<PathBuf>> {
    // 大きさで分ける（空のファイルは比べない）
    let mut by_size: HashMap<u64, Vec<(&PathBuf, Option<SystemTime>)>> = HashMap::new();
    for p in paths {
        let Ok(m) = std::fs::metadata(p) else { continue };
        if m.is_file() && m.len() > 0 {
            by_size.entry(m.len()).or_default().push((p, m.modified().ok()));
        }
    }
    let mut groups = Vec::new();
    for (size, v) in by_size {
        if v.len() < 2 {
            continue;
        }
        let mut by_hash: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        for (p, mtime) in v {
            let key = (p.clone(), size, mtime);
            let h = match cache.map.get(&key) {
                Some(h) => *h,
                None => match hash_file(p) {
                    Ok(h) => {
                        cache.map.insert(key, h);
                        h
                    }
                    Err(_) => continue,
                },
            };
            by_hash.entry(h).or_default().push(p.clone());
        }
        for (_, mut same) in by_hash {
            if same.len() < 2 {
                continue;
            }
            same.sort_by_key(|p| keep_rank(p));
            // 残す方とバイト単位で同じものだけ
            let keep = same[0].clone();
            let mut g = vec![keep.clone()];
            g.extend(same.into_iter().skip(1).filter(|p| same_content(&keep, p).unwrap_or(false)));
            if g.len() >= 2 {
                groups.push(g);
            }
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_duplicates_and_keeps_the_original() {
        let dir = std::env::temp_dir().join(format!("autoname-dup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let w = |n: &str, b: &[u8]| {
            let p = dir.join(n);
            std::fs::write(&p, b).unwrap();
            p
        };
        let copy = w("請求書 (1).pdf", b"same content");
        let orig = w("請求書.pdf", b"same content");
        let other = w("別の書類.pdf", b"same contenT");
        let empty1 = w("a.txt", b"");
        let empty2 = w("b.txt", b"");
        let mut cache = Cache::default();
        let g = find(&[copy.clone(), orig.clone(), other, empty1, empty2], &mut cache);
        assert_eq!(g, vec![vec![orig, copy]]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
