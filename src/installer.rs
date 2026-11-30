//! インストーラーの判定。インストーラーは名前を変えず、「インストーラー」フォルダにまとめるだけにする。
//! 中身は実行しない。.exe は埋め込みのバージョン情報と、インストーラー作成ツールの目印だけを読む。

use std::io::Read;
use std::path::Path;

/// インストーラーかもしれない拡張子（このうち .exe 以外は常にインストーラー）
/// 後半は他の OS・ブラウザ向け（Mac の .dmg/.pkg、Linux の .AppImage/.deb/.rpm、Android の .apk、Chrome 拡張の .crx）
pub const EXTS: &[&str] =
    &["exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "dmg", "pkg", "appimage", "deb", "rpm", "apk", "crx"];

/// Windows のバージョン情報を持ちうる形式
const HAS_VERSION_INFO: &[&str] = &["exe", "msi"];

/// 整理ルールで使う種別名
pub const TYPE: &str = "インストーラー";

/// 目印を探す範囲（先頭から）。作成ツールの印はプログラム本体の部分にあり、後ろの圧縮データには無い
const SCAN_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Default, Clone)]
pub struct Installer {
    pub product: String,
    pub company: String,
    pub version: String,
    /// インストーラーと判断した理由（例: 作成ツール Inno Setup）
    pub why: String,
}

impl Installer {
    /// 一覧・詳細に出す説明（例: 7-Zip 24.08 のインストーラー（Igor Pavlov））
    pub fn summary(&self, stem: &str) -> String {
        let name = if self.product.is_empty() { stem } else { &self.product };
        let mut s = name.to_string();
        if !self.version.is_empty() && !name.contains(&self.version) {
            s.push(' ');
            s.push_str(&self.version);
        }
        s.push_str(" のインストーラー");
        if !self.company.is_empty() {
            s.push_str(&format!("（{}）", self.company));
        }
        s
    }
}

fn ext_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// インストーラーかもしれない形式か（拡張子だけで判断）
pub fn is_candidate(path: &Path) -> bool {
    EXTS.contains(&ext_lower(path).as_str())
}

/// 名前・説明にあればインストーラーとみなす語（小文字で比較）
const WORDS: &[&str] = &["setup", "installer", "install", "インストーラ", "インストール", "セットアップ", "bootstrapper", "自己解凍", "self-extract", "selfextract", "sfx"];

/// インストーラー作成ツールの目印（ファイル先頭部分のバイト列）
const MARKERS: &[(&[u8], &str)] = &[
    (b"Nullsoft.NSIS", "NSIS"),
    (b"NullsoftInst", "NSIS"),
    (b"Inno Setup", "Inno Setup"),
    (b"JR.Inno.Setup", "Inno Setup"),
    (b"InstallShield", "InstallShield"),
    (b".wixburn", "WiX"),
    (b"WixBundle", "WiX"),
    (b"Squirrel", "Squirrel"),
    (b"Caphyon", "Advanced Installer"),
    (b"Setup Factory", "Setup Factory"),
];

fn has_word(s: &str) -> bool {
    let s = s.to_lowercase();
    // アンインストーラーは対象外
    if s.contains("uninst") || s.contains("アンインストール") {
        return false;
    }
    WORDS.iter().any(|w| s.contains(w))
}

fn find_marker(head: &[u8]) -> Option<&'static str> {
    MARKERS.iter().find(|(m, _)| head.windows(m.len()).any(|w| w == *m)).map(|(_, n)| *n)
}

