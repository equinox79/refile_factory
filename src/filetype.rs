//! 形式を中身で見分ける（Google の Magika。手元で動く小さな AI モデルと、先頭のバイト列の規則）。
//! 拡張子と中身が食い違うファイル（中身が HTML の .pdf、拡張子のない PDF など）に気づき、
//! 読める形式なら中身どおりに読む。外部には何も送らない。

use std::path::Path;
use std::sync::Mutex;

/// 中身から見た形式
#[derive(Debug, Clone)]
pub struct Kind {
    /// Magika の分類名（例: pdf, jpeg, html）
    pub label: String,
    /// 説明（例: PDF document）
    pub description: String,
    pub is_text: bool,
    /// この形式によく付く拡張子
    pub extensions: Vec<String>,
    /// 拡張子と中身が合っているか
    pub matches: bool,
    /// このアプリで読める拡張子（中身どおりに読むとき）
    pub readable_as: Option<&'static str>,
}

impl Kind {
    /// 画面・ログ用の短い説明（例: PDF 文書）
    pub fn label_ja(&self) -> String {
        let ja = match self.label.as_str() {
            "pdf" => "PDF 文書",
            "jpeg" => "JPEG 画像",
            "png" => "PNG 画像",
            "gif" => "GIF 画像",
            "webp" => "WebP 画像",
            "heif" => "HEIF 画像",
            "bmp" => "BMP 画像",
            "tiff" => "TIFF 画像",
            "html" => "HTML 文書",
            "xml" => "XML",
            "json" => "JSON",
            "csv" => "CSV",
            "txt" => "テキスト",
            "markdown" => "Markdown",
            "docx" | "doc" => "Word 文書",
            "xlsx" | "xls" => "Excel ブック",
            "pptx" | "ppt" => "PowerPoint",
            "zip" => "ZIP 圧縮ファイル",
            "rar" => "RAR 圧縮ファイル",
            "sevenzip" => "7-Zip 圧縮ファイル",
            "lha" => "LZH 圧縮ファイル",
            "gzip" => "gzip 圧縮ファイル",
            "bzip" => "bzip2 圧縮ファイル",
            "xz" => "xz 圧縮ファイル",
            "tar" => "tar アーカイブ",
            "cab" => "CAB 圧縮ファイル",
            "svg" => "SVG 画像",
            "mp4" => "MP4 動画",
            "mp3" => "MP3 音声",
            "pebin" => "Windows の実行ファイル",
            "msi" => "Windows インストーラー",
            "lnk" => "ショートカット",
            "internetshortcut" => "インターネットショートカット",
            _ => "",
        };
        if ja.is_empty() { self.description.clone() } else { ja.to_string() }
    }
}

/// 中身を言い当てられなかったときの分類（拡張子と比べない）
const VAGUE: &[&str] = &["unknown", "undefined", "unsupported", "empty", "txt", "randomtxt", "randombytes", "directory", "symlink"];

/// Magika の分類 → このアプリで読める拡張子
fn readable(label: &str) -> Option<&'static str> {
    Some(match label {
        "pdf" => "pdf",
        "docx" => "docx",
        "dotx" => "dotx",
        "xlsx" => "xlsx",
        "pptx" => "pptx",
        "doc" => "doc",
        "xls" => "xls",
        "ppt" => "ppt",
        "png" => "png",
        "jpeg" => "jpg",
        "gif" => "gif",
        "webp" => "webp",
        "bmp" => "bmp",
        "tiff" => "tif",
        "heif" => "heic",
        "zip" => "zip",
        "sevenzip" => "7z",
        "rar" => "rar",
        "lha" => "lzh",
        "gzip" => "gz",
        "bzip" => "bz2",
        "xz" => "xz",
        "tar" => "tar",
        "cab" => "cab",
        "html" => "html",
        "markdown" => "md",
        "csv" => "csv",
        "tsv" => "tsv",
        "json" => "json",
        "geojson" => "geojson",
        "xml" => "xml",
        "kml" => "kml",
        "gpx" => "gpx",
        "svg" => "svg",
        "srt" => "srt",
        "vtt" => "vtt",
        "ics" => "ics",
        "yaml" => "yml",
        "mp4" => "mp4",
        "mp3" => "mp3",
        "wav" => "wav",
        "avi" => "avi",
        "mkv" => "mkv",
        "webm" => "webm",
        "flac" => "flac",
        "ogg" => "ogg",
        _ => return None,
    })
}

/// 同じものとみなす拡張子のまとまり
const SAME: &[&[&str]] = &[
    &["jpg", "jpeg", "jfif", "jpe"],
    &["htm", "html", "mht", "mhtml"],
    &["tif", "tiff"],
    &["yml", "yaml"],
    &["md", "markdown"],
    &["heic", "heif"],
    &["mp4", "m4a", "m4v", "mov", "3gp"],
    // 圧縮ファイルの別名（.tgz は中身が gzip、.tbz2 は bzip2）
    &["gz", "tgz", "gzip"],
    &["bz2", "tbz", "tbz2", "bzip2"],
    &["xz", "txz"],
    &["lzh", "lha"],
    // Windows の実行ファイル（PE）と、Linux の実行ファイル（ELF）
    &["exe", "dll", "winmd", "sys", "ocx", "scr", "cpl", "efi", "mui", "com", "pebin"],
    &["appimage", "so", "elf", "run", "bin"],
    // 中身が ZIP の形式
    &["zip", "docx", "docm", "dotx", "xlsx", "xlsm", "xltx", "pptx", "pptm", "potx", "apk", "jar", "epub", "kmz", "crx", "xpi", "msix", "appx", "nupkg"],
    // 中身が OLE（複合ファイル）の形式
    &["doc", "xls", "ppt", "msi", "msg", "one", "pub", "vsd", "dot", "xlt", "pot"],
];

