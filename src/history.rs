//! 履歴: 改名（＋移動）とスキップの記録。改名は1件ずつ、またはまとめて元に戻せる。
//! 保存先: %LOCALAPPDATA%\autoname\history.json（旧形式 history.jsonl は初回に取り込む）

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// 改名済み（移動を含む）
    Done,
    /// スキップ（元の名前のまま残した）
    Skip,
    /// 元に戻し済み
    Undone,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Done => "改名済み",
            State::Skip => "スキップ",
            State::Undone => "元に戻し済み",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    pub id: u64,
    /// 同じ「適用」でまとめて実行したものは同じ batch
    pub batch: u64,
    /// UNIX 時刻（秒）
    pub when: u64,
    pub state: State,
    /// 元のパス
    pub old: PathBuf,
    /// 新しいパス（スキップは None）
    #[serde(default)]
    pub new: Option<PathBuf>,
    /// この操作で新しく作ったフォルダ（浅い順）
    #[serde(default)]
    pub dirs: Vec<PathBuf>,
    /// 振り分けに使った整理ルールの id
    #[serde(default)]
    pub rule: Option<String>,
}

impl Entry {
    /// 別フォルダへ移動したか
    pub fn moved(&self) -> bool {
        let parent = |p: &Path| p.parent().map(|d| d.to_string_lossy().to_lowercase());
        self.new.as_deref().map_or(false, |n| parent(n) != parent(&self.old))
    }
}

/// 実行した1件
pub struct DoneItem {
    pub old: PathBuf,
    pub new: PathBuf,
    pub dirs: Vec<PathBuf>,
    pub rule: Option<String>,
}

fn path() -> PathBuf {
    crate::data_dir().join("history.json")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// 旧形式（1行1バッチの jsonl）
#[derive(Deserialize)]
struct OldBatch {
    time: u64,
    renames: Vec<(PathBuf, PathBuf)>,
    #[serde(default)]
    dirs: Vec<PathBuf>,
}

fn migrate_old() -> Vec<Entry> {
    let Ok(s) = fs::read_to_string(crate::data_dir().join("history.jsonl")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (b, line) in s.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let Ok(batch) = serde_json::from_str::<OldBatch>(line) else { continue };
        for (i, (old, new)) in batch.renames.into_iter().enumerate() {
            out.push(Entry {
                id: out.len() as u64 + 1,
                batch: b as u64 + 1,
                when: batch.time,
                state: State::Done,
                old,
                new: Some(new),
                dirs: if i == 0 { batch.dirs.clone() } else { Vec::new() },
                rule: None,
            });
        }
    }
    out
}

/// 全履歴（古い順）
pub fn load() -> Vec<Entry> {
    match fs::read_to_string(path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => migrate_old(),
    }
}

fn save(entries: &[Entry]) -> Result<()> {
    let p = path();
    fs::create_dir_all(p.parent().unwrap())?;
    // 書きかけで壊れないよう、一時ファイルに書いてから置き換える
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(entries)?)?;
    fs::rename(&tmp, &p).context("履歴を保存できません")
}

fn next_ids(entries: &[Entry]) -> (u64, u64) {
    let id = entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    let batch = entries.iter().map(|e| e.batch).max().unwrap_or(0) + 1;
    (id, batch)
}

/// 改名（＋移動）した結果を記録する。戻り値: batch 番号
pub fn record_done(items: Vec<DoneItem>) -> Result<u64> {
    let mut all = load();
    let (mut id, batch) = next_ids(&all);
    if items.is_empty() {
        return Ok(batch);
    }
    let when = now();
    for it in items {
        all.push(Entry { id, batch, when, state: State::Done, old: it.old, new: Some(it.new), dirs: it.dirs, rule: it.rule });
        id += 1;
    }
    save(&all)?;
    Ok(batch)
}

/// スキップ（元の名前のまま残す）を記録する
pub fn record_skip(paths: Vec<PathBuf>) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut all = load();
    let (mut id, batch) = next_ids(&all);
    let when = now();
    for old in paths {
        all.push(Entry { id, batch, when, state: State::Skip, old, new: None, dirs: Vec::new(), rule: None });
        id += 1;
    }
    save(&all)
}

/// 1件を元に戻す（名前と場所の両方）。戻したファイルのパスを返す
fn undo_entry(all: &mut [Entry], id: u64) -> Result<PathBuf> {
    let e = all.iter_mut().find(|e| e.id == id).context("その履歴は見つかりません")?;
    if e.state != State::Done {
        bail!("「{}」の履歴は元に戻せません", e.state.label());
    }
    let new = e.new.clone().context("移動先の記録がありません")?;
    if !new.exists() {
        bail!("ファイルが見つかりません（移動・削除された可能性）: {}", new.display());
    }
    let same = new.to_string_lossy().to_lowercase() == e.old.to_string_lossy().to_lowercase();
    if e.old.exists() && !same {
        bail!("元の名前のファイルが既にあります: {}", e.old.display());
    }
    crate::sort::move_file(&new, &e.old).with_context(|| format!("元に戻せません: {}", new.display()))?;
    e.state = State::Undone;
    Ok(e.old.clone())
}

