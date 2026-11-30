//! ユーザーが手で直した名前を記憶し、似た文書の命名時にプロンプトへ好みの例として添える。
//! 保存先: %LOCALAPPDATA%\autoname\examples.jsonl（手元のみ。外部には送らない）

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const MAX_KEEP: usize = 200;
const SNIPPET_CHARS: usize = 160;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Example {
    /// 元のファイル名（拡張子なし）
    pub orig: String,
    /// 本文の冒頭
    pub snippet: String,
    /// ユーザーが最終的に付けた名前（拡張子なし）
    pub name: String,
}

fn path() -> PathBuf {
    crate::data_dir().join("examples.jsonl")
}

fn load() -> Vec<Example> {
    fs::read_to_string(path())
        .map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
        .unwrap_or_default()
}

/// 直した名前を1件記録する。古いものは MAX_KEEP 件を超えたら捨てる
pub fn record(orig: &str, snippet: &str, name: &str) -> std::io::Result<()> {
    let ex = Example { orig: orig.to_string(), snippet: snippet.chars().take(SNIPPET_CHARS).collect(), name: name.to_string() };
    let mut all = load();
    all.retain(|e| !(e.orig == ex.orig && e.snippet == ex.snippet));
    all.push(ex);
    if all.len() > MAX_KEEP {
        all.drain(..all.len() - MAX_KEEP);
    }
    let p = path();
    fs::create_dir_all(p.parent().unwrap())?;
    let mut f = fs::File::create(&p)?;
    for e in all {
        writeln!(f, "{}", serde_json::to_string(&e).unwrap_or_default())?;
    }
    Ok(())
}

pub fn count() -> usize {
    load().len()
}

pub fn clear() {
    let _ = fs::remove_file(path());
}

fn bigrams(s: &str) -> HashSet<(char, char)> {
    let c: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    c.windows(2).map(|w| (w[0], w[1])).collect()
}

/// 本文が似ている記録を最大 k 件返す（文字2-gramのJaccard類似度）
pub fn similar(content: &str, k: usize) -> Vec<Example> {
    let all = load();
    if all.is_empty() {
        return Vec::new();
    }
    let q = bigrams(&content.chars().take(SNIPPET_CHARS).collect::<String>());
    let mut scored: Vec<(f64, Example)> = all
        .into_iter()
        .map(|e| {
            let b = bigrams(&e.snippet);
            let inter = q.intersection(&b).count() as f64;
            let union = (q.len() + b.len()) as f64 - inter;
            (if union > 0.0 { inter / union } else { 0.0 }, e)
        })
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    // 少しでも似ているものだけを採用する（無関係な例で引っ張られないように）
    scored.into_iter().filter(|(s, _)| *s > 0.05).take(k).map(|(_, e)| e).collect()
}

/// プロンプトに添える文章。記録がなければ空
pub fn prompt_block(content: &str, k: usize) -> String {
    let ex = similar(content, k);
    if ex.is_empty() {
        return String::new();
    }
    let mut s = String::from("\n【ユーザーが過去に手で直した命名例（好みの参考。区切り文字・語順・粒度・言語を合わせる）】\n");
    for e in ex {
        let snip: String = e.snippet.chars().take(60).collect();
        s.push_str(&format!("- 元の名前「{}」／内容「{}」→ 最終的な名前「{}」\n", e.orig, snip, e.name));
    }
    s
}
