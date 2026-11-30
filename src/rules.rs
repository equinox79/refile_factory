//! 整理ルール: 読み取った内容（種別・発行元の種類・キーワード・ファイル名）から振り分け先を決める。
//! 上から順に判定し、最初に一致したルールを採用する。どれにも合わなければ移動しない。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::naming::{self, Fields};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    /// 履歴の集計用の識別子
    pub id: String,
    pub on: bool,
    /// 種別がこのどれか（言い換え・包含も一致とみなす。例: 保守契約書 → 契約書）
    pub types: Vec<String>,
    /// 発行元の種類がこのどれか（医療機関 / 官公庁・自治体 / 学校 / 企業 / 個人）
    pub org_kinds: Vec<String>,
    /// 題名・要約・発行元・本文・ファイル名のどこかにこの語を含む
    pub keywords: Vec<String>,
    /// ファイル名にこの語を含む
    pub filename: Vec<String>,
    /// 画像ファイルだけを対象にする（他の条件と AND）
    pub images_only: bool,
    /// 補足説明（画面表示用）
    pub note: String,
    /// 移動先。{documents} {pictures} {downloads} {desktop} で始めると既知のフォルダ。
    /// 続きに {year} {month} {type} {org} を使える（例: "{documents}/請求書/{year}"）
    pub dest: String,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            id: String::new(),
            on: true,
            types: Vec::new(),
            org_kinds: Vec::new(),
            keywords: Vec::new(),
            filename: Vec::new(),
            images_only: false,
            note: String::new(),
            dest: String::new(),
        }
    }
}

/// ルール判定に使う材料
pub struct MatchInput<'a> {
    pub fields: &'a Fields,
    /// 抽出した本文（先頭だけでよい）
    pub text: &'a str,
    pub file_name: &'a str,
    pub is_image: bool,
}

fn norm(s: &str) -> String {
    s.nfkc().collect::<String>().trim().to_lowercase()
}

fn quote_list(v: &[String]) -> String {
    v.iter().map(|s| format!("「{}」", s)).collect::<Vec<_>>().join("")
}

impl Rule {
    /// 条件の説明文（例: 種別が「請求書」、または発行元が医療機関）
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.types.is_empty() {
            parts.push(format!("種別が{}", quote_list(&self.types)));
        }
        if !self.org_kinds.is_empty() {
            parts.push(format!("発行元が{}", self.org_kinds.join("・")));
        }
        if !self.keywords.is_empty() {
            parts.push(format!("キーワードに{}を含む", quote_list(&self.keywords)));
        }
        if !self.filename.is_empty() {
            parts.push(format!("ファイル名に{}を含む", quote_list(&self.filename)));
        }
        let mut s = if parts.is_empty() { "（条件なし）".to_string() } else { parts.join("、または") };
        if self.images_only {
            s = format!("画像で、{}", s);
        }
        s
    }

    /// 一致したら理由を返す
    pub fn matches(&self, m: &MatchInput) -> Option<String> {
        if !self.on || (self.images_only && !m.is_image) {
            return None;
        }
        let f = m.fields;
        let t = f.doc_type.trim();
        if !t.is_empty() && !self.types.is_empty() {
            let c = naming::coerce_type(t, &self.types, false);
            if self.types.iter().any(|x| norm(x) == norm(&c)) {
                return Some(format!("種別「{}」が一致", t));
            }
        }
        let kind = norm(&f.org_kind);
        if !kind.is_empty() {
            if let Some(k) = self.org_kinds.iter().find(|k| {
                let k = norm(k);
                !k.is_empty() && (kind == k || kind.contains(&k) || k.contains(&kind))
            }) {
                return Some(format!("発行元が{}", k));
            }
        }
        if !self.keywords.is_empty() {
            let hay = norm(&format!("{} {} {} {} {}", f.title, f.summary, f.org, m.file_name, m.text));
            if let Some(k) = self.keywords.iter().find(|k| !norm(k).is_empty() && hay.contains(&norm(k))) {
                return Some(format!("キーワード「{}」を含む", k));
            }
        }
        let name = norm(m.file_name);
        if let Some(k) = self.filename.iter().find(|k| !norm(k).is_empty() && name.contains(&norm(k))) {
            return Some(format!("ファイル名に「{}」を含む", k));
        }
        None
    }
}

