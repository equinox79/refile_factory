//! ひとまとまりで使うフォルダ（ドライバー・保存した Web ページの部品・展開したアプリ・プログラムのソースなど）を見分ける。
//! 中のファイルを1件ずつ改名・移動すると使えなくなるので、サブフォルダをたどるときに中へ入らない。

use std::path::{Path, PathBuf};

/// 中を見る項目数の上限（巨大なフォルダでも時間をかけない）
const MAX_ENTRIES: usize = 3000;

/// フォルダの名前の終わり（保存した Web ページの部品、mac のアプリなど）
const NAME_SUFFIXES: &[(&str, &str)] = &[
    ("_files", "保存した Web ページの部品"),
    (".files", "保存した Web ページの部品"),
    ("_ファイル", "保存した Web ページの部品"),
    (".app", "アプリ"),
    (".bundle", "アプリの部品"),
    (".framework", "アプリの部品"),
    (".lproj", "アプリの部品"),
];

/// この名前のフォルダは中を見ない
const NAMES: &[(&str, &str)] = &[
    ("node_modules", "プログラムの部品"),
    ("__pycache__", "プログラムの部品"),
    ("venv", "プログラムの部品"),
    ("$pluginsdir", "インストール用のファイル一式"),
];

/// これがあればプログラムのソース（ひとまとまり）
const PROJECT_MARKERS: &[&str] = &[
    "package.json", "cargo.toml", "go.mod", "pom.xml", "build.gradle", "pyproject.toml", "setup.py", "cmakelists.txt", "makefile",
    "gemfile", "composer.json", ".git", ".gitignore",
];

/// ひとまとまりで使うフォルダなら、その説明（例: ドライバー）
pub fn bundle_kind(dir: &Path) -> Option<&'static str> {
    let name = dir.file_name()?.to_string_lossy().to_lowercase();
    for (suf, what) in NAME_SUFFIXES {
        if name.len() > suf.len() && name.ends_with(suf) {
            return Some(what);
        }
    }
    if let Some((_, what)) = NAMES.iter().find(|(n, _)| name == *n) {
        return Some(what);
    }
    // Notion などの書き出し（中のページ同士がリンクしている）
    if name.contains("_export-") || name.starts_with("export-") {
        return Some("書き出したページ一式");
    }
    let (mut inf, mut cat_or_sys, mut exe, mut dll, mut compressed, mut setup) = (false, false, false, false, false, false);
    let mut subdirs = Vec::new();
    for e in std::fs::read_dir(dir).ok()?.flatten().take(MAX_ENTRIES) {
        let n = e.file_name().to_string_lossy().to_lowercase();
        if e.file_type().map_or(false, |t| t.is_dir()) {
            subdirs.push(e.path());
            continue;
        }
        if PROJECT_MARKERS.contains(&n.as_str()) || n.ends_with(".sln") || n.ends_with(".csproj") || n.ends_with(".vcxproj") {
            return Some("プログラムのソース");
        }
        if n == "autorun.inf" || n == "setup.exe" || n == "install.exe" {
            setup = true;
        }
        let ext = n.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        match ext {
            "inf" => inf = true,
            "cat" | "sys" => cat_or_sys = true,
            "exe" => exe = true,
            // exe と一緒にあると、アプリ一式（部品・設定・ヘルプ・ファームウェアのデータ）
            "dll" | "ini" | "cfg" | "chm" | "pak" | "cap" | "rom" => dll = true,
            // 圧縮したインストール用ファイル（xxx.dl_ / xxx.in_ / xxx.sy_ など）と CAB
            "cab" => compressed = true,
            e if e.len() == 3 && e.ends_with('_') => compressed = true,
            _ => {}
        }
    }
    if inf && cat_or_sys {
        Some("ドライバー")
    } else if compressed || setup {
        Some("インストール用のファイル一式")
    } else if exe && dll {
        Some("展開したアプリ")
    } else if subdirs.iter().take(20).any(|d| is_driver_dir(d)) {
        // ドライバーが1つ下の階層にある配布物（Win10\ Win11\ など）
        Some("ドライバー")
    } else {
        None
    }
}

fn is_driver_dir(d: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(d) else { return false };
    let (mut inf, mut cat_or_sys) = (false, false);
    for e in rd.flatten().take(MAX_ENTRIES) {
        let n = e.file_name().to_string_lossy().to_lowercase();
        match n.rsplit_once('.').map(|(_, e)| e) {
            Some("inf") => inf = true,
            Some("cat") | Some("sys") => cat_or_sys = true,
            _ => {}
        }
    }
    inf && cat_or_sys
}

/// root の下（root 自身は除く）で、file を含むひとまとまりのフォルダ。なければ None
pub fn enclosing_bundle(root: &Path, file: &Path) -> Option<(PathBuf, &'static str)> {
    let rel = file.parent()?.strip_prefix(root).ok()?;
    let mut cur = root.to_path_buf();
    for c in rel.components() {
        cur.push(c);
        if let Some(k) = bundle_kind(&cur) {
            return Some((cur, k));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_bundles() {
        let root = std::env::temp_dir().join(format!("autoname-bundle-{}", std::process::id()));
        let mk = |rel: &str, files: &[&str]| {
            let d = root.join(rel);
            std::fs::create_dir_all(&d).unwrap();
            for f in files {
                std::fs::write(d.join(f), b"x").unwrap();
            }
            d
        };
        assert_eq!(bundle_kind(&mk("page_files", &["a.css"])), Some("保存した Web ページの部品"));
        assert_eq!(bundle_kind(&mk("drv", &["x.inf", "x.cat", "x.sys"])), Some("ドライバー"));
        assert_eq!(bundle_kind(&mk("gdi", &["a.dl_", "b.in_"])), Some("インストール用のファイル一式"));
        assert_eq!(bundle_kind(&mk("tool-x64", &["tool.exe", "tool.dll", "readme.txt"])), Some("展開したアプリ"));
        assert_eq!(bundle_kind(&mk("proj", &["package.json", "index.js"])), Some("プログラムのソース"));
        assert_eq!(bundle_kind(&mk("usbtool", &["tool.exe", "tool.cfg", "readme.txt"])), Some("展開したアプリ"));
        mk("nic/Win11", &["a.inf", "a.cat"]);
        assert_eq!(bundle_kind(&mk("nic", &["installer.msi", "notes.txt"])), Some("ドライバー"));
        // 写真や書類だけのフォルダは、ひとまとまりではない
        assert_eq!(bundle_kind(&mk("Photos-001", &["IMG_1.jpg", "IMG_2.jpg"])), None);
        assert_eq!(bundle_kind(&mk("新しいフォルダー", &["請求書.pdf", "setup_notes.txt"])), None);
        // 下の階層のファイルからさかのぼる
        let deep = mk("drv/amd64", &["y.dll"]);
        assert_eq!(enclosing_bundle(&root, &deep.join("y.dll")).map(|(_, k)| k), Some("ドライバー"));
        assert_eq!(enclosing_bundle(&root, &root.join("Photos-001").join("IMG_1.jpg")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 実フォルダで確かめる: AUTONAME_TEST_FILES 直下のフォルダの判定と、空のフォルダ
    #[test]
    #[ignore]
    fn real_dirs() {
        let Ok(dir) = std::env::var("AUTONAME_TEST_FILES") else { return };
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            if e.path().is_dir() {
                println!("{:<24} {}", bundle_kind(&e.path()).unwrap_or("-"), e.file_name().to_string_lossy());
            }
        }
        for d in crate::emptydirs::find(Path::new(&dir), true, &[]) {
            println!("空: {}", d.display());
        }
    }
}
