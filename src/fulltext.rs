//! 全文検索の索引。監視フォルダのファイルから本文を取り出して覚えておき、言葉で探せるようにする。
//! 索引はこの PC の中（data_dir の fulltext.json）にだけ置き、外部には送らない。
//!
//! 探すときは、大文字と小文字・カタカナとひらがな・全角と半角の違いを気にしない
//! （本文は取り出すときに NFKC で全角英数をそろえてあり、ここでは1文字ずつ小文字・ひらがなに寄せる）。

use std::collections::HashMap;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// 1ファイルから覚える本文の上限（文字）
const MAX_CHARS: usize = 200_000;
/// これより大きいファイルは本文を読まない（名前だけで探す）。一覧だけを読む圧縮ファイルは別
const MAX_BYTES: u64 = 200 * 1024 * 1024;
/// 一度に返す件数の上限
pub const MAX_HITS: usize = 300;

/// 1文字を、探すための形に寄せる（大文字→小文字、カタカナ→ひらがな）。1文字は必ず1文字になる
fn fold_char(c: char) -> char {
    match c {
        // ァ..ヶ → ぁ..ゖ
        '\u{30A1}'..='\u{30F6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
        'A'..='Z' => c.to_ascii_lowercase(),
        c if c.is_ascii() => c,
        c => {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        }
    }
}

/// 本文・名前を探すための形にする（文字数は変わらない）
pub fn fold(s: &str) -> String {
    s.chars().map(fold_char).collect()
}

/// 探す言葉を、本文と同じ形にする（全角英数などもそろえる）
fn fold_query(s: &str) -> String {
    fold(&s.nfkc().collect::<String>())
}

#[derive(Clone, Serialize, Deserialize)]
struct Doc {
    #[serde(rename = "p")]
    path: PathBuf,
    #[serde(rename = "s")]
    size: u64,
    #[serde(rename = "m")]
    mtime: u64,
    #[serde(rename = "t")]
    text: String,
    #[serde(skip)]
    folded: String,
    #[serde(skip)]
    name_folded: String,
}

impl Doc {
    fn new(path: PathBuf, size: u64, mtime: u64, text: String) -> Self {
        let mut d = Self { path, size, mtime, text, folded: String::new(), name_folded: String::new() };
        d.prepare();
        d
    }
    fn prepare(&mut self) {
        self.folded = fold(&self.text);
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.name_folded = fold_query(&name);
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    docs: Vec<Doc>,
}

/// 見つかった本文の一部。hit が true の所が探した言葉
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Piece {
    pub t: String,
    pub hit: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    /// 名前に言葉が入っている
    pub name_hit: bool,
    /// 本文の中で言葉が出てくる回数（多すぎる分は数えない）
    pub count: usize,
    /// 本文のうち、言葉が出てくるあたり
    pub snippet: Vec<Piece>,
    pub size: u64,
    pub mtime: u64,
}

/// ファイルの大きさと更新日時（秒）
pub fn stamp(path: &Path) -> Option<(u64, u64)> {
    let m = fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    let t = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    Some((m.len(), t))
}

/// 索引に入れる本文。読めない形式・大きすぎるもの・動画や音声は空（名前だけで探す）
pub fn text_for(path: &Path) -> String {
    use crate::extract;
    if !extract::is_supported(path) || crate::media::is_video(path) || crate::media::is_audio(path) {
        return String::new();
    }
    let size = fs::metadata(path).map_or(0, |m| m.len());
    if size > MAX_BYTES && !extract::reads_metadata_only(path) {
        return String::new();
    }
    // 壊れたファイルで読み取りが panic しても、索引づくりは止めない
    let got = catch_unwind(AssertUnwindSafe(|| extract::extract_text(path, false))).ok().and_then(|r| r.ok());
    let Some(x) = got else { return String::new() };
    let mut t = x.text;
    // 文字だけのファイルは、先頭にモデル向けの説明（例: （JSON のデータ））が付いているので外す
    if t.starts_with('（') && extract::TEXT_EXTS.iter().any(|e| path.extension().map_or(false, |x| x.eq_ignore_ascii_case(e))) {
        if let Some(p) = t.find('）') {
            t = t[p + '）'.len_utf8()..].trim_start().to_string();
        }
    }
    if t.chars().count() > MAX_CHARS {
        t = t.chars().take(MAX_CHARS).collect();
    }
    t
}

#[derive(Default)]
pub struct Index {
    docs: HashMap<String, Doc>,
    /// 保存していない変更がある
    dirty: bool,
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

impl Index {
    pub fn load(file: &Path) -> Self {
        let saved: Saved = fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let docs = saved
            .docs
            .into_iter()
            .map(|mut d| {
                d.prepare();
                (key(&d.path), d)
            })
            .collect();
        Self { docs, dirty: false }
    }

