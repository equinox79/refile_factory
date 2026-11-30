use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use clap::{Parser, ValueEnum};
use comfy_table::presets::UTF8_FULL_CONDENSED;
use comfy_table::{ContentArrangement, Table};

use autoname::history;
use autoname::llm::{self, Namer};
use autoname::naming::DateStyle;
use autoname::plan::{self, collect_files, PlanOpts, Planned, Status};
use autoname::rules::{self, RuleSet};

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Backend {
    /// 組み込み(candle, CPU のみ, 完全オフライン・遅い)
    Candle,
    /// ローカルの Ollama サーバー (既定。GPU 利用で高速)
    Ollama,
    /// Claude API (外部送信あり・開発用。要 ANTHROPIC_API_KEY)
    Claude,
}

#[derive(Parser, Debug)]
#[command(name = "autoname", version, about = "文書の中身を読んで、改名と振り分けを提案するCLI（解析はローカル）")]
struct Cli {
    /// 対象のファイル / ディレクトリ / ワイルドカード (例: C:\docs\*.pdf)。複数指定可
    #[arg(value_name = "PATH")]
    paths: Vec<String>,

    /// 提案どおりに実際に改名（＋振り分け）する（未指定なら提案の表示のみ）
    #[arg(short, long)]
    rename: bool,

    /// 確認プロンプトを省略
    #[arg(short, long)]
    yes: bool,

    /// 改名を元に戻す。ID 省略で直近の適用分をまとめて、ID 指定でその1件（ID は --history で確認）
    #[arg(long, value_name = "ID", num_args = 0..=1, default_missing_value = "0")]
    undo: Option<u64>,

    /// 履歴（改名・スキップ・元に戻し）を表示する
    #[arg(long)]
    history: bool,

    /// 整理ルールで振り分け先フォルダも決める（ルールは --rules で確認）
    #[arg(short = 's', long)]
    sort: bool,

    /// 整理ルールの一覧と保存場所を表示する
    #[arg(long)]
    rules: bool,

    /// 移動先フォルダが無いとき作らない（そのルールでは移動しない）
    #[arg(long)]
    no_create_dirs: bool,

    /// 推論バックエンド
    #[arg(long, value_enum, default_value_t = Backend::Ollama)]
    backend: Backend,

    /// モデル。ollama: モデル名 (既定 qwen3.5:4b)、candle: 0.5b / 1.5b / 3b
    #[arg(long)]
    model: Option<String>,

    /// Ollama のURL
    #[arg(long, default_value = "http://localhost:11434")]
    ollama_url: String,

    /// スキャン/画像を読む画像対応モデル（省略時は --model と同じ。qwen3.5:4b は画像も読める）
    #[arg(long)]
    vision_model: Option<String>,

    /// 画像対応モデルを使わず、OCRテキストだけで命名する
    #[arg(long)]
    no_vision: bool,

    /// 命名テンプレート。変数: {date} {title} {type} {org} {place} {orig}
    #[arg(short = 't', long, default_value = autoname::naming::DEFAULT_TEMPLATE)]
    template: String,

    /// 日付を 20261125 の形にする（既定は 2026-11-25）
    #[arg(long)]
    compact_date: bool,

    /// 実行対象にする確度のしきい値（%）。これ未満の提案は表示のみ
    #[arg(long, default_value_t = 70, value_parser = clap::value_parser!(u8).range(0..=100))]
    threshold: u8,

    /// すでに「日付_…」の規則どおりの名前のファイルも提案する
    #[arg(long)]
    include_conforming: bool,

    /// 先頭から N 件だけ処理する
    #[arg(short = 'n', long = "limit", value_name = "N")]
    limit: Option<usize>,

    /// 処理内容を詳細表示（使用デバイス、トークン数、速度など）
    #[arg(short, long)]
    verbose: bool,

    /// モデルに渡す本文の最大文字数
    #[arg(long, default_value_t = 600)]
    max_chars: usize,
}

/// 既定のモデル（文章・画像の両方を読める 4B）
const DEFAULT_OLLAMA_MODEL: &str = "qwen3.5:4b";

struct Item {
    src: PathBuf,
    status: Status,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if let Some(id) = cli.undo {
        if id == 0 {
            for m in history::undo_last_batch()? {
                println!("  {}", m);
            }
        } else {
            let p = history::undo(id)?;
            println!("元に戻しました: {}", p.display());
        }
        return Ok(());
    }
    if cli.history {
        print_history();
        return Ok(());
    }
    if cli.rules {
        print_rules();
        return Ok(());
    }
    if cli.paths.is_empty() {
        bail!("対象を指定してください。例: autoname C:\\docs\\*.pdf （--help 参照）");
    }

    let mut files = collect_files(&cli.paths)?;
    if files.is_empty() {
        bail!("対象ファイルが見つかりませんでした");
    }
    if let Some(n) = cli.limit {
        if files.len() > n {
            eprintln!("==> {} 件中、先頭 {} 件のみ処理します (-n)", files.len(), n);
            files.truncate(n);
        }
    }

