//! 整理ルールの提案。適用したファイルの記録（種別・発行元・最終的に置いたフォルダ・手で行き先を変えたか）を
//! 今のルールと照らし合わせ、「ルールを足す・直す・止める」案を作る。
//! 数えるのはこのプログラム。LLM は、似た種別をまとめてルール名・フォルダ名を考えるところだけに使う（refine_*）。
//! 記録の保存先: %LOCALAPPDATA%\autoname\decisions.jsonl（手元のみ。外部には送らない）

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::naming::Fields;
use crate::rules::{self, MatchInput, Rule, RuleSet};

/// 記録はこの件数まで残す（古いものから捨てる）
const MAX_KEEP: usize = 3000;
/// ルールに合わないファイルを、手で同じフォルダへこの回数以上移したら提案する
const MIN_MANUAL: usize = 2;
/// どのルールにも当たらない種別がこの件数以上あれば提案する
const MIN_UNRULED: usize = 3;
/// 「使われていないルール」を指摘するのに要る記録の件数
const MIN_FOR_UNUSED: usize = 50;
/// 提案の根拠として見せるファイル名の数
const EXAMPLES: usize = 3;

/// 適用した1件の記録
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Record {
    /// UNIX 秒
    pub when: u64,
    /// 適用後のファイル名
    pub file: String,
    pub is_image: bool,
    pub fields: Fields,
    /// 解析したときに一致したルール
    pub rule: Option<String>,
    /// 最終的に置いたフォルダ
    pub dir: PathBuf,
    /// 元のフォルダ
    pub src_dir: PathBuf,
    /// 行き先を手で選んだ
    pub manual: bool,
}

fn path() -> PathBuf {
    crate::data_dir().join("decisions.jsonl")
}

fn dismissed_path() -> PathBuf {
    crate::data_dir().join("suggest_dismissed.json")
}

