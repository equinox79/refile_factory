//! Claude API キーの取得と保管。
//! 取得順: 環境変数 ANTHROPIC_API_KEY → Windows 資格情報マネージャー。
//! キーを設定ファイルやログに書き出さない。

use anyhow::{Context, Result};

const SERVICE: &str = "autoname";
const ACCOUNT: &str = "anthropic-api-key";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeySource {
    Env,
    Stored,
}

fn entry() -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, ACCOUNT).context("資格情報マネージャーを開けません")
}

/// キーとその取得元。未設定なら None
pub fn api_key() -> Option<(String, KeySource)> {
    if let Ok(k) = std::env::var("ANTHROPIC_API_KEY") {
        let k = k.trim().to_string();
        if !k.is_empty() {
            return Some((k, KeySource::Env));
        }
    }
    let k = entry().ok()?.get_password().ok()?;
    let k = k.trim().to_string();
    (!k.is_empty()).then_some((k, KeySource::Stored))
}

pub fn save_key(key: &str) -> Result<()> {
    entry()?.set_password(key.trim()).context("キーを保存できませんでした")
}

pub fn delete_key() -> Result<()> {
    entry()?.delete_credential().context("保存済みのキーを削除できませんでした")
}

pub fn describe() -> &'static str {
    match api_key() {
        Some((_, KeySource::Env)) => "環境変数 ANTHROPIC_API_KEY から取得",
        Some((_, KeySource::Stored)) => "保存済み（Windows 資格情報マネージャー）",
        None => "未設定",
    }
}
