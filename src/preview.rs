//! 詳細ペインに出すプレビュー。縮小画像（画像・PDFの1ページ目・Explorer のサムネイル）か、本文の抜粋。
//! ファイルは読むだけで書き換えない。外部にも送らない。

use std::fs::File;
use std::io::Read;
use std::path::Path;

pub enum Preview {
    /// 縮小画像（PNG/JPEG のバイト列）
    Image { mime: &'static str, bytes: Vec<u8> },
    /// 本文の冒頭（改行は残す）
    Text(String),
    /// 出せるものがない
    None,
}

/// 抜粋の上限文字数
const TEXT_CHARS: usize = 1500;
/// テキストファイルを読む上限
const TEXT_BYTES: u64 = 64 * 1024;
/// 縮小する元画像の上限（これより大きい画像は Explorer のサムネイルに任せる）
const IMAGE_MAX_BYTES: u64 = 80 * 1024 * 1024;

fn ext_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// `width` は縮小画像の長辺(px)
pub fn make(path: &Path, width: u32) -> Preview {
    let ext = ext_lower(path);
    match ext.as_str() {
        "pdf" => {
            if let Ok(mut pages) = crate::ocr::render_pdf_png(path, 1, width) {
                if let Some(bytes) = pages.pop() {
                    return Preview::Image { mime: "image/png", bytes };
                }
            }
            shell_or_none(path, width)
        }
        "txt" | "md" | "markdown" | "csv" | "tsv" | "log" | "json" | "geojson" | "ini" | "yaml" | "yml" => {
            text_head(path).map(Preview::Text).unwrap_or(Preview::None)
        }
        // SVG は絵にして見せる（描けなければ中の文字）
        "svg" => match crate::extract::svg_png(path, width) {
            Some(bytes) => Preview::Image { mime: "image/png", bytes },
            None => crate::extract::extract_text_lines(path).and_then(|t| excerpt(&t)).map(Preview::Text).unwrap_or(Preview::None),
        },
        // 字幕・予定・地図は読み取りと同じ整え方（時刻やタグを除いたもの）
        "srt" | "vtt" | "ics" | "kml" | "gpx" | "xml" => match crate::extract::extract_text_lines(path) {
            Some(t) => excerpt(&t).map(Preview::Text).unwrap_or(Preview::None),
            None => Preview::None,
        },
        // 古い Office 形式: Explorer の縮小画像、なければ本文
        "doc" | "xls" | "ppt" => shell_thumbnail(path, width)
            .or_else(|| crate::ifilter::extract(path).ok().and_then(|t| excerpt(&t)).map(Preview::Text))
            .unwrap_or(Preview::None),
        "docm" | "dotx" | "xlsm" | "xltx" | "pptm" | "potx" => {
            let base = match ext.as_str() {
                "docm" | "dotx" => "docx",
                "xlsm" | "xltx" => "xlsx",
                _ => "pptx",
            };
            shell_thumbnail(path, width)
                .or_else(|| office_text(path, base).and_then(|t| excerpt(&t)).map(Preview::Text))
                .unwrap_or(Preview::None)
        }
        "html" | "htm" | "docx" | "xlsx" | "pptx" => {
            // Office 文書は保存時に縮小画像を持っていることがある。なければ本文の抜粋
            if ext != "html" && ext != "htm" {
                if let Some(p) = shell_thumbnail(path, width) {
                    return p;
                }
            }
            match crate::extract::extract_text(path, false) {
                Ok(x) => {
                    let t = if ext == "html" || ext == "htm" { x.text } else { office_text(path, &ext).unwrap_or(x.text) };
                    excerpt(&t).map(Preview::Text).unwrap_or(Preview::None)
                }
                Err(_) => Preview::None,
            }
        }
        _ if crate::archive::is_archive(path) => match crate::archive::describe(path) {
            Ok(t) => {
                let t: Vec<&str> = t.lines().filter(|l| !l.starts_with("【名前の付け方】")).collect();
                excerpt(&t.join("\n")).map(Preview::Text).unwrap_or(Preview::None)
            }
            Err(_) => Preview::None,
        },
        // 動画は Explorer と同じコマ、音声はジャケット画像。なければ長さなどの情報
        _ if crate::media::is_video(path) || crate::media::is_audio(path) => shell_thumbnail(path, width).unwrap_or_else(|| {
            let d = crate::media::read(path).describe();
            Preview::Text(d.lines().next().unwrap_or("").replace(" / ", "\n"))
        }),
        _ if crate::extract::is_image(path) => {
            let small_enough = std::fs::metadata(path).map_or(false, |m| m.len() <= IMAGE_MAX_BYTES);
            if small_enough {
                if let Ok(p) = scaled_image(path, width) {
                    return p;
                }
            }
            shell_or_none(path, width)
        }
        _ => shell_or_none(path, width),
    }
}

/// 改行を残した Office 本文（属性行は除く）
fn office_text(path: &Path, ext: &str) -> Option<String> {
    let t = crate::office::extract(path, ext).ok()?;
    Some(t.lines().filter(|l| !l.starts_with("【ファイルの属性")).collect::<Vec<_>>().join("\n"))
}

fn text_head(path: &Path) -> Option<String> {
    let mut buf = Vec::new();
    File::open(path).ok()?.take(TEXT_BYTES).read_to_end(&mut buf).ok()?;
    let s = match std::str::from_utf8(&buf) {
        Ok(s) => s.to_string(),
        // 途中で切れた UTF-8 の末尾だけが壊れている場合
        Err(e) if e.error_len().is_none() && e.valid_up_to() + 4 > buf.len() => String::from_utf8_lossy(&buf[..e.valid_up_to()]).into_owned(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(&buf).0.into_owned(),
    };
    excerpt(s.trim_start_matches('\u{feff}'))
}

/// 空行の連続を畳み、先頭 TEXT_CHARS 文字にする
fn excerpt(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut blank = 0;
    let mut lines = s.lines().peekable();
    let mut cut = false;
    while let Some(line) = lines.next() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
        if out.chars().count() > TEXT_CHARS {
            cut = lines.peek().is_some() || out.trim().chars().count() > TEXT_CHARS;
            break;
        }
    }
    let mut out: String = out.trim().chars().take(TEXT_CHARS).collect();
    if out.is_empty() {
        return None;
    }
    if cut {
        out.push_str(" …");
    }
    Some(out)
}

fn shell_or_none(path: &Path, width: u32) -> Preview {
    shell_thumbnail(path, width).unwrap_or(Preview::None)
}

#[cfg(windows)]
use imp::{scaled_image, shell_thumbnail};
#[cfg(windows)]
pub use imp::video_frame;
#[cfg(not(windows))]
pub fn video_frame(_: &Path, _: u32) -> Option<Vec<u8>> {
    None
}

#[cfg(not(windows))]
fn scaled_image(_: &Path, _: u32) -> anyhow::Result<Preview> {
    anyhow::bail!("Windows のみ")
}
#[cfg(not(windows))]
fn shell_thumbnail(_: &Path, _: u32) -> Option<Preview> {
    None
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use anyhow::Result;
    use windows::core::Interface;
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform,
        ColorManagementMode, ExifOrientationMode,
    };
    use windows::Storage::FileAccessMode;
    use windows::Storage::FileProperties::{ThumbnailMode, ThumbnailType};
    use windows::Storage::Streams::{DataReader, IRandomAccessStream, InMemoryRandomAccessStream};

