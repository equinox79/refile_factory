use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_STEM_CHARS: usize = 80;
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 命名テンプレートに差し込む各要素（LLMが埋める）
#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Fields {
    pub title: String,
    pub doc_type: String,
    /// YYYYMMDD（または YYYYMM）。不明なら空
    pub date: String,
    pub org: String,
    /// 発行元の種類（医療機関 / 官公庁・自治体 / 学校 / 企業 / 個人 / その他）。整理ルールの条件に使う
    pub org_kind: String,
    pub place: String,
    /// 金額（書かれている表記のまま。例: 54,000円）
    pub amount: String,
    /// 何の文書かの一文要約（詳細ペインの「読み取り内容」用）
    pub summary: String,
    /// モデル自身の確信度 high / medium / low（出さないモデルでは空）
    pub confidence: String,
}

/// 提案の確度の区分。高=85%以上 / 中=60–84% / 低=60%未満
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

impl Confidence {
    pub fn label(self) -> &'static str {
        match self {
            Confidence::High => "高",
            Confidence::Medium => "中",
            Confidence::Low => "低",
        }
    }

    pub fn from_score(score: u8) -> Self {
        match score {
            85.. => Confidence::High,
            60..=84 => Confidence::Medium,
            _ => Confidence::Low,
        }
    }
}

/// 日付の書き方
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DateStyle {
    /// 2026-11-25（既定）
    #[default]
    Hyphen,
    /// 20261125
    Compact,
}

/// 正規化済みの日付(YYYYMMDD / YYYYMM)を指定の書き方にする
pub fn format_date(compact: &str, style: DateStyle) -> String {
    match (style, compact.len()) {
        (DateStyle::Hyphen, 8) => format!("{}-{}-{}", &compact[0..4], &compact[4..6], &compact[6..8]),
        (DateStyle::Hyphen, 6) => format!("{}-{}", &compact[0..4], &compact[4..6]),
        _ => compact.to_string(),
    }
}

/// 題名として汎用的すぎる（中身を表していない）語
const GENERIC_TITLES: &[&str] = &[
    "資料", "文書", "書類", "ドキュメント", "ファイル", "画像", "写真", "メモ", "スキャン", "無題", "不明", "テキスト",
    "動画", "音声", "アーカイブ", "圧縮ファイル",
    "document", "file", "image", "photo", "scan", "untitled", "text", "memo", "video", "audio", "archive",
];

/// 確度の判定結果
#[derive(Debug, Clone)]
pub struct Assessment {
    /// 0–100
    pub score: u8,
    pub level: Confidence,
    /// 確度を下げた理由
    pub reasons: Vec<String>,
    /// 推測で命名せず元の名前のまま残す（保持）べき理由。None なら提案してよい
    pub hold: Option<String>,
}

/// モデルの自己申告と機械的な判定を組み合わせて確度(0–100)を決める。
/// text_chars: 抽出できた本文の文字数 / saw_image: 画像モデルが実物を見たか / has_meta: EXIF の撮影情報があるか
///
/// 保持にするのは: モデルが「読めない」と判断 / 題名が汎用的・文字化け / 中国語混入 /
/// 本文がほぼ読めていない / 日付と種別の両方が取れない（写真の撮影情報があれば除く）
pub fn assess(f: &Fields, text_chars: usize, ocr: bool, saw_image: bool, has_meta: bool) -> Assessment {
    let mut reasons = Vec::new();
    let mut hold: Option<String> = None;
    let mut score: i32 = match f.confidence.trim().to_lowercase().as_str() {
        "high" | "高" => 92,
        "medium" | "中" => {
            reasons.push("モデルの判断が「中」".to_string());
            72
        }
        "low" | "低" => {
            hold.get_or_insert("モデルが内容を読み取れないと判断".to_string());
            30
        }
        _ => {
            reasons.push("モデルが確度を出していない".to_string());
            70
        }
    };
    let cap = |to: i32, why: &str, score: &mut i32, hold: &mut Option<String>| {
        *score = (*score).min(to);
        hold.get_or_insert(why.to_string());
    };
    let t = f.title.trim();
    let t_low = t.to_lowercase();
    if t.is_empty() || GENERIC_TITLES.iter().any(|g| t_low == *g) {
        cap(30, "題名が汎用的すぎる", &mut score, &mut hold);
    }
    if t.contains('\u{FFFD}') {
        cap(20, "題名に文字化けがある", &mut score, &mut hold);
    }
    if [&f.title, &f.doc_type, &f.org, &f.place].iter().any(|s| has_simplified_chinese(s)) {
        cap(20, "中国語(簡体字)が混ざっている", &mut score, &mut hold);
    }
    if !saw_image && !has_meta && text_chars < 20 {
        cap(25, "本文がほとんど読めていない", &mut score, &mut hold);
    } else if ocr && !saw_image && text_chars < 80 {
        score -= 15;
        reasons.push("OCRで読めた文字が少ない".to_string());
    }
    let no_date = normalize_date(&f.date).is_empty();
    let no_type = f.doc_type.trim().is_empty();
    if no_date && no_type && !has_meta {
        cap(40, "日付も種別も取れていない", &mut score, &mut hold);
    } else {
        if no_date && !has_meta {
            score -= 6;
            reasons.push("日付が取れていない".to_string());
        }
        if no_type {
            score -= 8;
            reasons.push("種別が取れていない".to_string());
        }
    }
    if f.org.trim().is_empty() && !has_meta {
        score -= 3;
    }
    let score = score.clamp(0, 100) as u8;
    Assessment { score, level: Confidence::from_score(score), reasons, hold }
}

