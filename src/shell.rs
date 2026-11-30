//! ファイルを OS の既定のアプリで開く・開くアプリを選ぶ・エクスプローラーで場所を表示する。
//! 実行ファイル（インストーラーやスクリプト）は「開く」で実行しない。

use std::path::Path;

use anyhow::{bail, Result};

/// 開くと実行されてしまう拡張子（ダブルクリックでは開かず、場所を表示する）
const RUNS: &[&str] = &[
    "exe", "msi", "msix", "appx", "bat", "cmd", "com", "scr", "pif", "cpl", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh",
    "hta", "lnk", "url", "reg", "jar", "appref-ms", "application", "msc", "inf", "sct", "chm",
];

/// 開くと実行される種類か
pub fn runs_when_opened(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    RUNS.contains(&ext.as_str())
}

/// 既定のアプリで開く（実行ファイルは断る）
pub fn open(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("ファイルが見つかりません");
    }
    if runs_when_opened(path) {
        bail!("実行ファイルは開きません");
    }
    imp::open(path)
}

/// 「プログラムから開く」の画面を出す（閉じるまで待つので、別スレッドから呼ぶ）
pub fn open_with(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("ファイルが見つかりません");
    }
    imp::open_with(path)
}

/// エクスプローラーで、このファイルを選んだ状態でフォルダを開く
pub fn reveal(path: &Path) -> Result<()> {
    imp::reveal(path)
}

/// ごみ箱へ送る（完全には消さない）。ごみ箱に入らない大きさなら、OS が完全に消してよいか聞く。
/// 確認の画面が出ることがあるので、別スレッドから呼ぶ
pub fn trash(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("ファイルが見つかりません");
    }
    imp::trash(path)?;
    if path.exists() {
        bail!("ごみ箱へ送れませんでした（使用中か、取り消されました）");
    }
    Ok(())
}

/// 空のフォルダをごみ箱へ送る（送る直前にも空か確かめる）
pub fn trash_empty_dir(path: &Path) -> Result<()> {
    if !path.is_dir() {
        bail!("フォルダが見つかりません");
    }
    if !crate::emptydirs::is_empty(path) {
        bail!("空ではなくなっています");
    }
    imp::trash(path)?;
    if path.exists() {
        bail!("ごみ箱へ送れませんでした（使用中か、取り消されました）");
    }
    Ok(())
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::Path;

    use anyhow::{bail, Result};
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{ShellExecuteW, SHOpenWithDialog, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub fn open(path: &Path) -> Result<()> {
        let file = HSTRING::from(path.as_os_str());
        let dir = HSTRING::from(path.parent().map(|p| p.as_os_str()).unwrap_or_default());
        let r = unsafe { ShellExecuteW(HWND::default(), w!("open"), &file, PCWSTR::null(), &dir, SW_SHOWNORMAL) };
        // 32 以下は失敗（関連づけがない など）
        if (r.0 as isize) <= 32 {
            bail!("このファイルを開けるアプリがありません");
        }
        Ok(())
    }

    pub fn open_with(path: &Path) -> Result<()> {
        let file = HSTRING::from(path.as_os_str());
        let info = OPENASINFO { pcszFile: PCWSTR(file.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC };
        // 選ばずに閉じたときもエラーが返るので、知らせない
        let _ = unsafe { SHOpenWithDialog(HWND::default(), &info) };
        Ok(())
    }

    pub fn trash(path: &Path) -> Result<()> {
        use windows::Win32::UI::Shell::{
            SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
        };
        // パスは「\0\0」で終える決まり
        let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
        from.extend([0, 0]);
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            // ALLOWUNDO = ごみ箱へ。WANTNUKEWARNING = ごみ箱に入らないなら完全に消す前に聞く
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING).0 as u16,
            ..Default::default()
        };
        let r = unsafe { SHFileOperationW(&mut op) };
        if r != 0 {
            bail!("ごみ箱へ送れませんでした（0x{:X}）", r);
        }
        Ok(())
    }

    pub fn reveal(path: &Path) -> Result<()> {
        if path.exists() {
            std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn()?;
        } else if let Some(dir) = path.ancestors().find(|a| a.is_dir()) {
            std::process::Command::new("explorer.exe").arg(dir).spawn()?;
        } else {
            bail!("フォルダが見つかりません");
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;

    use anyhow::Result;

    fn opener() -> &'static str {
        if cfg!(target_os = "macos") { "open" } else { "xdg-open" }
    }

    pub fn open(path: &Path) -> Result<()> {
        std::process::Command::new(opener()).arg(path).spawn()?;
        Ok(())
    }

    pub fn trash(path: &Path) -> Result<()> {
        if cfg!(target_os = "macos") {
            let script = format!("tell application \"Finder\" to delete POSIX file \"{}\"", path.display().to_string().replace('"', "\\\""));
            std::process::Command::new("osascript").arg("-e").arg(script).status()?;
        } else {
            std::process::Command::new("gio").arg("trash").arg(path).status()?;
        }
        Ok(())
    }

    pub fn open_with(path: &Path) -> Result<()> {
        // macOS は Finder の「このアプリケーションで開く」に相当する画面がないので、場所を表示する
        reveal(path)
    }

    pub fn reveal(path: &Path) -> Result<()> {
        if cfg!(target_os = "macos") {
            std::process::Command::new("open").arg("-R").arg(path).spawn()?;
        } else if let Some(d) = path.parent() {
            std::process::Command::new("xdg-open").arg(d).spawn()?;
        }
        Ok(())
    }
}
