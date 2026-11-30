//! 動画・音声の情報（長さ・解像度・撮影/録音日・GPS・タイトルなど）。中身の再生や文字起こしはしない。
//! 撮影日は MP4/MOV の mvhd から（スマホの動画・ボイスメモはここに入る）。それ以外は Windows のプロパティから。
//! GPS の地名はオフラインで引く（外部に送らない）。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const VIDEO_EXTS: &[&str] = &["mp4", "mov", "m4v", "3gp", "avi", "mkv", "wmv", "webm", "mts", "m2ts"];
pub const AUDIO_EXTS: &[&str] = &["mp3", "m4a", "wav", "flac", "wma", "aac", "ogg"];

fn ext_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

pub fn is_video(path: &Path) -> bool {
    VIDEO_EXTS.contains(&ext_lower(path).as_str())
}

pub fn is_audio(path: &Path) -> bool {
    AUDIO_EXTS.contains(&ext_lower(path).as_str())
}

#[derive(Default, Debug, Clone)]
pub struct MediaInfo {
    pub video: bool,
    pub seconds: u64,
    pub width: u32,
    pub height: u32,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// 撮影日・録音日 (YYYY-MM-DD)
    pub date: Option<String>,
    pub gps: Option<(f64, f64)>,
}

impl MediaInfo {
    /// モデルに渡す説明文
    pub fn describe(&self) -> String {
        let mut parts = vec![format!("【{}ファイル】", if self.video { "動画" } else { "音声" })];
        if self.seconds > 0 {
            let (h, m, s) = (self.seconds / 3600, self.seconds / 60 % 60, self.seconds % 60);
            parts.push(if h > 0 { format!("長さ {}時間{}分", h, m) } else { format!("長さ {}分{}秒", m, s) });
        }
        if self.width > 0 && self.height > 0 {
            let shape = if self.height > self.width { "縦長" } else { "横長" };
            parts.push(format!("{}x{}（{}）", self.width, self.height, shape));
        }
        for (k, v) in [("タイトル", &self.title), ("アーティスト", &self.artist), ("アルバム", &self.album)] {
            if !v.trim().is_empty() {
                parts.push(format!("{}: {}", k, v.trim()));
            }
        }
        let mut s = parts.join(" / ");
        // 種類と題名の付け方（モデルが「写真」「撮影音声」としがちなため）
        s.push_str(if self.video {
            "\n【名前の付け方】type は「動画」。title は写っている場面・内容を簡潔に（「1コマ」「動画」「撮影」とだけ書かない）。"
        } else if self.title.trim().is_empty() {
            "\n【名前の付け方】音声の中身は聞けないが、録音日と長さが分かれば名前を付けてよい（confidence は medium）。type は「録音」。title は「録音」か、元のファイル名に意味があればそれを活かす（「撮影」とは書かない）。"
        } else {
            "\n【名前の付け方】type は「音楽」など内容に合うもの。title は曲名やタイトル（あればアーティスト名も）。"
        });
        s
    }

    pub fn photo_meta(&self) -> Option<crate::exif::PhotoMeta> {
        if self.date.is_none() && self.gps.is_none() {
            return None;
        }
        let place = self.gps.map(|(la, lo)| crate::exif::place_name(la, lo));
        Some(crate::exif::PhotoMeta { date: self.date.clone(), gps: self.gps, place, recorded: !self.video })
    }
}

/// 読めるだけ読む（読めない項目は空のまま）
pub fn read(path: &Path) -> MediaInfo {
    let mut m = MediaInfo { video: is_video(path), ..Default::default() };
    #[cfg(windows)]
    imp::fill(path, &mut m);
    if let Some(secs) = mp4_created(path) {
        m.date = local_date(secs);
    }
    if m.gps.is_none() {
        m.gps = mp4_location(path);
    }
    m
}

