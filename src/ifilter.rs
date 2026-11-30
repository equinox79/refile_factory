//! 古い Office 形式（.doc / .xls / .ppt）の本文を、Windows 標準の文書読み取り機能（IFilter、OffFilt.dll）で取り出す。
//! Windows の検索インデックスが使っているのと同じ仕組み。ファイルは読むだけで、Office は要らない。

use std::path::Path;

use anyhow::Result;

/// 取り出す上限（文字）。名前を決めるには冒頭で足りる
const MAX_CHARS: usize = 20_000;

#[cfg(windows)]
pub fn extract(path: &Path) -> Result<String> {
    use anyhow::{bail, Context};
    use windows::core::{Interface, HSTRING, PWSTR};
    use windows::Win32::Storage::IndexServer::{
        IFilter, LoadIFilter, CHUNK_TEXT, FILTER_E_END_OF_CHUNKS, FILTER_E_NO_MORE_TEXT, FILTER_S_LAST_TEXT,
        IFILTER_INIT_APPLY_INDEX_ATTRIBUTES, IFILTER_INIT_CANON_PARAGRAPHS, IFILTER_INIT_HARD_LINE_BREAKS, STAT_CHUNK,
    };

    crate::ocr::winrt_init();
    let p = HSTRING::from(std::fs::canonicalize(path)?.to_string_lossy().trim_start_matches(r"\\?\"));
    let filter: IFilter = unsafe {
        let mut raw = std::ptr::null_mut();
        LoadIFilter(&p, None, &mut raw).context("この形式を読む Windows の機能が見つかりません")?;
        IFilter::from_raw(raw)
    };
    let flags = (IFILTER_INIT_CANON_PARAGRAPHS.0 | IFILTER_INIT_HARD_LINE_BREAKS.0 | IFILTER_INIT_APPLY_INDEX_ATTRIBUTES.0) as u32;
    let mut out_flags = 0u32;
    let hr = unsafe { filter.Init(flags, &[], &mut out_flags) };
    if hr < 0 {
        bail!("文書を開けません（壊れているか、パスワード付きの可能性） 0x{:08x}", hr);
    }
    let mut out = String::new();
    let mut buf = vec![0u16; 4096];
    'chunks: loop {
        let mut stat = STAT_CHUNK::default();
        let hr = unsafe { filter.GetChunk(&mut stat) };
        if hr == FILTER_E_END_OF_CHUNKS.0 {
            break;
        }
        if hr < 0 {
            // 読めない部分（埋め込み画像など）は飛ばす。続けて失敗するなら終わる
            if out.is_empty() {
                bail!("本文を取り出せません 0x{:08x}", hr);
            }
            break;
        }
        if stat.flags.0 & CHUNK_TEXT.0 == 0 {
            continue;
        }
        loop {
            let mut len = buf.len() as u32;
            let hr = unsafe { filter.GetText(&mut len, PWSTR(buf.as_mut_ptr())) };
            if hr == FILTER_E_NO_MORE_TEXT.0 {
                break;
            }
            if hr < 0 {
                break;
            }
            out.push_str(&String::from_utf16_lossy(&buf[..len as usize]));
            if out.chars().count() >= MAX_CHARS {
                break 'chunks;
            }
            if hr == FILTER_S_LAST_TEXT.0 {
                break;
            }
        }
        out.push('\n');
    }
    // 制御文字（セルの区切りなど）は空白に
    Ok(out.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).take(MAX_CHARS).collect())
}

#[cfg(not(windows))]
pub fn extract(_: &Path) -> Result<String> {
    anyhow::bail!("Windows のみ対応")
}
