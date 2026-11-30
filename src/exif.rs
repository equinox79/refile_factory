//! 写真の EXIF（撮影日・GPS）の読み取りと、オフラインでの大まかな地名の逆引き。
//! 地名の検索は内蔵データのみで行い、座標を外部に送信しない。

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::OnceLock;

use exif::{In, Reader, Tag, Value};
use reverse_geocoder::ReverseGeocoder;

pub struct PhotoMeta {
    /// 撮影日 (YYYY-MM-DD)
    pub date: Option<String>,
    /// 緯度・経度
    pub gps: Option<(f64, f64)>,
    /// 大まかな地名（英語表記。例: "Shibuya, Tokyo, JP"）
    pub place: Option<String>,
    /// 音声の録音日（「撮影日」ではなく「録音日」と書く）
    pub recorded: bool,
}

impl PhotoMeta {
    /// LLM に渡す説明文
    pub fn hint(&self) -> String {
        let mut parts = Vec::new();
        if let Some(d) = &self.date {
            parts.push(format!("{}: {}", if self.recorded { "録音日" } else { "撮影日" }, d));
        }
        if let Some(p) = &self.place {
            parts.push(format!("撮影場所(GPSから推定・英語表記): {}", p));
        }
        parts.join(" / ")
    }
}

fn geocoder() -> &'static ReverseGeocoder {
    static G: OnceLock<ReverseGeocoder> = OnceLock::new();
    G.get_or_init(ReverseGeocoder::new)
}

/// 座標から最寄りの都市名を引く。遠い場合は「付近」と距離を添える
pub fn place_name(lat: f64, lon: f64) -> String {
    let r = geocoder().search((lat, lon));
    let rec = r.record;
    let mut parts: Vec<&str> = vec![rec.name.as_str()];
    if !rec.admin1.is_empty() && rec.admin1 != rec.name {
        parts.push(rec.admin1.as_str());
    }
    parts.push(rec.cc.as_str());
    let base = parts.join(", ");
    // distance は km
    if r.distance > 30.0 {
        format!("{} 付近（約{:.0}km）", base, r.distance)
    } else {
        base
    }
}

fn dms(reader: &exif::Exif, tag: Tag, ref_tag: Tag) -> Option<f64> {
    let f = reader.get_field(tag, In::PRIMARY)?;
    let Value::Rational(v) = &f.value else { return None };
    if v.len() < 3 {
        return None;
    }
    let deg = v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0;
    let r = reader.get_field(ref_tag, In::PRIMARY).map(|f| f.display_value().to_string()).unwrap_or_default();
    Some(if r.contains('S') || r.contains('W') { -deg } else { deg })
}

/// EXIF があれば撮影日と GPS を読む。何も取れなければ None
pub fn read(path: &Path) -> Option<PhotoMeta> {
    let file = File::open(path).ok()?;
    from_reader(&mut BufReader::new(file))
}

/// メモリ上の画像（ZIP の中の写真など。先頭部分だけでもよい）から読む
pub fn read_bytes(bytes: &[u8]) -> Option<PhotoMeta> {
    from_reader(&mut std::io::Cursor::new(bytes))
}

fn from_reader<R: std::io::BufRead + std::io::Seek>(r: &mut R) -> Option<PhotoMeta> {
    let exif = Reader::new().read_from_container(r).ok()?;

    let date = [Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::DateTime].iter().find_map(|t| {
        let s = exif.get_field(*t, In::PRIMARY)?.display_value().to_string();
        let d: String = s.chars().take(10).collect();
        // "YYYY-MM-DD" 形式で、0000 などの無効値は除く
        (d.len() == 10 && !d.starts_with("0000")).then_some(d)
    });

    let gps = dms(&exif, Tag::GPSLatitude, Tag::GPSLatitudeRef)
        .zip(dms(&exif, Tag::GPSLongitude, Tag::GPSLongitudeRef))
        .filter(|(la, lo)| (la.abs() > 1e-6 || lo.abs() > 1e-6) && la.abs() <= 90.0 && lo.abs() <= 180.0);
    let place = gps.map(|(la, lo)| place_name(la, lo));

    if date.is_none() && gps.is_none() {
        return None;
    }
    Some(PhotoMeta { date, gps, place, recorded: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokyo_is_resolved_offline() {
        let p = place_name(35.6595, 139.7005); // 渋谷付近
        assert!(p.contains("JP"), "{}", p);
    }
}
