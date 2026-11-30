use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::extract;
use crate::llm::Namer;
use crate::naming::{self, Confidence, DateStyle, Fields};
use crate::rules::{self, MatchInput, RuleSet};
use crate::sort;

/// 改名（＋振り分け）の提案。詳細ペインに出す根拠も持つ
#[derive(Clone, Debug)]
pub struct Proposal {
    /// 拡張子なしの新しい名前（手直しできる）
    pub stem: String,
    /// 提案どおりに適用したときの行き先（フォルダ＋名前）
    pub dst: PathBuf,
    /// 同名があったので連番を付けたか
    pub numbered: bool,
    /// どの経路で読んだか（テキスト / OCR / 画像モデル）
    pub via: &'static str,
    /// 本文の冒頭（学習用）
    pub snippet: String,
    /// 確度 0–100 と区分
    pub score: u8,
    pub level: Confidence,
    /// 確度を下げた理由
    pub reasons: Vec<String>,
    /// 読み取った項目
    pub fields: Fields,
    /// 振り分け先（None なら移動しない）と理由・候補
    pub dest: Option<PathBuf>,
    pub dest_reason: String,
    pub rule_id: Option<String>,
    pub candidates: Vec<PathBuf>,
    /// 中身と違う拡張子を直すときの新しい拡張子（None なら元のまま）
    pub ext: Option<String>,
    /// モデルの推測ではなく、確かめた情報（ダウンロード元・署名・中身の形式）
    pub facts: Vec<(&'static str, String)>,
}

impl Proposal {
    /// 別フォルダへ移すか
    pub fn moved(&self) -> bool {
        self.dest.is_some()
    }

    /// 一覧の「読み取り内容」欄（例: 請求書のようです：田中商事・54,000円）
    pub fn read_summary(&self) -> String {
        let f = &self.fields;
        let mut s = if f.doc_type.is_empty() { f.summary.clone() } else { format!("{}のようです", f.doc_type) };
        let extra: Vec<&str> = [f.org.as_str(), f.amount.as_str()].into_iter().filter(|x| !x.is_empty()).collect();
        if !extra.is_empty() {
            s.push('：');
            s.push_str(&extra.join("・"));
        }
        s
    }

    /// 詳細ペインの「読み取った内容」（取れた項目だけ）
    pub fn extracted(&self) -> Vec<(&'static str, String)> {
        let f = &self.fields;
        let date = naming::format_date(&naming::normalize_date(&f.date), DateStyle::Hyphen);
        [("日付", date), ("発行元", f.org.clone()), ("種別", f.doc_type.clone()), ("金額", f.amount.clone()), ("場所", f.place.clone()), ("内容", f.summary.clone())]
            .into_iter()
            .chain(self.facts.iter().cloned())
            .filter(|(_, v)| !v.is_empty())
            .collect()
    }
}

pub enum Status {
    /// 改名（＋振り分け）の提案
    Rename(Box<Proposal>),
    /// 読めない・確度が低いので、推測で命名せず元の名前のまま残す（理由, 読み取れた要約）
    Hold { reason: String, summary: String },
    /// 提案が現在の名前・場所と同じ
    Same,
    /// 判定の対象外（未対応の形式、隠しファイル、サイズ超過、規則どおりの名前など）
    Skipped(String),
    Failed(String),
}

/// 解析の設定
pub struct PlanOpts<'a> {
    pub max_chars: usize,
    /// 命名テンプレート
    pub template: &'a str,
    pub date_style: DateStyle,
    /// 整理ルール（None なら振り分けしない＝同じフォルダで改名のみ）
    pub rules: Option<&'a RuleSet>,
    /// 移動先フォルダが無ければ作る
    pub auto_create: bool,
    /// すでに「日付_…」の規則どおりの名前なら提案しない
    pub skip_conforming: bool,
    /// これより大きいファイルは対象外（バイト）
    pub max_bytes: Option<u64>,
}

impl Default for PlanOpts<'_> {
    fn default() -> Self {
        Self {
            max_chars: 600,
            template: naming::DEFAULT_TEMPLATE,
            date_style: DateStyle::Hyphen,
            rules: None,
            auto_create: true,
            skip_conforming: true,
            max_bytes: Some(200 * 1024 * 1024),
        }
    }
}

