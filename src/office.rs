//! Office 文書（docx / xlsx / pptx）からテキストを取り出す。
//! どれも zip の中に XML が入っている形式なので、本文の文字要素（w:t / a:t / t）だけを集める。

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;

/// 読み込む XML の上限（巨大なブックで時間を食わないように）
const MAX_XML_BYTES: u64 = 8 * 1024 * 1024;
/// 集める本文の上限文字数（命名には冒頭で十分）
const MAX_CHARS: usize = 20_000;
/// pptx で読むスライド数
const MAX_SLIDES: usize = 10;

pub fn extract(path: &Path, ext: &str) -> Result<String> {
    let f = File::open(path).with_context(|| format!("読み込み失敗: {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(f).context("Office ファイルとして開けません（壊れているか、パスワード付きの可能性）")?;

    let parts: Vec<String> = match ext {
        "docx" => vec!["word/document.xml".into()],
        "xlsx" => vec!["xl/workbook.xml".into(), "xl/sharedStrings.xml".into()],
        "pptx" => {
            let mut slides: Vec<(u32, String)> = zip
                .file_names()
                .filter_map(|n| {
                    let num = n.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse().ok()?;
                    Some((num, n.to_string()))
                })
                .collect();
            slides.sort();
            slides.into_iter().take(MAX_SLIDES).map(|(_, n)| n).collect()
        }
        other => anyhow::bail!("未対応の Office 形式: .{}", other),
    };

    let mut out = String::new();
    if let Some(props) = read_part(&mut zip, "docProps/core.xml").map(|x| core_props(&x)) {
        if !props.is_empty() {
            out.push_str(&format!("【ファイルの属性（参考。本文に日付や作成者があれば本文を優先）】{}\n", props));
        }
    }
    for p in parts {
        let Some(xml) = read_part(&mut zip, &p) else { continue };
        if p.ends_with("workbook.xml") {
            let names = sheet_names(&xml);
            if !names.is_empty() {
                out.push_str(&format!("【シート】{}\n", names.join(" / ")));
            }
        } else {
            out.push_str(&body_text(&xml));
            out.push('\n');
        }
        if out.chars().count() > MAX_CHARS {
            break;
        }
    }
    Ok(out.chars().take(MAX_CHARS).collect())
}

fn read_part(zip: &mut zip::ZipArchive<File>, name: &str) -> Option<String> {
    let entry = zip.by_name(name).ok()?;
    let mut s = String::new();
    entry.take(MAX_XML_BYTES).read_to_string(&mut s).ok()?;
    Some(s)
}

fn local(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&b| b == b':') {
        Some(i) => &name[i + 1..],
        None => name,
    }
}

/// 文字要素 <w:t> <a:t> <t> の中身を集め、段落(<w:p> <a:p>)やセル文字列(<si>)の終わりで改行する
pub fn body_text(xml: &str) -> String {
    let mut r = Reader::from_str(xml);
    let mut out = String::new();
    let mut in_t = false;
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => {
                if local(e.name().as_ref()) == b"t" {
                    in_t = true;
                }
            }
            Ok(Event::End(e)) => match local(e.name().as_ref()) {
                b"t" => in_t = false,
                b"p" | b"si" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if matches!(local(e.name().as_ref()), b"tab" | b"br") {
                    out.push(' ');
                }
            }
            Ok(Event::Text(t)) if in_t => {
                if let Ok(s) = t.unescape() {
                    out.push_str(&s);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// docProps/core.xml のタイトル・作成者・日付
fn core_props(xml: &str) -> String {
    let mut r = Reader::from_str(xml);
    let mut cur: Vec<u8> = Vec::new();
    let mut items: Vec<String> = Vec::new();
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => cur = local(e.name().as_ref()).to_vec(),
            Ok(Event::End(_)) => cur.clear(),
            Ok(Event::Text(t)) => {
                let v = t.unescape().map(|s| s.trim().to_string()).unwrap_or_default();
                if v.is_empty() {
                    continue;
                }
                let label = match cur.as_slice() {
                    b"title" => "タイトル",
                    b"subject" => "件名",
                    b"creator" => "作成者",
                    b"created" => "作成日",
                    b"modified" => "更新日",
                    _ => continue,
                };
                // 日付は先頭の YYYY-MM-DD だけ
                let v = if label.ends_with('日') { v.chars().take(10).collect() } else { v };
                items.push(format!("{}: {}", label, v));
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    items.join(" / ")
}

fn sheet_names(xml: &str) -> Vec<String> {
    let mut r = Reader::from_str(xml);
    let mut names = Vec::new();
    loop {
        match r.read_event() {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) if local(e.name().as_ref()) == b"sheet" => {
                if let Some(Ok(a)) = e.attributes().find(|a| a.as_ref().map_or(false, |a| a.key.as_ref() == b"name")) {
                    if let Ok(v) = a.unescape_value() {
                        names.push(v.into_owned());
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docx_paragraphs() {
        let xml = r#"<w:document xmlns:w="x"><w:body><w:p><w:r><w:t>御 見積書</w:t></w:r></w:p><w:p><w:r><w:t xml:space="preserve">山田商事 </w:t></w:r><w:r><w:tab/><w:t>&amp; 様</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(body_text(xml), "御 見積書\n山田商事  & 様\n");
    }

    #[test]
    fn core_and_sheets() {
        let core = r#"<cp:coreProperties xmlns:cp="a" xmlns:dc="b" xmlns:dcterms="c"><dc:title>月次報告</dc:title><dc:creator>佐藤</dc:creator><dcterms:created>2024-03-15T09:00:00Z</dcterms:created></cp:coreProperties>"#;
        assert_eq!(core_props(core), "タイトル: 月次報告 / 作成者: 佐藤 / 作成日: 2024-03-15");
        let wb = r#"<workbook><sheets><sheet name="売上" sheetId="1"/><sheet name="経費" sheetId="2"/></sheets></workbook>"#;
        assert_eq!(sheet_names(wb), vec!["売上", "経費"]);
    }
}