    /// 変更があれば保存する（書きかけで壊れないよう、別名に書いてから置き換える）
    pub fn save(&mut self, file: &Path) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let mut docs: Vec<&Doc> = self.docs.values().collect();
        docs.sort_by(|a, b| a.path.cmp(&b.path));
        #[derive(Serialize)]
        struct Out<'a> {
            docs: Vec<&'a Doc>,
        }
        let s = serde_json::to_string(&Out { docs }).unwrap_or_default();
        if let Some(d) = file.parent() {
            fs::create_dir_all(d)?;
        }
        let tmp = file.with_extension("json.tmp");
        fs::write(&tmp, s)?;
        fs::rename(&tmp, file)?;
        self.dirty = false;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    pub fn contains(&self, p: &Path) -> bool {
        self.docs.contains_key(&key(p))
    }

    /// 索引の内容がこのファイルの今の状態と同じか
    pub fn is_fresh(&self, p: &Path, size: u64, mtime: u64) -> bool {
        self.docs.get(&key(p)).map_or(false, |d| d.size == size && d.mtime == mtime)
    }

    pub fn put(&mut self, path: PathBuf, size: u64, mtime: u64, text: String) {
        self.docs.insert(key(&path), Doc::new(path, size, mtime, text));
        self.dirty = true;
    }

    /// keep に入っていないファイルを索引から外す。戻り値: 外した数
    pub fn retain(&mut self, keep: &std::collections::HashSet<String>) -> usize {
        let before = self.docs.len();
        self.docs.retain(|k, _| keep.contains(k));
        let n = before - self.docs.len();
        if n > 0 {
            self.dirty = true;
        }
        n
    }

    /// 言葉（空白で区切ると「すべてを含む」）で探す。名前に入っているもの・何度も出てくるものを先に
    pub fn search(&self, query: &str) -> Vec<Hit> {
        let terms: Vec<String> = fold_query(query).split_whitespace().map(str::to_string).collect();
        if terms.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(usize, Hit)> = Vec::new();
        for d in self.docs.values() {
            let mut name_terms = 0;
            let mut count = 0;
            let mut ok = true;
            for t in &terms {
                let in_name = d.name_folded.contains(t.as_str());
                let n = d.folded.match_indices(t.as_str()).take(99).count();
                if !in_name && n == 0 {
                    ok = false;
                    break;
                }
                name_terms += in_name as usize;
                count += n;
            }
            if !ok {
                continue;
            }
            let score = name_terms * 1000 + count.min(999);
            hits.push((
                score,
                Hit {
                    path: d.path.clone(),
                    name: d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    name_hit: name_terms > 0,
                    count,
                    snippet: snippet(&d.text, &d.folded, &terms),
                    size: d.size,
                    mtime: d.mtime,
                },
            ));
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.mtime.cmp(&a.1.mtime)).then(a.1.name.cmp(&b.1.name)));
        hits.into_iter().take(MAX_HITS).map(|(_, h)| h).collect()
    }
}