/// autoname が作ったフォルダのうち、空になったものを片付ける（深い方から）
fn cleanup_dirs(all: &[Entry]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = all.iter().flat_map(|e| e.dirs.iter().cloned()).collect();
    dirs.sort_by_key(|d| d.components().count());
    dirs.dedup();
    crate::sort::remove_empty_dirs(&dirs)
}

/// 1件を元に戻す。戻したファイルのパス
pub fn undo(id: u64) -> Result<PathBuf> {
    let mut all = load();
    let r = undo_entry(&mut all, id);
    cleanup_dirs(&all);
    save(&all)?;
    r
}

/// 直近の「適用」でまとめて改名したものを元に戻す。経過メッセージを返す
pub fn undo_last_batch() -> Result<Vec<String>> {
    let mut all = load();
    let batch = all.iter().filter(|e| e.state == State::Done).map(|e| e.batch).max().context("元に戻せる履歴がありません")?;
    let ids: Vec<u64> = all.iter().rev().filter(|e| e.batch == batch && e.state == State::Done).map(|e| e.id).collect();
    let mut msgs = Vec::new();
    let mut failed = 0;
    for id in ids {
        let new = all.iter().find(|e| e.id == id).and_then(|e| e.new.clone()).unwrap_or_default();
        match undo_entry(&mut all, id) {
            Ok(old) => msgs.push(format!("戻しました: {} -> {}", new.display(), old.display())),
            Err(e) => {
                failed += 1;
                msgs.push(format!("失敗: {:#}", e));
            }
        }
    }
    for d in cleanup_dirs(&all) {
        msgs.push(format!("空になったフォルダを削除: {}", d.display()));
    }
    save(&all)?;
    if failed > 0 {
        msgs.push(format!("{} 件は戻せませんでした", failed));
    }
    Ok(msgs)
}

/// 今日（ローカル時刻）に改名した件数。元に戻したものは数えない
pub fn renamed_today() -> usize {
    let start = local_midnight();
    load().iter().filter(|e| e.state == State::Done && e.when >= start).count()
}

/// 整理ルールごとの今月（ローカル時刻）の適用件数
pub fn rule_count_this_month(rule: &str) -> usize {
    let start = local_month_start();
    load().iter().filter(|e| e.state == State::Done && e.when >= start && e.rule.as_deref() == Some(rule)).count()
}

/// 経過時間の表示（例: 3分前 / 2時間前 / 5日前）
pub fn ago(when: u64) -> String {
    let d = now().saturating_sub(when);
    match d {
        0..=59 => "たった今".into(),
        60..=3599 => format!("{}分前", d / 60),
        3600..=86399 => format!("{}時間前", d / 3600),
        _ => format!("{}日前", d / 86400),
    }
}

// --- ローカル時刻（タイムゾーンのずれだけ使う。外部ライブラリなし）

#[cfg(windows)]
fn utc_offset_secs() -> i64 {
    // 日本など夏時間のない地域を主対象に、現在のバイアスを使う
    #[repr(C)]
    struct SystemTime16([u16; 8]);
    #[repr(C)]
    struct Tzi {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime16,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime16,
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTimeZoneInformation(tzi: *mut Tzi) -> u32;
    }
    let mut t: Tzi = unsafe { std::mem::zeroed() };
    let r = unsafe { GetTimeZoneInformation(&mut t) };
    let bias = t.bias + if r == 2 { t.daylight_bias } else { t.standard_bias };
    -(bias as i64) * 60
}

#[cfg(not(windows))]
fn utc_offset_secs() -> i64 {
    0
}

fn local_now() -> i64 {
    now() as i64 + utc_offset_secs()
}

fn local_midnight() -> u64 {
    let l = local_now();
    (l - l.rem_euclid(86400) - utc_offset_secs()).max(0) as u64
}

fn local_month_start() -> u64 {
    let l = local_now();
    let days = l.div_euclid(86400);
    let (y, m, _) = civil_from_days(days);
    let start_days = days_from_civil(y, m, 1);
    (start_days * 86400 - utc_offset_secs()).max(0) as u64
}

/// 1970-01-01 からの日数 → (年, 月, 日)（Howard Hinnant のアルゴリズム）
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(days_from_civil(2026, 11, 29)), (2026, 11, 29));
        assert_eq!(days_from_civil(2024, 3, 1) - days_from_civil(2024, 2, 28), 2);
    }
}