    let mut namer: Box<dyn Namer> = match cli.backend {
        Backend::Candle => {
            let model = cli.model.as_deref().unwrap_or("3b");
            eprintln!("==> モデルを準備中 (candle / {}) ※初回のみダウンロードが発生します", model);
            Box::new(llm::Candle::load(model)?)
        }
        Backend::Claude => {
            let model = cli.model.as_deref().unwrap_or("claude-opus-5-5");
            let Some((key, _)) = autoname::secrets::api_key() else {
                bail!("APIキーがありません。環境変数 ANTHROPIC_API_KEY を設定するか、GUI でキーを保存してください");
            };
            eprintln!("==> Claude API を使用 ({}) ※文書の内容が Anthropic のサーバーに送信されます", model);
            Box::new(llm::Claude::new(&key, model, &cli.template))
        }
        Backend::Ollama => {
            let model = cli.model.as_deref().unwrap_or(DEFAULT_OLLAMA_MODEL);
            eprintln!("==> Ollama を使用 ({} / {})", cli.ollama_url, model);
            let vision = cli.vision_model.as_deref().unwrap_or(model);
            let vision = (!cli.no_vision).then_some(vision);
            Box::new(llm::Ollama::new(&cli.ollama_url, model, vision, &cli.template))
        }
    };

    let rule_set = cli.sort.then(RuleSet::load);
    if let Some(rs) = &rule_set {
        namer.set_type_choices(rs.type_choices());
        eprintln!("==> 整理ルールで振り分け（有効 {} 件。--rules で一覧）", rs.enabled_count());
    }
    let opts = PlanOpts {
        max_chars: cli.max_chars,
        template: &cli.template,
        date_style: if cli.compact_date { DateStyle::Compact } else { DateStyle::Hyphen },
        rules: rule_set.as_ref(),
        auto_create: !cli.no_create_dirs,
        skip_conforming: !cli.include_conforming,
        ..Default::default()
    };

    let v = cli.verbose;
    if v {
        for line in namer.describe() {
            eprintln!("[info] {}", line);
        }
        eprintln!("[info] 対象 {} ファイル / 本文は先頭 {} 文字を使用", files.len(), cli.max_chars);
    }

    let mut taken: HashSet<String> = HashSet::new();
    let total = files.len();
    let t_all = std::time::Instant::now();
    let mut slots: Vec<Option<Item>> = (0..total).map(|_| None).collect();

    for (i, orig_idx) in plan::processing_order(&files).into_iter().enumerate() {
        let src = files[orig_idx].clone();
        if v {
            eprintln!("\n[{}/{}] {}", i + 1, total, src.display());
        } else {
            eprint!("[{}/{}] {} ... ", i + 1, total, display_name(&src));
        }
        let t0 = std::time::Instant::now();
        let mut log = |s: String| {
            if v {
                eprintln!("  {}", s);
            }
        };
        let status = plan::plan_one(&src, namer.as_mut(), &opts, &mut taken, &mut log);
        // 接続できない・キーが無効など、全件で失敗するエラーはその場で止める
        if let Status::Failed(w) = &status {
            if ["Ollamaへの接続に失敗", "APIキーが無効", "api.anthropic.com に接続できません"].iter().any(|k| w.contains(k)) {
                eprintln!("失敗");
                bail!("{}", w);
            }
        }
        let label = match &status {
            Status::Rename(p) => format!("{}%", p.score),
            Status::Hold { .. } => "保持".into(),
            Status::Same => "変更なし".into(),
            Status::Skipped(_) => "対象外".into(),
            Status::Failed(_) => "失敗".into(),
        };
        if v {
            eprintln!("  => {} ({:.1} 秒)", label, t0.elapsed().as_secs_f64());
        } else {
            eprintln!("{}", label);
        }
        slots[orig_idx] = Some(Item { src, status });
    }
    let items: Vec<Item> = slots.into_iter().flatten().collect();

    if v {
        eprintln!("\n[info] 全体の処理時間: {:.1} 秒", t_all.elapsed().as_secs_f64());
    }
    print_table(&items, cli.sort, cli.threshold);

    let targets: Vec<Planned> = items
        .iter()
        .filter_map(|it| match &it.status {
            Status::Rename(p) if p.score >= cli.threshold => Some(Planned {
                src: it.src.clone(),
                dir: p.dst.parent().map(Path::to_path_buf).unwrap_or_default(),
                stem: p.stem.clone(),
                rule: p.rule_id.clone(),
                ext: p.ext.clone(),
            }),
            _ => None,
        })
        .collect();
    let below = items.iter().filter(|it| matches!(&it.status, Status::Rename(p) if p.score < cli.threshold)).count();
    let held = items.iter().filter(|it| matches!(it.status, Status::Hold { .. })).count();
    let moves = items.iter().filter(|it| matches!(&it.status, Status::Rename(p) if p.score >= cli.threshold && p.moved())).count();
    println!();
    if below > 0 {
        println!("確度が {}% 未満の {} 件は要確認のため実行対象外です（--threshold で変更）。", cli.threshold, below);
    }
    if held > 0 {
        println!("{} 件は内容を読み取れない・確度が低いため、元の名前のまま保持します。", held);
    }

