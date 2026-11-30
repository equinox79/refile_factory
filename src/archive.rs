//! 圧縮ファイル（ZIP・7z・RAR・LZH・tar・tar.gz/bz2/xz）の中身の説明。一覧・種類の内訳に加えて、
//! - 中の写真の EXIF（撮影日・GPS→地名）を集計する
//! - 中身を最大3つまで実際に読む（文書は本文の冒頭、写真は画像対応モデルに見せる）
//! これらを合わせて、モデルに全体のまとまりを判断させる。全体の展開はしない。
//! ZIP は自前で読み、ほかの形式は OS に入っている bsdtar（libarchive。Windows 10 以降・mac に標準）で読む。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};

use crate::exif::PhotoMeta;

/// 一覧に載せる最大件数（プレビュー用 / 解析用。解析では見本を優先して短くする）
const MAX_LIST: usize = 40;
const MAX_LIST_WITH_SAMPLES: usize = 25;
/// 解析でモデルに渡す ZIP の説明の上限文字数（ふつうの文書より長く取る）
pub const MODEL_CHARS: usize = 2000;
/// 中身を読む数
const SAMPLES: usize = 3;
/// 本文を読む文書（中の ZIP は読まない）
const DOC_EXTS: &[&str] = &["pdf", "docx", "xlsx", "pptx", "txt", "md", "markdown", "csv", "html", "htm"];
const MAX_DOC_ENTRY: u64 = 30 * 1024 * 1024;
const DOC_CHARS: usize = 250;
/// 画像対応モデルに見せる写真
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png"];
const MAX_IMAGE_ENTRY: u64 = 6 * 1024 * 1024;
/// EXIF を読む写真（先頭だけ読めば足りる）
const EXIF_EXTS: &[&str] = &["jpg", "jpeg", "heic", "heif", "tif", "tiff"];
const EXIF_HEAD: u64 = 256 * 1024;
const MAX_EXIF: usize = 500;

/// ZIP を読んだ結果
pub struct ZipRead {
    /// モデルに渡す説明文
    pub text: String,
    /// 画像対応モデルに見せる中の写真
    pub images: Vec<Vec<u8>>,
    /// 写真が中心の ZIP なら、EXIF から割り出した撮影日（最も早い日）と撮影場所（最も多い場所）
    pub meta: Option<PhotoMeta>,
}

struct Entry {
    index: usize,
    name: String,
    ext: String,
    size: u64,
    encrypted: bool,
}

/// ZIP と同じように扱う圧縮ファイルの拡張子
pub const ARCHIVE_EXTS: &[&str] = &["zip", "7z", "rar", "lzh", "lha", "tar", "tgz", "tbz", "tbz2", "txz", "gz", "bz2", "xz", "cab"];

/// 圧縮ファイルの種類
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Zip,
    /// bsdtar で一覧・中身を読めるもの（7z・RAR・LZH・tar・tar.gz など・CAB）
    Other(&'static str),
    /// 1つのファイルを圧縮しただけのもの（xxx.csv.gz など）
    Single(&'static str),
}

/// 圧縮ファイルなら、その種類
pub fn kind(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    Some(match ext {
        "zip" => Kind::Zip,
        "7z" => Kind::Other("7z"),
        "rar" => Kind::Other("RAR"),
        "lzh" | "lha" => Kind::Other("LZH"),
        "cab" => Kind::Other("CAB"),
        "tar" | "tgz" | "tbz" | "tbz2" | "txz" => Kind::Other("tar"),
        "gz" | "bz2" | "xz" if name.trim_end_matches(&format!(".{}", ext)).ends_with(".tar") => Kind::Other("tar"),
        "gz" => Kind::Single("gzip"),
        "bz2" => Kind::Single("bzip2"),
        "xz" => Kind::Single("xz"),
        _ => return None,
    })
}

pub fn is_archive(path: &Path) -> bool {
    kind(path).is_some()
}

/// プレビュー用の軽い説明（一覧と EXIF の集計だけ。中身は読まない）
pub fn describe(path: &Path) -> Result<String> {
    Ok(read_with(path, false, false)?.text)
}

/// 解析用。中身を最大3つ読み、want_images なら写真を画像対応モデル用に添える
pub fn read(path: &Path, want_images: bool) -> Result<ZipRead> {
    read_with(path, want_images, true)
}

fn read_with(path: &Path, want_images: bool, sample: bool) -> Result<ZipRead> {
    match kind(path) {
        Some(Kind::Zip) | None => read_zip_with(path, want_images, sample),
        Some(Kind::Other(label)) => read_bsdtar(path, label, want_images, sample),
        Some(Kind::Single(label)) => {
            let inner = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            Ok(ZipRead {
                text: format!(
                    "【{}で圧縮した1つのファイル】中身のファイル名: {}\n【名前の付け方】中身はこの1つのファイル。その名前から何のファイルかを判断する。分からなければ confidence を low にする。\n",
                    label, inner
                ),
                images: Vec::new(),
                meta: None,
            })
        }
    }
}

// ---------------------------------------------------------------- bsdtar（ZIP 以外）

/// 使う bsdtar（PATH の別の tar、たとえば Git の GNU tar を拾わないよう、OS の場所を指す）
fn bsdtar() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Path::new(&root).join("System32").join("tar.exe")
    }
    #[cfg(target_os = "macos")]
    {
        "/usr/bin/tar".into()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        "bsdtar".into()
    }
}

