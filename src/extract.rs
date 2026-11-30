use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use anyhow::{Context, Result};
use pulldown_cmark::{Event, Parser as MdParser, TagEnd};
use scraper::{Html, Selector};

pub const SUPPORTED: &[&str] = &[
    "txt", "md", "markdown", "html", "htm", "pdf", "docx", "xlsx", "pptx", "png", "jpg", "jpeg", "bmp", "tif", "tiff",
    // Office のマクロ付き・テンプレート（中身は docx/xlsx/pptx と同じ）
    "docm", "dotx", "xlsm", "xltx", "pptm", "potx",
    // 古い Office 形式（Windows 標準の IFilter で読む）
    "doc", "xls", "ppt",
    // JPEG の別名・WebP・GIF・HEIC（Windows の画像機能で PNG に直して読む）
    "jfif", "webp", "gif", "heic",
];

/// 文字だけのファイル（テキストとして読む）
pub const TEXT_EXTS: &[&str] = &[
    "csv", "tsv", "json", "geojson", "xml", "kml", "gpx", "svg", "srt", "vtt", "ics", "log", "yaml", "yml",
];

/// テキストとして読む上限
const TEXT_MAX_BYTES: u64 = 256 * 1024;

/// テキスト層がこれ未満の文字数ならスキャンPDFとみなしOCRを使う
const MIN_TEXT_CHARS: usize = 20;
/// OCR する最大ページ数
const OCR_PAGES: u32 = 2;

pub struct Extracted {
    pub text: String,
    /// OCR で得たテキストか
    pub ocr: bool,
    /// 画像対応モデルに渡すページ画像（PNG/JPEG）。OCRを使った場合のみ
    pub images: Vec<Vec<u8>>,
    /// 写真の EXIF（撮影日・GPS）。画像ファイルで取得できた場合のみ
    pub meta: Option<crate::exif::PhotoMeta>,
}

/// 画像対応モデルに渡すページ画像の幅(px)と、元画像をそのまま渡す上限サイズ
const VISION_WIDTH: u32 = 800;
const VISION_PAGES: u32 = 1;
const VISION_MAX_BYTES: u64 = 6 * 1024 * 1024;

pub fn is_supported(path: &Path) -> bool {
    let ext = ext_lower(path);
    SUPPORTED.contains(&ext.as_str()) || TEXT_EXTS.contains(&ext.as_str()) || reads_metadata_only(path) || crate::archive::is_archive(path)
}

/// 中身全体は読まず、一覧や情報だけを読む形式（ZIP など一覧が別にある圧縮ファイル・動画・音声）。大きくてもサイズ上限の対象にしない。
/// tar.gz などは一覧を作るのに全体を展開しながら読むので、ふつうのサイズ上限に従う
pub fn reads_metadata_only(path: &Path) -> bool {
    matches!(ext_lower(path).as_str(), "zip" | "7z" | "rar" | "cab") || crate::media::is_video(path) || crate::media::is_audio(path)
}

pub fn is_image(path: &Path) -> bool {
    matches!(ext_lower(path).as_str(), "png" | "jpg" | "jpeg" | "jfif" | "bmp" | "tif" | "tiff" | "gif" | "webp" | "heic")
}

