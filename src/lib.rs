//! autoname: 文書内容からファイル名を提案する。CLI と GUI の共通ロジック。

pub mod archive;
pub mod bundle;
pub mod dupes;
pub mod emptydirs;
pub mod examples;
pub mod exif;
pub mod extract;
pub mod filetype;
pub mod fulltext;
pub mod history;
pub mod ifilter;
pub mod imageprep;
pub mod installer;
pub mod llm;
pub mod media;
pub mod naming;
pub mod ocr;
pub mod office;
pub mod origin;
pub mod plan;
pub mod preview;
pub mod rules;
/// APIキーの保管（開発用の Claude バックエンドだけが使う）
#[cfg(feature = "dev")]
pub mod secrets;
pub mod shell;
pub mod sort;
pub mod suggest;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DEV_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// 開発版として動かす（repo はリポジトリの場所）。本番のデータや実際のフォルダに触れないよう、
/// 設定・履歴などは autoname-dev に分け、監視は testdata/real、振り分け先は testdata/sorted にする
pub fn set_dev_root(repo: PathBuf) {
    let _ = DEV_ROOT.set(repo);
}

/// 開発版ならリポジトリの場所
pub fn dev_root() -> Option<&'static Path> {
    DEV_ROOT.get().map(PathBuf::as_path)
}

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// 設定・履歴・ルールなどの保存先（%LOCALAPPDATA%\autoname。開発版は autoname-dev）
pub fn data_dir() -> PathBuf {
    local_app_data().join(if dev_root().is_some() { "autoname-dev" } else { "autoname" })
}

/// 本番のデータ置き場。モデルのような大きなファイルは開発版もここを共有する
pub fn shared_data_dir() -> PathBuf {
    local_app_data().join("autoname")
}