    use super::Preview;
    use crate::ocr::{storage_file, winrt_init};

    fn read_all(stream: &InMemoryRandomAccessStream) -> Result<Vec<u8>> {
        let size = stream.Size()? as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.get()?;
        let mut buf = vec![0u8; size as usize];
        reader.ReadBytes(&mut buf)?;
        Ok(buf)
    }

    /// 長辺 `max` px に縮小し（向きは EXIF に合わせる）、写真は JPEG・それ以外は PNG にする
    fn encode(decoder: &BitmapDecoder, max: u32, jpeg: bool) -> Result<Preview> {
        let (w, h) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
        let scale = (max as f64 / w.max(h).max(1) as f64).min(1.0);
        let t = BitmapTransform::new()?;
        t.SetScaledWidth(((w as f64 * scale).round() as u32).max(1))?;
        t.SetScaledHeight(((h as f64 * scale).round() as u32).max(1))?;
        t.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
        let alpha = if jpeg { BitmapAlphaMode::Ignore } else { BitmapAlphaMode::Premultiplied };
        let bmp = decoder
            .GetSoftwareBitmapTransformedAsync(
                BitmapPixelFormat::Bgra8,
                alpha,
                &t,
                ExifOrientationMode::RespectExifOrientation,
                ColorManagementMode::ColorManageToSRgb,
            )?
            .get()?;
        let out = InMemoryRandomAccessStream::new()?;
        let id = if jpeg { BitmapEncoder::JpegEncoderId()? } else { BitmapEncoder::PngEncoderId()? };
        let enc = BitmapEncoder::CreateAsync(id, &out)?.get()?;
        enc.SetSoftwareBitmap(&bmp)?;
        enc.FlushAsync()?.get()?;
        Ok(Preview::Image { mime: if jpeg { "image/jpeg" } else { "image/png" }, bytes: read_all(&out)? })
    }