/// 先頭だけを文字として読む（UTF-8 でなければ Shift_JIS）
fn read_text_head(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut buf = Vec::new();
    fs::File::open(path)
        .with_context(|| format!("読み込み失敗: {}", path.display()))?
        .take(TEXT_MAX_BYTES)
        .read_to_end(&mut buf)?;
    let s = match std::str::from_utf8(&buf) {
        Ok(s) => s.to_string(),
        // 途中で切った UTF-8 の末尾だけが壊れている場合
        Err(e) if e.error_len().is_none() => String::from_utf8_lossy(&buf[..e.valid_up_to()]).into_owned(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(&buf).0.into_owned(),
    };
    Ok(s.trim_start_matches('\u{feff}').to_string())
}

/// 文字だけのファイルを、モデルに渡しやすい形にする（字幕は時刻を、XML はタグを除く）
/// 1行目はモデル向けの説明（例: （動画の字幕））
fn text_file(path: &Path, ext: &str) -> Result<String> {
    let s = read_text_head(path)?;
    let (hint, body) = match ext {
        "csv" | "tsv" => ("表の先頭。1行目は見出しのことが多い", s),
        "xml" => ("XML のデータ", xml_text(&s)),
        "kml" | "gpx" => ("地図の地点・経路のデータ", xml_text(&s)),
        "svg" => ("SVG の図。図の中の文字", xml_text(&s)),
        "geojson" => ("地図の地点・範囲のデータ", s),
        "srt" | "vtt" => ("動画の字幕", subtitle_text(&s)),
        "ics" => ("カレンダーの予定", ics_text(&s)),
        "json" => ("JSON のデータ", s),
        "yaml" | "yml" => ("YAML の設定・データ", s),
        _ => ("ログなどの文字のファイル", s),
    };
    Ok(format!("（{}）\n{}", hint, body))
}

/// SVG を白地の PNG にする（長辺 width px）。描けなければ None。中の文字は描かない（文字は別に読む）
pub fn svg_png(path: &Path, width: u32) -> Option<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    if fs::metadata(path).ok()?.len() > 8 * 1024 * 1024 {
        return None;
    }
    let data = fs::read(path).ok()?;
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).ok()?;
    let size = tree.size();
    let (w0, h0) = (size.width().max(1.0), size.height().max(1.0));
    let scale = width as f32 / w0.max(h0);
    let (w, h) = (((w0 * scale).ceil() as u32).clamp(1, 4096), ((h0 * scale).ceil() as u32).clamp(1, 4096));
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    pixmap.fill(tiny_skia::Color::WHITE);
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.encode_png().ok()
}

/// 改行を残した本文（プレビュー用、説明の行は除く）。文字だけのファイルのみ
pub fn extract_text_lines(path: &Path) -> Option<String> {
    let ext = ext_lower(path);
    if !TEXT_EXTS.contains(&ext.as_str()) {
        return None;
    }
    text_file(path, &ext).ok().map(|t| t.lines().skip(1).collect::<Vec<_>>().join("\n"))
}

/// XML の文字の部分だけ（KML・GPX・SVG など。タグは捨てる）
fn xml_text(s: &str) -> String {
    use quick_xml::events::Event as X;
    let mut r = quick_xml::Reader::from_str(s);
    let mut out = String::new();
    // <style> と <script> の中身は見た目の指定なので読まない
    let mut skip = 0usize;
    let is_skip = |n: &[u8]| matches!(n, b"style" | b"script");
    let push = |t: &str, out: &mut String| {
        let t = strip_tags(t);
        let t = t.trim();
        if !t.is_empty() {
            out.push_str(t);
            out.push('\n');
        }
    };
    loop {
        match r.read_event() {
            Ok(X::Start(e)) if is_skip(e.local_name().as_ref()) => skip += 1,
            Ok(X::End(e)) if is_skip(e.local_name().as_ref()) => skip = skip.saturating_sub(1),
            Ok(X::Text(t)) if skip == 0 => {
                if let Ok(t) = t.unescape() {
                    push(&t, &mut out);
                }
            }
            Ok(X::CData(t)) if skip == 0 => push(&String::from_utf8_lossy(&t), &mut out),
            Ok(X::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// 文字の中に埋め込まれた HTML のタグを除く（KML の説明欄など）
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// 字幕（SRT / VTT）: 番号と時刻の行を除いたせりふ
fn subtitle_text(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("-->") && !l.chars().all(|c| c.is_ascii_digit()) && *l != "WEBVTT")
        .collect::<Vec<_>>()
        .join("\n")
}

/// 予定（ICS）: 件名・日時・場所・説明だけ
fn ics_text(s: &str) -> String {
    const KEYS: &[(&str, &str)] =
        &[("SUMMARY", "件名"), ("DTSTART", "開始"), ("DTEND", "終了"), ("LOCATION", "場所"), ("DESCRIPTION", "説明"), ("ORGANIZER", "主催")];
    let mut out = String::new();
    for l in s.lines() {
        let Some((k, v)) = l.split_once(':') else { continue };
        let k = k.split(';').next().unwrap_or("");
        if let Some((_, name)) = KEYS.iter().find(|(key, _)| *key == k) {
            out.push_str(&format!("{}: {}\n", name, v.replace("\\n", " ").replace("\\,", ",")));
        }
    }
    if out.is_empty() {
        s.to_string()
    } else {
        out
    }
}

fn ext_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// UTF-8 でなければ Shift_JIS として読む
fn read_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("読み込み失敗: {}", path.display()))?;
    match String::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(e) => {
            let (s, _, _) = encoding_rs::SHIFT_JIS.decode(e.as_bytes());
            Ok(s.into_owned())
        }
    }
}