/// 移動先の設定値を画面表示用にする（例: "{documents}/請求書/{year}" → "ドキュメント › 請求書 › 〈年〉"）
pub fn dest_display(dest: &str) -> String {
    let mut s = dest.trim().replace('\\', "/");
    for (tok, path, label) in known_folders() {
        if s.starts_with(tok) {
            s = format!("{}{}", label, &s[tok.len()..]);
            break;
        }
        // 実パスで書かれていても既知フォルダなら表示名にする
        if let Some(p) = path {
            let ps = p.to_string_lossy().replace('\\', "/");
            if s.to_lowercase().starts_with(&ps.to_lowercase()) {
                s = format!("{}{}", label, &s[ps.len()..]);
                break;
            }
        }
    }
    for (var, name) in [("{year}", "〈年〉"), ("{month}", "〈月〉"), ("{type}", "〈種別〉"), ("{org}", "〈発行元〉"), ("{place}", "〈場所〉")] {
        s = s.replace(var, name);
    }
    s.split('/').filter(|p| !p.trim().is_empty()).collect::<Vec<_>>().join(" › ")
}

/// 既知フォルダの表示名。OS ごとに、エクスプローラーや Finder での呼び方に合わせる
#[cfg(target_os = "macos")]
const FOLDER_NAMES: [&str; 4] = ["書類", "ピクチャ", "ダウンロード", "デスクトップ"];
#[cfg(all(unix, not(target_os = "macos")))]
const FOLDER_NAMES: [&str; 4] = ["ドキュメント", "画像", "ダウンロード", "デスクトップ"];
#[cfg(not(unix))]
const FOLDER_NAMES: [&str; 4] = ["ドキュメント", "ピクチャ", "ダウンロード", "デスクトップ"];

/// 「ドキュメント」フォルダの表示名（説明文用）
pub fn documents_name() -> &'static str {
    FOLDER_NAMES[0]
}

/// 既知フォルダの記号 → (実際の場所, 表示名)
pub fn known_folders() -> Vec<(&'static str, Option<PathBuf>, &'static str)> {
    let [docs, pics, downloads, desktop] = FOLDER_NAMES;
    // 開発版は実際のフォルダに振り分けず、testdata/sorted の下に同じ名前で作る
    if let Some(root) = crate::dev_root() {
        let sorted = root.join("testdata").join("sorted");
        return vec![
            ("{documents}", Some(sorted.join(docs)), docs),
            ("{pictures}", Some(sorted.join(pics)), pics),
            ("{downloads}", Some(sorted.join(downloads)), downloads),
            ("{desktop}", Some(sorted.join(desktop)), desktop),
        ];
    }
    vec![
        ("{documents}", dirs::document_dir(), docs),
        ("{pictures}", dirs::picture_dir(), pics),
        ("{downloads}", dirs::download_dir(), downloads),
        ("{desktop}", dirs::desktop_dir(), desktop),
    ]
}

/// ルールの移動先を実際のパスにする（変数を埋める）
pub fn resolve_dest(dest: &str, f: &Fields) -> PathBuf {
    let dest = dest.trim().replace('\\', "/");
    let (base, rest) = match known_folders().into_iter().find(|(tok, _, _)| dest.starts_with(tok)) {
        Some((tok, Some(p), _)) => (p, dest[tok.len()..].trim_start_matches('/').to_string()),
        Some((tok, None, _)) => (PathBuf::from("."), dest[tok.len()..].trim_start_matches('/').to_string()),
        None => {
            // 絶対パスなら先頭のドライブ等はそのまま、続きの変数だけ埋める
            let p = PathBuf::from(dest.replace('/', std::path::MAIN_SEPARATOR_STR));
            if !dest.contains('{') {
                return p;
            }
            // "C:" + "x" を PathBuf で繋ぐとドライブ相対 "C:x" になるので、文字列で繋ぐ
            let sep = std::path::MAIN_SEPARATOR.to_string();
            let fixed = PathBuf::from(format!(
                "{}{}",
                dest.split('/').take_while(|s| !s.contains('{')).collect::<Vec<_>>().join(&sep),
                sep
            ));
            let rest: String = dest.split('/').skip_while(|s| !s.contains('{')).collect::<Vec<_>>().join("/");
            (fixed, rest)
        }
    };
    if rest.trim().is_empty() {
        return base;
    }
    naming::join_folder(&base, &rest, f)
}