/// インストーラーなら製品名などを返す。違えば None
pub fn detect(path: &Path) -> Option<Installer> {
    let ext = ext_lower(path);
    if !EXTS.contains(&ext.as_str()) {
        return None;
    }
    let mut info = if HAS_VERSION_INFO.contains(&ext.as_str()) { imp::version_info(path) } else { Installer::default() };
    if ext != "exe" {
        info.why = match ext.as_str() {
            "dmg" | "pkg" => "Mac 用のインストーラー".into(),
            "appimage" | "deb" | "rpm" => "Linux 用のインストーラー".into(),
            "apk" => "Android 用のアプリ".into(),
            "crx" => "Chrome の拡張機能".into(),
            _ => format!("{} パッケージ", ext.to_uppercase()),
        };
        return Some(info);
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(SCAN_BYTES).read_to_end(&mut head).ok()?;
    if !head.starts_with(b"MZ") {
        return None;
    }
    if let Some(tool) = find_marker(&head) {
        info.why = format!("作成ツール {}", tool);
    } else if has_word(&imp::description(path)) || has_word(&info.product) {
        info.why = "説明にセットアップ・インストール・自己解凍とある".into();
    } else if has_word(stem) {
        info.why = "ファイル名にセットアップ・インストールとある".into();
    } else {
        return None;
    }
    Some(info)
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

    use super::Installer;

    /// バージョン情報のブロックを読む
    fn block(path: &Path) -> Option<Vec<u8>> {
        let p = HSTRING::from(path.as_os_str());
        unsafe {
            let size = GetFileVersionInfoSizeW(&p, None);
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            GetFileVersionInfoW(&p, 0, size, buf.as_mut_ptr().cast()).ok()?;
            Some(buf)
        }
    }

    fn query(buf: &[u8], sub: &str) -> Option<(*const u8, u32)> {
        let sub = HSTRING::from(sub);
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        unsafe {
            if !VerQueryValueW(buf.as_ptr().cast(), PCWSTR(sub.as_ptr()), &mut ptr, &mut len).as_bool() || ptr.is_null() {
                return None;
            }
        }
        Some((ptr as *const u8, len))
    }

    /// 文字列の項目（ProductName など）。言語ごとの表を順に探す
    fn string(buf: &[u8], key: &str) -> String {
        let mut tables = Vec::new();
        if let Some((p, len)) = query(buf, r"\VarFileInfo\Translation") {
            let n = len as usize / 4;
            let words = unsafe { std::slice::from_raw_parts(p as *const u16, n * 2) };
            for c in words.chunks_exact(2) {
                tables.push(format!("{:04x}{:04x}", c[0], c[1]));
            }
        }
        tables.extend(["041104b0", "040904b0", "040904e4", "000004b0"].map(String::from));
        for t in tables {
            if let Some((p, len)) = query(buf, &format!(r"\StringFileInfo\{}\{}", t, key)) {
                let s = unsafe { std::slice::from_raw_parts(p as *const u16, len as usize) };
                let s = String::from_utf16_lossy(s);
                let s = s.trim_end_matches('\0').trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
        String::new()
    }

    pub fn version_info(path: &Path) -> Installer {
        let Some(buf) = block(path) else { return Installer::default() };
        let mut version = string(&buf, "ProductVersion");
        if version.is_empty() {
            version = string(&buf, "FileVersion");
        }
        Installer {
            product: string(&buf, "ProductName"),
            company: string(&buf, "CompanyName"),
            // "1, 2, 3, 0" のような書き方をそろえる
            version: tidy_version(&version),
            why: String::new(),
        }
    }

    /// "1, 2, 3, 0" を "1.2.3.0" に。末尾の長いビルド番号（+8c3e64… など）は落とす
    fn tidy_version(v: &str) -> String {
        let v = v.replace(", ", ".");
        let v = v.split_whitespace().next().unwrap_or("");
        match v.split_once('+') {
            Some((a, b)) if b.len() > 8 => a.to_string(),
            _ => v.to_string(),
        }
    }

    /// 説明・内部名・元のファイル名（インストーラーかどうかの判断用）
    pub fn description(path: &Path) -> String {
        let Some(buf) = block(path) else { return String::new() };
        ["FileDescription", "InternalName", "OriginalFilename", "Comments"].map(|k| string(&buf, k)).join(" ")
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Installer;
    pub fn version_info(_: &std::path::Path) -> Installer {
        Installer::default()
    }
    pub fn description(_: &std::path::Path) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_markers() {
        assert!(has_word("VSCodeUserSetup-x64-1.95.3"));
        assert!(has_word("Firefox Installer"));
        assert!(!has_word("unins000"));
        assert!(!has_word("notepad"));
        assert_eq!(find_marker(b"MZ....<assemblyIdentity name=\"Nullsoft.NSIS.exehead\""), Some("NSIS"));
        assert_eq!(find_marker(b"MZ plain program"), None);
    }

    #[test]
    fn summary_reads_naturally() {
        let i = Installer { product: "7-Zip".into(), company: "Igor Pavlov".into(), version: "24.08".into(), why: String::new() };
        assert_eq!(i.summary("7z2408-x64"), "7-Zip 24.08 のインストーラー（Igor Pavlov）");
        assert_eq!(Installer::default().summary("setup"), "setup のインストーラー");
    }

    /// 実ファイルで確かめる: AUTONAME_TEST_FILES の .exe/.msi を判定する
    #[test]
    #[ignore]
    fn real_files() {
        let Ok(dir) = std::env::var("AUTONAME_TEST_FILES") else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if is_candidate(&p) {
                println!("{} → {:?}", e.file_name().to_string_lossy(), detect(&p));
            }
        }
    }
}