/// 拡張子に応じてテキストを抽出し、空白を畳んで返す
pub fn extract_text(path: &Path, want_images: bool) -> Result<Extracted> {
    let mut ocr = false;
    let mut images: Vec<Vec<u8>> = Vec::new();
    let mut meta = None;
    let raw = match ext_lower(path).as_str() {
        "txt" => read_text(path)?,
        "md" | "markdown" => {
            let content = read_text(path)?;
            let mut text = String::new();
            for event in MdParser::new(&content) {
                match event {
                    Event::Text(t) | Event::Code(t) => text.push_str(&t),
                    Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item) => text.push('\n'),
                    _ => {}
                }
            }
            text
        }
        "html" | "htm" => {
            let content = read_text(path)?;
            let document = Html::parse_document(&content);
            let selector = Selector::parse("title, h1, h2, h3, p").unwrap();
            let mut text = String::new();
            for element in document.select(&selector) {
                text.push_str(&element.text().collect::<Vec<_>>().join(" "));
                text.push('\n');
            }
            text
        }
        ext @ ("docx" | "xlsx" | "pptx") => crate::office::extract(path, ext)?,
        "docm" | "dotx" => crate::office::extract(path, "docx")?,
        "xlsm" | "xltx" => crate::office::extract(path, "xlsx")?,
        "pptm" | "potx" => crate::office::extract(path, "pptx")?,
        "doc" | "xls" | "ppt" => crate::ifilter::extract(path)?,
        // SVG は中の文字に加えて、絵にしたものを画像対応モデルに見せる（文字のない図・ロゴも分かるように）
        "svg" => {
            if want_images {
                if let Some(png) = svg_png(path, VISION_WIDTH) {
                    images.push(png);
                }
            }
            let t = text_file(path, "svg")?;
            // 中に文字がなければ、説明の行も渡さない（絵だけで判断させる）
            if t.lines().skip(1).all(|l| l.trim().is_empty()) && !images.is_empty() {
                String::new()
            } else {
                t
            }
        }
        ext if TEXT_EXTS.contains(&ext) => text_file(path, ext)?,
        "pdf" => {
            // pdf-extract は壊れたPDFで panic することがある。失敗/空ならOCRにフォールバック
            let layer = catch_unwind(AssertUnwindSafe(|| pdf_extract::extract_text(path)))
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            if layer.chars().filter(|c| !c.is_whitespace()).count() >= MIN_TEXT_CHARS {
                layer
            } else {
                ocr = true;
                if want_images {
                    images = crate::ocr::render_pdf_png(path, VISION_PAGES, VISION_WIDTH).unwrap_or_default();
                }
                crate::ocr::ocr_pdf(path, OCR_PAGES).context("テキスト層がなくOCRも失敗")?
            }
        }
        ext @ ("png" | "jpg" | "jpeg" | "jfif" | "bmp" | "tif" | "tiff" | "gif" | "webp" | "heic") => {
            ocr = true;
            meta = crate::exif::read(path);
            // 背景が透明な画像・PNG/JPEG 以外・大きすぎる画像は、白で塗った PNG に直してから読む
            // （透明な部分は黒として読まれ、黒い文字や線画が見えなくなるため）
            let prepared = crate::imageprep::for_model(path);
            if want_images {
                match &prepared {
                    Some(b) => images.push(b.clone()),
                    None if matches!(ext, "png" | "jpg" | "jpeg") && fs::metadata(path).map_or(false, |m| m.len() <= VISION_MAX_BYTES) => {
                        images.push(fs::read(path)?)
                    }
                    None => {}
                }
            }
            let ocr_result = match &prepared {
                Some(b) => crate::ocr::ocr_bytes(b),
                None => crate::ocr::ocr_image(path),
            };
            // 画像対応モデルがあれば OCR 失敗は致命的でない
            match ocr_result {
                Ok(t) => t,
                Err(_) if !images.is_empty() => String::new(),
                Err(e) => return Err(e.context("画像のOCRに失敗")),
            }
        }
        _ if crate::archive::is_archive(path) => {
            let z = crate::archive::read(path, want_images)?;
            images = z.images;
            meta = z.meta;
            z.text
        }
        _ if crate::media::is_video(path) || crate::media::is_audio(path) => {
            let info = crate::media::read(path);
            meta = info.photo_meta();
            // 動画は1コマを画像対応モデルに見せる
            if info.video && want_images {
                if let Some(frame) = crate::preview::video_frame(path, VISION_WIDTH) {
                    images.push(frame);
                }
            }
            let mut d = info.describe();
            if !images.is_empty() {
                d.push_str("\n（添付画像はこの動画から取り出した1コマ）");
            }
            d
        }
        other => anyhow::bail!("未対応の拡張子: .{}", other),
    };
    // NFKC: 康熙部首（⼿→手）や全角英数などの互換文字を正規化
    use unicode_normalization::UnicodeNormalization;
    let mut text = raw.nfkc().collect::<String>();
    if ocr {
        text = crate::ocr::tidy_cjk_spaces(&text);
    }
    Ok(Extracted { text: text.split_whitespace().collect::<Vec<_>>().join(" "), ocr, images, meta })
}




