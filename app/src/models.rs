//! 同梱エンジンで使うモデル（GGUF）の一覧・ダウンロード・削除。
//! モデルは %LOCALAPPDATA%\autoname\models\<id>\ に置く。
//! ダウンロードは途中から再開でき、終わったら SHA-256 で中身を確かめる。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

pub struct ModelDef {
    pub id: &'static str,
    pub name: &'static str,
    pub desc: &'static str,
    /// 本体
    pub model: ModelFile,
    /// 画像を読むための追加ファイル
    pub mmproj: ModelFile,
    /// GPU で快適に動かすのに欲しい専用メモリ（MB）
    pub vram_mb: u64,
}

pub const STANDARD: &str = "qwen3.5-4b";
pub const HIGH: &str = "qwen3.5-9b";

pub static CATALOG: &[ModelDef] = &[
    ModelDef {
        id: STANDARD,
        name: "標準（Qwen3.5 4B）",
        desc: "多くのPCで動きます。GPUがなくても使えます",
        model: ModelFile {
            name: "Qwen3.5-4B-Q4_K_M.gguf",
            url: "https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/Qwen3.5-4B-Q4_K_M.gguf",
            size: 2_740_937_888,
            sha256: "00fe7986ff5f6b463e62455821146049db6f9313603938a70800d1fb69ef11a4",
        },
        mmproj: ModelFile {
            name: "mmproj-F16.gguf",
            url: "https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/mmproj-F16.gguf",
            size: 672_423_616,
            sha256: "cd88edcf8d031894960bb0c9c5b9b7e1fea6ebee02b9f7ce925a00d12891f864",
        },
        vram_mb: 0,
    },
    ModelDef {
        id: HIGH,
        name: "高機能（Qwen3.5 9B）",
        desc: "読み取りの精度が上がります。GPUメモリ 8GB 以上を推奨",
        model: ModelFile {
            name: "Qwen3.5-9B-Q4_K_M.gguf",
            url: "https://huggingface.co/unsloth/Qwen3.5-9B-GGUF/resolve/main/Qwen3.5-9B-Q4_K_M.gguf",
            size: 5_680_522_464,
            sha256: "03b74727a860a56338e042c4420bb3f04b2fec5734175f4cb9fa853daf52b7e8",
        },
        mmproj: ModelFile {
            name: "mmproj-F16.gguf",
            url: "https://huggingface.co/unsloth/Qwen3.5-9B-GGUF/resolve/main/mmproj-F16.gguf",
            size: 918_166_080,
            sha256: "f70dc3509053962b0d0d3ee8a7eacebf5d60aa560cad78254ae8698516ae029f",
        },
        vram_mb: 7_500,
    },
];

pub fn get(id: &str) -> Option<&'static ModelDef> {
    CATALOG.iter().find(|m| m.id == id)
}

pub fn dir() -> PathBuf {
    // 開発版も本番と同じモデルを使う（数GBあるので二重に持たない）
    autoname::shared_data_dir().join("models")
}

pub fn model_path(m: &ModelDef) -> PathBuf {
    dir().join(m.id).join(m.model.name)
}

pub fn mmproj_path(m: &ModelDef) -> PathBuf {
    dir().join(m.id).join(m.mmproj.name)
}

fn present(p: &Path, f: &ModelFile) -> bool {
    fs::metadata(p).map_or(false, |md| md.len() == f.size)
}

/// 本体と画像用ファイルがそろっているか
pub fn installed(m: &ModelDef) -> bool {
    present(&model_path(m), &m.model) && present(&mmproj_path(m), &m.mmproj)
}

pub fn has_mmproj(m: &ModelDef) -> bool {
    present(&mmproj_path(m), &m.mmproj)
}

// ---------------------------------------------------------------- 画面用

#[derive(Clone, Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub id: String,
    pub done: u64,
    pub total: u64,
    /// "download" / "verify"
    pub stage: String,
    /// 1秒あたりのバイト数
    pub speed: u64,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModelRow {
    pub id: String,
    pub name: String,
    pub desc: String,
    pub size: u64,
    pub installed: bool,
    pub recommended: bool,
    pub progress: Option<Progress>,
    pub error: Option<String>,
}

