//! 解析ログ: 1件の解析ごと（と、適用・スキップしたとき）に1行の JSON を
//! %LOCALAPPDATA%\autoname\logs\analysis.jsonl へ追記する。
//! 「保持（判定できない）」や「失敗」がなぜ起きたかを後から調べるためのもの。外部には送らない。
//! 集計は app/scripts/analysis-report.ps1。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use autoname::plan::Status;
use serde_json::{json, Value};

/// これを超えたら analysis.1.jsonl に回す（古い分は1世代だけ残す）
const MAX_BYTES: u64 = 20 * 1024 * 1024;

static LOCK: Mutex<()> = Mutex::new(());

pub fn dir() -> PathBuf {
    autoname::data_dir().join("logs")
}

pub fn path() -> PathBuf {
    dir().join("analysis.jsonl")
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn append(mut v: Value) {
    v["when"] = json!(now());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let p = path();
    let _ = fs::create_dir_all(dir());
    if fs::metadata(&p).map_or(false, |m| m.len() > MAX_BYTES) {
        let _ = fs::rename(&p, dir().join("analysis.1.jsonl"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}", v);
    }
}

fn ext(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// 解析1件。steps は plan_one の詳細ログ（抽出文字数・モデル出力・確度の理由など）
pub fn analyzed(path: &Path, engine: &str, model: &str, status: &Status, steps: Vec<String>, ms: u128) {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut v = json!({
        "event": "analyzed",
        "file": path,
        "name": path.file_name().map(|n| n.to_string_lossy()),
        "ext": ext(path),
        "size": size,
        "engine": engine,
        "model": model,
        "ms": ms as u64,
        "steps": steps,
    });
    match status {
        Status::Rename(p) => {
            let f = &p.fields;
            v["outcome"] = json!("rename");
            v["suggestion"] = json!(p.dst.file_name().map(|n| n.to_string_lossy()));
            v["score"] = json!(p.score);
            v["reasons"] = json!(p.reasons);
            v["via"] = json!(p.via);
            v["fields"] = json!({
                "title": f.title, "type": f.doc_type, "date": f.date, "org": f.org, "orgKind": f.org_kind,
                "place": f.place, "amount": f.amount, "summary": f.summary, "confidence": f.confidence,
            });
            v["dest"] = json!(p.dest);
            v["destReason"] = json!(p.dest_reason);
            v["rule"] = json!(p.rule_id);
        }
        Status::Hold { reason, summary } => {
            v["outcome"] = json!("hold");
            v["reason"] = json!(reason);
            v["summary"] = json!(summary);
        }
        Status::Failed(m) => {
            v["outcome"] = json!("failed");
            v["reason"] = json!(m);
        }
        Status::Skipped(m) => {
            v["outcome"] = json!("skipped");
            v["reason"] = json!(m);
        }
        Status::Same => v["outcome"] = json!("same"),
    }
    append(v);
}

/// 適用したもの。提案を手直ししたか・振り分け先を変えたかも残す（提案の当たり外れを見るため）
pub fn applied(old: &Path, new: &Path, suggestion: Option<&str>, edited: bool, dest_manual: bool) {
    append(json!({
        "event": "applied",
        "file": old,
        "newFile": new,
        "suggestion": suggestion,
        "final": new.file_name().map(|n| n.to_string_lossy()),
        "edited": edited,
        "destManual": dest_manual,
    }));
}

/// 解析の件数と内訳（設定画面用）
pub fn summary() -> String {
    let Ok(s) = fs::read_to_string(path()) else { return "まだ記録はありません".into() };
    let (mut n, mut hold, mut failed, mut edited) = (0, 0, 0, 0);
    for line in s.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        match (v["event"].as_str(), v["outcome"].as_str()) {
            (Some("analyzed"), o) => {
                n += 1;
                match o {
                    Some("hold") => hold += 1,
                    Some("failed") => failed += 1,
                    _ => {}
                }
            }
            (Some("applied"), _) if v["edited"].as_bool() == Some(true) => edited += 1,
            _ => {}
        }
    }
    if n == 0 {
        return "まだ記録はありません".into();
    }
    format!("解析 {} 件（判定できず {}・失敗 {}・名前を手直し {}）", n, hold, failed, edited)
}

pub fn skipped(path: &Path, status: &str) {
    append(json!({ "event": "userSkip", "file": path, "status": status }));
}