/// bsdtar を動かして標準出力を受け取る（limit バイトまで。時間がかかりすぎたら止める）
fn run_bsdtar(args: &[&std::ffi::OsStr], limit: u64) -> Result<Vec<u8>> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(bsdtar());
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // 黒い画面を出さない
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().context("tar を起動できません")?;
    let mut out = child.stdout.take().context("tar の出力を受け取れません")?;
    let mut err = child.stderr.take().context("tar の出力を受け取れません")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(limit).read_to_end(&mut buf);
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut err).take(4096).read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let buf = reader.join().unwrap_or_default();
    let ebuf = err_reader.join().unwrap_or_default();
    match status {
        None => anyhow::bail!("圧縮ファイルの読み取りに時間がかかりすぎました"),
        // 上限まで読んで途中で閉じたときは失敗扱いにしない
        Some(s) if !s.success() && (buf.len() as u64) < limit => {
            let msg = decode_name(&ebuf);
            if msg.to_lowercase().contains("encrypt") || msg.contains("passphrase") {
                anyhow::bail!("パスワード付きの圧縮ファイルです");
            }
            anyhow::bail!("圧縮ファイルとして読めません（{}）", msg.lines().next().unwrap_or("").trim());
        }
        Some(_) => Ok(buf),
    }
}

/// `tar -tvf` の1行（権限 リンク数 所有者 グループ 大きさ 日付×3 名前）から (ディレクトリか, 大きさ, 名前)
fn parse_tv_line(line: &str) -> Option<(bool, u64, String)> {
    let mut rest = line;
    let mut fields = Vec::with_capacity(8);
    for _ in 0..8 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        fields.push(&rest[..end]);
        rest = &rest[end..];
    }
    let name = rest.trim_start_matches([' ', '\t']).trim_end_matches(['\r', '\n']);
    // シンボリックリンクは「名前 -> 先」
    let name = name.split(" -> ").next().unwrap_or(name);
    if name.is_empty() {
        return None;
    }
    Some((fields[0].starts_with('d'), fields[4].parse().unwrap_or(0), name.to_string()))
}

fn read_bsdtar(path: &Path, label: &str, want_images: bool, sample: bool) -> Result<ZipRead> {
    let p = path.as_os_str();
    let listing = run_bsdtar(&["-tvf".as_ref(), p], 8 * 1024 * 1024)?;
    let mut entries = Vec::new();
    for (i, line) in decode_name(&listing).lines().enumerate() {
        let Some((dir, size, name)) = parse_tv_line(line) else { continue };
        let name = name.replace('\\', "/").trim_start_matches("./").to_string();
        if dir || name.ends_with('/') {
            continue;
        }
        let ext = Path::new(&name).extension().and_then(|x| x.to_str()).unwrap_or("").to_lowercase();
        entries.push(Entry { index: i, name, ext, size, encrypted: false });
    }
    // 中身を1つ取り出す（名前が - で始まるものは tar の指定と紛れるので読まない）
    let mut fetch = |e: &Entry, limit: u64| -> Option<Vec<u8>> {
        if e.name.starts_with('-') {
            return None;
        }
        let b = run_bsdtar(&["-xOf".as_ref(), p, e.name.as_ref()], limit).ok()?;
        (!b.is_empty()).then_some(b)
    };
    describe_entries(label, entries, None, &mut fetch, want_images, sample, MAX_EXIF_STREAM)
}