static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);
static LAST_ERROR: Mutex<Option<(String, String)>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// このPCに合うモデル（GPU の専用メモリで決める）
pub fn recommended(vram_mb: u64) -> &'static str {
    if vram_mb >= get(HIGH).map_or(u64::MAX, |m| m.vram_mb) {
        HIGH
    } else {
        STANDARD
    }
}

pub fn rows(vram_mb: u64) -> Vec<ModelRow> {
    let prog = lock(&PROGRESS).clone();
    let err = lock(&LAST_ERROR).clone();
    let rec = recommended(vram_mb);
    CATALOG
        .iter()
        .map(|m| ModelRow {
            id: m.id.into(),
            name: m.name.into(),
            desc: m.desc.into(),
            size: m.model.size + m.mmproj.size,
            installed: installed(m),
            recommended: m.id == rec,
            progress: prog.clone().filter(|p| p.id == m.id),
            error: err.clone().filter(|(id, _)| id == m.id).map(|(_, e)| e),
        })
        .collect()
}

pub fn downloading() -> Option<String> {
    lock(&PROGRESS).as_ref().map(|p| p.id.clone())
}

pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

// ---------------------------------------------------------------- ダウンロード

/// モデルをダウンロードする（終わるまで戻らない）。on_progress は進み具合が変わるたびに呼ぶ
pub fn download(id: &str, on_progress: &dyn Fn()) -> Result<()> {
    let m = get(id).context("知らないモデルです")?;
    {
        let mut p = lock(&PROGRESS);
        if p.is_some() {
            bail!("ほかのモデルをダウンロード中です");
        }
        *p = Some(Progress { id: id.into(), total: m.model.size + m.mmproj.size, stage: "download".into(), ..Default::default() });
    }
    CANCEL.store(false, Ordering::SeqCst);
    *lock(&LAST_ERROR) = None;
    on_progress();
    let r = (|| {
        // 先に小さい画像用ファイル、次に本体
        fetch(&m.mmproj, &mmproj_path(m), 0, on_progress)?;
        fetch(&m.model, &model_path(m), m.mmproj.size, on_progress)
    })();
    *lock(&PROGRESS) = None;
    if let Err(e) = &r {
        let msg = if CANCEL.load(Ordering::SeqCst) { "中止しました（続きから再開できます）".to_string() } else { format!("{:#}", e) };
        *lock(&LAST_ERROR) = Some((id.into(), msg));
    }
    on_progress();
    r
}

fn set_progress(f: impl FnOnce(&mut Progress)) {
    if let Some(p) = lock(&PROGRESS).as_mut() {
        f(p);
    }
}

/// 1ファイルを取ってくる。offset はこのファイルより前に済んだバイト数（進み具合の表示用）
fn fetch(f: &ModelFile, dest: &Path, offset: u64, on_progress: &dyn Fn()) -> Result<()> {
    if present(dest, f) {
        set_progress(|p| p.done = offset + f.size);
        return Ok(());
    }
    let dir = dest.parent().context("保存先が不正です")?;
    fs::create_dir_all(dir)?;
    let part = dest.with_extension("gguf.part");
    let mut have = fs::metadata(&part).map_or(0, |m| m.len());
    if have > f.size {
        fs::remove_file(&part)?;
        have = 0;
    }
    if have < f.size {
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout_read(Duration::from_secs(60)).build();
        let mut req = agent.get(f.url).set("User-Agent", "autoname");
        if have > 0 {
            req = req.set("Range", &format!("bytes={}-", have));
        }
        let resp = req.call().map_err(|e| anyhow::anyhow!("ダウンロードを始められませんでした: {}", e))?;
        #[cfg(test)]
        eprintln!("{}: {} バイトから, HTTP {}", f.name, have, resp.status());
        if resp.status() != 206 {
            // 途中から受け取れないサーバーなら最初から
            have = 0;
        }
        let mut out = fs::OpenOptions::new().create(true).write(true).append(have > 0).truncate(have == 0).open(&part)?;
        let mut rd = resp.into_reader();
        let mut buf = vec![0u8; 1 << 20];
        let (mut last, mut last_bytes, start) = (Instant::now(), have, Instant::now());
        let mut speed = 0u64;
        loop {
            if CANCEL.load(Ordering::SeqCst) {
                bail!("中止しました");
            }
            let n = rd.read(&mut buf).context("ダウンロードが途切れました（もう一度押すと続きから再開します）")?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).context("保存に失敗しました（ディスクの空きを確かめてください）")?;
            have += n as u64;
            if last.elapsed() >= Duration::from_millis(400) {
                let dt = last.elapsed().as_secs_f64();
                let now_speed = ((have - last_bytes) as f64 / dt) as u64;
                speed = if speed == 0 || start.elapsed() < Duration::from_secs(2) { now_speed } else { (speed * 3 + now_speed) / 4 };
                last = Instant::now();
                last_bytes = have;
                set_progress(|p| {
                    p.done = offset + have;
                    p.speed = speed;
                });
                on_progress();
            }
        }
        out.flush()?;
        drop(out);
        if have != f.size {
            bail!("ダウンロードが途中で終わりました（もう一度押すと続きから再開します）");
        }
    }
    // 中身を確かめる
    set_progress(|p| {
        p.stage = "verify".into();
        p.done = offset + f.size;
    });
    on_progress();
    let got = sha256_file(&part)?;
    if !got.eq_ignore_ascii_case(f.sha256) {
        let _ = fs::remove_file(&part);
        bail!("ダウンロードしたファイルが壊れていました。もう一度お試しください");
    }
    fs::rename(&part, dest)?;
    set_progress(|p| p.stage = "download".into());
    Ok(())
}

