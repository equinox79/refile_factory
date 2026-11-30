//! ファイルの出どころ: ダウンロード元（Windows が付ける Mark of the Web）と、
//! 実行ファイルのデジタル署名（Windows の WinVerifyTrust）。
//! どちらも手元の情報だけを読み、ネットには問い合わせない（署名の失効確認もしない）。

use std::path::Path;

/// ダウンロード元（Zone.Identifier の記録）
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Origin {
    /// インターネットから来たか（ZoneId 3 / 4）
    pub internet: bool,
    /// 落としたファイルの URL のホスト（例: www.e-tax.nta.go.jp）。なければ空
    pub host: String,
    /// そのページ（リンク元）のホスト
    pub referrer: String,
}

impl Origin {
    /// 画面・モデル用の表示（例: www.e-tax.nta.go.jp）。ダウンロード元とリンク元が違えば両方
    pub fn label(&self) -> String {
        match (self.host.is_empty(), self.referrer.is_empty() || self.referrer == self.host) {
            (false, true) => self.host.clone(),
            (false, false) => format!("{}（リンク元 {}）", self.host, self.referrer),
            (true, false) => self.referrer.clone(),
            (true, true) => if self.internet { "インターネット".into() } else { String::new() },
        }
    }
}

/// URL からホストだけを取り出す（パス・問い合わせの部分には個人の情報が入りうるので残さない）
fn host_of(url: &str) -> String {
    let u = url.trim();
    let rest = match u.split_once("://") {
        Some((scheme, r)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => r,
        _ => return String::new(),
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    // user:pass@ は落とす
    let host = host.rsplit('@').next().unwrap_or("");
    host.split(':').next().unwrap_or("").to_lowercase()
}

/// Zone.Identifier の中身を読む
pub fn parse_zone(s: &str) -> Origin {
    let mut o = Origin::default();
    for line in s.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim() {
            "ZoneId" => o.internet = matches!(v.trim(), "3" | "4"),
            "HostUrl" => o.host = host_of(v),
            "ReferrerUrl" => o.referrer = host_of(v),
            _ => {}
        }
    }
    o
}

/// ダウンロード元。記録がなければ None
pub fn origin(path: &Path) -> Option<Origin> {
    #[cfg(windows)]
    {
        // 代替データストリーム「ファイル名:Zone.Identifier」に書かれている
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let s = std::fs::read_to_string(std::path::PathBuf::from(ads)).ok()?;
        let o = parse_zone(&s);
        (o.internet || !o.host.is_empty() || !o.referrer.is_empty()).then_some(o)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// デジタル署名の状態
#[derive(Debug, Clone, PartialEq)]
pub enum Signature {
    /// 正しい署名（署名した会社・人の名前）
    Valid(String),
    /// 署名がない
    Unsigned,
    /// 署名はあるが正しくない（改ざん・信頼されていない発行元・期限切れなど）
    Invalid(String),
}

impl Signature {
    pub fn label(&self) -> String {
        match self {
            Signature::Valid(who) => format!("{}（正しい署名）", who),
            Signature::Unsigned => "署名なし".into(),
            Signature::Invalid(why) => format!("署名が正しくありません（{}）", why),
        }
    }
}

/// 実行ファイル・インストーラーの署名を確かめる。Windows 以外は None
pub fn signature(path: &Path) -> Option<Signature> {
    imp::signature(path)
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use windows::core::{GUID, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_SIMPLE_DISPLAY_TYPE};
    use windows::Win32::Security::WinTrust::{
        WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA,
        WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE,
        WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };

    use super::Signature;

    const TRUST_E_NOSIGNATURE: i32 = 0x800B0100u32 as i32;
    const TRUST_E_SUBJECT_FORM_UNKNOWN: i32 = 0x800B0003u32 as i32;
    const TRUST_E_PROVIDER_UNKNOWN: i32 = 0x800B0001u32 as i32;
    const TRUST_E_EXPLICIT_DISTRUST: i32 = 0x800B0111u32 as i32;
    const TRUST_E_BAD_DIGEST: i32 = 0x80096010u32 as i32;
    const CERT_E_UNTRUSTEDROOT: i32 = 0x800B0109u32 as i32;
    const CERT_E_EXPIRED: i32 = 0x800B0101u32 as i32;
    const CERT_E_CHAINING: i32 = 0x800B010Au32 as i32;
    const CRYPT_E_FILE_ERROR: i32 = 0x80092003u32 as i32;

    pub fn signature(path: &Path) -> Option<Signature> {
        let p = HSTRING::from(path.as_os_str());
        let mut file = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(p.as_ptr()),
            ..Default::default()
        };
        let mut data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            // ネットに問い合わせない: 失効の確認をせず、URL の取得も手元のキャッシュだけ
            fdwRevocationChecks: WTD_REVOKE_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
            ..Default::default()
        };
        let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let hr = unsafe { WinVerifyTrust(HWND(-1isize as _), &mut action, &mut data as *mut _ as *mut _) };
        let result = match hr {
            0 => Some(Signature::Valid(signer_name(&data).unwrap_or_else(|| "発行元不明".into()))),
            TRUST_E_NOSIGNATURE | TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN => Some(Signature::Unsigned),
            CRYPT_E_FILE_ERROR => None,
            TRUST_E_BAD_DIGEST => Some(Signature::Invalid("署名のあとで中身が変えられています".into())),
            TRUST_E_EXPLICIT_DISTRUST => Some(Signature::Invalid("信頼しないと設定された発行元".into())),
            CERT_E_UNTRUSTEDROOT | CERT_E_CHAINING => Some(Signature::Invalid("信頼されていない発行元".into())),
            CERT_E_EXPIRED => Some(Signature::Invalid("証明書の期限切れ".into())),
            other => Some(Signature::Invalid(format!("0x{:08X}", other as u32))),
        };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        unsafe {
            WinVerifyTrust(HWND(-1isize as _), &mut action, &mut data as *mut _ as *mut _);
        }
        result
    }

    /// 検証した署名の、署名者の名前
    fn signer_name(data: &WINTRUST_DATA) -> Option<String> {
        unsafe {
            let prov = WTHelperProvDataFromStateData(HANDLE(data.hWVTStateData.0));
            if prov.is_null() {
                return None;
            }
            let signer = WTHelperGetProvSignerFromChain(prov, 0, false, 0);
            if signer.is_null() || (*signer).pasCertChain.is_null() || (*signer).csCertChain == 0 {
                return None;
            }
            let cert = (*(*signer).pasCertChain).pCert;
            if cert.is_null() {
                return None;
            }
            let mut buf = [0u16; 256];
            let n = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buf));
            let s = String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]).trim().to_string();
            (!s.is_empty()).then_some(s)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn signature(_: &std::path::Path) -> Option<super::Signature> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_identifier_keeps_only_hosts() {
        let s = "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://www.e-tax.nta.go.jp/download/index.html?user=taro\r\nHostUrl=https://user:pw@dl.example.com:8443/files/a.pdf?token=secret\r\n";
        let o = parse_zone(s);
        assert!(o.internet);
        assert_eq!(o.host, "dl.example.com");
        assert_eq!(o.referrer, "www.e-tax.nta.go.jp");
        assert_eq!(o.label(), "dl.example.com（リンク元 www.e-tax.nta.go.jp）");
        // ファイルやデータの URL はホストとみなさない
        assert_eq!(parse_zone("ZoneId=3\nHostUrl=about:internet\n").label(), "インターネット");
        assert_eq!(parse_zone("ZoneId=0\n"), Origin::default());
    }

    #[cfg(windows)]
    #[test]
    fn windows_binaries_are_signed() {
        // Windows に入っている署名つきのファイル（カタログ署名のものもあるので、署名なし扱いでも失敗にしない）
        let p = Path::new(r"C:\Windows\System32\OffFilt.dll");
        if p.exists() {
            let s = signature(p);
            assert!(s.is_some());
        }
        // 署名のないファイル
        let dir = std::env::temp_dir().join(format!("autoname-sig-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("plain.txt");
        std::fs::write(&f, "hello").unwrap();
        assert_eq!(signature(&f), Some(Signature::Unsigned));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 実ファイルで確かめる: AUTONAME_TEST_FILES 以下の .exe/.msi/.dll の署名とダウンロード元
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
                    continue;
                }
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                let sig = if matches!(ext.as_str(), "exe" | "msi" | "dll") { signature(&p).map(|s| s.label()) } else { None };
                println!("{:<60} 元: {:<40} 署名: {:?}", p.file_name().unwrap().to_string_lossy(), origin(&p).map(|o| o.label()).unwrap_or_default(), sig);
            }
        }
    }
}