/// 簡体字にしかない字（日本語の漢字と字形が同じものは含めない）
const SIMPLIFIED_ONLY: &str = "议笔记们这说时间问题话发现见长门关车书钱银铁网图标经济应该还过两个对东边进运动开实产业务员质级总结报价单购销账户码类别县乡镇统计视频页设项负责联邮简历备纪";

/// 中国語(簡体字)が混ざっているか。ローカルモデルが日本語の代わりに中国語を出すことがある
pub fn has_simplified_chinese(s: &str) -> bool {
    s.chars().any(|c| SIMPLIFIED_ONLY.contains(c))
}

/// 種類の言い換え（左の候補に寄せる）
const TYPE_SYNONYMS: &[(&str, &[&str])] = &[
    ("請求書", &["invoice", "bill", "請求"]),
    ("領収書", &["receipt", "レシート", "領収"]),
    ("見積書", &["quote", "quotation", "estimate", "見積", "見積り"]),
    ("納品書", &["delivery note", "納品"]),
    ("注文書", &["発注書", "purchase order", "order", "注文"]),
    ("契約書", &["contract", "agreement", "覚書", "契約"]),
    ("議事録", &["会議メモ", "議事メモ", "ミーティングメモ", "会議録", "meeting notes", "minutes", "meeting minutes"]),
    ("報告書", &["report", "レポート", "報告"]),
    ("提案書", &["proposal", "企画書", "提案資料", "提案"]),
    ("申請書", &["申込書", "application", "申請"]),
    ("精算書", &["経費精算書", "経費精算", "精算", "expense report"]),
    ("明細書", &["statement", "明細"]),
    ("通知", &["お知らせ", "通知書", "notice", "案内"]),
    ("マニュアル", &["ガイド", "guide", "手順書", "説明書", "取扱説明書", "manual", "入門"]),
    ("資料", &["スライド", "プレゼン", "presentation", "document", "解説"]),
    ("写真", &["photo", "picture"]),
    ("地図", &["map", "路線図"]),
    ("スクリーンショット", &["screenshot", "スクショ", "画面"]),
    ("メモ", &["memo", "note", "notes", "手書きメモ"]),
];

fn norm(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfkc().collect::<String>().trim().to_lowercase()
}

/// モデルが出した種類を候補のどれかに寄せる。
/// 完全一致 → 言い換え表 → 候補を含む（例: 保守契約書→契約書）の順。
/// どれにも当たらなければ allow_new なら元のまま、そうでなければ「その他」
/// 種別が空のとき、題名の末尾にある候補名から推定する（例: 〜業務委託契約書 → 契約書）。
/// 「請求書の書き方」のような誤爆を避けるため末尾一致のみ
pub fn type_from_title(title: &str, choices: &[String]) -> Option<String> {
    let n = norm(title);
    choices
        .iter()
        .filter(|c| c.as_str() != "その他")
        .filter(|c| {
            let cn = norm(c);
            cn.chars().count() >= 2 && n.ends_with(&cn)
        })
        .max_by_key(|c| c.chars().count())
        .cloned()
}

pub fn coerce_type(t: &str, choices: &[String], allow_new: bool) -> String {
    let n = norm(t);
    if n.is_empty() || choices.is_empty() {
        return t.trim().to_string();
    }
    let find = |name: &str| choices.iter().find(|c| norm(c) == norm(name)).cloned();
    if let Some(c) = find(t) {
        return c;
    }
    for (target, words) in TYPE_SYNONYMS {
        if words.iter().any(|w| norm(w) == n) {
            if let Some(c) = find(target) {
                return c;
            }
        }
    }
    // 候補名を含む（長い候補を優先）。英語は単語単位の誤爆を避けるため2文字以上のみ
    let mut best: Option<&String> = None;
    for c in choices {
        let cn = norm(c);
        if cn.chars().count() >= 2 && n.contains(&cn) && best.map_or(true, |b| norm(b).chars().count() < cn.chars().count()) {
            best = Some(c);
        }
    }
    if let Some(b) = best {
        return b.clone();
    }
    // 言い換え語を含む（例: 経費精算書（10月分）→ 精算書）
    for (target, words) in TYPE_SYNONYMS {
        if words.iter().any(|w| norm(w).chars().count() >= 2 && n.contains(&norm(w))) {
            if let Some(c) = find(target) {
                return c;
            }
        }
    }
    if allow_new {
        t.trim().to_string()
    } else {
        find("その他").unwrap_or_else(|| "その他".to_string())
    }
}

pub const DEFAULT_TEMPLATE: &str = "{date}_{org}_{place}_{title}";

/// 命名形式のプリセット（UI の「形式」セレクト）。(表示名, テンプレート)
/// 「種別」は題名に含まれるので、題名側で表す（同じ語は二重に付かない）
pub const NAME_FORMATS: &[(&str, &str)] = &[
    ("日付 _ 発行元 _ 種別", "{date}_{org}_{place}_{title}"),
    ("種別 _ 日付 _ 発行元", "{type}_{date}_{org}_{title}"),
    ("日付 _ 内容の要約", "{date}_{title}"),
];