#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_formats_are_tidied() {
        assert_eq!(subtitle_text("1\n00:00:01,000 --> 00:00:02,000\nこんにちは\n\n2\n00:00:03,000 --> 00:00:04,000\nまた明日"), "こんにちは\nまた明日");
        let ics = "BEGIN:VEVENT\nDTSTART;TZID=Asia/Tokyo:20260722T145000\nSUMMARY:健康診断\nLOCATION:市民病院\nUID:abc\nEND:VEVENT";
        assert_eq!(ics_text(ics), "開始: 20260722T145000\n件名: 健康診断\n場所: 市民病院\n");
        // 文字のない図も絵にできる
        let dir = std::env::temp_dir().join(format!("autoname-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("logo.svg");
        std::fs::write(&p, r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#e33"/></svg>"##).unwrap();
        let png = svg_png(&p, 200).expect("SVG を絵にできる");
        assert!(png.starts_with(b"\x89PNG"));
        let _ = std::fs::remove_dir_all(&dir);
        let svg = "<svg><style>.st0{fill:#4B4B4B;}</style><text>会議室</text></svg>";
        assert_eq!(xml_text(svg).trim(), "会議室");
        let kml = "<kml><Placemark><name>棲雲寺</name><description><![CDATA[<div style=\"x\">山の寺</div>]]></description></Placemark></kml>";
        assert_eq!(xml_text(kml).lines().map(str::trim).collect::<Vec<_>>(), ["棲雲寺", "山の寺"]);
    }

    /// 実ファイルで確かめる: AUTONAME_TEST_FILES のファイルから読み取れる内容を表示
    #[test]
    #[ignore]
    fn real_files() {
        let Ok(dir) = std::env::var("AUTONAME_TEST_FILES") else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if !is_supported(&p) {
                continue;
            }
            let t = std::time::Instant::now();
            match extract_text(&p, true) {
                Ok(x) => println!(
                    "{} ({}ms) images={} meta={:?}\n  {}",
                    p.file_name().unwrap().to_string_lossy(),
                    t.elapsed().as_millis(),
                    x.images.iter().map(Vec::len).collect::<Vec<_>>().len(),
                    x.meta.as_ref().map(|m| m.hint()),
                    x.text.chars().take(300).collect::<String>()
                ),
                Err(e) => println!("{}: ERROR {:#}", p.display(), e),
            }
        }
    }
}