/// moov/udta/©xyz の位置（ISO 6709 の "+35.2329+139.1069/" 形式。Android の動画が入れる）
fn mp4_location(path: &Path) -> Option<(f64, f64)> {
    if !matches!(ext_lower(path).as_str(), "mp4" | "mov" | "m4v" | "3gp") {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let (ms, me) = find_box(&mut f, 0, len, b"moov")?;
    let (us, ue) = find_box(&mut f, ms, me, b"udta")?;
    let read = |f: &mut File, s: u64, e: u64| -> Option<Vec<u8>> {
        if e - s > 512 {
            return None;
        }
        f.seek(SeekFrom::Start(s)).ok()?;
        let mut b = vec![0u8; (e - s) as usize];
        f.read_exact(&mut b).ok()?;
        Some(b)
    };
    if let Some((xs, xe)) = find_box(&mut f, us, ue, b"\xa9xyz") {
        let b = read(&mut f, xs, xe)?;
        // 長さ(2) + 言語(2) + 文字列
        return parse_iso6709(&String::from_utf8_lossy(b.get(4..)?));
    }
    // 3GPP の loci（ffmpeg などが書く）
    let (ls, le) = find_box(&mut f, us, ue, b"loci")?;
    parse_loci(&read(&mut f, ls, le)?)
}

/// loci: version/flags(4) 言語(2) 地名(NUL終端) role(1) 経度(16.16) 緯度(16.16) …
fn parse_loci(b: &[u8]) -> Option<(f64, f64)> {
    let name_end = 6 + b.get(6..)?.iter().position(|&c| c == 0)?;
    let p = name_end + 2;
    let fixed = |i: usize| -> Option<f64> { Some(i32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as f64 / 65536.0) };
    let (lo, la) = (fixed(p)?, fixed(p + 4)?);
    ((la.abs() > 1e-6 || lo.abs() > 1e-6) && la.abs() <= 90.0 && lo.abs() <= 180.0).then_some((la, lo))
}

fn parse_iso6709(s: &str) -> Option<(f64, f64)> {
    let s = s.trim().trim_end_matches('/');
    // 2つ目の符号の位置で緯度と経度に分ける（高度が続くこともある）
    let mut cuts = s.char_indices().filter(|(i, c)| *i > 0 && (*c == '+' || *c == '-')).map(|(i, _)| i);
    let a = cuts.next()?;
    let b = cuts.next().unwrap_or(s.len());
    let la: f64 = s[..a].parse().ok()?;
    let lo: f64 = s[a..b].parse().ok()?;
    ((la.abs() > 1e-6 || lo.abs() > 1e-6) && la.abs() <= 90.0 && lo.abs() <= 180.0).then_some((la, lo))
}

// ---------------------------------------------------------------- MP4/MOV の作成日時

/// 1904-01-01 から 1970-01-01 までの秒数
const MAC_EPOCH: u64 = 2_082_844_800;

/// ボックスを探す。戻り値は (中身の開始位置, 終了位置)
fn find_box(f: &mut File, start: u64, end: u64, typ: &[u8; 4]) -> Option<(u64, u64)> {
    let mut pos = start;
    while pos + 8 <= end {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 8];
        f.read_exact(&mut h).ok()?;
        let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let mut header = 8;
        if size == 1 {
            let mut l = [0u8; 8];
            f.read_exact(&mut l).ok()?;
            size = u64::from_be_bytes(l);
            header = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header {
            return None;
        }
        if &h[4..8] == typ {
            return Some((pos + header, (pos + size).min(end)));
        }
        pos += size;
    }
    None
}

/// moov/mvhd の作成日時（UNIX 秒）。0 や 1990 年より前は無効
fn mp4_created(path: &Path) -> Option<u64> {
    if !matches!(ext_lower(path).as_str(), "mp4" | "mov" | "m4v" | "3gp" | "m4a") {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let (ms, me) = find_box(&mut f, 0, len, b"moov")?;
    let (hs, _) = find_box(&mut f, ms, me, b"mvhd")?;
    f.seek(SeekFrom::Start(hs)).ok()?;
    let mut b = [0u8; 12];
    f.read_exact(&mut b).ok()?;
    let created = if b[0] == 1 {
        u64::from_be_bytes([b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11]])
    } else {
        u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as u64
    };
    let unix = created.checked_sub(MAC_EPOCH)?;
    (unix > 631_152_000).then_some(unix) // 1990-01-01 以降
}

/// UNIX 秒 → この PC の時刻での日付
fn local_date(unix: u64) -> Option<String> {
    #[cfg(windows)]
    if let Some(d) = imp::local_date(unix) {
        return Some(d);
    }
    // 予備: UTC の日付（Howard Hinnant の civil_from_days）
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    Some(format!("{:04}-{:02}-{:02}", y, m, d))
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use windows::Foundation::DateTime;
    use windows::Globalization::Calendar;

    use super::MediaInfo;
    use crate::ocr::{storage_file, winrt_init};

    /// TimeSpan / DateTime は 100ns 単位
    const TICKS: i64 = 10_000_000;
    /// 1601-01-01 から 1970-01-01 までの秒数
    const WIN_EPOCH: i64 = 11_644_473_600;

    pub fn fill(path: &Path, m: &mut MediaInfo) {
        winrt_init();
        let Ok(file) = storage_file(path) else { return };
        let Ok(props) = file.Properties() else { return };
        if m.video {
            if let Ok(v) = props.GetVideoPropertiesAsync().and_then(|op| op.get()) {
                m.seconds = v.Duration().map(|d| (d.Duration / TICKS) as u64).unwrap_or(0);
                m.width = v.Width().unwrap_or(0);
                m.height = v.Height().unwrap_or(0);
                // 90°/270° 回転して記録された縦動画
                if matches!(v.Orientation().map(|o| o.0), Ok(6) | Ok(8)) {
                    std::mem::swap(&mut m.width, &mut m.height);
                }
                m.title = v.Title().map(|s| s.to_string()).unwrap_or_default();
                let la = v.Latitude().and_then(|r| r.Value()).ok();
                let lo = v.Longitude().and_then(|r| r.Value()).ok();
                if let (Some(la), Some(lo)) = (la, lo) {
                    if (la.abs() > 1e-6 || lo.abs() > 1e-6) && la.abs() <= 90.0 && lo.abs() <= 180.0 {
                        m.gps = Some((la, lo));
                    }
                }
            }
        } else if let Ok(a) = props.GetMusicPropertiesAsync().and_then(|op| op.get()) {
            m.seconds = a.Duration().map(|d| (d.Duration / TICKS) as u64).unwrap_or(0);
            m.title = a.Title().map(|s| s.to_string()).unwrap_or_default();
            m.artist = a.Artist().map(|s| s.to_string()).unwrap_or_default();
            m.album = a.Album().map(|s| s.to_string()).unwrap_or_default();
        }
    }

    pub fn local_date(unix: u64) -> Option<String> {
        let cal = Calendar::new().ok()?;
        cal.SetDateTime(DateTime { UniversalTime: (unix as i64 + WIN_EPOCH) * TICKS }).ok()?;
        // 和暦などの設定でも西暦で取る
        cal.ChangeCalendarSystem(&windows::core::HSTRING::from("GregorianCalendar")).ok()?;
        Some(format!("{:04}-{:02}-{:02}", cal.Year().ok()?, cal.Month().ok()?, cal.Day().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_reads_naturally() {
        let m = MediaInfo { video: true, seconds: 192, width: 1080, height: 1920, ..Default::default() };
        assert!(m.describe().starts_with("【動画ファイル】 / 長さ 3分12秒 / 1080x1920（縦長）\n"), "{}", m.describe());
    }

    #[test]
    fn iso6709_is_parsed() {
        assert_eq!(parse_iso6709("+35.2329+139.1069/"), Some((35.2329, 139.1069)));
        assert_eq!(parse_iso6709("-33.8688+151.2093+012.5/"), Some((-33.8688, 151.2093)));
        assert_eq!(parse_iso6709("+00.0000+000.0000/"), None);
        assert_eq!(parse_iso6709("garbage"), None);
    }

    #[test]
    fn mvhd_creation_time_is_read() {
        // ftyp + moov(mvhd v0, 作成 2026-10-03 00:00:00 UTC)
        let created = 1_790_985_600u64 + MAC_EPOCH;
        let mut mvhd = vec![0u8; 4];
        mvhd.extend_from_slice(&(created as u32).to_be_bytes());
        mvhd.extend_from_slice(&[0u8; 92]);
        let mut moov = Vec::new();
        moov.extend_from_slice(&((8 + mvhd.len()) as u32).to_be_bytes());
        moov.extend_from_slice(b"mvhd");
        moov.extend_from_slice(&mvhd);
        let mut file = Vec::new();
        file.extend_from_slice(&16u32.to_be_bytes());
        file.extend_from_slice(b"ftypisom\0\0\0\0");
        file.extend_from_slice(&((8 + moov.len()) as u32).to_be_bytes());
        file.extend_from_slice(b"moov");
        file.extend_from_slice(&moov);
        let p = std::env::temp_dir().join(format!("autoname-mvhd-{}.mp4", std::process::id()));
        std::fs::write(&p, &file).unwrap();
        let got = mp4_created(&p);
        std::fs::remove_file(&p).ok();
        assert_eq!(got, Some(1_790_985_600));
    }
}