/// ZIP 以外は1つ取り出すたびに tar を動かすので、EXIF を読む写真の数を抑える
const MAX_EXIF_STREAM: usize = 24;

/// Windows で作った ZIP は名前が Shift_JIS のことが多い（UTF-8 の印がない）
fn decode_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(raw).0.into_owned(),
    }
}

fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.0} KB", (b / 1e3).max(1.0))
    }
}

/// プレビュー用の軽い説明（一覧と EXIF の集計だけ。中身は読まない）
pub fn describe_zip(path: &Path) -> Result<String> {
    Ok(read_zip_with(path, false, false)?.text)
}

/// 解析用（ZIP）。中身を最大3つ読み、want_images なら写真を画像対応モデル用に添える
pub fn read_zip(path: &Path, want_images: bool) -> Result<ZipRead> {
    read_zip_with(path, want_images, true)
}

/// 偏りなく k 個を選ぶ（先頭・中ほど・末尾…）
fn spread<T: Copy>(v: &[T], k: usize) -> Vec<T> {
    if v.len() <= k {
        return v.to_vec();
    }
    (0..k).map(|i| v[if k == 1 { 0 } else { i * (v.len() - 1) / (k - 1) }]).collect()
}

fn read_entry(zip: &mut zip::ZipArchive<File>, index: usize, limit: u64) -> Option<Vec<u8>> {
    let e = zip.by_index(index).ok()?;
    let mut buf = Vec::new();
    e.take(limit).read_to_end(&mut buf).ok()?;
    (!buf.is_empty()).then_some(buf)
}

/// 中の文書の本文の冒頭（一時ファイルに書き出して、ふだんの抽出処理で読む）
fn doc_excerpt(fetch: &mut dyn FnMut(&Entry, u64) -> Option<Vec<u8>>, e: &Entry) -> Option<String> {
    let bytes = fetch(e, MAX_DOC_ENTRY)?;
    let tmp = std::env::temp_dir().join(format!("autoname-zip-{}-{}.{}", std::process::id(), e.index, e.ext));
    std::fs::write(&tmp, bytes).ok()?;
    let text = crate::extract::extract_text(&tmp, false).map(|x| x.text);
    let _ = std::fs::remove_file(&tmp);
    let s: String = text.ok()?.chars().take(DOC_CHARS).collect();
    (!s.trim().is_empty()).then_some(s)
}