/// 隠し・システム・クラウド上にだけあるファイルなど、触らないもの。理由を返す
pub fn excluded(src: &Path, max_bytes: Option<u64>) -> Option<String> {
    let name = src.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.starts_with('.') || name.eq_ignore_ascii_case("thumbs.db") || name.eq_ignore_ascii_case("desktop.ini") || name.starts_with("~$") {
        return Some("隠し・システムファイル".into());
    }
    let meta = fs::metadata(src).ok()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let a = meta.file_attributes();
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        const OFFLINE: u32 = 0x1000;
        const RECALL_ON_OPEN: u32 = 0x40000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x400000;
        if a & (HIDDEN | SYSTEM) != 0 {
            return Some("隠し・システムファイル".into());
        }
        // OneDrive 等の「オンライン専用」ファイルは読むとダウンロードが走るので触らない
        if a & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0 {
            return Some("クラウド上にだけあるファイル（端末に保存されていない）".into());
        }
    }
    if let Some(max) = max_bytes.filter(|_| !extract::reads_metadata_only(src)) {
        if meta.len() > max {
            return Some(format!("サイズ上限（{} MB）を超えている", max / 1024 / 1024));
        }
    }
    None
}

/// 1ファイルを解析して名前案を作る。詳細ログは log に渡す（-v / GUIログ用）
pub fn plan_one(
    src: &Path,
    namer: &mut dyn Namer,
    opts: &PlanOpts,
    taken: &mut HashSet<String>,
    log: &mut dyn FnMut(String),
) -> Status {
    let (max_chars, template) = (opts.max_chars, opts.template);
    macro_rules! vlog {
        ($($a:tt)*) => { log(format!($($a)*)) };
    }

    if let Some(st) = plan_installer(src, opts, taken, log) {
        return st;
    }
    if let Some(why) = excluded(src, opts.max_bytes) {
        vlog!("対象外  : {}", why);
        return Status::Skipped(why);
    }
    let mut facts: Vec<(&'static str, String)> = Vec::new();
    // ダウンロード元（Windows の記録）。モデルと整理ルールの手がかりにする
    let origin = crate::origin::origin(src).map(|o| o.label()).filter(|s| !s.is_empty());
    if let Some(o) = &origin {
        vlog!("出どころ: {}", o);
        facts.push(("ダウンロード元", o.clone()));
    }
    // 形式を中身で確かめる（拡張子だけを信じない）
    let declared = src.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let kind = crate::filetype::identify(src);
    let mut fix_ext: Option<&'static str> = None;
    if let Some(k) = &kind {
        vlog!("形式    : 中身は {}（{}）{}", k.label_ja(), k.label, if k.matches { "" } else { " ※拡張子と違う" });
        if !k.matches {
            facts.push(("中身の形式", k.label_ja()));
            if let Some(r) = k.readable_as.filter(|_| crate::filetype::may_fix_ext(&declared)) {
                vlog!("形式    : 拡張子 .{} ではなく、中身どおり .{} として読み、拡張子も直します", declared, r);
                fix_ext = Some(r);
            }
        }
    }
    if fix_ext.is_none() && !extract::is_supported(src) {
        vlog!("形式    : 未対応のため読み取らない");
        let what = kind.as_ref().filter(|k| !crate::filetype::is_vague(k)).map(|k| format!("（中身は {}）", k.label_ja())).unwrap_or_default();
        return Status::Hold { reason: format!("この形式の中身は読み取れません{}", what), summary: String::new() };
    }
    // xxx.tar.gz などは「.tar.gz」までを拡張子として扱う（.gz だけにすると .tar が落ちる）
    let double_ext = double_ext(src);
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let stem = if double_ext.is_some() { stem.strip_suffix(".tar").or_else(|| stem.strip_suffix(".TAR")).unwrap_or(stem) } else { stem };
    if opts.skip_conforming && fix_ext.is_none() && naming::is_conforming_name(stem) {
        vlog!("対象外  : すでに規則どおりの名前");
        return Status::Skipped("すでに規則どおりの名前".into());
    }
    // 拡張子を直すものは、正しい拡張子の写しを一時フォルダに作って読む（読み取りはどれも拡張子で形式を決めるため）
    let tmp = match fix_ext {
        Some(e) => match TempCopy::new(src, e) {
            Ok(t) => Some(t),
            Err(e) => return Status::Failed(format!("一時ファイルを作れません: {:#}", e)),
        },
        None => None,
    };
    let read_path: &Path = tmp.as_ref().map_or(src, |t| t.path.as_path());
    let t = std::time::Instant::now();
    let ex = match extract::extract_text(read_path, namer.vision_model().is_some()) {
        Ok(t) => t,
        Err(e) => return Status::Failed(format!("{:#}", e)),
    };
    let text = ex.text;
    let images = ex.images;
    vlog!(
        "抽出    : {} 文字 ({:.2} 秒){}",
        text.chars().count(),
        t.elapsed().as_secs_f64(),
        if ex.ocr { " ※テキスト層なし → Windows OCR を使用" } else { "" }
    );
    let meta_hint = ex.meta.as_ref().map(|m| m.hint()).unwrap_or_default();
    if !meta_hint.is_empty() {
        vlog!("撮影情報: {}", meta_hint);
        if let Some((la, lo)) = ex.meta.as_ref().and_then(|m| m.gps) {
            vlog!("GPS     : {:.5}, {:.5}（地名は内蔵データでオフライン推定。外部送信なし）", la, lo);
        }
    }
    if text.is_empty() && images.is_empty() && meta_hint.is_empty() {
        return Status::Hold { reason: "内容を読み取れません（OCRでも文字を検出できず）".into(), summary: String::new() };
    }
    // ZIP は一覧・写真の情報・中身の見本を合わせて判断するので、長めに渡す
    let is_zip = crate::archive::is_archive(read_path);
    let limit = if is_zip { max_chars.max(crate::archive::MODEL_CHARS) } else { max_chars };
    let snippet: String = text.chars().take(limit).collect();
    vlog!("入力    : 本文 {} 文字をモデルへ / 本文冒頭「{}」", snippet.chars().count(), snippet.chars().take(60).collect::<String>());

    // ダウンロード元はモデルにも伝える（例: e-tax の書類 → 税金）
    let model_text = match &origin {
        Some(o) => format!("（ダウンロード元: {}）\n{}", o, snippet),
        None => snippet.clone(),
    };
    let (sug, via) = match ask(namer, stem, &model_text, &images, &meta_hint, ex.ocr, "", log) {
        Ok(x) => x,
        Err(st) => return st,
    };
    // JSON なら各要素に分解、そうでなければ全体を題名として扱う
    let mut fields = naming::parse_fields(&sug.text);
    // ローカルモデルが中国語(簡体字)で答えたら、日本語で出し直させる（1回だけ）
    if [&fields.title, &fields.doc_type, &fields.org, &fields.place].iter().any(|s| naming::has_simplified_chinese(s)) {
        vlog!("再試行  : 中国語(簡体字)が混ざっていたので、日本語で出し直させます");
        let note = "【注意】前回の出力に中国語(簡体字)が混ざっていました。中国語は使わず、日本語（日本の漢字・ひらがな・カタカナ）か英語で出力してください。";
        if let Ok((s2, _)) = ask(namer, stem, &model_text, &images, &meta_hint, ex.ocr, note, log) {
            let f2 = naming::parse_fields(&s2.text);
            if [&f2.title, &f2.doc_type, &f2.org, &f2.place].iter().any(|s| naming::has_simplified_chinese(s)) {
                vlog!("再試行  : まだ中国語が混ざっています（確信度「低」で改名しません）");
            } else {
                fields = f2;
            }
        }
    }
    tidy_fields(&mut fields, src, ex.meta.as_ref(), opts, log);
    let mut a = naming::assess(&fields, text.chars().count(), ex.ocr, via == "画像モデル", !meta_hint.is_empty());
    let mut via = via;

    // 予備の読み方: 画像・スキャンPDFが読み取れなかったら、絵や文字のある範囲を切り抜いて拡大し、もう一度読む
    // （余白の多いポスター・チラシ、手書き、小さな文字に効く）
    let scanned = ex.ocr && (extract::is_image(read_path) || read_path.extension().map_or(false, |e| e.eq_ignore_ascii_case("pdf")));
    if a.hold.is_some() && scanned {
        if let Some(big) = crate::imageprep::enhanced_from_file(read_path) {
            vlog!("再試行  : 読み取れなかったので、絵や文字のある範囲を切り抜いて拡大し、読み直します（{} KB）", big.len() / 1024);
            let ocr2 = crate::ocr::ocr_bytes(&big).map(|t| crate::ocr::tidy_cjk_spaces(&t)).unwrap_or_default();
            let ocr2: String = ocr2.split_whitespace().collect::<Vec<_>>().join(" ");
            vlog!("抽出(2) : {} 文字（拡大した画像を OCR）", ocr2.chars().count());
            let snippet2: String = ocr2.chars().take(limit).collect();
            let imgs: Vec<Vec<u8>> = if namer.vision_model().is_some() { vec![big] } else { Vec::new() };
            let note = "【注意】1回目は内容を読み取れませんでした。今回は絵や文字のある範囲を切り抜いて拡大した画像です。\
                        手書きの文字・飾り文字・イラストも読み取り、何のポスター・チラシ・メモ・資料かを判断してください。";
            if !snippet2.is_empty() || !imgs.is_empty() {
                if let Ok((s2, via2)) = ask(namer, stem, &snippet2, &imgs, &meta_hint, true, note, log) {
                    let mut f2 = naming::parse_fields(&s2.text);
                    tidy_fields(&mut f2, src, ex.meta.as_ref(), opts, log);
                    let a2 = naming::assess(&f2, ocr2.chars().count().max(text.chars().count()), true, via2 == "画像モデル", !meta_hint.is_empty());
                    match &a2.hold {
                        None => {
                            vlog!("再試行  : 切り抜き・拡大で読み取れました");
                            fields = f2;
                            a = a2;
                            via = if via2 == "画像モデル" { "画像モデル（拡大）" } else { "OCR（拡大）" };
                        }
                        Some(why) => vlog!("再試行  : それでも読み取れませんでした（{}）", why),
                    }
                }
            }
        }
    }

    // ZIP は一覧と一部の中身だけで判断しているので、自動ではチェックしない（確かめてから適用）
    if is_zip && a.hold.is_none() && a.score >= 70 {
        a.score = 69;
        a.level = Confidence::from_score(69);
        a.reasons.push("圧縮ファイルは中身の一部だけを見て判断".into());
    }
    // 拡張子を直すものは、確かめてから適用してもらう（自動ではチェックしない）
    if let Some(e) = fix_ext {
        a.reasons.push(format!("拡張子を .{} に直す（中身は {}）", e, kind.as_ref().map(|k| k.label_ja()).unwrap_or_default()));
        if a.hold.is_none() && a.score >= 70 {
            a.score = 69;
            a.level = Confidence::from_score(69);
        }
    }
    vlog!(
        "確度    : {}%（{}）{}",
        a.score,
        a.level.label(),
        if a.reasons.is_empty() { String::new() } else { format!(" 理由: {}", a.reasons.join(" / ")) }
    );
    if let Some(why) = a.hold {
        vlog!("保持    : {}（推測で命名せず元の名前のまま残す）", why);
        return Status::Hold { reason: why, summary: fields.summary };
    }
    let rendered = naming::render(template, &fields, stem, opts.date_style);
    vlog!("テンプレート: {} → {:?}", template, rendered);
    let Some(new_stem) = naming::sanitize(&rendered) else {
        return Status::Failed("有効な名前を生成できませんでした".into());
    };
    vlog!("整形後  : {:?}", new_stem);

    // 振り分け先: 整理ルールを上から判定。合わなければ移動しない
    let decision = match opts.rules {
        Some(rs) => {
            let file_name = src.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // ダウンロード元もキーワードの対象にする（例: キーワード「e-tax」）
            let rule_text = match &origin {
                Some(o) => format!("{} {}", snippet, o),
                None => snippet.clone(),
            };
            let m = MatchInput { fields: &fields, text: &rule_text, file_name, is_image: extract::is_image(read_path) };
            let d = rs.decide(&m, opts.auto_create);
            vlog!(
                "振り分け: {} — {}",
                d.dest.as_deref().map(rules::dest_label).unwrap_or_else(|| "移動しない".into()),
                d.reason
            );
            d
        }
        None => rules::Decision { reason: "振り分けはOFF（改名のみ）".into(), ..Default::default() },
    };
    // 既にその振り分け先にあるなら移動しない
    let src_dir = src.parent().map(Path::to_path_buf).unwrap_or_default();
    let dest = decision.dest.filter(|d| !same_path(d, &src_dir));
    let dir = dest.clone().unwrap_or_else(|| src_dir.clone());
    let out_ext: Option<String> = fix_ext.map(str::to_string).or(double_ext);
    let (dst, numbered) = naming::unique_target_ext(&dir, src, &new_stem, out_ext.as_deref(), taken);
    if numbered {
        vlog!("衝突    : 同名があるため連番を付与");
    }
    if dst == src {
        return Status::Same;
    }
    let file_name = dst.file_name().and_then(|s| s.to_str()).unwrap_or(&new_stem);
    let stem = match &out_ext {
        Some(e) => file_name.strip_suffix(&format!(".{}", e)).unwrap_or(file_name).to_string(),
        None => dst.file_stem().and_then(|s| s.to_str()).unwrap_or(&new_stem).to_string(),
    };
    Status::Rename(Box::new(Proposal {
        stem,
        dst,
        numbered,
        via,
        snippet: snippet.chars().take(160).collect(),
        score: a.score,
        level: a.level,
        reasons: a.reasons,
        fields,
        dest,
        dest_reason: decision.reason,
        rule_id: decision.rule_id,
        candidates: decision.candidates,
        ext: out_ext,
        facts,
    }))
}

/// 2段の拡張子（tar.gz / tar.bz2 / tar.xz）。元の大文字・小文字のまま
pub fn double_ext(p: &Path) -> Option<String> {
    let name = p.file_name()?.to_str()?;
    let lower = name.to_lowercase();
    ["tar.gz", "tar.bz2", "tar.xz", "tar.zst"]
        .iter()
        .find(|e| lower.ends_with(&format!(".{}", e)) && lower.len() > e.len() + 1)
        .map(|e| name[name.len() - e.len()..].to_string())
}

/// 拡張子を付け替えた一時的な写し。使い終わったら消す
struct TempCopy {
    path: PathBuf,
}

impl TempCopy {
    fn new(src: &Path, ext: &str) -> std::io::Result<Self> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join("autoname-read");
        fs::create_dir_all(&dir)?;
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{}-{}.{}", std::process::id(), n, ext));
        fs::copy(src, &path)?;
        Ok(Self { path })
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// インストーラー（.exe / .msi など）の扱い。モデルは使わず、名前は変えずに整理ルールの行き先へまとめる。
/// インストーラーかもしれない形式でなければ None（ふつうの解析へ）。
/// .exe でもインストーラーでなければ、中身は読まずに元の場所・名前のまま残す
pub fn plan_installer(src: &Path, opts: &PlanOpts, taken: &mut HashSet<String>, log: &mut dyn FnMut(String)) -> Option<Status> {
    if !crate::installer::is_candidate(src) {
        return None;
    }
    // サイズの上限は見ない（大きなインストーラーも先頭だけを読む）
    if let Some(why) = excluded(src, None) {
        log(format!("対象外  : {}", why));
        return Some(Status::Skipped(why));
    }
    use crate::origin::Signature;
    let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    // 署名（.exe / .msi）とダウンロード元。どちらも手元の記録だけで確かめる
    let sig = if matches!(ext.as_str(), "exe" | "msi") { crate::origin::signature(src) } else { None };
    let origin = crate::origin::origin(src).map(|o| o.label()).filter(|s| !s.is_empty());
    if let Some(s) = &sig {
        log(format!("署名    : {}", s.label()));
    }
    if let Some(o) = &origin {
        log(format!("出どころ: {}", o));
    }
    let mut facts: Vec<(&'static str, String)> = Vec::new();
    if let Some(s) = &sig {
        facts.push(("署名", s.label()));
    }
    if let Some(o) = &origin {
        facts.push(("ダウンロード元", o.clone()));
    }
    // 署名が壊れている・信頼できないものは動かさない（改ざんのおそれ）
    if let Some(Signature::Invalid(why)) = &sig {
        return Some(Status::Hold {
            reason: format!("署名が正しくありません（{}）。念のため移動しません", why),
            summary: facts.iter().map(|(k, v)| format!("{}: {}", k, v)).collect::<Vec<_>>().join(" / "),
        });
    }
    let Some(mut info) = crate::installer::detect(src) else {
        log("形式    : 実行ファイル（インストーラーではない）。中身は読み取りません".into());
        return Some(Status::Hold {
            reason: "インストーラーではない実行ファイルです".into(),
            summary: facts.iter().map(|(k, v)| format!("{}: {}", k, v)).collect::<Vec<_>>().join(" / "),
        });
    };
    // 署名した会社は偽れないので、ファイルに書かれた会社名より優先する
    if let Some(Signature::Valid(who)) = &sig {
        info.company = who.clone();
    }
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let summary = info.summary(&stem);
    log(format!("インストーラー: {}（{}）", summary, info.why));
    let fields = Fields {
        title: if info.product.is_empty() { stem.clone() } else { info.product.clone() },
        doc_type: crate::installer::TYPE.into(),
        org: info.company.clone(),
        summary: summary.clone(),
        ..Default::default()
    };
    let file_name = src.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let decision = match opts.rules {
        Some(rs) => rs.decide(&MatchInput { fields: &fields, text: "", file_name, is_image: false }, opts.auto_create),
        None => rules::Decision::default(),
    };
    let src_dir = src.parent().map(Path::to_path_buf).unwrap_or_default();
    let Some(dest) = decision.dest.filter(|d| !same_path(d, &src_dir)) else {
        // すでにまとめ先にある／ルールが無効: そのまま
        log(format!("振り分け: 移動しない — {}", decision.reason));
        return Some(if decision.rule_id.is_some() { Status::Same } else { Status::Skipped(format!("インストーラー（{}）", decision.reason)) });
    };
    log(format!("振り分け: {} — {}", rules::dest_label(&dest), decision.reason));
    // 名前は変えない（移動先に同名があるときだけ連番）
    let (dst, numbered) = naming::unique_target_in(&dest, src, &stem, taken);
    let stem = dst.file_stem().and_then(|s| s.to_str()).unwrap_or(&stem).to_string();
    // 署名のない .exe / .msi は発行元を確かめられないので、確度を少し下げて知らせる
    let (score, reasons) = match &sig {
        Some(Signature::Unsigned) => (80, vec!["署名なし（発行元を確かめられません）".to_string()]),
        _ => (95, Vec::new()),
    };
    Some(Status::Rename(Box::new(Proposal {
        stem,
        dst,
        numbered,
        via: "インストーラー情報",
        snippet: summary,
        score,
        level: Confidence::from_score(score),
        reasons,
        fields,
        dest: Some(dest),
        dest_reason: decision.reason,
        rule_id: decision.rule_id,
        candidates: decision.candidates,
        ext: None,
        facts,
    })))
}

/// モデルの答えを整える（拡張子の除去・撮影日の優先・種別を候補に寄せる・動画/音声の種別）
fn tidy_fields(fields: &mut Fields, src: &Path, meta: Option<&crate::exif::PhotoMeta>, opts: &PlanOpts, log: &mut dyn FnMut(String)) {
    // 末尾の拡張子は捨てる（モデルが ".pdf" 等を付けた場合）。「No.4」「Ver.2」のような途中の点は残す
    fields.title = strip_ext_suffix(fields.title.trim()).to_string();
    // 「要綱(1)」のようなコピーの番号は題名に要らない
    fields.title = naming::strip_copy_suffix(&fields.title);
    // 発行元の種類「官公庁・自治体」は、名前が役所らしくなければ採らない（管理組合・協会・連盟などを行政に送らない）
    let kind = naming::check_org_kind(&fields.org, &fields.org_kind);
    if kind != fields.org_kind {
        log(format!("発行元種: {:?} → {:?}（{:?} は役所の名前ではない）", fields.org_kind, kind, fields.org));
        fields.org_kind = kind;
    }
    // 発行元を別に付ける命名なら、題名の頭の発行元は重ねない（例: 東京テアトル株式会社_東京テアトル住宅変更図）
    if opts.template.contains("{org}") {
        let t = naming::strip_org_prefix(&fields.title, &fields.org);
        if t != fields.title {
            log(format!("題名    : {:?} → {:?}（発行元と重なる部分を除いた）", fields.title, t));
            fields.title = t;
        }
    }
    // 「インストーラー」は実行ファイルだけの種別（インストール手順書などをまとめ先へ送らない）
    if fields.doc_type.trim() == crate::installer::TYPE {
        fields.doc_type = "マニュアル".into();
    }
    // 写真の撮影日(EXIF)は確実なので、モデルの推測より優先する
    if let Some(d) = meta.and_then(|m| m.date.as_deref()) {
        let d = naming::normalize_date(d);
        if !d.is_empty() {
            fields.date = d;
        }
    }
    // 種別は候補（既定 + 整理ルールの種別）に寄せる。言い換えをそろえてルールに当てやすくする
    if let Some(rs) = opts.rules {
        if fields.doc_type.trim().is_empty() {
            if let Some(t) = naming::type_from_title(&fields.title, &rs.type_choices()) {
                log(format!("種別    : 空 → {:?}（題名から推定）", t));
                fields.doc_type = t;
            }
        }
        let t = naming::coerce_type(&fields.doc_type, &rs.type_choices(), true);
        if t != fields.doc_type {
            log(format!("種別    : {:?} → {:?}（候補に寄せた）", fields.doc_type, t));
            fields.doc_type = t;
        }
    }
    // 動画・音声を「写真」とされることがあるので直す
    let media_type = if crate::media::is_video(src) {
        Some("動画")
    } else if crate::media::is_audio(src) {
        Some("録音")
    } else {
        None
    };
    if let Some(t) = media_type {
        if matches!(fields.doc_type.trim(), "" | "写真" | "画像" | "スクリーンショット" | "その他") && !(t == "録音" && fields.doc_type == "音楽") {
            log(format!("種別    : {:?} → {:?}（{}ファイル）", fields.doc_type, t, if t == "動画" { "動画" } else { "音声" }));
            fields.doc_type = t.into();
        }
    }
    log(format!(
        "要素    : title={:?} type={:?} date={:?} org={:?}({}) amount={:?} place={:?} confidence={:?}",
        fields.title, fields.doc_type, fields.date, fields.org, fields.org_kind, fields.amount, fields.place, fields.confidence
    ));
    log(format!("要約    : {}", fields.summary));
}

/// 末尾が拡張子（"." + 英字で始まる2〜5文字の英数字）なら取り除く
fn strip_ext_suffix(s: &str) -> &str {
    if let Some((head, ext)) = s.rsplit_once('.') {
        let looks_ext = (2..=5).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
            && ext.starts_with(|c: char| c.is_ascii_alphabetic());
        if looks_ext && !head.trim().is_empty() {
            return head.trim_end();
        }
    }
    s
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase().trim_end_matches('\\') == b.to_string_lossy().to_lowercase().trim_end_matches('\\')
}

/// モデルに名前案を聞く。OCRを使った（=画像として読む必要がある）ファイルは、画像対応モデルに実物を見せる。
/// note: 追加の指示（再試行のときの注意書き。普段は空）。戻り値: (提案, どの経路で読んだか)
#[allow(clippy::too_many_arguments)]
fn ask(
    namer: &mut dyn Namer,
    stem: &str,
    snippet: &str,
    images: &[Vec<u8>],
    meta_hint: &str,
    ocr: bool,
    note: &str,
    log: &mut dyn FnMut(String),
) -> Result<(crate::llm::Suggestion, &'static str), Status> {
    let with_note = |s: &str| if note.is_empty() { s.to_string() } else { format!("{}\n{}", note, s) };
    let mut out = None;
    if !images.is_empty() && namer.vision_model().is_some() {
        log(format!(
            "画像    : {} 枚 ({} KB) を画像対応モデル {} に送信",
            images.len(),
            images.iter().map(Vec::len).sum::<usize>() / 1024,
            namer.vision_model().unwrap_or("")
        ));
        match namer.suggest_image(stem, &with_note(snippet), images, meta_hint) {
            Ok(r) => out = Some((r, "画像モデル")),
            Err(e) => log(format!("画像モデル失敗 → OCRテキストで代替: {:#}", e)),
        }
    }
    let (sug, via) = match out {
        Some(x) => x,
        None => {
            // 画像モデルを使わない/失敗した場合は、撮影情報をテキストの先頭に添える
            let content = match (snippet.is_empty(), meta_hint.is_empty()) {
                (true, true) => return Err(Status::Failed("画像モデルが失敗し、OCRテキストもありません".into())),
                (false, true) => snippet.to_string(),
                (true, false) => meta_hint.to_string(),
                (false, false) => format!("{}\n{}", meta_hint, snippet),
            };
            match namer.suggest(stem, &with_note(&content)) {
                Ok(r) => (r, if ocr { "OCR" } else { "テキスト" }),
                Err(e) => return Err(Status::Failed(format!("{:#}", e))),
            }
        }
    };
    for s in &sug.stats {
        log(s.clone());
    }
    log(format!("モデル出力: {:?}", sug.text));
    Ok((sug, via))
}

/// 処理する順番（元の並びの添字）。画像は画像対応モデルを使うので最後にまとめる。
/// VRAM が小さいと文章用と画像用のモデルを同時に載せられず、交互に処理すると毎回読み込み直しになるため
pub fn processing_order(files: &[PathBuf]) -> Vec<usize> {
    let rank = |p: &PathBuf| {
        let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        match e.as_str() {
            _ if extract::is_image(p) => 2,
            _ if crate::media::is_video(p) => 2, // 1コマを画像対応モデルに見せる
            "svg" => 2, // 絵にして画像対応モデルに見せる
            "pdf" => 1, // スキャンPDF なら画像モデルを使う
            _ if crate::archive::is_archive(p) => 1, // 写真入りの圧縮ファイルも
            _ => 0,
        }
    };
    let mut idx: Vec<usize> = (0..files.len()).collect();
    idx.sort_by_key(|&i| rank(&files[i]));
    idx
}

/// 引数（ファイル / ディレクトリ / ワイルドカード）から対象ファイルを集める
pub fn collect_files(args: &[String]) -> Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    for arg in args {
        let p = Path::new(arg);
        if arg.contains(['*', '?', '[']) {
            for entry in glob::glob(arg)? {
                let path = entry?;
                if path.is_file() {
                    out.push(path);
                }
            }
        } else if p.is_dir() {
            let mut v: Vec<PathBuf> = fs::read_dir(p)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file())
                .collect();
            v.sort();
            out.extend(v);
        } else if p.is_file() {
            out.push(p.to_path_buf());
        } else {
            bail!("見つかりません: {}", arg);
        }
    }
    let mut seen = HashSet::new();
    out.retain(|p| seen.insert(p.to_string_lossy().to_lowercase()));
    Ok(out)
}

/// 実行する1件: 元パス / 移動先フォルダ（移動しないなら元のフォルダ）/ 新しい名前(拡張子なし)
pub struct Planned {
    pub src: PathBuf,
    pub dir: PathBuf,
    pub stem: String,
    /// 振り分けに使った整理ルール（履歴の集計用）
    pub rule: Option<String>,
    /// 拡張子を直すときの新しい拡張子（None なら元のまま）
    pub ext: Option<String>,
}

#[derive(Default)]
pub struct Applied {
    /// 成功したもの（元・新・作ったフォルダ）
    pub done: Vec<crate::history::DoneItem>,
    pub errors: Vec<String>,
}

/// リネーム・移動を実行する。名前は直前に再確認し、既存ファイルは上書きしない（同名は連番）
pub fn apply_plan(items: &[Planned]) -> Applied {
    let mut taken = HashSet::new();
    let mut out = Applied::default();
    for it in items {
        let Some(clean) = naming::sanitize(&it.stem) else {
            out.errors.push(format!("{}: 無効な名前です", it.src.display()));
            continue;
        };
        let (dst, _) = naming::unique_target_ext(&it.dir, &it.src, &clean, it.ext.as_deref(), &mut taken);
        if dst == it.src {
            continue;
        }
        match sort::move_file(&it.src, &dst) {
            Ok(dirs) => out.done.push(crate::history::DoneItem { old: it.src.clone(), new: dst, dirs, rule: it.rule.clone() }),
            Err(e) => out.errors.push(format!("{}: {}", it.src.display(), e)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_keeps_inner_dots() {
        assert_eq!(strip_ext_suffix("管理組合広報No.4"), "管理組合広報No.4");
        assert_eq!(strip_ext_suffix("見積書.pdf"), "見積書");
        assert_eq!(strip_ext_suffix("議事録 Ver.2"), "議事録 Ver.2");
        assert_eq!(strip_ext_suffix("報告書.docx"), "報告書");
        assert_eq!(strip_ext_suffix("v1.2.3"), "v1.2.3");
    }

    #[test]
    fn installers_keep_their_name_and_are_grouped() {
        let dir = std::env::temp_dir().join(format!("autoname-inst-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Foo-1.2.3.exe");
        fs::write(&exe, b"MZ\x90\x00 stub <assemblyIdentity name=\"Nullsoft.NSIS.exehead\"/>").unwrap();
        let plain = dir.join("tool.exe");
        fs::write(&plain, b"MZ\x90\x00 just a program").unwrap();
        let rules = RuleSet::defaults();
        let opts = PlanOpts { rules: Some(&rules), auto_create: true, ..Default::default() };
        let st = plan_installer(&exe, &opts, &mut HashSet::new(), &mut |_| {}).unwrap();
        let Status::Rename(p) = st else { panic!("改名提案になるはず") };
        assert_eq!(p.stem, "Foo-1.2.3");
        assert_eq!(p.dst.file_name().unwrap(), "Foo-1.2.3.exe");
        assert_eq!(p.dest, Some(dirs::download_dir().unwrap().join("インストーラー")));
        assert!(matches!(plan_installer(&plain, &opts, &mut HashSet::new(), &mut |_| {}), Some(Status::Hold { .. })));
        assert!(plan_installer(&dir.join("a.pdf"), &opts, &mut HashSet::new(), &mut |_| {}).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 動いている llama-server で通しの解析を試す:
    /// AUTONAME_TEST_URL=http://127.0.0.1:<port> AUTONAME_TEST_FILES=<フォルダ> AUTONAME_TEST_MODEL=<モデル名>
    #[test]
    #[ignore]
    fn real_plan() {
        let (Ok(url), Ok(dir)) = (std::env::var("AUTONAME_TEST_URL"), std::env::var("AUTONAME_TEST_FILES")) else { return };
        let model = std::env::var("AUTONAME_TEST_MODEL").unwrap_or_default();
        let rules = RuleSet::defaults();
        let opts = PlanOpts { rules: Some(&rules), auto_create: false, skip_conforming: false, ..Default::default() };
        let mut namer = crate::llm::LlamaServer::new(&url, &model, true, naming::DEFAULT_TEMPLATE);
        namer.set_type_choices(rules.type_choices());
        for e in fs::read_dir(dir).unwrap().flatten() {
            let t = std::time::Instant::now();
            let mut steps = Vec::new();
            let st = plan_one(&e.path(), &mut namer, &opts, &mut HashSet::new(), &mut |l| steps.push(l));
            let s = match st {
                Status::Rename(p) => format!("→ {} ({}%, {}) {}", p.stem, p.score, p.via, p.reasons.join(" / ")),
                Status::Hold { reason, summary } => format!("HOLD {} / {}", reason, summary),
                Status::Failed(m) => format!("FAILED {}", m),
                Status::Skipped(m) => format!("SKIP {}", m),
                Status::Same => "SAME".into(),
            };
            println!("[{:.1}s] {}: {}", t.elapsed().as_secs_f64(), e.file_name().to_string_lossy(), s);
            if let Some(o) = steps.iter().find(|l| l.starts_with("モデル出力")) {
                println!("        {}", o);
            }
        }
    }
}