/// 画面表示用の振り分け先名（例: ドキュメント › 経理・請求書）
pub fn dest_label(path: &Path) -> String {
    for (_, p, label) in known_folders() {
        if let Some(p) = p {
            if let Ok(rel) = path.strip_prefix(&p) {
                let mut parts = vec![label.to_string()];
                parts.extend(rel.iter().map(|s| s.to_string_lossy().into_owned()));
                return parts.join(" › ");
            }
        }
    }
    // 既知フォルダの外: 末尾2階層
    let parts: Vec<String> = path.iter().map(|s| s.to_string_lossy().into_owned()).collect();
    parts[parts.len().saturating_sub(2)..].join(" › ")
}

/// 振り分けの結果
#[derive(Clone, Debug, Default)]
pub struct Decision {
    /// 移動先。None なら移動しない
    pub dest: Option<PathBuf>,
    pub rule_id: Option<String>,
    /// 振り分けの理由（画面表示用）
    pub reason: String,
    /// 振り分け先の候補（詳細ペインのセレクト用）。近い順
    pub candidates: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RuleSet {
    pub rules: Vec<Rule>,
    /// これまでに入れた初期ルールの id。後から増えた初期ルールだけを足し、消したルールは戻さない
    #[serde(default)]
    pub known: Vec<String>,
}

/// known が無い古い保存データで、すでに入っていた初期ルール
const FIRST_DEFAULTS: &[&str] = &["invoice", "receipt", "quote", "contract", "medical", "tax", "gov", "insurance", "screenshot"];

impl RuleSet {
    pub fn path() -> PathBuf {
        crate::data_dir().join("rules.json")
    }

    /// 保存済みのルール。無ければ初期セット
    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
            .map(|mut rs| {
                rs.add_new_defaults();
                rs
            })
            .unwrap_or_else(Self::defaults)
    }

    /// 後から増えた初期ルール（例: インストーラー）を足す。利用者が消したものは戻さない
    fn add_new_defaults(&mut self) {
        if self.known.is_empty() {
            self.known = FIRST_DEFAULTS.iter().map(|s| s.to_string()).collect();
        }
        let defaults = Self::defaults();
        for r in &defaults.rules {
            if !self.known.contains(&r.id) && !self.rules.iter().any(|x| x.id == r.id) {
                self.rules.push(r.clone());
            }
        }
        self.known = defaults.known;
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(d) = p.parent() {
            fs::create_dir_all(d)?;
        }
        fs::write(&p, serde_json::to_string_pretty(self)?).with_context(|| format!("{} に保存できません", p.display()))
    }

    /// 一般向けの初期セット（個人的な分類は含めない）
    pub fn defaults() -> Self {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let r = |id: &str, types: &[&str], kinds: &[&str], kw: &[&str], note: &str, dest: &str| Rule {
            id: id.into(),
            types: v(types),
            org_kinds: v(kinds),
            keywords: v(kw),
            note: note.into(),
            dest: dest.into(),
            ..Default::default()
        };
        let mut rules = vec![
            r("invoice", &["請求書"], &[], &[], "発行元は問いません", "{documents}/請求書/{year}"),
            r("receipt", &["領収書"], &[], &[], "レシートの写真・スキャンも含みます", "{documents}/領収書/{year}"),
            r("quote", &["見積書", "注文書", "納品書"], &[], &[], "取引の書類", "{documents}/見積・発注・納品"),
            r("contract", &["契約書"], &[], &[], "覚書・合意書も含みます", "{documents}/契約書"),
            r(
                "medical",
                &["健康診断結果", "診断書", "処方箋", "検査結果"],
                &["医療機関"],
                &[],
                "クリニック・病院・健診センターなど",
                "{documents}/健康・医療",
            ),
            r(
                "tax",
                &["源泉徴収票", "給与明細"],
                &[],
                &["源泉徴収", "給与明細", "確定申告", "年末調整", "ふるさと納税", "住民税"],
                "給与・税金の書類",
                "{documents}/給与・税金/{year}",
            ),
            r("gov", &[], &["官公庁・自治体"], &[], "e-Tax、マイナポータル、自治体など", "{documents}/行政・手続き"),
            r("insurance", &["保険証券"], &[], &["保険証券", "保険料控除"], "保険の契約・控除証明", "{documents}/保険"),
            r(
                "installer",
                &[crate::installer::TYPE],
                &[],
                &[],
                ".exe / .msi などのインストーラー。名前は変えずにまとめます",
                "{downloads}/インストーラー",
            ),
        ];
        rules.push(Rule {
            id: "screenshot".into(),
            on: false,
            filename: v(&["screenshot", "スクリーンショット", "スクリーン ショット"]),
            images_only: true,
            note: "既定は無効（手動で振り分け）".into(),
            dest: "{pictures}/スクリーンショット".into(),
            ..Default::default()
        });
        let known = rules.iter().map(|r| r.id.clone()).collect();
        Self { rules, known }
    }

