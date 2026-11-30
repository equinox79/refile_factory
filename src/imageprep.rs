//! 画像の下処理（OCR と画像対応モデルに渡す前）。
//! - 透明な部分を白で塗る: 背景が透明な PNG は、透明＝黒として読まれ、黒い文字や線画が背景に溶けて見えなくなる
//! - PNG/JPEG 以外（BMP・TIFF・GIF・WebP など）や大きすぎる画像は、モデルが読める PNG に直す
//! - 読み取れなかったときの予備: 絵や文字のある範囲だけを切り抜いて拡大する（余白の多いポスター・チラシ向け）
//! 元のファイルは書き換えない。

use std::path::Path;

/// 画像対応モデルにそのまま渡せる大きさ
const MODEL_MAX_BYTES: u64 = 6 * 1024 * 1024;
/// 縮小するときの長辺
const MODEL_MAX_EDGE: u32 = 2048;
/// 切り抜いて拡大するときの長辺（拡大は最大3倍まで）
const ENHANCE_EDGE: u32 = 1600;
const ENHANCE_MAX_SCALE: f64 = 3.0;
/// 白とみなす明るさ（これより暗い画素を「絵や文字」とみなす）
const INK: u8 = 232;

/// 下処理した画素（BGRA、白で塗り済み）
struct Pixels {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
    /// 透明な画素があったか
    had_alpha: bool,
}

/// 透明な部分を白で塗る（アルファは Straight で受け取る）
fn flatten_white(p: &mut [u8]) -> bool {
    let mut had = false;
    for px in p.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a < 255 {
            had = true;
            for c in &mut px[..3] {
                *c = ((*c as u32 * a + 255 * (255 - a)) / 255) as u8;
            }
            px[3] = 255;
        }
    }
    had
}