fn same_family(a: &str, b: &str) -> bool {
    a == b || SAME.iter().any(|g| g.contains(&a) && g.contains(&b))
}

/// 文字だけのファイルによく付く拡張子（テキストの細かい種類までは争わない）
const TEXT_LIKE: &[&str] = &[
    "txt", "log", "csv", "tsv", "md", "markdown", "json", "geojson", "xml", "kml", "gpx", "svg", "srt", "vtt", "ics", "yml", "yaml",
    "ini", "cfg", "conf", "toml", "html", "htm", "js", "ts", "tsx", "jsx", "py", "rs", "c", "h", "cpp", "java", "go", "rb", "sh",
    "ps1", "bat", "cmd", "sql", "css", "scss", "mmd", "tex", "rst", "properties", "env", "reg",
];

/// 拡張子が無い・あいまいなもの（中身どおりの拡張子を付けてよい）
const GENERIC_EXTS: &[&str] = &["", "dat", "bin", "tmp", "file", "data", "download", "unknown", "octet-stream", "attachment"];

/// 中身を言い当てたとき、拡張子を中身どおりに直してよいか。
/// よく知られた形式の拡張子（中身と食い違えば明らかにおかしい）と、拡張子が無い・あいまいなものだけ。
/// アプリ独自の形式（中身は XML・ZIP・INI など）は、拡張子を変えると開けなくなるので直さない
pub fn may_fix_ext(declared: &str) -> bool {
    let e = declared.to_lowercase();
    GENERIC_EXTS.contains(&e.as_str())
        || crate::extract::SUPPORTED.contains(&e.as_str())
        || crate::extract::TEXT_EXTS.contains(&e.as_str())
        || crate::media::VIDEO_EXTS.contains(&e.as_str())
        || crate::media::AUDIO_EXTS.contains(&e.as_str())
        // 圧縮ファイルも ZIP と同じ扱い（中身が別の圧縮形式なら直す）
        || crate::archive::ARCHIVE_EXTS.contains(&e.as_str())
}

/// 中身を言い当てられなかったか（テキスト・不明など）
pub fn is_vague(k: &Kind) -> bool {
    VAGUE.contains(&k.label.as_str())
}

static SESSION: Mutex<Option<magika::Session>> = Mutex::new(None);

/// 中身から形式を見分ける。見分けられなければ None
pub fn identify(path: &Path) -> Option<Kind> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let mut g = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = magika::Session::new().ok();
    }
    let ft = g.as_mut()?.identify_file(path).ok()?;
    let info = ft.info();
    let label = info.label.to_string();
    let extensions: Vec<String> = info.extensions.iter().map(|e| e.to_lowercase()).collect();
    let vague = VAGUE.contains(&label.as_str());
    let matches = vague
        || extensions.iter().any(|e| same_family(e, &ext))
        || readable(&label).map_or(false, |r| same_family(r, &ext))
        || (info.is_text && TEXT_LIKE.contains(&ext.as_str()));
    Some(Kind {
        description: info.description.to_string(),
        is_text: info.is_text,
        extensions,
        matches,
        readable_as: if vague { None } else { readable(&label) },
        label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn finds_mismatched_extensions() {
        let dir = std::env::temp_dir().join(format!("autoname-ft-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let html = b"<!DOCTYPE html><html><head><title>Invoice</title></head><body><h1>Invoice 2024</h1><p>Total due: 54,000 JPY. Please pay by the end of the month.</p></body></html>\n";
        // 中身が HTML の .pdf
        let k = identify(&write(&dir, "fake.pdf", html)).unwrap();
        assert_eq!(k.label, "html");
        assert!(!k.matches);
        assert_eq!(k.readable_as, Some("html"));
        // 正しい拡張子なら合っている
        assert!(identify(&write(&dir, "ok.html", html)).unwrap().matches);
        // 本物の PNG（最小の1ピクセル）を拡張子なしで
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
            0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0, 1, 0, 0, 5, 0, 1, 0x0D, 0x0A, 0x2D, 0xB4,
            0, 0, 0, 0, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let k = identify(&write(&dir, "noext", png)).unwrap();
        assert_eq!(k.readable_as, Some("png"), "{:?}", k);
        assert!(!k.matches);
        // 中身がテキストの .csv は争わない
        assert!(identify(&write(&dir, "a.csv", b"name,age\nTaro,30\nHanako,28\n")).unwrap().matches);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 実ファイルで確かめる: AUTONAME_TEST_FILES 以下をたどって、拡張子と中身が違うものを出す
    #[test]
    #[ignore]
    fn real_files() {
        let Ok(dir) = std::env::var("AUTONAME_TEST_FILES") else { return };
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Some(k) = identify(&p) {
                    println!("{} {:<10} {:<28} {}", if k.matches { "  " } else { "!!" }, k.label, k.label_ja(), p.display());
                }
            }
        }
    }
}