    pub fn enabled_count(&self) -> usize {
        self.rules.iter().filter(|r| r.on).count()
    }

    /// 種別の候補（既定の一覧 + 有効なルールの種別）。モデルにこの中から選ばせる
    pub fn type_choices(&self) -> Vec<String> {
        let mut v: Vec<String> = naming::DEFAULT_TYPES.iter().map(|s| s.to_string()).collect();
        for r in self.rules.iter().filter(|r| r.on) {
            // インストーラーはモデルに選ばせない（実行ファイルの情報だけで判定する）
            for t in r.types.iter().filter(|t| norm(t) != norm(crate::installer::TYPE)) {
                if !v.iter().any(|x| norm(x) == norm(t)) {
                    // 「その他」は最後に置きたいので、その前に入れる
                    let pos = v.iter().position(|x| x == "その他").unwrap_or(v.len());
                    v.insert(pos, t.clone());
                }
            }
        }
        v
    }

    /// 振り分け先を決める。auto_create=false で移動先フォルダが無ければ移動しない
    pub fn decide(&self, m: &MatchInput, auto_create: bool) -> Decision {
        let mut d = Decision::default();
        // 候補: 有効なルールの移動先（重複なし）。近い順に並べる
        let mut cands: Vec<(f32, PathBuf)> = Vec::new();
        let key = format!("{} {} {}", m.fields.doc_type, m.fields.title, m.fields.summary);
        for r in self.rules.iter().filter(|r| r.on) {
            let p = resolve_dest(&r.dest, m.fields);
            if !cands.iter().any(|(_, c)| c == &p) {
                let label = format!("{} {} {}", dest_label(&p), r.types.join(" "), r.keywords.join(" "));
                cands.push((similarity(&key, &label), p));
            }
        }
        cands.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        d.candidates = cands.into_iter().map(|(_, p)| p).collect();

        for r in &self.rules {
            if let Some(why) = r.matches(m) {
                let p = resolve_dest(&r.dest, m.fields);
                if !auto_create && !p.exists() {
                    d.reason = format!("{}が一致しましたが、移動先フォルダがありません（自動作成がOFF）", r.describe());
                    return d;
                }
                d.reason = format!("{}（整理ルール: {}）", why, r.describe());
                d.rule_id = Some(r.id.clone());
                d.dest = Some(p);
                return d;
            }
        }
        d.reason = "どの整理ルールにも当てはまらないため、移動しません".into();
        d
    }
}