fn read_zip_with(path: &Path, want_images: bool, sample: bool) -> Result<ZipRead> {
    let f = File::open(path).with_context(|| format!("読み込み失敗: {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(f).context("ZIP として開けません（壊れているか、分割された一部の可能性）")?;

    // ---- 一覧
    let mut entries: Vec<Entry> = Vec::new();
    let mut latest = String::new();
    for i in 0..zip.len() {
        let Ok(e) = zip.by_index_raw(i) else { continue };
        let name = decode_name(e.name_raw()).replace('\\', "/");
        if e.is_dir() || name.ends_with('/') {
            continue;
        }
        if let Some(d) = e.last_modified() {
            let s = format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day());
            if d.year() > 1980 && s > latest {
                latest = s;
            }
        }
        let ext = Path::new(&name).extension().and_then(|x| x.to_str()).unwrap_or("").to_lowercase();
        entries.push(Entry { index: i, name, ext, size: e.size(), encrypted: e.encrypted() });
    }
    let mut fetch = |e: &Entry, limit: u64| read_entry(&mut zip, e.index, limit);
    describe_entries("ZIP", entries, (!latest.is_empty()).then_some(latest), &mut fetch, want_images, sample, MAX_EXIF)
}

/// 一覧と中身の見本から、モデルに渡す説明を作る（形式によらず共通）
fn describe_entries(
    label: &str,
    entries: Vec<Entry>,
    latest: Option<String>,
    fetch: &mut dyn FnMut(&Entry, u64) -> Option<Vec<u8>>,
    want_images: bool,
    sample: bool,
    max_exif: usize,
) -> Result<ZipRead> {
    // Mac の付帯ファイルは数えない
    let mut entries: Vec<Entry> = entries
        .into_iter()
        .filter(|e| !(e.name.starts_with("__MACOSX/") || e.name.rsplit('/').next().map_or(false, |n| n.starts_with("._") || n == ".DS_Store")))
        .collect();
    if entries.is_empty() {
        anyhow::bail!("圧縮ファイルの中にファイルがありません");
    }
    let mut by_ext: BTreeMap<String, usize> = BTreeMap::new();
    let mut top_dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut total = 0u64;
    for e in &entries {
        total += e.size;
        *by_ext.entry(if e.ext.is_empty() { "拡張子なし".into() } else { e.ext.to_uppercase() }).or_default() += 1;
        if let Some((d, _)) = e.name.split_once('/') {
            *top_dirs.entry(d.to_string()).or_default() += 1;
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let encrypted = entries.iter().any(|e| e.encrypted);

    // ---- 写真の EXIF を集計（撮影日の範囲・撮影場所）。多ければ偏りなく選ぶ
    let all_photos: Vec<&Entry> = entries.iter().filter(|e| EXIF_EXTS.contains(&e.ext.as_str()) && !e.encrypted).collect();
    let photos: Vec<&Entry> = spread(&all_photos, max_exif);
    let mut dates: Vec<String> = Vec::new();
    let mut places: BTreeMap<String, usize> = BTreeMap::new();
    for e in &photos {
        let Some(head) = fetch(e, EXIF_HEAD) else { continue };
        let Some(m) = crate::exif::read_bytes(&head) else { continue };
        if let Some(d) = m.date {
            dates.push(d);
        }
        if let Some(p) = m.place {
            *places.entry(p).or_default() += 1;
        }
    }
    dates.sort();
    let mut places: Vec<(String, usize)> = places.into_iter().collect();
    places.sort_by(|a, b| b.1.cmp(&a.1));

    // ---- 説明文
    let mut out = format!("【{}ファイルの中身】ファイル {} 個（展開後 合計 {}）", label, entries.len(), human(total));
    if let Some(latest) = &latest {
        out.push_str(&format!("。中のファイルの最新の更新日: {}", latest));
    }
    if encrypted {
        out.push_str("。パスワード付き");
    }
    let mut kinds: Vec<(String, usize)> = by_ext.into_iter().collect();
    kinds.sort_by(|a, b| b.1.cmp(&a.1));
    out.push_str(&format!(
        "\n種類の内訳: {}",
        kinds.iter().take(8).map(|(k, n)| format!("{} {}", k, n)).collect::<Vec<_>>().join(" / ")
    ));
    if !top_dirs.is_empty() {
        out.push_str(&format!("\n中のフォルダ: {}", top_dirs.keys().take(10).cloned().collect::<Vec<_>>().join(" / ")));
    }
    // 写真が半分以上なら「写真の ZIP」。そうでなければ文書が主（写真は画像対応モデルに見せない。画像に引っぱられるため）
    let image_count = entries.iter().filter(|e| IMAGE_EXTS.contains(&e.ext.as_str()) || EXIF_EXTS.contains(&e.ext.as_str())).count();
    let photo_centric = image_count * 2 >= entries.len();
    // 文書が主の ZIP では、一部の写真の撮影日・場所は渡さない（題名や日付がそれに引っぱられるため）
    if !photo_centric {
        dates.clear();
        places.clear();
    }
    if let (Some(first), Some(last)) = (dates.first(), dates.last()) {
        let range = if first == last { first.clone() } else { format!("{} 〜 {}", first, last) };
        out.push_str(&format!("\n写真の撮影日（EXIF）: {}（写真 {} 枚のうち {} 枚に記録）", range, photos.len(), dates.len()));
    }
    if !places.is_empty() {
        out.push_str(&format!(
            "\n写真の撮影場所（GPSから推定・英語表記）: {}",
            places.iter().take(3).map(|(p, n)| format!("{}（{}枚）", p, n)).collect::<Vec<_>>().join(" / ")
        ));
    }
    out.push_str(
        "\n【名前の付け方】複数のファイルをまとめた圧縮ファイル。一覧・写真の撮影日と場所・中身の見本を合わせて、中身全体のまとまり\
         （形の例: 「〈場所〉の〈出来事〉の写真」「〈案件名〉の資料一式」。〈〉の中は実際の中身から決め、例の言葉を流用しない）を title にする。\
         写真と文書が混ざっていれば、多いほう・主なほうを中心に。見本の1つの題名をそのまま使わない。\
         IMG_1234・DSC0001 のような意味のない名前や番号は題名に入れない。type は中身に合わせる（写真が中心なら「写真」、文書なら「資料」など）。\
         写真の撮影日があれば date はその最初の日。何のまとまりか分からなければ confidence を low にする。",
    );
    out.push('\n');

    // ---- 中身の見本（最大3つ）。文書と写真の両方があれば両方から、一覧の中で偏らないように選ぶ。
    // モデルに渡す文字数には上限があるので、見本を一覧より先に置く
    let mut images = Vec::new();
    if sample {
        let docs: Vec<usize> = (0..entries.len())
            .filter(|&i| {
                let e = &entries[i];
                DOC_EXTS.contains(&e.ext.as_str()) && e.size <= MAX_DOC_ENTRY && !e.encrypted
            })
            .collect();
        let imgs: Vec<usize> = if want_images && photo_centric {
            (0..entries.len())
                .filter(|&i| {
                    let e = &entries[i];
                    IMAGE_EXTS.contains(&e.ext.as_str()) && e.size <= MAX_IMAGE_ENTRY && !e.encrypted
                })
                .collect()
        } else {
            Vec::new()
        };
        let (nd, ni) = match (docs.len(), imgs.len()) {
            (0, i) => (0, i.min(SAMPLES)),
            (d, 0) => (d.min(SAMPLES), 0),
            (d, i) => {
                // 数の多いほうを多めに（どちらも最低1つ）
                let want_d = ((SAMPLES * d) as f64 / (d + i) as f64).round().clamp(1.0, (SAMPLES - 1) as f64) as usize;
                let nd = want_d.min(d);
                (nd, (SAMPLES - nd).min(i))
            }
        };
        let mut picked: Vec<usize> = spread(&docs, nd);
        picked.extend(spread(&imgs, ni));
        picked.sort();
        if !picked.is_empty() {
            out.push_str(&format!("【中身の見本（{} 個中 {} 個を読んだもの。参考）】\n", entries.len(), picked.len()));
        }
        for (n, &i) in picked.iter().enumerate() {
            let e = &entries[i];
            if IMAGE_EXTS.contains(&e.ext.as_str()) {
                if let Some(b) = fetch(e, MAX_IMAGE_ENTRY) {
                    images.push(b);
                    out.push_str(&format!("{}) {}: 写真（添付画像の {} 枚目）\n", n + 1, e.name, images.len()));
                }
            } else {
                match doc_excerpt(fetch, e) {
                    Some(s) => out.push_str(&format!("{}) {}: {}\n", n + 1, e.name, s)),
                    None => out.push_str(&format!("{}) {}: （本文を読み取れず）\n", n + 1, e.name)),
                }
            }
        }
    }

    let max_list = if sample { MAX_LIST_WITH_SAMPLES } else { MAX_LIST };
    out.push_str("一覧:\n");
    for e in entries.iter().take(max_list) {
        out.push_str(&e.name);
        out.push('\n');
    }
    if entries.len() > max_list {
        out.push_str(&format!("…ほか {} 個\n", entries.len() - max_list));
    }

    // 写真が中心（半分以上）の ZIP なら、EXIF の撮影日・場所を確かな情報として使う
    let meta = (photo_centric && (!dates.is_empty() || !places.is_empty())).then(|| PhotoMeta {
        date: dates.first().cloned(),
        gps: None,
        place: places.first().map(|(p, _)| p.clone()),
        recorded: false,
    });
    Ok(ZipRead { text: out, images, meta })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip(files: &[(&str, &[u8])]) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("autoname-zip-test-{}-{}", std::process::id(), files.len()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.zip");
        let mut w = zip::ZipWriter::new(File::create(&p).unwrap());
        for (name, data) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
        (dir, p)
    }

    #[test]
    fn lists_entries_and_samples_documents() {
        let (dir, p) = make_zip(&[
            ("旅行/IMG_0001.jpg", b"x"),
            ("旅行/IMG_0002.jpg", b"x"),
            ("readme.txt", "箱根旅行の写真です".as_bytes()),
            ("行程.md", "# 1日目 箱根湯本".as_bytes()),
            ("__MACOSX/._readme.txt", b"x"),
        ]);
        let r = read_zip(&p, false).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let d = r.text;
        assert!(d.contains("ファイル 4 個"), "{}", d);
        assert!(d.contains("JPG 2"), "{}", d);
        assert!(d.contains("旅行/IMG_0001.jpg"), "{}", d);
        assert!(d.contains("readme.txt: 箱根旅行の写真です"), "{}", d);
        assert!(d.contains("1日目 箱根湯本"), "{}", d);
        assert!(!d.contains("__MACOSX"), "{}", d);
        assert!(r.images.is_empty());
    }

    #[test]
    fn samples_at_most_three_from_both_kinds() {
        let files: Vec<(String, Vec<u8>)> = (0..6)
            .map(|i| (format!("doc{}.txt", i), format!("文書{}", i).into_bytes()))
            .chain((0..6).map(|i| (format!("p{}.png", i), b"\x89PNG".to_vec())))
            .collect();
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        let (dir, p) = make_zip(&refs);
        let r = read_zip(&p, true).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let n = r.text.lines().filter(|l| l.starts_with(|c: char| c.is_ascii_digit()) && l.contains(") ")).count();
        assert_eq!(n, 3, "{}", r.text);
        assert!(!r.images.is_empty() && r.images.len() < 3, "{}", r.text);
    }

    /// 撮影日と GPS だけを持つ最小の EXIF（APP1）を JPEG の先頭に入れる
    pub(crate) fn with_exif(jpeg: &[u8], date: &str, lat: f64, lon: f64) -> Vec<u8> {
        let mut t: Vec<u8> = b"II*\0\x08\0\0\0".to_vec();
        let entry = |t: &mut Vec<u8>, tag: u16, typ: u16, n: u32, v: u32| {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&typ.to_le_bytes());
            t.extend_from_slice(&n.to_le_bytes());
            t.extend_from_slice(&v.to_le_bytes());
        };
        // IFD0(8..38): Exif と GPS への参照
        t.extend_from_slice(&2u16.to_le_bytes());
        entry(&mut t, 0x8769, 4, 1, 38);
        entry(&mut t, 0x8825, 4, 1, 76);
        t.extend_from_slice(&0u32.to_le_bytes());
        // Exif IFD(38..56) + 撮影日時(56..76)
        t.extend_from_slice(&1u16.to_le_bytes());
        entry(&mut t, 0x9003, 2, 20, 56);
        t.extend_from_slice(&0u32.to_le_bytes());
        let mut d = format!("{} 10:00:00", date.replace('-', ":")).into_bytes();
        d.resize(20, 0);
        t.extend_from_slice(&d);
        // GPS IFD(76..130) + 緯度(130..154) + 経度(154..178)
        t.extend_from_slice(&4u16.to_le_bytes());
        entry(&mut t, 1, 2, 2, u32::from_le_bytes(*b"N\0\0\0"));
        entry(&mut t, 2, 5, 3, 130);
        entry(&mut t, 3, 2, 2, u32::from_le_bytes(*b"E\0\0\0"));
        entry(&mut t, 4, 5, 3, 154);
        t.extend_from_slice(&0u32.to_le_bytes());
        for v in [lat, lon] {
            let (deg, min) = (v.trunc(), (v.fract() * 60.0));
            for (num, den) in [(deg as u32, 1u32), (min.trunc() as u32, 1), ((min.fract() * 6000.0).round() as u32, 100)] {
                t.extend_from_slice(&num.to_le_bytes());
                t.extend_from_slice(&den.to_le_bytes());
            }
        }
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&((2 + 6 + t.len()) as u16).to_be_bytes());
        out.extend_from_slice(b"Exif\0\0");
        out.extend_from_slice(&t);
        out.extend_from_slice(jpeg.get(2..).unwrap_or(&[0xFF, 0xD9]));
        out
    }

    #[test]
    fn photo_zip_dates_and_places_come_from_exif() {
        let a = with_exif(&[0xFF, 0xD8, 0xFF, 0xD9], "2026-10-03", 35.2329, 139.1069);
        let b = with_exif(&[0xFF, 0xD8, 0xFF, 0xD9], "2026-10-05", 35.2329, 139.1069);
        let (dir, p) = make_zip(&[("DSC0001.jpg", &a), ("DSC0002.jpg", &b), ("memo.txt", "持ち物".as_bytes())]);
        let r = read_zip(&p, false).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert!(r.text.contains("写真の撮影日（EXIF）: 2026-10-03 〜 2026-10-05（写真 2 枚のうち 2 枚に記録）"), "{}", r.text);
        assert!(r.text.contains("JP（2枚）"), "{}", r.text);
        let m = r.meta.expect("写真が中心なので撮影情報を使う");
        assert_eq!(m.date.as_deref(), Some("2026-10-03"));
        assert!(m.place.is_some());
    }

    /// 確認用の ZIP を作る: AUTONAME_ZIP_SRC の JPEG に撮影日（10/3〜）と箱根の GPS を付けて写真の ZIP に、
    /// AUTONAME_ZIP_DOCS の文書と写真2枚で混在の ZIP にする。出力先は AUTONAME_TEST_OUT
    #[test]
    #[ignore]
    fn make_fixture_zips() {
        let (Ok(src), Ok(docs), Ok(out)) =
            (std::env::var("AUTONAME_ZIP_SRC"), std::env::var("AUTONAME_ZIP_DOCS"), std::env::var("AUTONAME_TEST_OUT"))
        else {
            return;
        };
        let photos: Vec<(String, Vec<u8>)> = std::fs::read_dir(src)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().map_or(false, |x| x == "jpg"))
            .enumerate()
            .map(|(i, e)| {
                let date = format!("2026-10-{:02}", 3 + i / 3);
                (format!("DCIM/DSC_{:04}.JPG", 101 + i), with_exif(&std::fs::read(e.path()).unwrap(), &date, 35.2329, 139.1069))
            })
            .collect();
        let write = |name: &str, files: &[(String, Vec<u8>)]| {
            let mut w = zip::ZipWriter::new(File::create(Path::new(&out).join(name)).unwrap());
            for (n, d) in files {
                w.start_file(n.as_str(), zip::write::SimpleFileOptions::default()).unwrap();
                w.write_all(d).unwrap();
            }
            w.finish().unwrap();
        };
        write("photos_1003.zip", &photos);
        let mut mixed: Vec<(String, Vec<u8>)> = std::fs::read_dir(docs)
            .unwrap()
            .flatten()
            .map(|e| (format!("資料/{}", e.file_name().to_string_lossy()), std::fs::read(e.path()).unwrap()))
            .collect();
        mixed.extend(photos.into_iter().take(2));
        write("download (5).zip", &mixed);
    }

    #[test]
    fn parses_bsdtar_listing() {
        assert_eq!(
            parse_tv_line("-rw-rw-rw-  0 0      0          23 11 30 09:44 資料/メモ 1.txt"),
            Some((false, 23, "資料/メモ 1.txt".to_string()))
        );
        assert_eq!(parse_tv_line("drwxr-xr-x  0 user   staff       0 Nov 30  2025 資料/").map(|x| x.0), Some(true));
        assert_eq!(kind(Path::new("a.TAR.GZ")), Some(Kind::Other("tar")));
        assert_eq!(kind(Path::new("data.csv.gz")), Some(Kind::Single("gzip")));
        assert_eq!(kind(Path::new("old.lzh")), Some(Kind::Other("LZH")));
        assert_eq!(kind(Path::new("a.pdf")), None);
    }

    /// OS の bsdtar で tar.bz2・tgz・7z を作って読む（bsdtar がなければ何もしない）
    #[test]
    fn reads_other_archives_with_bsdtar() {
        if !bsdtar().exists() && cfg!(windows) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("autoname-bsdtar-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("資料")).unwrap();
        std::fs::write(dir.join("資料").join("行程.txt"), "箱根旅行の行程 1日目は湯本".as_bytes()).unwrap();
        std::fs::write(dir.join("資料").join("持ち物.md"), "# 持ち物\nタオル".as_bytes()).unwrap();
        for (name, args) in [("a.tar.bz2", vec!["-cjf"]), ("a.tgz", vec!["-czf"]), ("a.7z", vec!["--format", "7zip", "-cf"])] {
            let mut c = std::process::Command::new(bsdtar());
            c.current_dir(&dir).args(&args).arg(name).arg("資料");
            if !c.status().map_or(false, |s| s.success()) {
                continue;
            }
            let r = read(&dir.join(name), false).unwrap();
            assert!(r.text.contains("ファイル 2 個"), "{}: {}", name, r.text);
            assert!(r.text.contains("箱根旅行の行程"), "{}: {}", name, r.text);
            assert!(r.text.contains("資料/持ち物.md"), "{}: {}", name, r.text);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spread_picks_evenly() {
        assert_eq!(spread(&[1, 2, 3, 4, 5, 6, 7], 3), vec![1, 4, 7]);
        assert_eq!(spread(&[1, 2], 3), vec![1, 2]);
        assert_eq!(spread(&[1, 2, 3], 1), vec![1]);
    }
}
