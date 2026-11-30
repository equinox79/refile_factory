//! Windows 標準の PDF レンダラ + OCR エンジン(Windows.Media.Ocr)を使った文字認識。

use std::sync::RwLock;

/// OCR の言語（BCP-47。"ja" / "en" / "auto" = Windows の言語設定）。空なら日本語
static LANG: RwLock<String> = RwLock::new(String::new());

/// OCR の言語を設定する（"ja" / "en" / "auto"）
pub fn set_language(lang: &str) {
    if let Ok(mut l) = LANG.write() {
        *l = lang.to_string();
    }
}

fn language() -> String {
    LANG.read().map(|l| l.clone()).unwrap_or_default()
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use anyhow::{Context, Result};
    use windows::core::HSTRING;
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::InMemoryRandomAccessStream;
    use windows::Storage::{FileAccessMode, StorageFile};
    use windows::UI::Color;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    pub(crate) fn init() {
        // 既に初期化済みなら失敗するが無視してよい
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
    }

    fn engine() -> Result<OcrEngine> {
        // 既定は日本語（日本語エンジンは英数字も読める）
        let want = super::language();
        let want = if want.is_empty() { "ja".to_string() } else { want };
        if want != "auto" {
            if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(want.as_str())) {
                if let Ok(e) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(e);
                }
            }
        }
        OcrEngine::TryCreateFromUserProfileLanguages()
            .context("OCRエンジンを作成できません（設定 > 時刻と言語 > 言語 で日本語のOCRを追加してください）")
    }

    pub(crate) fn storage_file(path: &Path) -> Result<StorageFile> {
        let abs = std::fs::canonicalize(path)?;
        // canonicalize が付ける \\?\ は StorageFile が受け付けない
        let s = abs.to_string_lossy();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
        Ok(StorageFile::GetFileFromPathAsync(&HSTRING::from(s))?.get()?)
    }

    fn recognize(engine: &OcrEngine, bmp: &SoftwareBitmap) -> Result<String> {
        let bmp = SoftwareBitmap::ConvertWithAlpha(bmp, BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied)?;
        Ok(engine.RecognizeAsync(&bmp)?.get()?.Text()?.to_string())
    }

    pub fn ocr_pdf(path: &Path, max_pages: u32) -> Result<String> {
        init();
        let engine = engine()?;
        let doc = PdfDocument::LoadFromFileAsync(&storage_file(path)?)?.get().context("PDFを開けません（パスワード付き？）")?;
        let mut out = String::new();
        for i in 0..doc.PageCount()?.min(max_pages) {
            let page = doc.GetPage(i)?;
            let opts = PdfPageRenderOptions::new()?;
            opts.SetDestinationWidth(1654)?;
            opts.SetBackgroundColor(Color { A: 255, R: 255, G: 255, B: 255 })?;
            let stream = InMemoryRandomAccessStream::new()?;
            page.RenderWithOptionsToStreamAsync(&stream, &opts)?.get()?;
            let bmp = BitmapDecoder::CreateAsync(&stream)?.get()?.GetSoftwareBitmapAsync()?.get()?;
            out.push_str(&recognize(&engine, &bmp)?);
            out.push('\n');
        }
        Ok(out)
    }

    /// PDF の先頭ページ群を PNG バイト列にレンダリングする（画像対応モデルへ渡す用）
    pub fn render_pdf_png(path: &Path, max_pages: u32, width: u32) -> Result<Vec<Vec<u8>>> {
        use windows::Storage::Streams::DataReader;
        init();
        let doc = PdfDocument::LoadFromFileAsync(&storage_file(path)?)?.get().context("PDFを開けません")?;
        let mut out = Vec::new();
        for i in 0..doc.PageCount()?.min(max_pages) {
            let page = doc.GetPage(i)?;
            let opts = PdfPageRenderOptions::new()?;
            opts.SetDestinationWidth(width)?;
            opts.SetBackgroundColor(Color { A: 255, R: 255, G: 255, B: 255 })?;
            let stream = InMemoryRandomAccessStream::new()?;
            page.RenderWithOptionsToStreamAsync(&stream, &opts)?.get()?;
            let size = stream.Size()? as u32;
            let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
            reader.LoadAsync(size)?.get()?;
            let mut buf = vec![0u8; size as usize];
            reader.ReadBytes(&mut buf)?;
            out.push(buf);
        }
        Ok(out)
    }

    /// メモリ上の画像（下処理した PNG など）を OCR する
    pub fn ocr_bytes(bytes: &[u8]) -> Result<String> {
        init();
        let engine = engine()?;
        let s = crate::imageprep::stream_from(bytes)?;
        let bmp = BitmapDecoder::CreateAsync(&s)?.get()?.GetSoftwareBitmapAsync()?.get()?;
        recognize(&engine, &bmp)
    }

    pub fn ocr_image(path: &Path) -> Result<String> {
        init();
        let engine = engine()?;
        let stream = storage_file(path)?.OpenAsync(FileAccessMode::Read)?.get()?;
        let bmp = BitmapDecoder::CreateAsync(&stream)?.get()?.GetSoftwareBitmapAsync()?.get()?;
        recognize(&engine, &bmp)
    }
}

#[cfg(windows)]
pub use imp::{ocr_bytes, ocr_image, ocr_pdf, render_pdf_png};

#[cfg(not(windows))]
pub fn ocr_bytes(_: &[u8]) -> anyhow::Result<String> {
    anyhow::bail!("OCRはWindowsのみ対応")
}
#[cfg(windows)]
pub(crate) use imp::{init as winrt_init, storage_file};

#[cfg(not(windows))]
pub fn render_pdf_png(_: &std::path::Path, _: u32, _: u32) -> anyhow::Result<Vec<Vec<u8>>> {
    anyhow::bail!("PDFレンダリングはWindowsのみ対応")
}

#[cfg(not(windows))]
pub fn ocr_pdf(_: &std::path::Path, _: u32) -> anyhow::Result<String> {
    anyhow::bail!("OCRはWindowsのみ対応")
}
#[cfg(not(windows))]
pub fn ocr_image(_: &std::path::Path) -> anyhow::Result<String> {
    anyhow::bail!("OCRはWindowsのみ対応")
}

/// 日本語OCRは文字間に空白が入るので、CJK文字同士の間の空白を除去する
pub fn tidy_cjk_spaces(s: &str) -> String {
    let is_cjk = |c: char| matches!(c, '\u{3000}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}');
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &c) in chars.iter().enumerate() {
        if c.is_whitespace() {
            let prev = out.chars().rev().find(|p| !p.is_whitespace());
            let next = chars[i + 1..].iter().find(|n| !n.is_whitespace());
            if let (Some(p), Some(n)) = (prev, next) {
                if is_cjk(p) && is_cjk(*n) {
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