    if targets.is_empty() {
        return Ok(());
    }
    let verb = if moves > 0 { format!("改名（うち {} 件はフォルダ移動）", moves) } else { "改名".to_string() };
    if !cli.rename {
        println!("{} 件の{}の提案です。実行するには --rename を付けてください。", targets.len(), verb);
        return Ok(());
    }
    if !cli.yes && !confirm(targets.len(), &verb)? {
        println!("中止しました");
        return Ok(());
    }

    let res = plan::apply_plan(&targets);
    for e in &res.errors {
        eprintln!("失敗: {}", e);
    }
    let n = res.done.len();
    history::record_done(res.done)?;
    println!("{} 件を{}しました（元に戻す: autoname --undo / 1件ずつ: autoname --history）", n, verb);
    Ok(())
}

fn display_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 元の名前と提案を左右に並べて表示
fn print_table(items: &[Item], sort: bool, threshold: u8) {
    let multi_dir = items
        .iter()
        .map(|i| i.src.parent().map(Path::to_path_buf).unwrap_or_default())
        .collect::<HashSet<_>>()
        .len()
        > 1;
    let name = |p: &Path| {
        if multi_dir { p.display().to_string() } else { display_name(p) }
    };

    let mut table = Table::new();
    let mut header = vec!["#", "現在のファイル名", "読み取り内容", "→ 提案名"];
    if sort {
        header.push("振り分け先フォルダ");
    }
    header.extend(["確度", "備考"]);
    table.load_preset(UTF8_FULL_CONDENSED).set_content_arrangement(ContentArrangement::Dynamic).set_header(header);

    for (i, it) in items.iter().enumerate() {
        let (read, new, dest, conf, note) = match &it.status {
            Status::Rename(p) => {
                let mut notes = Vec::new();
                if p.score < threshold {
                    notes.push("要確認（実行対象外）".to_string());
                }
                if p.numbered {
                    notes.push("同名あり→連番".to_string());
                }
                notes.extend(p.reasons.iter().cloned());
                let dest = p.dest.as_deref().map(rules::dest_label).unwrap_or_else(|| "移動しない".into());
                (p.read_summary(), display_name(&p.dst), dest, format!("{} {}%", p.level.label(), p.score), notes.join(" / "))
            }
            Status::Hold { reason, .. } => ("内容を読み取れず、元の名を保持".into(), "—".into(), "移動しない".into(), "—".into(), reason.clone()),
            Status::Same => (String::new(), "(変更なし)".into(), String::new(), String::new(), String::new()),
            Status::Skipped(why) => (String::new(), "-".into(), String::new(), String::new(), format!("対象外: {}", why)),
            Status::Failed(why) => (String::new(), "-".into(), String::new(), String::new(), format!("エラー: {}", why)),
        };
        let mut row = vec![(i + 1).to_string(), name(&it.src), read, new];
        if sort {
            row.push(dest);
        }
        row.extend([conf, note]);
        table.add_row(row);
    }

    if !multi_dir {
        if let Some(dir) = items.first().and_then(|i| i.src.parent()) {
            if !dir.as_os_str().is_empty() {
                println!("\n場所: {}", dir.display());
            }
        }
    }
    println!("{table}");
}

fn print_history() {
    let all = history::load();
    if all.is_empty() {
        println!("履歴はまだありません");
        return;
    }
    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec!["ID", "状態", "元の名前", "→ 新しい名前", "移動先", "いつ"]);
    for e in all.iter().rev().take(50) {
        let new = e.new.as_deref().map(display_name).unwrap_or_default();
        let dest = if e.moved() { e.new.as_deref().and_then(Path::parent).map(rules::dest_label).unwrap_or_default() } else { String::new() };
        table.add_row(vec![e.id.to_string(), e.state.label().to_string(), display_name(&e.old), new, dest, history::ago(e.when)]);
    }
    println!("{table}");
    println!("1件だけ戻す: autoname --undo <ID>　／　直近の適用分をまとめて戻す: autoname --undo");
}

fn print_rules() {
    let rs = RuleSet::load();
    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec!["#", "有効", "条件", "→ 移動先", "今月"]);
    for (i, r) in rs.rules.iter().enumerate() {
        let dest = rules::dest_label(&rules::resolve_dest(&r.dest, &Default::default()));
        table.add_row(vec![
            (i + 1).to_string(),
            if r.on { "ON".into() } else { "OFF".into() },
            format!("{}\n  {}", r.describe(), r.note),
            dest,
            format!("{}件", history::rule_count_this_month(&r.id)),
        ]);
    }
    println!("{table}");
    let p = RuleSet::path();
    if p.exists() {
        println!("ルールの保存場所: {}", p.display());
    } else {
        println!("初期セットを使用中（編集するには {} に保存して書き換えます）", p.display());
    }
}

fn confirm(n: usize, verb: &str) -> Result<bool> {
    print!("\n{} 件を{}しますか？ [y/N]: ", n, verb);
    io::stdout().flush()?;
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    Ok(matches!(s.trim().to_lowercase().as_str(), "y" | "yes"))
}