/// 種類(type)の既定の候補。仕分け時はここと整理ルールの種別から選ばせる
pub const DEFAULT_TYPES: &[&str] = &[
    "請求書", "領収書", "見積書", "納品書", "注文書", "契約書", "議事録", "報告書", "提案書", "申請書", "精算書",
    "明細書", "通知", "資料", "マニュアル", "メモ", "写真", "地図", "スクリーンショット", "その他",
];

/// 仕分け先のフォルダ名が取れなかった階層に使う名前
pub const UNSORTED: &str = "未分類";

/// テンプレートで使える変数の説明（UI/ヘルプ用）
pub const TEMPLATE_HELP: &str = "{date} 日付(YYYY-MM-DD) / {title} 題名 / {type} 文書の種類 / {org} 会社名・人名 / {place} 場所 / {orig} 元のファイル名";

/// LLM の出力を Fields に変換する。JSON でなければ全体を題名として扱う
pub fn parse_fields(text: &str) -> Fields {
    let t = text.trim();
    if let (Some(s), Some(e)) = (t.find('{'), t.rfind('}')) {
        if s < e {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t[s..=e]) {
                // 「不明」「なし」などの穴埋め語は空として扱う
                let get = |k: &str| {
                    let s = v[k].as_str().map(|x| x.trim().to_string()).unwrap_or_default();
                    let low = s.to_lowercase();
                    if ["不明", "なし", "無し", "該当なし", "unknown", "n/a", "none", "null", "-", "－", "―"].contains(&low.as_str()) {
                        String::new()
                    } else {
                        s
                    }
                };
                let f = Fields {
                    title: get("title"),
                    doc_type: get("type"),
                    date: get("date"),
                    org: get("org"),
                    place: get("place"),
                    org_kind: get("org_kind"),
                    amount: get("amount"),
                    summary: get("summary"),
                    confidence: get("confidence"),
                };
                if !f.title.is_empty() {
                    return f;
                }
            }
        }
    }
    Fields { title: t.to_string(), ..Default::default() }
}

/// 日付を数字だけにして YYYYMMDD / YYYYMM のみ許可する
pub fn normalize_date(s: &str) -> String {
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if !(d.len() == 8 || d.len() == 6) || !(d.starts_with("19") || d.starts_with("20")) {
        return String::new();
    }
    // 暦として正しいか（20261131 のような存在しない日付を弾く）
    let y: u32 = d[0..4].parse().unwrap_or(0);
    let m: u32 = d[4..6].parse().unwrap_or(0);
    if !(1..=12).contains(&m) {
        return String::new();
    }
    if d.len() == 8 {
        let day: u32 = d[6..8].parse().unwrap_or(0);
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let max = match m {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if !(1..=max).contains(&day) {
            // 日だけおかしいなら年月は活かす
            return d[0..6].to_string();
        }
    }
    d
}

/// すでに「日付_…」の規則どおりの名前か（YYYY-MM-DD_ / YYYYMMDD_ / YYYY-MM_ で始まり、後ろに中身がある）
pub fn is_conforming_name(stem: &str) -> bool {
    let b = stem.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r.clone()).map_or(false, |s| s.iter().all(u8::is_ascii_digit));
    let head = if digits(0..4) && b.get(4) == Some(&b'-') && digits(5..7) && b.get(7) == Some(&b'-') && digits(8..10) {
        10
    } else if digits(0..4) && b.get(4) == Some(&b'-') && digits(5..7) {
        7
    } else if digits(0..8) {
        8
    } else {
        return false;
    };
    if !normalize_date(&stem[..head]).is_empty() {
        return b.get(head) == Some(&b'_') && stem.len() > head + 1;
    }
    false
}

fn is_sep(c: char) -> bool {
    matches!(c, '_' | '-' | ' ' | '　')
}

/// テンプレートに要素を差し込んでファイル名（拡張子なし、未サニタイズ）を作る。
/// 空の要素や、題名にすでに含まれている要素は省き、余分な区切りや空の括弧を片付ける
pub fn render(template: &str, f: &Fields, orig: &str, style: DateStyle) -> String {
    let date = normalize_date(&f.date);
    // 日付を別に付けるなら、題名の中の同じ日付は消す（20261008_2026年10月8日… の二重化を防ぐ）
    let stripped;
    let title = if template.contains("{date}") && !date.is_empty() {
        stripped = strip_same_date(f.title.trim(), &date);
        stripped.as_str()
    } else {
        f.title.trim()
    };
    let dup = |v: &str| {
        let v = v.trim();
        if v.is_empty() || title.contains(v) { String::new() } else { v.to_string() }
    };
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '{' {
            out.push(c);
            continue;
        }
        let mut name = String::new();
        for n in chars.by_ref() {
            if n == '}' {
                break;
            }
            name.push(n);
        }
        out.push_str(&match name.trim() {
            "title" => title.to_string(),
            "date" => format_date(&date, style),
            "type" => dup(&f.doc_type),
            "org" => dup(&f.org),
            "place" => dup(&f.place),
            "orig" => orig.to_string(),
            _ => String::new(),
        });
    }
    tidy(out)
}