    pub fn scaled_image(path: &Path, max: u32) -> Result<Preview> {
        winrt_init();
        let stream = storage_file(path)?.OpenAsync(FileAccessMode::Read)?.get()?;
        let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
        let ext = super::ext_lower(path);
        encode(&decoder, max, matches!(ext.as_str(), "jpg" | "jpeg" | "heic" | "heif"))
    }

    /// Explorer と同じ縮小画像。アイコンしか得られない（縮小画像のない形式）なら None
    pub fn shell_thumbnail(path: &Path, max: u32) -> Option<Preview> {
        thumb(path, max, ThumbnailMode::SingleItem, false)
    }

    /// 動画の1コマ（Explorer が縮小画像に使うのと同じコマ）を JPEG で
    pub fn video_frame(path: &Path, max: u32) -> Option<Vec<u8>> {
        match thumb(path, max, ThumbnailMode::VideosView, true)? {
            Preview::Image { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    fn thumb(path: &Path, max: u32, mode: ThumbnailMode, jpeg: bool) -> Option<Preview> {
        let r: Result<Option<Preview>> = (|| {
            winrt_init();
            let file = storage_file(path)?;
            let thumb = file.GetThumbnailAsyncOverloadDefaultOptions(mode, max)?.get()?;
            if thumb.Type()? != ThumbnailType::Image {
                return Ok(None);
            }
            let stream: IRandomAccessStream = thumb.cast()?;
            let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
            Ok(Some(encode(&decoder, max, jpeg)?))
        })();
        r.ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実ファイルで確かめる: AUTONAME_TEST_FILES のファイルのプレビューを AUTONAME_TEST_OUT に書き出す
    #[test]
    #[ignore]
    fn real_files() {
        let (Ok(dir), Ok(out)) = (std::env::var("AUTONAME_TEST_FILES"), std::env::var("AUTONAME_TEST_OUT")) else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let t = std::time::Instant::now();
            let name = e.file_name().to_string_lossy().into_owned();
            let desc = match make(&e.path(), 560) {
                Preview::Image { mime, bytes } => {
                    let ext = if mime == "image/png" { "png" } else { "jpg" };
                    std::fs::write(Path::new(&out).join(format!("{}.{}", name, ext)), &bytes).unwrap();
                    format!("image {} {} bytes", mime, bytes.len())
                }
                Preview::Text(t) => format!("text {:?}", t.chars().take(60).collect::<String>()),
                Preview::None => "none".into(),
            };
            println!("{:<32} {:>5}ms {}", name, t.elapsed().as_millis(), desc);
        }
    }

    #[test]
    fn excerpt_folds_blank_lines_and_truncates() {
        assert_eq!(excerpt("a\n\n\n\nb\n").unwrap(), "a\n\nb");
        assert!(excerpt("  \n\n").is_none());
        let long = "あ".repeat(TEXT_CHARS + 50);
        let e = excerpt(&long).unwrap();
        assert!(e.ends_with(" …"));
        assert_eq!(e.chars().count(), TEXT_CHARS + 2);
    }
}