/// 本文のうち、最初に言葉が出てくるあたり（前に少し・後ろに多め）。言葉の所に印を付ける
fn snippet(text: &str, folded: &str, terms: &[String]) -> Vec<Piece> {
    const BEFORE: usize = 30;
    const AFTER: usize = 110;
    let first = terms.iter().filter_map(|t| folded.find(t.as_str())).min();
    let tc: Vec<char> = text.chars().collect();
    let fc: Vec<char> = folded.chars().collect();
    if tc.len() != fc.len() {
        return Vec::new();
    }
    let (start, end) = match first {
        Some(b) => {
            let at = folded[..b].chars().count();
            let s = at.saturating_sub(BEFORE);
            (s, (at + AFTER).min(tc.len()))
        }
        // 名前だけに入っている: 本文の頭
        None => (0, (BEFORE + AFTER).min(tc.len())),
    };
    // 窓の中で言葉に当たる文字に印
    let mut mark = vec![false; end - start];
    let win: Vec<char> = fc[start..end].to_vec();
    for t in terms {
        let tv: Vec<char> = t.chars().collect();
        if tv.is_empty() || tv.len() > win.len() {
            continue;
        }
        let mut i = 0;
        while i + tv.len() <= win.len() {
            if win[i..i + tv.len()] == tv[..] {
                mark[i..i + tv.len()].iter_mut().for_each(|m| *m = true);
                i += tv.len();
            } else {
                i += 1;
            }
        }
    }
    let mut out: Vec<Piece> = Vec::new();
    for (k, c) in tc[start..end].iter().enumerate() {
        match out.last_mut() {
            Some(p) if p.hit == mark[k] => p.t.push(*c),
            _ => out.push(Piece { t: c.to_string(), hit: mark[k] }),
        }
    }
    if start > 0 {
        out.insert(0, Piece { t: "…".into(), hit: false });
    }
    if end < tc.len() {
        out.push(Piece { t: "…".into(), hit: false });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_kana_and_case() {
        assert_eq!(fold("カタカナABCｶ"), "かたかなabcｶ");
        assert_eq!(fold_query("ＡＢＣ　ﾃｽﾄ"), "abc てすと");
        assert_eq!(fold("Ä").chars().count(), 1);
    }

    #[test]
    fn searches_body_and_name() {
        let mut ix = Index::default();
        ix.put(PathBuf::from(r"C:\d\請求書.pdf"), 1, 10, "株式会社テスト 御中 ご請求金額 12,000円 お支払期限".into());
        ix.put(PathBuf::from(r"C:\d\memo.txt"), 1, 20, "明日の会議はテスト環境について".into());
        ix.put(PathBuf::from(r"C:\d\photo.jpg"), 1, 30, String::new());

        // ひらがなで探してもカタカナに当たる。両方に入っているので2件
        let h = ix.search("てすと");
        assert_eq!(h.len(), 2);
        // 空白区切りは「すべてを含む」
        let h = ix.search("テスト 請求");
        assert_eq!(h.len(), 1);
        assert!(h[0].name_hit, "名前に「請求」が入っている");
        assert!(h[0].snippet.iter().any(|p| p.hit && p.t == "テスト"));
        // 名前だけで探せる
        assert_eq!(ix.search("PHOTO").len(), 1);
        assert!(ix.search("ない言葉").is_empty());
    }

    #[test]
    fn snippet_marks_terms() {
        let text = "あいうえお Rust の検索 かきくけこ";
        let s = snippet(text, &fold(text), &["rust".into()]);
        let joined: String = s.iter().map(|p| p.t.as_str()).collect();
        assert_eq!(joined, text);
        assert_eq!(s.iter().filter(|p| p.hit).map(|p| p.t.as_str()).collect::<Vec<_>>(), ["Rust"]);
    }

    #[test]
    fn saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("autoname-ft-{}", std::process::id()));
        let file = dir.join("fulltext.json");
        let mut ix = Index::default();
        ix.put(PathBuf::from(r"C:\d\a.txt"), 5, 7, "本文です".into());
        ix.save(&file).unwrap();
        let ix2 = Index::load(&file);
        assert!(ix2.is_fresh(Path::new(r"C:\D\A.TXT"), 5, 7));
        assert_eq!(ix2.search("本文").len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