/// 題名から、date(YYYYMMDD / YYYYMM)と同じ日付の表記を取り除く。
/// 対応: 2026年10月8日 / 2026年10月 / 2026-10-08 / 2026/10/8 / 2026.10.08 / 20261008 / 202610。
/// 「9月分」「年度」「期」のように意味のある続きがある場合は残す。全部消えてしまうなら元のまま
pub fn strip_same_date(title: &str, date: &str) -> String {
    let (y, m, d) = (
        date[0..4].parse::<u32>().unwrap_or(0),
        date[4..6].parse::<u32>().unwrap_or(0),
        date.get(6..8).and_then(|x| x.parse::<u32>().ok()),
    );
    let cs: Vec<char> = title.chars().collect();
    let num = |i: usize, max: usize| -> (u32, usize) {
        let mut j = i;
        let mut v = 0u32;
        while j < cs.len() && j - i < max && cs[j].is_ascii_digit() {
            v = v * 10 + cs[j].to_digit(10).unwrap();
            j += 1;
        }
        (v, j - i)
    };
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        // 数字の途中からは見ない
        if !cs[i].is_ascii_digit() || (i > 0 && cs[i - 1].is_ascii_digit()) {
            out.push(cs[i]);
            i += 1;
            continue;
        }
        if let Some(end) = match_date_at(&cs, i, &num, y, m, d) {
            let next = cs.get(end).copied();
            if !matches!(next, Some('分' | '度' | '期' | '版')) {
                i = end;
                continue;
            }
        }
        out.push(cs[i]);
        i += 1;
    }
    // 先頭に残った「の」「、」などを除く
    let cleaned = tidy(out.trim_start_matches(['の', '、', '・', '(', '（', ')', '）']).to_string());
    if cleaned.trim().is_empty() { title.to_string() } else { cleaned }
}

/// cs[i..] が y/m/(d) と同じ日付表記なら、その終わりの位置
fn match_date_at(cs: &[char], i: usize, num: &dyn Fn(usize, usize) -> (u32, usize), y: u32, m: u32, d: Option<u32>) -> Option<usize> {
    let (yy, n) = num(i, 8);
    // 区切りなし: 20261008 / 202610
    if n == 8 {
        let ok = d.is_some() && yy == y * 10000 + m * 100 + d.unwrap();
        return ok.then_some(i + 8);
    }
    if n == 6 {
        return (yy == y * 100 + m).then_some(i + 6);
    }
    if n != 4 || yy != y {
        return None;
    }
    let mut j = i + 4;
    let sep = *cs.get(j)?;
    if !matches!(sep, '年' | '-' | '/' | '.') {
        return None;
    }
    j += 1;
    let (mm, n) = num(j, 2);
    if n == 0 || mm != m {
        return None;
    }
    j += n;
    if sep == '年' {
        if cs.get(j) != Some(&'月') {
            return None;
        }
        j += 1;
        // 日まであれば日も一致を確認（違う日なら消さない）
        let (dd, n) = num(j, 2);
        if n > 0 && cs.get(j + n) == Some(&'日') {
            return (Some(dd) == d).then_some(j + n + 1);
        }
        return Some(j);
    }
    // 2026-10-08 形式
    if cs.get(j) == Some(&sep) {
        let (dd, n) = num(j + 1, 2);
        if n > 0 {
            return (Some(dd) == d).then_some(j + 1 + n);
        }
    }
    Some(j)
}

/// 空の括弧を除き、連続する区切りを1つにまとめ、両端の区切りを除く
fn tidy(mut out: String) -> String {
    for pair in ["【】", "「」", "『』", "()", "（）", "[]", "［］"] {
        out = out.replace(pair, "");
    }
    // 連続する区切りを1つにまとめ、両端の区切りを除く
    let mut res = String::new();
    let mut run: Vec<char> = Vec::new();
    let flush = |res: &mut String, run: &mut Vec<char>| {
        if !run.is_empty() {
            if !res.is_empty() {
                res.push(if run.contains(&'_') { '_' } else { run[0] });
            }
            run.clear();
        }
    };
    for c in out.chars() {
        if is_sep(c) {
            run.push(c);
        } else {
            flush(&mut res, &mut run);
            res.push(c);
        }
    }
    res
}