/// 絵や文字のある範囲（白でない画素の外接矩形）。ほぼ真っ白なら None
fn content_box(p: &Pixels) -> Option<(u32, u32, u32, u32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
    let mut count = 0u64;
    // 大きな画像は間引いて調べる（4画素おき）
    let step = if p.w as u64 * p.h as u64 > 4_000_000 { 4 } else { 1 };
    for y in (0..p.h).step_by(step) {
        let row = (y * p.w * 4) as usize;
        for x in (0..p.w).step_by(step) {
            let i = row + (x * 4) as usize;
            if p.bgra[i] < INK || p.bgra[i + 1] < INK || p.bgra[i + 2] < INK {
                count += 1;
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if count < 20 {
        return None;
    }
    // 少し余白を残す
    let (mx, my) = (((x1 - x0) / 30).max(8), ((y1 - y0) / 30).max(8));
    let x0 = x0.saturating_sub(mx);
    let y0 = y0.saturating_sub(my);
    let x1 = (x1 + mx + step as u32).min(p.w);
    let y1 = (y1 + my + step as u32).min(p.h);
    Some((x0, y0, x1 - x0, y1 - y0))
}

fn crop(p: &Pixels, (x, y, w, h): (u32, u32, u32, u32)) -> Pixels {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let s = ((row * p.w + x) * 4) as usize;
        out.extend_from_slice(&p.bgra[s..s + (w * 4) as usize]);
    }
    Pixels { w, h, bgra: out, had_alpha: p.had_alpha }
}

fn ext_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// 画像対応モデルに渡す画像。そのまま渡してよければ None（呼び出し側で元のファイルを使う）。
/// 透明な部分がある・PNG/JPEG 以外・大きすぎる場合は、白で塗った PNG（必要なら縮小）を返す
pub fn for_model(path: &Path) -> Option<Vec<u8>> {
    let ext = ext_lower(path);
    let size = std::fs::metadata(path).ok()?.len();
    let plain = matches!(ext.as_str(), "jpg" | "jpeg") && size <= MODEL_MAX_BYTES;
    if plain {
        return None;
    }
    let p = imp::load(&std::fs::read(path).ok()?).ok()?;
    let needs = p.had_alpha || ext != "png" || size > MODEL_MAX_BYTES;
    if !needs {
        return None;
    }
    let long = p.w.max(p.h);
    let scale = if long > MODEL_MAX_EDGE { MODEL_MAX_EDGE as f64 / long as f64 } else { 1.0 };
    imp::encode_png(&p, scale).ok()
}

/// 予備の読み方: 白で塗って、絵や文字のある範囲だけを切り抜き、長辺 1600px 程度まで拡大した PNG。
/// bytes は画像ファイルの中身（PDF なら描画したページの PNG）
pub fn enhanced(bytes: &[u8]) -> Option<Vec<u8>> {
    let p = imp::load(bytes).ok()?;
    let p = match content_box(&p) {
        Some(b) if b.2 < p.w || b.3 < p.h => crop(&p, b),
        _ => p,
    };
    let long = p.w.max(p.h).max(1);
    let scale = (ENHANCE_EDGE as f64 / long as f64).min(ENHANCE_MAX_SCALE);
    imp::encode_png(&p, scale).ok()
}

/// 予備の読み方を画像ファイル／スキャン PDF から作る
pub fn enhanced_from_file(path: &Path) -> Option<Vec<u8>> {
    if ext_lower(path) == "pdf" {
        let page = crate::ocr::render_pdf_png(path, 1, 1800).ok()?.into_iter().next()?;
        return enhanced(&page);
    }
    enhanced(&std::fs::read(path).ok()?)
}

#[cfg(windows)]
pub(crate) use imp::stream_from;

#[cfg(windows)]
mod imp {
    use anyhow::Result;
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform,
        ColorManagementMode, ExifOrientationMode,
    };
    use windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};

    use super::{flatten_white, Pixels};
    use crate::ocr::winrt_init;

    pub(crate) fn stream_from(bytes: &[u8]) -> Result<InMemoryRandomAccessStream> {
        let s = InMemoryRandomAccessStream::new()?;
        let w = DataWriter::CreateDataWriter(&s)?;
        w.WriteBytes(bytes)?;
        w.StoreAsync()?.get()?;
        w.DetachStream()?;
        s.Seek(0)?;
        Ok(s)
    }

    /// 画像を読み、向きを EXIF に合わせ、透明な部分を白で塗った BGRA にする
    pub(super) fn load(bytes: &[u8]) -> Result<Pixels> {
        winrt_init();
        let dec = BitmapDecoder::CreateAsync(&stream_from(bytes)?)?.get()?;
        let data = dec
            .GetPixelDataTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Straight,
                &BitmapTransform::new()?,
                ExifOrientationMode::RespectExifOrientation,
                ColorManagementMode::ColorManageToSRgb,
            )?
            .get()?;
        let mut bgra = data.DetachPixelData()?.to_vec();
        let had_alpha = flatten_white(&mut bgra);
        Ok(Pixels { w: dec.OrientedPixelWidth()?, h: dec.OrientedPixelHeight()?, bgra, had_alpha })
    }

    pub(super) fn encode_png(p: &Pixels, scale: f64) -> Result<Vec<u8>> {
        let out = InMemoryRandomAccessStream::new()?;
        let enc = BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId()?, &out)?.get()?;
        enc.SetPixelData(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore, p.w, p.h, 96.0, 96.0, &p.bgra)?;
        if (scale - 1.0).abs() > 0.01 {
            let t = enc.BitmapTransform()?;
            t.SetScaledWidth(((p.w as f64 * scale).round() as u32).max(1))?;
            t.SetScaledHeight(((p.h as f64 * scale).round() as u32).max(1))?;
            t.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
        }
        enc.FlushAsync()?.get()?;
        let size = out.Size()? as u32;
        let r = DataReader::CreateDataReader(&out.GetInputStreamAt(0)?)?;
        r.LoadAsync(size)?.get()?;
        let mut buf = vec![0u8; size as usize];
        r.ReadBytes(&mut buf)?;
        Ok(buf)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Pixels;
    pub(super) fn load(_: &[u8]) -> anyhow::Result<Pixels> {
        anyhow::bail!("Windows のみ")
    }
    pub(super) fn encode_png(_: &Pixels, _: f64) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("Windows のみ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実ファイルで確かめる: AUTONAME_TEST_FILES の画像の下処理結果と OCR を AUTONAME_TEST_OUT に書き出す
    #[test]
    #[ignore]
    fn real_files() {
        let (Ok(dir), Ok(out)) = (std::env::var("AUTONAME_TEST_FILES"), std::env::var("AUTONAME_TEST_OUT")) else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let m = for_model(&p);
            if let Some(b) = &m {
                std::fs::write(Path::new(&out).join(format!("{}.model.png", name)), b).unwrap();
            }
            let ocr1 = match &m {
                Some(b) => crate::ocr::ocr_bytes(b),
                None => crate::ocr::ocr_image(&p),
            }
            .map(|t| crate::ocr::tidy_cjk_spaces(&t))
            .unwrap_or_else(|e| format!("ERR {:#}", e));
            let big = enhanced_from_file(&p);
            if let Some(b) = &big {
                std::fs::write(Path::new(&out).join(format!("{}.enhanced.png", name)), b).unwrap();
            }
            let ocr2 = big.as_deref().map(|b| crate::ocr::ocr_bytes(b).map(|t| crate::ocr::tidy_cjk_spaces(&t)).unwrap_or_default()).unwrap_or_default();
            println!("{}\n  下処理: {}\n  OCR(1): {:?}\n  OCR(拡大): {:?}", name, m.as_ref().map_or("なし".into(), |b| format!("{} KB", b.len() / 1024)), ocr1, ocr2);
        }
    }

    #[test]
    fn transparent_becomes_white_and_ink_stays() {
        // 透明(黒) / 半透明の黒 / 不透明の黒
        let mut p = vec![0, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 255];
        assert!(flatten_white(&mut p));
        assert_eq!(&p[0..4], &[255, 255, 255, 255]);
        assert!(p[4] > 120 && p[4] < 135);
        assert_eq!(&p[8..12], &[0, 0, 0, 255]);
    }

    #[test]
    fn content_box_finds_the_drawing() {
        let (w, h) = (100u32, 80u32);
        let mut bgra = vec![255u8; (w * h * 4) as usize];
        for y in 30..50 {
            for x in 40..60 {
                let i = ((y * w + x) * 4) as usize;
                bgra[i..i + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        let (x, y, bw, bh) = content_box(&Pixels { w, h, bgra, had_alpha: false }).unwrap();
        assert!(x <= 40 && y <= 30 && x + bw >= 60 && y + bh >= 50, "{:?}", (x, y, bw, bh));
        assert!(bw < 50 && bh < 50, "{:?}", (bw, bh));
    }
}