/// 文字の2-gram の重なり（候補の並べ替え用の大まかな近さ）
fn similarity(a: &str, b: &str) -> f32 {
    let grams = |s: &str| {
        let c: Vec<char> = norm(s).chars().filter(|c| !c.is_whitespace()).collect();
        c.windows(2).map(|w| (w[0], w[1])).collect::<std::collections::HashSet<_>>()
    };
    let (x, y) = (grams(a), grams(b));
    if x.is_empty() || y.is_empty() {
        return 0.0;
    }
    x.intersection(&y).count() as f32 / x.union(&y).count() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(t: &str, kind: &str, title: &str) -> Fields {
        Fields { doc_type: t.into(), org_kind: kind.into(), title: title.into(), date: "20261125".into(), ..Default::default() }
    }

    fn input<'a>(f: &'a Fields, name: &'a str) -> MatchInput<'a> {
        MatchInput { fields: f, text: "", file_name: name, is_image: false }
    }

    #[test]
    fn first_match_wins() {
        let rs = RuleSet::defaults();
        let docs = dirs::document_dir().unwrap();
        let f = fields("請求書", "企業", "リース料請求書");
        let d = rs.decide(&input(&f, "scan.pdf"), true);
        assert_eq!(d.dest, Some(docs.join("請求書").join("2026")));
        assert_eq!(d.rule_id.as_deref(), Some("invoice"));
        // 言い換え・包含も種別一致
        let f = fields("保守契約書", "企業", "保守契約");
        assert_eq!(rs.decide(&input(&f, "a.pdf"), true).rule_id.as_deref(), Some("contract"));
        // 発行元の種類で一致
        let f = fields("お知らせ", "医療機関", "予約のお知らせ");
        assert_eq!(rs.decide(&input(&f, "a.pdf"), true).dest, Some(docs.join("健康・医療")));
        // 税金キーワードは行政より先
        let f = fields("通知", "官公庁・自治体", "住民税決定通知");
        assert_eq!(rs.decide(&input(&f, "a.pdf"), true).rule_id.as_deref(), Some("tax"));
        let f = fields("通知", "官公庁・自治体", "児童手当のお知らせ");
        assert_eq!(rs.decide(&input(&f, "a.pdf"), true).rule_id.as_deref(), Some("gov"));
    }

    #[test]
    fn no_match_does_not_move() {
        let rs = RuleSet::defaults();
        let f = fields("マニュアル", "", "Rust入門");
        let d = rs.decide(&input(&f, "rust.md"), true);
        assert!(d.dest.is_none());
        assert!(!d.candidates.is_empty());
        // 無効なルール（スクリーンショット）は使わない
        let f = fields("スクリーンショット", "", "設定画面");
        let mut m = input(&f, "Screenshot 2026-11-25.png");
        m.is_image = true;
        assert!(rs.decide(&m, true).dest.is_none());
    }

    #[test]
    fn new_defaults_are_added_once() {
        // 古い保存データ（known なし）には、インストーラーのルールが足される
        let mut old = RuleSet::defaults();
        old.rules.retain(|r| r.id != "installer" && r.id != "gov");
        old.known.clear();
        let mut rs: RuleSet = serde_json::from_str(&serde_json::to_string(&old).unwrap().replace(",\"known\":[]", "")).unwrap();
        rs.add_new_defaults();
        assert!(rs.rules.iter().any(|r| r.id == "installer"));
        // 利用者が消したルール（gov）は戻さない
        assert!(!rs.rules.iter().any(|r| r.id == "gov"));
        // 一度入れた後に消したら、もう足さない
        rs.rules.retain(|r| r.id != "installer");
        rs.add_new_defaults();
        assert!(!rs.rules.iter().any(|r| r.id == "installer"));
        // インストーラーはモデルの種別候補に入れない
        assert!(!rs.type_choices().iter().any(|t| t == crate::installer::TYPE));
    }

    #[test]
    fn absolute_dest_keeps_drive_root() {
        let f = fields("請求書", "企業", "x");
        let p = resolve_dest("D:/書類/{type}", &f);
        assert!(p.is_absolute(), "{}", p.display());
        assert!(p.ends_with("書類/請求書"), "{}", p.display());
        assert_eq!(resolve_dest("D:/書類", &f), PathBuf::from("D:/書類"));
    }

    #[test]
    fn dest_display_shows_tokens() {
        let [docs, pics, ..] = FOLDER_NAMES;
        assert_eq!(dest_display("{documents}/請求書/{year}"), format!("{docs} › 請求書 › 〈年〉"));
        assert_eq!(dest_display("{pictures}/スクリーンショット"), format!("{pics} › スクリーンショット"));
    }

    #[test]
    fn labels_and_descriptions() {
        let docs = dirs::document_dir().unwrap();
        assert_eq!(dest_label(&docs.join("健康・医療")), format!("{} › 健康・医療", documents_name()));
        let rs = RuleSet::defaults();
        assert_eq!(rs.rules[4].describe(), "種別が「健康診断結果」「診断書」「処方箋」「検査結果」、または発行元が医療機関");
        assert!(rs.type_choices().contains(&"健康診断結果".to_string()));
        assert_eq!(rs.type_choices().last().map(String::as_str), Some("その他"));
    }
}