/// LLM出力をファイル名（拡張子なし）として安全な形に整える。空になったら None
pub fn sanitize(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut s = String::new();
    for c in first_line.chars() {
        if c.is_control() || matches!(c, '"' | '\'' | '`' | '*' | '?' | ':' | '/' | '\\' | '<' | '>' | '|') {
            continue;
        }
        // カンマは名前の並び（A社,B社）なら「・」、英語なら区切りの _ にする
        if matches!(c, ',' | '，') {
            let prev_ascii = s.trim_end_matches('_').chars().last().map_or(true, |p| p.is_ascii());
            s.push(if prev_ascii { '_' } else { '・' });
            continue;
        }
        s.push(if c.is_whitespace() { '_' } else { c });
    }
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    s = s.replace("・_", "・").replace("_・", "・");
    while s.contains("・・") {
        s = s.replace("・・", "・");
    }
    let mut s: String = s.trim_matches(|c| c == '_' || c == '.' || c == ' ').chars().take(MAX_STEM_CHARS).collect();
    s = s.trim_end_matches(|c| c == '_' || c == '.' || c == ' ').to_string();
    if s.is_empty() {
        return None;
    }
    if RESERVED.contains(&s.to_uppercase().as_str()) {
        s.push('_');
    }
    Some(s)
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// 仕分けテンプレートから、相対フォルダパスを作る（例: "請求書/2024"）。
/// 値が取れなかった階層は「未分類」、ただし末尾の空の階層は省く
pub fn render_folder(template: &str, f: &Fields) -> PathBuf {
    let date = normalize_date(&f.date);
    let year = date.get(0..4).unwrap_or("").to_string();
    let month = date.get(4..6).unwrap_or("").to_string();
    let segs: Vec<String> = template
        .split(['/', '\\'])
        .filter(|s| !s.trim().is_empty())
        .map(|seg| {
            let mut out = seg.to_string();
            for (var, val) in [
                ("{type}", f.doc_type.trim()),
                ("{year}", year.as_str()),
                ("{month}", month.as_str()),
                ("{org}", f.org.trim()),
                ("{place}", f.place.trim()),
            ] {
                out = out.replace(var, val);
            }
            // 未知の変数は消す
            while let (Some(s), Some(e)) = (out.find('{'), out.find('}')) {
                if s >= e {
                    break;
                }
                out.replace_range(s..=e, "");
            }
            // フォルダ名は短めに
            sanitize(&tidy(out)).map(|s| s.chars().take(40).collect()).unwrap_or_default()
        })
        .collect();
    let last = segs.iter().rposition(|s| !s.is_empty());
    let mut p = PathBuf::new();
    match last {
        None => p.push(UNSORTED),
        Some(last) => {
            for s in &segs[..=last] {
                p.push(if s.is_empty() { UNSORTED } else { s.as_str() });
            }
        }
    }
    p
}

/// 基準フォルダの下に render_folder を付ける。末尾の変数が空（例: 年が不明）ならその階層は作らない
pub fn join_folder(base: &Path, template: &str, f: &Fields) -> PathBuf {
    let rel = render_folder(template, f);
    // 全部空で「未分類」になった場合は、テンプレート自体が未分類を指していない限り基準フォルダに置く
    if rel == Path::new(UNSORTED) && !template.contains(UNSORTED) {
        base.to_path_buf()
    } else {
        base.join(rel)
    }
}

/// 既存ファイル・計画済みの名前と衝突しない出力先を決める。(パス, 連番を付けたか)
pub fn unique_target(src: &Path, stem: &str, taken: &mut HashSet<String>) -> (PathBuf, bool) {
    let dir = src.parent().unwrap_or(Path::new(""));
    unique_target_in(dir, src, stem, taken)
}

/// unique_target のフォルダ指定版（仕分けで別フォルダへ移す場合）
pub fn unique_target_in(dir: &Path, src: &Path, stem: &str, taken: &mut HashSet<String>) -> (PathBuf, bool) {
    unique_target_ext(dir, src, stem, None, taken)
}

/// 拡張子を変える版（中身と違う拡張子を直すとき）。new_ext が None なら元の拡張子のまま
pub fn unique_target_ext(dir: &Path, src: &Path, stem: &str, new_ext: Option<&str>, taken: &mut HashSet<String>) -> (PathBuf, bool) {
    let ext = new_ext.or_else(|| src.extension().and_then(|e| e.to_str()));
    let build = |n: u32| {
        let name = if n == 1 { stem.to_string() } else { format!("{}_{}", stem, n) };
        match ext {
            Some(e) => dir.join(format!("{}.{}", name, e)),
            None => dir.join(name),
        }
    };
    let mut n = 1;
    loop {
        let cand = build(n);
        let is_self = key(&cand) == key(src);
        if is_self || (!cand.exists() && !taken.contains(&key(&cand))) {
            taken.insert(key(&cand));
            return (cand, n > 1);
        }
        n += 1;
    }
}

/// 題名の末尾のコピー番号「(1)」「 (2)」「（3）」を除く
pub fn strip_copy_suffix(title: &str) -> String {
    let t = title.trim_end();
    for (open, close) in [('(', ')'), ('（', '）')] {
        if let Some(rest) = t.strip_suffix(close) {
            if let Some(p) = rest.rfind(open) {
                let num = &rest[p + open.len_utf8()..];
                let head = rest[..p].trim_end();
                if !num.is_empty() && num.len() <= 2 && num.chars().all(|c| c.is_ascii_digit()) && head.chars().count() >= 2 {
                    return head.to_string();
                }
            }
        }
    }
    t.to_string()
}

/// 役所・自治体の名前に付く語
const GOV_MARKS: &[&str] = &[
    "役所", "役場", "県庁", "都庁", "府庁", "道庁", "省", "庁", "税務署", "年金事務所", "日本年金機構", "法務局", "警察", "消防",
    "裁判所", "教育委員会", "保健所", "ハローワーク", "公共職業安定所", "選挙管理委員会", "政府", "内閣",
];
/// 役所の名前を含んでいても、役所そのものではない団体
const NOT_GOV_MARKS: &[&str] = &[
    "組合", "協会", "連盟", "連合", "クラブ", "株式会社", "有限会社", "合同会社", "社団法人", "財団法人", "学校法人", "法人", "部会",
    "学校", "高校", "中学", "小学", "大学", "学園", "幼稚園", "保育園", "病院", "医院", "クリニック", "センター", "郵政", "郵便",
];

/// 地方自治体の名前か（例: 川崎市・川崎市多摩区・神奈川県・東京都・〇〇町）
fn is_municipality(org: &str) -> bool {
    let o = org.trim();
    ["市", "区", "町", "村", "県", "都", "府", "道"].iter().any(|s| o.ends_with(s)) && o.chars().count() <= 12
}

/// 発行元の種類「官公庁・自治体」を名前で確かめる。役所らしくなければ「その他」（学校らしければ「学校」）にする
pub fn check_org_kind(org: &str, kind: &str) -> String {
    if kind.trim() != "官公庁・自治体" {
        return kind.to_string();
    }
    let o = org.trim();
    let not_gov = NOT_GOV_MARKS.iter().any(|m| o.contains(m));
    if !o.is_empty() && !not_gov && (GOV_MARKS.iter().any(|m| o.contains(m)) || is_municipality(o)) {
        return kind.to_string();
    }
    // 「〇〇高等学校体育連盟」のような団体は学校ではない
    let assoc = ["組合", "協会", "連盟", "連合", "部会"].iter().any(|m| o.contains(m));
    if !assoc && ["学校", "高校", "中学", "小学", "大学", "学園"].iter().any(|m| o.contains(m)) {
        "学校".into()
    } else {
        "その他".into()
    }
}

/// 比べるときに読み替える（高等学校 → 高校、法人の種類は落とす）
fn org_core(s: &str) -> String {
    let mut s = s.replace("高等学校", "高校").replace("中学校", "中学").replace("小学校", "小学");
    for x in ["株式会社", "有限会社", "合同会社", "一般社団法人", "公益社団法人", "一般財団法人", "公益財団法人", "特定非営利活動法人", "学校法人", "NPO法人", "(株)", "（株）"] {
        s = s.replace(x, "");
    }
    s.chars().filter(|c| !c.is_whitespace() && !matches!(c, '_' | '・' | '-')).collect()
}

fn bigram_dice(a: &[char], b: &[char]) -> f32 {
    if a.len() < 2 || b.len() < 2 {
        return 0.0;
    }
    let ba: Vec<(char, char)> = a.windows(2).map(|w| (w[0], w[1])).collect();
    let mut bb: Vec<(char, char)> = b.windows(2).map(|w| (w[0], w[1])).collect();
    let mut common = 0;
    for x in &ba {
        if let Some(p) = bb.iter().position(|y| y == x) {
            bb.swap_remove(p);
            common += 1;
        }
    }
    2.0 * common as f32 / (a.len() - 1 + b.len() - 1) as f32
}

/// 題名の頭が発行元と同じ（表記の揺れ・誤字を含む）なら、その部分を除く。残りが短すぎるならそのまま
pub fn strip_org_prefix(title: &str, org: &str) -> String {
    let core: Vec<char> = org_core(org).chars().collect();
    if core.len() < 2 {
        return title.to_string();
    }
    let seps = |c: char| c == '_' || c == ' ' || c == '　' || c == '・';
    let tc: Vec<char> = title.chars().collect();
    let finish = |cut: usize| -> Option<String> {
        let rest: String = tc[cut..].iter().collect::<String>().trim_start_matches(|c: char| seps(c) || c == 'の').to_string();
        (rest.chars().count() >= 3).then_some(rest)
    };
    // 1. 区切りまでの最初のかたまりが、発行元に含まれる（例: アクサダイレクト_契約内容証明書）
    if let Some(p) = tc.iter().position(|&c| seps(c)) {
        let head = org_core(&tc[..p].iter().collect::<String>());
        if head.chars().count() >= 2 && org_core(org).contains(&head) {
            if let Some(r) = finish(p) {
                return r;
            }
        }
    }
    // 2. 頭の何文字かが発行元とほぼ同じ（例: 国士舘高校3年3組… / かわさき健づくりセンター女子練習試合）
    let mut best = (0.0f32, 0usize);
    let lo = core.len().saturating_sub(3).max(2);
    for len in lo..=(core.len() + 3).min(tc.len()) {
        let head: Vec<char> = org_core(&tc[..len].iter().collect::<String>()).chars().collect();
        let d = if head == core { 1.0 } else { bigram_dice(&head, &core) };
        if d > best.0 {
            best = (d, len);
        }
    }
    if best.0 >= 0.8 {
        if let Some(r) = finish(best.1) {
            return r;
        }
    }
    title.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_cleanup() {
        assert_eq!(strip_copy_suffix("クラブ交流大会要綱(1)"), "クラブ交流大会要綱");
        assert_eq!(strip_copy_suffix("要綱 （2）"), "要綱");
        assert_eq!(strip_copy_suffix("第(1)版"), "第(1)版");
        assert_eq!(strip_copy_suffix("第2024号(1)"), "第2024号");

        assert_eq!(check_org_kind("サンビーム多摩川管理組合", "官公庁・自治体"), "その他");
        assert_eq!(check_org_kind("東京都高等学校体育連盟", "官公庁・自治体"), "その他");
        assert_eq!(check_org_kind("川崎市立川崎高等学校", "官公庁・自治体"), "学校");
        assert_eq!(check_org_kind("中華郵政", "官公庁・自治体"), "その他");
        assert_eq!(check_org_kind("", "官公庁・自治体"), "その他");
        assert_eq!(check_org_kind("川崎市多摩区", "官公庁・自治体"), "官公庁・自治体");
        assert_eq!(check_org_kind("府中市役所", "官公庁・自治体"), "官公庁・自治体");
        assert_eq!(check_org_kind("神奈川県教育委員会", "官公庁・自治体"), "官公庁・自治体");
        assert_eq!(check_org_kind("渋谷税務署", "官公庁・自治体"), "官公庁・自治体");
        assert_eq!(check_org_kind("田中商事", "企業"), "企業");

        assert_eq!(strip_org_prefix("東京テアトル_住宅変更図", "東京テアトル株式会社"), "住宅変更図");
        assert_eq!(strip_org_prefix("アクサダイレクト_契約時契約内容証明書", "アクサダイレクト総合自動車保険"), "契約時契約内容証明書");
        assert_eq!(strip_org_prefix("国士舘高校3年3組保護者親睦会のご案内", "国士舘高等学校"), "3年3組保護者親睦会のご案内");
        assert_eq!(strip_org_prefix("かわさき健づくりセンター女子練習試合", "かわさき健康づくりセンター"), "女子練習試合");
        // 重ならないもの・残りが短すぎるものはそのまま
        assert_eq!(strip_org_prefix("令和6年度インテグリティ研修会案内", "一般社団法人徳島県バスケットボール協会"), "令和6年度インテグリティ研修会案内");
        assert_eq!(strip_org_prefix("田中商事御中", "田中商事"), "田中商事御中");
        assert_eq!(strip_org_prefix("東京都高校バスケットボール大会日程表", "東京都高等学校体育連盟"), "東京都高校バスケットボール大会日程表");
    }

    #[test]
    fn sanitize_basic() {
        assert_eq!(sanitize("  a b: c?*  ").as_deref(), Some("a_b_c"));
        assert_eq!(sanitize("\"報告書\"\n解説").as_deref(), Some("報告書"));
        assert_eq!(sanitize("..."), None);
        assert_eq!(sanitize("con").as_deref(), Some("con_"));
        assert_eq!(sanitize("株式会社ミライ技研, 合同会社サンプル_契約書").as_deref(), Some("株式会社ミライ技研・合同会社サンプル_契約書"));
        assert_eq!(sanitize("A社，B社").as_deref(), Some("A社・B社"));
        assert_eq!(sanitize("Tokyo, Japan trip").as_deref(), Some("Tokyo_Japan_trip"));
    }

    fn f(title: &str, t: &str, date: &str, org: &str) -> Fields {
        Fields { title: title.into(), doc_type: t.into(), date: date.into(), org: org.into(), ..Default::default() }
    }

    #[test]
    fn date_not_duplicated() {
        assert_eq!(strip_same_date("2026年10月8日ミーティングノート", "20261008"), "ミーティングノート");
        assert_eq!(strip_same_date("2026年10月8日の会議メモ", "20261008"), "会議メモ");
        assert_eq!(strip_same_date("議事録_2026-10-08", "20261008"), "議事録");
        assert_eq!(strip_same_date("20261008_定例会", "20261008"), "定例会");
        assert_eq!(strip_same_date("2026年10月 月次報告", "202610"), "月次報告");
        // 意味のある続き・違う日付・年度は残す
        assert_eq!(strip_same_date("リース料請求書（2026年9月分）", "202609"), "リース料請求書（2026年9月分）");
        assert_eq!(strip_same_date("2026年度第3四半期売上報告書", "202609"), "2026年度第3四半期売上報告書");
        assert_eq!(strip_same_date("2026年10月9日打合せ", "20261008"), "2026年10月9日打合せ");
        // 消すと空になるなら残す
        assert_eq!(strip_same_date("2026年10月8日", "20261008"), "2026年10月8日");
        // テンプレートに {date} があるときだけ
        let x = f("2026年10月8日ミーティングノート", "", "20261008", "");
        assert_eq!(render("{date}_{title}", &x, "o", DateStyle::Compact), "20261008_ミーティングノート");
        assert_eq!(render("{title}", &x, "o", DateStyle::Compact), "2026年10月8日ミーティングノート");
    }

    #[test]
    fn simplified_chinese() {
        assert!(has_simplified_chinese("2026年10月8日会议笔记"));
        assert!(!has_simplified_chinese("第5回営業戦略会議議事録"));
        assert!(!has_simplified_chinese("事務機器リース料請求書"));
        let mut x = f("会议笔记", "メモ", "20261008", "");
        x.confidence = "high".into();
        let a = assess(&x, 500, false, false, false);
        assert_eq!(a.level, Confidence::Low);
        assert!(a.hold.is_some());
    }

    #[test]
    fn type_coercion() {
        let ch: Vec<String> = DEFAULT_TYPES.iter().map(|s| s.to_string()).chain(["経費".to_string()]).collect();
        assert_eq!(coerce_type("請求書", &ch, false), "請求書");
        assert_eq!(coerce_type("Invoice", &ch, false), "請求書");
        assert_eq!(coerce_type("Meeting Notes", &ch, false), "議事録");
        assert_eq!(coerce_type("ガイド", &ch, false), "マニュアル");
        assert_eq!(coerce_type("保守契約書", &ch, false), "契約書");
        assert_eq!(coerce_type("経費精算書", &ch, false), "精算書");
        // 既存フォルダ（候補に追加されたもの）も一致すればそのまま
        assert_eq!(coerce_type("経費", &ch, false), "経費");
        // 当てはまらないもの
        assert_eq!(coerce_type("年賀状", &ch, false), "その他");
        assert_eq!(coerce_type("年賀状", &ch, true), "年賀状");
        // 空はそのまま（フォルダは未分類になる）
        assert_eq!(coerce_type("", &ch, false), "");
        // 題名からの推定は末尾一致のみ
        assert_eq!(type_from_title("Webシステム保守業務委託契約書", &ch).as_deref(), Some("契約書"));
        assert_eq!(type_from_title("請求書の書き方", &ch), None);
    }

    #[test]
    fn date_validation() {
        assert_eq!(normalize_date("2026-11-31"), "202611");
        assert_eq!(normalize_date("20240229"), "20240229");
        assert_eq!(normalize_date("20250229"), "202502");
        assert_eq!(normalize_date("202613"), "");
        assert_eq!(normalize_date("2026-10-08"), "20261008");
    }

    #[test]
    fn folder_template() {
        let x = f("見積書", "見積書", "2024-03-15", "山田商事");
        assert_eq!(render_folder("{type}/{year}", &x), PathBuf::from("見積書").join("2024"));
        assert_eq!(render_folder("{year}/{month}_{org}", &x), PathBuf::from("2024").join("03_山田商事"));
        // 末尾が空なら省く、途中が空なら未分類、全部空なら未分類
        let y = f("メモ", "", "2024", "");
        assert_eq!(render_folder("{type}/{year}", &f("x", "請求書", "", "")), PathBuf::from("請求書"));
        assert_eq!(render_folder("{type}/{org}", &f("x", "", "", "A社")), PathBuf::from(UNSORTED).join("A社"));
        assert_eq!(render_folder("{type}", &y), PathBuf::from(UNSORTED));
        // パスとして危険な文字は落とす
        assert_eq!(render_folder("{org}", &f("x", "", "", "A/B:社")), PathBuf::from("AB社"));
    }

    #[test]
    fn confidence_rules() {
        let mut x = f("Webサイト改修見積書", "見積書", "20240315", "山田商事");
        x.confidence = "high".into();
        let a = assess(&x, 500, false, false, false);
        assert_eq!((a.score, a.level, a.hold.is_none()), (92, Confidence::High, true));
        // 本文がほぼ無い → 保持
        assert!(assess(&x, 5, true, false, false).hold.is_some());
        // 画像モデルが見ていれば本文が無くても下げない
        assert_eq!(assess(&x, 0, true, true, false).level, Confidence::High);
        // 汎用的な題名 → 保持
        let mut g = f("資料", "資料", "", "");
        g.confidence = "high".into();
        assert!(assess(&g, 500, false, false, false).hold.is_some());
        // 日付も種別も取れない → 保持
        let mut n = f("会議のメモ書き", "", "", "");
        n.confidence = "high".into();
        assert!(assess(&n, 500, false, false, false).hold.is_some());
        // 日付のないマニュアルは保持にしない（確度は少し下がる）
        let mut m = f("Rust所有権入門", "資料", "", "");
        m.confidence = "high".into();
        let a = assess(&m, 500, false, false, false);
        assert!(a.hold.is_none());
        assert_eq!(a.level, Confidence::Medium);
        // モデルが「読めない」と言ったら保持
        let mut l = x.clone();
        l.confidence = "low".into();
        assert!(assess(&l, 500, false, false, false).hold.is_some());
        // 写真は撮影情報があれば日付・種別がなくても保持にしない
        let mut p = f("夕日", "", "", "");
        p.confidence = "high".into();
        assert!(assess(&p, 0, true, true, true).hold.is_none());
    }

    #[test]
    fn render_template() {
        let x = f("Webサイト改修見積書", "見積書", "2024-03-15", "山田商事");
        assert_eq!(render("{date}_{title}", &x, "o", DateStyle::Compact), "20240315_Webサイト改修見積書");
        // 題名に含まれない org は別に付く。type は題名に含まれるので省かれる
        assert_eq!(render("{date}_{org}_{type}_{title}", &x, "o", DateStyle::Compact), "20240315_山田商事_Webサイト改修見積書");
        // 日付が空なら区切りも消える
        let y = f("議事録", "", "", "");
        assert_eq!(render("{date}_{title}", &y, "o", DateStyle::Compact), "議事録");
        assert_eq!(render("【{type}】{title}_{org}", &y, "o", DateStyle::Compact), "議事録");
        assert_eq!(render("{orig}_{title}", &y, "scan001", DateStyle::Compact), "scan001_議事録");
        // 仕様の既定: 日付は YYYY-MM-DD
        assert_eq!(render("{date}_{org}_{title}", &x, "o", DateStyle::Hyphen), "2024-03-15_山田商事_Webサイト改修見積書");
        assert_eq!(render("{date}_{title}", &f("月次報告", "", "202609", ""), "o", DateStyle::Hyphen), "2026-09_月次報告");
    }

    #[test]
    fn conforming_names() {
        assert!(is_conforming_name("2026-11-25_IMSクリニック_健康診断結果"));
        assert!(is_conforming_name("20261125_田中商事_請求書"));
        assert!(is_conforming_name("2026-11_月次報告"));
        assert!(!is_conforming_name("scan_20261129"));
        assert!(!is_conforming_name("2026-11-25"));
        assert!(!is_conforming_name("IMG_4821"));
    }

    #[test]
    fn parse_fields_json_and_plain() {
        let p = parse_fields("```json\n{\"title\":\"請求書\",\"type\":\"請求書\",\"date\":\"20261001\",\"org\":null,\"place\":\"\"}\n```");
        assert_eq!(p.title, "請求書");
        assert_eq!(p.date, "20261001");
        assert_eq!(p.org, "");
        assert_eq!(parse_fields("ただの名前").title, "ただの名前");
    }

    #[test]
    fn sanitize_truncates() {
        let long = "あ".repeat(200);
        assert_eq!(sanitize(&long).unwrap().chars().count(), MAX_STEM_CHARS);
    }
}