pub fn load() -> Vec<Record> {
    fs::read_to_string(path()).map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

fn save_all(all: &[Record]) -> std::io::Result<()> {
    let p = path();
    fs::create_dir_all(p.parent().unwrap())?;
    let tmp = p.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    for r in all {
        writeln!(f, "{}", serde_json::to_string(r).unwrap_or_default())?;
    }
    drop(f);
    fs::rename(tmp, p)
}

/// 1件追記する。多くなりすぎたら古いものを捨てる
pub fn record(r: Record) -> std::io::Result<()> {
    let p = path();
    fs::create_dir_all(p.parent().unwrap())?;
    {
        let mut f = fs::OpenOptions::new().create(true).append(true).open(&p)?;
        writeln!(f, "{}", serde_json::to_string(&r).unwrap_or_default())?;
    }
    let all = load();
    if all.len() > MAX_KEEP + MAX_KEEP / 5 {
        save_all(&all[all.len() - MAX_KEEP..])?;
    }
    Ok(())
}

/// 元に戻したものは記録から外す（間違いだった操作を根拠にしない）
pub fn forget(applied: &Path) {
    let all = load();
    let key = path_key(applied);
    let kept: Vec<Record> = all.iter().filter(|r| path_key(&r.dir.join(&r.file)) != key).cloned().collect();
    if kept.len() != all.len() {
        let _ = save_all(&kept);
    }
}

pub fn clear() {
    let _ = fs::remove_file(path());
    let _ = fs::remove_file(dismissed_path());
}

pub fn dismissed() -> Vec<String> {
    fs::read_to_string(dismissed_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// 「今後出さない」にした提案（id は "|" 区切りのキーの並び）
pub fn dismiss(id: &str) -> std::io::Result<()> {
    let mut d = dismissed();
    for k in id.split('|') {
        if !d.iter().any(|x| x == k) {
            d.push(k.to_string());
        }
    }
    let p = dismissed_path();
    fs::create_dir_all(p.parent().unwrap())?;
    fs::write(p, serde_json::to_string(&d).unwrap_or_default())
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase().trim_end_matches('\\').to_string()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

fn norm(s: &str) -> String {
    s.nfkc().collect::<String>().trim().to_lowercase()
}

/// 提案の材料にしない種別
fn is_vague_type(t: &str) -> bool {
    let t = t.trim();
    t.is_empty() || ["その他", "不明", "なし", "unknown", "other", crate::installer::TYPE].iter().any(|v| norm(v) == norm(t))
}

/// フォルダ名に使えない文字を除き、長さを抑える
fn folder_name(s: &str) -> String {
    let s: String = s.chars().filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') && !c.is_control()).collect();
    s.trim().trim_end_matches('.').chars().take(30).collect()
}

/// 実際のフォルダを、ルールの移動先の書き方にする（例: C:\Users\me\Documents\車 → {documents}/車）
pub fn dest_token(dir: &Path) -> String {
    for (tok, p, _) in rules::known_folders() {
        if let Some(p) = p {
            if let Ok(rel) = dir.strip_prefix(&p) {
                let rel: Vec<String> = rel.iter().map(|s| s.to_string_lossy().into_owned()).collect();
                return if rel.is_empty() { tok.to_string() } else { format!("{}/{}", tok, rel.join("/")) };
            }
        }
    }
    dir.to_string_lossy().replace('\\', "/")
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    /// 「今後出さない」用の識別子。"|" 区切りのキーの並び
    pub id: String,
    /// new（ルールを足す）/ addType（既存ルールに種別を足す）/ dest（行き先を変える）/ disable（止める）
    pub kind: String,
    /// 一覧の見出し
    pub title: String,
    /// 提案の理由
    pub why: String,
    /// 根拠のファイル名（新しい順）
    pub examples: Vec<String>,
    pub count: usize,
    /// 足す・直したあとのルール（disable は止めたあと）
    pub rule: Rule,
    /// 対象の既存ルールの id（new は None）
    pub target: Option<String>,
    /// LLM でまとめ直してよい（どのルールにも当たらない種別から作った新ルール）
    pub refinable: bool,
    /// 画面表示用: ルールの条件と移動先
    pub cond: String,
    pub dest_label: String,
}

/// 並べ替えと、画面表示用の項目の埋め込み
fn finish(mut v: Vec<Proposal>) -> Vec<Proposal> {
    for p in &mut v {
        p.cond = p.rule.describe();
        p.dest_label = rules::dest_display(&p.rule.dest);
    }
    // 根拠の多い順。止める提案は最後
    v.sort_by(|a, b| (a.kind == "disable").cmp(&(b.kind == "disable")).then(b.count.cmp(&a.count)));
    v
}

/// 今のルールで、記録がどのルールに当たるか（本文は残していないので、解析時の一致も手がかりにする）
fn matched_rule(rs: &RuleSet, r: &Record) -> Option<usize> {
    let m = MatchInput { fields: &r.fields, text: "", file_name: &r.file, is_image: r.is_image };
    rs.rules.iter().position(|x| x.matches(&m).is_some()).or_else(|| {
        let id = r.rule.as_deref()?;
        rs.rules.iter().position(|x| x.on && x.id == id)
    })
}

fn moved_by_hand(r: &Record) -> bool {
    r.manual && !same_dir(&r.dir, &r.src_dir)
}

fn examples(recs: &[&Record]) -> Vec<String> {
    let mut v: Vec<&&Record> = recs.iter().collect();
    v.sort_by(|a, b| b.when.cmp(&a.when));
    let mut out: Vec<String> = Vec::new();
    for r in v {
        if !out.contains(&r.file) {
            out.push(r.file.clone());
        }
        if out.len() >= EXAMPLES {
            break;
        }
    }
    out
}

/// 種別を多い順に（言い換えの揺れは大文字小文字・全角半角だけそろえる）
fn types_by_count(recs: &[&Record]) -> Vec<(String, usize)> {
    let mut m: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for r in recs {
        let t = r.fields.doc_type.trim();
        if is_vague_type(t) {
            continue;
        }
        m.entry(norm(t)).or_insert_with(|| (t.to_string(), 0)).1 += 1;
    }
    let mut v: Vec<(String, usize)> = m.into_values().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v
}

/// すべての記録で同じ発行元なら、それを返す
fn common_org(recs: &[&Record]) -> Option<String> {
    let first = recs.first()?.fields.org.trim();
    (!first.is_empty() && recs.iter().all(|r| norm(&r.fields.org) == norm(first))).then(|| first.to_string())
}

fn quoted(v: &[String]) -> String {
    v.iter().map(|s| format!("「{}」", s)).collect::<Vec<_>>().join("")
}

/// 記録と今のルールから提案を作る。「今後出さない」にしたものは除く
pub fn propose(recs: &[Record], rs: &RuleSet, dismissed: &[String]) -> Vec<Proposal> {
    let hits: Vec<Option<usize>> = recs.iter().map(|r| matched_rule(rs, r)).collect();
    let mut out: Vec<Proposal> = Vec::new();
    let mut used_types: HashSet<String> = HashSet::new();

    // 1. ルールは当たったのに、毎回その行き先ではない同じフォルダへ手で移している → 行き先を変える
    let mut by_rule_dir: BTreeMap<(usize, String), Vec<&Record>> = BTreeMap::new();
    for (r, h) in recs.iter().zip(&hits) {
        let Some(i) = *h else { continue };
        if moved_by_hand(r) && !same_dir(&rules::resolve_dest(&rs.rules[i].dest, &r.fields), &r.dir) {
            by_rule_dir.entry((i, path_key(&r.dir))).or_default().push(r);
        }
    }
    for ((i, _), g) in &by_rule_dir {
        let total = hits.iter().filter(|h| **h == Some(*i)).count();
        if g.len() < MIN_MANUAL || g.len() * 2 < total {
            continue;
        }
        let rule = &rs.rules[*i];
        let mut new = rule.clone();
        new.dest = dest_token(&g[0].dir);
        let label = rules::dest_label(&g[0].dir);
        out.push(Proposal {
            id: format!("dest:{}:{}", rule.id, path_key(&g[0].dir)),
            kind: "dest".into(),
            title: format!("行き先を「{}」に変える", label),
            why: format!(
                "「{}」に当たった {} 件のうち {} 件を、ルールの行き先「{}」ではなく、手で「{}」へ移しています。",
                rule.describe(),
                total,
                g.len(),
                rules::dest_display(&rule.dest),
                label
            ),
            examples: examples(g),
            count: g.len(),
            rule: new,
            target: Some(rule.id.clone()),
            refinable: false,
            cond: String::new(),
            dest_label: String::new(),
        });
    }

    // 2. どのルールにも当たらないのに、手で同じフォルダへ移している → 新しいルールか、そこへ行く既存ルールに種別を足す
    let mut by_dir: BTreeMap<String, Vec<&Record>> = BTreeMap::new();
    for (r, h) in recs.iter().zip(&hits) {
        if h.is_none() && moved_by_hand(r) {
            by_dir.entry(path_key(&r.dir)).or_default().push(r);
        }
    }
    for (key, g) in &by_dir {
        if g.len() < MIN_MANUAL {
            continue;
        }
        let dir = &g[0].dir;
        let label = rules::dest_label(dir);
        let types: Vec<String> = types_by_count(g).into_iter().map(|(t, _)| t).take(6).collect();
        let org = if types.is_empty() { common_org(g) } else { None };
        if types.is_empty() && org.is_none() {
            continue;
        }
        for t in &types {
            used_types.insert(norm(t));
        }
        let what = if types.is_empty() { format!("発行元「{}」", org.as_deref().unwrap_or("")) } else { format!("種別{}", quoted(&types)) };
        let why = format!("どのルールにも当たらない{}のファイル {} 件を、手で「{}」へ移しています。", what, g.len(), label);
        // そのフォルダへ行く既存ルールがあれば、そこに足す
        let target = rs.rules.iter().position(|x| x.on && g.iter().any(|r| same_dir(&rules::resolve_dest(&x.dest, &r.fields), dir)));
        if let Some(i) = target {
            let rule = &rs.rules[i];
            let mut new = rule.clone();
            for t in &types {
                if !new.types.iter().any(|x| norm(x) == norm(t)) {
                    new.types.push(t.clone());
                }
            }
            if let Some(o) = &org {
                if !new.keywords.iter().any(|x| norm(x) == norm(o)) {
                    new.keywords.push(o.clone());
                }
            }
            out.push(Proposal {
                id: format!("add:{}:{}", rule.id, key),
                kind: "addType".into(),
                title: format!("「{}」のルールに{}を足す", label, what),
                why,
                examples: examples(g),
                count: g.len(),
                rule: new,
                target: Some(rule.id.clone()),
                refinable: false,
                cond: String::new(),
                dest_label: String::new(),
            });
        } else {
            let rule = Rule {
                types: types.clone(),
                keywords: org.clone().into_iter().collect(),
                images_only: g.iter().all(|r| r.is_image) && types.is_empty(),
                dest: dest_token(dir),
                ..Default::default()
            };
            out.push(Proposal {
                id: format!("dir:{}", key),
                kind: "new".into(),
                title: format!("{}を「{}」へ振り分けるルール", what, label),
                why,
                examples: examples(g),
                count: g.len(),
                rule,
                target: None,
                refinable: false,
                cond: String::new(),
                dest_label: String::new(),
            });
        }
    }

    // 3. どのルールにも当たらない種別がよく出る → その種別のフォルダを作るルール
    let unruled: Vec<&Record> = recs.iter().zip(&hits).filter(|(r, h)| h.is_none() && !moved_by_hand(r)).map(|(r, _)| r).collect();
    for (t, n) in types_by_count(&unruled) {
        if n < MIN_UNRULED || used_types.contains(&norm(&t)) {
            continue;
        }
        let g: Vec<&Record> = unruled.iter().copied().filter(|r| norm(&r.fields.doc_type) == norm(&t)).collect();
        let folder = folder_name(&t);
        let rule = Rule { types: vec![t.clone()], dest: format!("{{documents}}/{}", folder), ..Default::default() };
        out.push(Proposal {
            id: format!("type:{}", norm(&t)),
            kind: "new".into(),
            title: format!("種別「{}」を「{}」へ振り分けるルール", t, rules::dest_display(&rule.dest)),
            why: format!("種別「{}」のファイルが {} 件ありましたが、どのルールにも当たらず、移動していません。", t, n),
            examples: examples(&g),
            count: n,
            rule,
            target: None,
            refinable: true,
            cond: String::new(),
            dest_label: String::new(),
        });
    }

    // 4. 長く当たっていないルール → 止める
    for (i, rule) in rs.rules.iter().enumerate() {
        if !rule.on {
            continue;
        }
        // 自分で足したルールは、足したあとの記録だけで数える
        let since = rule.id.strip_prefix("user-").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let seen = recs.iter().filter(|r| r.when >= since).count();
        let used = recs.iter().zip(&hits).any(|(r, h)| *h == Some(i) || r.rule.as_deref() == Some(rule.id.as_str()));
        if seen < MIN_FOR_UNUSED || used {
            continue;
        }
        let mut new = rule.clone();
        new.on = false;
        out.push(Proposal {
            id: format!("off:{}", rule.id),
            kind: "disable".into(),
            title: format!("「{}」のルールを無効にする", rules::dest_display(&rule.dest)),
            why: format!("直近 {} 件の整理で、一度も当たっていません（{}）。消さずに無効にするだけなので、あとで戻せます。", seen, rule.describe()),
            examples: Vec::new(),
            count: 0,
            rule: new,
            target: Some(rule.id.clone()),
            refinable: false,
            cond: String::new(),
            dest_label: String::new(),
        });
    }

    out.retain(|p| !p.id.split('|').any(|k| dismissed.iter().any(|d| d == k)));
    finish(out)
}

// ---------------------------------------------------------------- LLM でまとめる

/// LLM に渡すプロンプト（system, user）。まとめられる提案が2つ未満なら None
pub fn refine_prompt(props: &[Proposal], rs: &RuleSet) -> Option<(String, String)> {
    let items: Vec<(usize, &Proposal)> = props.iter().enumerate().filter(|(_, p)| p.refinable).collect();
    if items.is_empty() {
        return None;
    }
    let existing: Vec<String> = rs.rules.iter().filter(|r| r.on).map(|r| rules::dest_display(&r.dest)).collect();
    let system = "あなたはファイル整理の専門家です。ユーザーの「ドキュメント」フォルダに、新しく振り分け用のフォルダを作ります。\n\
渡された文書の種別の一覧を、同じフォルダに入れるのが自然なものどうしでまとめ、各まとまりにフォルダ名と短い説明を付けてください。\n\
次のJSONだけを出力すること: {\"groups\": [{\"items\": [番号, ...], \"folder\": フォルダ名, \"note\": 説明}]}\n\
ルール: 番号は一覧の番号をそのまま使い、どの番号も必ずちょうど1つのまとまりに入れる。無理にまとめず、関係の薄いものは別のまとまりにする。\
folder は日本語で2〜10文字程度、一般的で分かりやすい名前（例: 車・バイク、学校、住まい）。既存のフォルダと同じ名前は避ける。\
note は何を入れるフォルダかを20字以内で（例: 車検証・自動車税の書類）。"
        .to_string();
    let mut user = String::from("【既存のフォルダ】\n");
    user.push_str(&if existing.is_empty() { "（なし）".to_string() } else { existing.join("、") });
    user.push_str("\n【種別の一覧】\n");
    for (n, (_, p)) in items.iter().enumerate() {
        user.push_str(&format!("{}. {}（{}件。例: {}）\n", n + 1, p.rule.types.join("・"), p.count, p.examples.join("、")));
    }
    Some((system, user))
}

#[derive(Deserialize)]
struct Groups {
    groups: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    #[serde(default)]
    items: Vec<serde_json::Value>,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    note: String,
}

/// LLM の答えで、まとめられる提案をまとめ直す。答えがおかしければ元のまま
pub fn refine_apply(props: Vec<Proposal>, answer: &str) -> Vec<Proposal> {
    let text = answer.trim().trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim();
    let Ok(g) = serde_json::from_str::<Groups>(text) else { return props };
    let idx: Vec<usize> = props.iter().enumerate().filter(|(_, p)| p.refinable).map(|(i, _)| i).collect();
    let mut taken = vec![false; idx.len()];
    let mut merged: Vec<Proposal> = Vec::new();
    for grp in g.groups {
        // 番号は 1 から。数字の文字列でも受ける
        let members: Vec<usize> = grp
            .items
            .iter()
            .filter_map(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
            .filter_map(|n| (n as usize).checked_sub(1))
            .filter(|&n| n < idx.len() && !taken[n])
            .collect();
        if members.is_empty() {
            continue;
        }
        for &n in &members {
            taken[n] = true;
        }
        let ps: Vec<&Proposal> = members.iter().map(|&n| &props[idx[n]]).collect();
        let folder = folder_name(&grp.folder);
        let mut p = ps[0].clone();
        if ps.len() > 1 {
            p.id = ps.iter().map(|x| x.id.as_str()).collect::<Vec<_>>().join("|");
            p.rule.types = ps.iter().flat_map(|x| x.rule.types.clone()).collect();
            p.count = ps.iter().map(|x| x.count).sum();
            p.examples = ps.iter().flat_map(|x| x.examples.clone()).take(EXAMPLES).collect();
            p.why = format!(
                "種別{}のファイルが合わせて {} 件ありましたが、どのルールにも当たらず、移動していません。",
                quoted(&p.rule.types),
                p.count
            );
        }
        if !folder.is_empty() {
            p.rule.dest = format!("{{documents}}/{}", folder);
        }
        let note: String = grp.note.trim().chars().take(40).collect();
        if !note.is_empty() {
            p.rule.note = note;
        }
        p.title = format!("種別{}を「{}」へ振り分けるルール", quoted(&p.rule.types), rules::dest_display(&p.rule.dest));
        merged.push(p);
    }
    // 答えに入っていなかったものは元のまま
    for (n, &i) in idx.iter().enumerate() {
        if !taken[n] {
            merged.push(props[i].clone());
        }
    }
    let mut out: Vec<Proposal> = props.into_iter().filter(|p| !p.refinable).collect();
    out.extend(merged);
    finish(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(file: &str, t: &str, dir: &Path, src: &Path, manual: bool) -> Record {
        Record {
            when: 1,
            file: file.into(),
            fields: Fields { doc_type: t.into(), ..Default::default() },
            dir: dir.to_path_buf(),
            src_dir: src.to_path_buf(),
            manual,
            ..Default::default()
        }
    }

    #[test]
    fn proposes_from_hand_moves_and_frequent_types() {
        let rs = RuleSet::defaults();
        let dl = PathBuf::from("C:/dl");
        let car = dirs::document_dir().unwrap().join("車");
        let mut recs = vec![
            rec("a.pdf", "車検証", &car, &dl, true),
            rec("b.pdf", "自動車税納税証明書", &car, &dl, true),
        ];
        for i in 0..3 {
            recs.push(rec(&format!("s{}.pdf", i), "成績表", &dl, &dl, false));
        }
        // 請求書のルールは当たるのに、毎回同じ別フォルダへ移している
        let other = PathBuf::from("D:/経理");
        for i in 0..2 {
            recs.push(rec(&format!("i{}.pdf", i), "請求書", &other, &dl, true));
        }
        let ps = propose(&recs, &rs, &[]);
        let kinds: Vec<&str> = ps.iter().map(|p| p.kind.as_str()).collect();
        assert!(kinds.contains(&"new") && kinds.contains(&"dest"), "{:?}", kinds);
        let car_rule = ps.iter().find(|p| p.id.starts_with("dir:")).unwrap();
        assert_eq!(car_rule.rule.dest, "{documents}/車");
        assert_eq!(car_rule.rule.types.len(), 2);
        let grades = ps.iter().find(|p| p.id == "type:成績表").unwrap();
        assert_eq!(grades.count, 3);
        let dest = ps.iter().find(|p| p.kind == "dest").unwrap();
        assert_eq!(dest.rule.dest, "D:/経理");
        // 今後出さないにしたものは出ない
        let ps2 = propose(&recs, &rs, &["type:成績表".to_string()]);
        assert!(!ps2.iter().any(|p| p.id == "type:成績表"));
        // ルールを足したあとは、もう提案しない
        let mut rs2 = rs.clone();
        rs2.rules.push(car_rule.rule.clone());
        assert!(!propose(&recs, &rs2, &[]).iter().any(|p| p.id.starts_with("dir:")));
    }

    /// 実際のエンジンで、まとめ方を確かめる: AUTONAME_TEST_LLM=http://127.0.0.1:ポート
    #[test]
    #[ignore]
    fn real_refine() {
        let Ok(url) = std::env::var("AUTONAME_TEST_LLM") else { return };
        let dl = PathBuf::from("C:/dl");
        let mut recs = Vec::new();
        for (t, n) in [("車検証", 3), ("自動車税納税通知書", 4), ("成績表", 3), ("時間割", 5), ("学校だより", 6), ("取扱説明書", 3), ("賃貸借契約更新のお知らせ", 3), ("レシピ", 4)] {
            for i in 0..n {
                recs.push(rec(&format!("{}_{}.pdf", t, i), t, &dl, &dl, false));
            }
        }
        let rs = RuleSet::defaults();
        let ps = propose(&recs, &rs, &[]);
        let (sys, user) = refine_prompt(&ps, &rs).unwrap();
        println!("{}", user);
        let t = std::time::Instant::now();
        let a = crate::llm::chat_json(&url, "", &sys, &user, 600).unwrap();
        println!("--- {:.1}s\n{}\n---", t.elapsed().as_secs_f32(), a);
        for p in refine_apply(ps, &a) {
            println!("[{}] {} / {} / {}", p.kind, p.title, p.rule.note, p.id);
        }
    }

    #[test]
    fn refine_merges_groups() {
        let mk = |t: &str, n: usize| Proposal {
            id: format!("type:{}", t),
            kind: "new".into(),
            title: String::new(),
            why: String::new(),
            examples: vec![format!("{}.pdf", t)],
            count: n,
            rule: Rule { types: vec![t.into()], dest: format!("{{documents}}/{}", t), ..Default::default() },
            target: None,
            refinable: true,
            cond: String::new(),
            dest_label: String::new(),
        };
        let ps = vec![mk("成績表", 3), mk("時間割", 4), mk("車検証", 5)];
        let out = refine_apply(ps.clone(), r#"{"groups":[{"items":[1,2],"folder":"学校","note":"成績表・時間割"},{"items":["3"],"folder":"車/バイク","note":""}]}"#);
        assert_eq!(out.len(), 2);
        let school = out.iter().find(|p| p.rule.types.len() == 2).unwrap();
        assert_eq!(school.rule.dest, "{documents}/学校");
        assert_eq!(school.count, 7);
        assert_eq!(school.id, "type:成績表|type:時間割");
        assert!(out.iter().any(|p| p.rule.dest == "{documents}/車バイク"));
        // 壊れた答えなら元のまま
        assert_eq!(refine_apply(ps, "nope").len(), 3);
    }
}