fn sha256_file(p: &Path) -> Result<String> {
    let mut f = fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if CANCEL.load(Ordering::SeqCst) {
            bail!("中止しました");
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{:02x}", b)).collect())
}

/// モデルを消す（途中までのファイルも）
pub fn delete(id: &str) -> Result<()> {
    let m = get(id).context("知らないモデルです")?;
    if downloading().as_deref() == Some(id) {
        bail!("ダウンロード中です。先に中止してください");
    }
    let d = dir().join(m.id);
    if d.exists() {
        fs::remove_dir_all(&d).context("モデルを削除できませんでした（使用中かもしれません）")?;
    }
    *lock(&LAST_ERROR) = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendation_follows_vram() {
        assert_eq!(recommended(0), STANDARD);
        assert_eq!(recommended(4096), STANDARD);
        assert_eq!(recommended(8151), HIGH);
    }

    /// 実際にダウンロードする（数GB）。途中で中止して、続きから再開できるかも確かめる。
    /// AUTONAME_TEST_MODEL=qwen3.5-4b cargo test -p autoname-app -- --ignored real_download
    #[test]
    #[ignore]
    fn real_download() {
        let id = std::env::var("AUTONAME_TEST_MODEL").unwrap_or_else(|_| STANDARD.into());
        let m = get(&id).unwrap();
        if !installed(m) {
            let t = std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(8));
                cancel();
            });
            let first = download(&id, &|| {});
            t.join().unwrap();
            let part = |f: &ModelFile, p: PathBuf| fs::metadata(p.with_extension("gguf.part")).map_or(0, |m| m.len()).min(f.size);
            let had = part(&m.mmproj, mmproj_path(m)) + part(&m.model, model_path(m)) + if present(&mmproj_path(m), &m.mmproj) { m.mmproj.size } else { 0 };
            eprintln!("1回目: {:?}, 途中まで {} バイト", first.as_ref().err(), had);
            let last = std::sync::Mutex::new(Instant::now());
            download(&id, &|| {
                let mut l = last.lock().unwrap();
                if l.elapsed() > Duration::from_secs(20) {
                    *l = Instant::now();
                    if let Some(p) = lock(&PROGRESS).clone() {
                        eprintln!("{} {:.1}/{:.1} GB {:.1} MB/s", p.stage, p.done as f64 / 1e9, p.total as f64 / 1e9, p.speed as f64 / 1e6);
                    }
                }
            })
            .unwrap();
        }
        assert!(installed(m));
    }

    #[test]
    fn catalog_is_consistent() {
        for m in CATALOG {
            assert_eq!(m.model.sha256.len(), 64);
            assert_eq!(m.mmproj.sha256.len(), 64);
            assert!(m.model.url.ends_with(m.model.name));
            assert!(m.mmproj.url.ends_with(m.mmproj.name));
        }
    }
}
