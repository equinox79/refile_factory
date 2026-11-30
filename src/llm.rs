#[cfg(feature = "dev")]
use std::path::PathBuf;
#[cfg(feature = "dev")]
use std::time::Instant;

use anyhow::{Context, Result};
#[cfg(feature = "dev")]
use candle_core::quantized::gguf_file;
#[cfg(feature = "dev")]
use candle_core::{DType, Device, Tensor};
#[cfg(feature = "dev")]
use candle_transformers::models::quantized_qwen2::ModelWeights;
#[cfg(feature = "dev")]
use tokenizers::Tokenizer;

pub struct Suggestion {
    pub text: String,
    /// -v 用の詳細（トークン数・速度・使用デバイスなど）
    pub stats: Vec<String>,
}

pub trait Namer {
    /// バックエンド/デバイスの説明（-v 用）
    fn describe(&self) -> Vec<String>;
    /// 元のファイル名(拡張子なし)と本文から、拡張子なしのファイル名案を返す
    fn suggest(&mut self, orig_stem: &str, content: &str) -> Result<Suggestion>;
    /// 画像を見られるモデル名（対応していなければ None）
    fn vision_model(&self) -> Option<&str> {
        None
    }
    /// 画像（ページ/写真のPNG・JPEG）と参考のOCRテキストから名前案を返す
    /// meta: 撮影日・場所などの説明文（なければ空）
    fn suggest_image(&mut self, _orig_stem: &str, _ocr_text: &str, _images: &[Vec<u8>], _meta: &str) -> Result<Suggestion> {
        anyhow::bail!("このバックエンドは画像入力に未対応")
    }
    /// 種類(type)をこの候補から選ばせる（フォルダ仕分け用）。空なら自由
    fn set_type_choices(&mut self, _choices: Vec<String>) {}
}

/// 種類の候補をプロンプトに足す文
fn choices_note(choices: &[String]) -> String {
    if choices.is_empty() {
        return String::new();
    }
    format!(
        "\ntype は次の候補から最も近いものを1つ選ぶこと（どれにも当てはまらない場合だけ、短い新しい種類名を付ける）: {}。",
        choices.join("・")
    )
}

/// 題名だけを自由形式で出力させるプロンプト（組み込み candle 用。小型モデルはJSONが不安定）
const SYSTEM: &str = "あなたは文書整理の専門家です。文書の内容と元のファイル名から、内容が一目で分かる簡潔なファイル名（拡張子なし）を1つだけ出力してください。\n\
ルール: 【出力言語】で指定された言語で書く（日本語の漢字は日本の字体を使い、中国語や簡体字は絶対に使わない）。元のファイル名に有用な情報（日付・社名・案件名・版数 v2 など）があれば活かして残し、すでに内容を適切に表していればほぼそのまま出力してよい。scan001・IMG_1234・download (3) のような意味のない名前は無視する。10〜30文字程度。サイト名・記号・説明文は入れない。ファイル名のみを1行で出力する。";

/// 構造化(JSON)出力のプロンプト。命名テンプレートの各要素（日付・種類・会社名など）を埋めさせる
const SYSTEM_JSON: &str = "あなたは文書整理の専門家です。文書の内容と元のファイル名を読み、次のJSONオブジェクトだけを出力してください（説明文やコードブロックは不要）。\n\
{\"title\": 題名, \"type\": 文書の種類, \"date\": 日付, \"org\": 発行元, \"org_kind\": 発行元の種類, \"place\": 場所, \"amount\": 金額, \"summary\": 要約, \"confidence\": 確信度}\n\
各項目: title=内容が一目で分かる簡潔な題名（10〜25文字程度。サイト名・記号・説明文は入れない）/ type=請求書・領収書・見積書・契約書・議事録・報告書・健康診断結果・資料・写真・路線図など（不明なら空文字）/ date=文書に書かれた日付や撮影日を YYYYMMDD 形式で（不明なら空文字）/ org=発行元や相手の会社名・団体名・医療機関名・役所名・人名（なければ空文字）/ org_kind=発行元の種類を「医療機関」「官公庁・自治体」「学校」「企業」「個人」「その他」から1つ（発行元がなければ空文字）/ place=【撮影情報】に撮影場所がある場合のみ、日本語の市区町村名などで（それ以外は必ず空文字。文書や画像から場所を推測しない）/ amount=請求額・合計など主な金額を書かれたとおりに（例: 54,000円。なければ空文字）/ summary=何の文書かを30字以内の1文で（例: 田中商事からの9月分リース料の請求書）/ confidence=題名の確かさ。high=内容から何の文書かはっきり分かる、medium=推測を含む、low=文字化け・断片的・意味が読み取れない（low のときは無理に題名を作らなくてよい）。\n\
ルール: 【出力言語】で指定された言語で書く（日本語の漢字は日本の字体を使い、中国語や簡体字は絶対に使わない）。元のファイル名に有用な情報（案件名・版数 v2 など）があれば title に活かし、scan001・IMG_1234・download (3) のような意味のない名前は無視する。";

/// (元のファイル名, 本文, title, type, date, org, place, confidence)
type Example = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str);
const EXAMPLES: &[Example] = &[
    ("download (3)", "令和6年度 町内会総会 議事録 日時 6月2日 場所 公民館 出席者 32名 議題 会計報告", "令和6年度町内会総会議事録", "議事録", "20240602", "町内会", "", "high"),
    ("scan001", "Invoice No. 2024-0183 Acme Corp. Web hosting service March 2024 Total $480", "Acme Web Hosting Invoice", "Invoice", "202403", "Acme Corp", "", "high"),
    ("20240315_山田商事_見積_v2", "見積書 山田商事 御中 件名 Webサイト改修 合計 128,000円 有効期限 2024年4月30日", "山田商事_Webサイト改修見積書_v2", "見積書", "20240315", "山田商事", "", "high"),
    ("議事録", "第12回 開発定例会議 議事録 日時 2025年1月8日 参加者 佐藤 鈴木 議題 リリース日程の確認", "第12回開発定例会議議事録", "議事録", "20250108", "", "", "high"),
    ("「Rustの所有権」入門ガイド｜Qiita", "Rustの所有権とは メモリ安全性を保証する仕組み ムーブと借用", "Rust所有権入門ガイド", "資料", "", "", "", "high"),
    ("IMG_0412", "ヨ 3 ﾐ lll 0 ー 宀 ｪ 2", "判読できない断片", "", "", "", "", "low"),
    ("新しいドキュメント", "来週の件 よろしくお願いします 先日の資料 確認しました", "資料確認の連絡メモ", "メモ", "", "", "", "medium"),
];

/// かな/漢字が一定以上含まれれば日本語、なければ英語とみなす
fn output_language(content: &str) -> &'static str {
    let is_ja = |c: char| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}');
    let ja = content.chars().filter(|c| is_ja(*c)).count();
    if ja * 10 >= content.chars().count().max(1) { "日本語" } else { "English" }
}

/// テンプレートに別枠で入る要素は、題名に含めないよう指示する文を作る
fn exclude_note(template: &str) -> String {
    let mut ex = vec!["日付"];
    let mut inc = Vec::new();
    for (var, label) in [("{type}", "文書の種類"), ("{org}", "会社名・人名"), ("{place}", "場所")] {
        if template.contains(var) {
            ex.push(label);
        } else {
            inc.push(label);
        }
    }
    let mut s = format!("\n題名(title)には次の要素を含めないこと（別に付加されるため）: {}。", ex.join("・"));
    if !inc.is_empty() {
        s.push_str(&format!("\n題名(title)には、次の要素が分かる場合は自然に含めること（別には付加されないため）: {}。", inc.join("・")));
    }
    s
}

fn user_msg(orig_stem: &str, content: &str) -> String {
    format!(
        "【出力言語】{}（中国語・簡体字は使用禁止）\n【元のファイル名】\n{}\n【文書内容】\n{}",
        output_language(content), orig_stem, content
    )
}

/// 構造化出力(JSON)を使う場合のシステムプロンプト。学習済みの好みの例も添える
fn json_system(template: &str, content: &str, base: &str, choices: &[String]) -> String {
    format!("{}{}{}{}", base, exclude_note(template), choices_note(choices), crate::examples::prompt_block(content, 3))
}

/// EXAMPLES と同じ並びの (org_kind, amount, summary)
const EXAMPLE_EXTRA: &[(&str, &str, &str)] = &[
    ("その他", "", "町内会の令和6年度総会の議事録"),
    ("企業", "$480", "Acme社からの2024年3月分Webホスティング請求書"),
    ("企業", "128,000円", "山田商事宛てのWebサイト改修の見積書"),
    ("", "", "第12回開発定例会議の議事録"),
    ("", "", "Rustの所有権の仕組みを解説する入門記事"),
    ("", "", "内容を読み取れない断片"),
    ("", "", "資料の確認についての短い連絡"),
];

fn example_json(i: usize, e: &Example) -> String {
    let (kind, amount, summary) = EXAMPLE_EXTRA.get(i).copied().unwrap_or_default();
    serde_json::json!({
        "title": e.2, "type": e.3, "date": e.4, "org": e.5, "org_kind": kind, "place": e.6,
        "amount": amount, "summary": summary, "confidence": e.7
    })
    .to_string()
}

/// json=true なら構造化出力(JSON)用、false なら題名のみの自由形式
fn messages(orig_stem: &str, content: &str, json: bool, template: &str, choices: &[String]) -> Vec<(&'static str, String)> {
    let system = if json {
        json_system(template, content, SYSTEM_JSON, choices)
    } else {
        format!("{}{}", SYSTEM, crate::examples::prompt_block(content, 3))
    };
    let mut m = vec![("system", system)];
    for (i, e) in EXAMPLES.iter().enumerate() {
        // 題名だけの自由形式(小型モデル)には、読めない例は混乱のもとなので見せない
        if !json && e.7 != "high" {
            continue;
        }
        m.push(("user", user_msg(e.0, e.1)));
        m.push(("assistant", if json { example_json(i, e) } else { e.2.to_string() }));
    }
    m.push(("user", user_msg(orig_stem, content)));
    m
}

// ---------------------------------------------------------------- Candle (組み込み)

#[cfg(feature = "dev")]
pub struct Candle {
    model: ModelWeights,
    tokenizer: Tokenizer,
    device: Device,
    info: Vec<String>,
}

#[cfg(feature = "dev")]
fn preset(name: &str) -> Result<(&'static str, &'static str, &'static str)> {
    Ok(match name {
        "0.5b" => ("Qwen/Qwen2.5-0.5B-Instruct-GGUF", "qwen2.5-0.5b-instruct-q4_k_m.gguf", "Qwen/Qwen2.5-0.5B-Instruct"),
        "1.5b" => ("Qwen/Qwen2.5-1.5B-Instruct-GGUF", "qwen2.5-1.5b-instruct-q4_k_m.gguf", "Qwen/Qwen2.5-1.5B-Instruct"),
        "3b" => ("Qwen/Qwen2.5-3B-Instruct-GGUF", "qwen2.5-3b-instruct-q4_k_m.gguf", "Qwen/Qwen2.5-3B-Instruct"),
        other => anyhow::bail!("未知のモデル指定: {} (0.5b / 1.5b / 3b)", other),
    })
}

#[cfg(feature = "dev")]
impl Candle {
    pub fn load(model: &str) -> Result<Self> {
        let (gguf_repo, gguf_file_name, tok_repo) = preset(model)?;
        let api = hf_hub::api::sync::Api::new()?;
        let model_path: PathBuf = api.model(gguf_repo.to_string()).get(gguf_file_name)?;
        let tok_path = api.model(tok_repo.to_string()).get("tokenizer.json")?;

        let t0 = Instant::now();
        let tokenizer = Tokenizer::from_file(tok_path).map_err(anyhow::Error::msg)?;
        let device = Device::Cpu;
        let mut file = std::fs::File::open(&model_path)?;
        let size_mb = file.metadata()?.len() as f64 / 1024.0 / 1024.0;
        let content = gguf_file::Content::read(&mut file).context("GGUFの読み込みに失敗")?;
        let model = ModelWeights::from_gguf(content, &mut file, &device)?;

        use candle_core::utils as u;
        let simd: Vec<&str> = [
            (u::with_avx(), "AVX"),
            (u::with_neon(), "NEON"),
            (u::with_simd128(), "SIMD128"),
            (u::with_f16c(), "F16C"),
        ]
        .into_iter()
        .filter_map(|(on, n)| on.then_some(n))
        .collect();
        let info = vec![
            "backend: candle（組み込み）".to_string(),
            format!(
                "device : CPU（スレッド数 {} / SIMD: {} / CUDA: {}）",
                u::get_num_threads(),
                if simd.is_empty() { "なし".to_string() } else { simd.join(",") },
                if u::cuda_is_available() { "利用可だが未使用(CPU固定)" } else { "なし" }
            ),
            format!("model  : {} ({}, {:.0} MB)", model_path.display(), model_name_hint(gguf_file_name), size_mb),
            format!("ロード : {:.1} 秒", t0.elapsed().as_secs_f64()),
        ];
        Ok(Self { model, tokenizer, device, info })
    }

    fn render(msgs: &[(&str, String)]) -> String {
        let mut p = String::new();
        for (role, text) in msgs {
            p.push_str(&format!("<|im_start|>{}\n{}<|im_end|>\n", role, text));
        }
        p.push_str("<|im_start|>assistant\n");
        p
    }
}

#[cfg(feature = "dev")]
fn model_name_hint(file: &str) -> &str {
    file.trim_end_matches(".gguf")
}

#[cfg(feature = "dev")]
impl Namer for Candle {
    fn describe(&self) -> Vec<String> {
        self.info.clone()
    }

    fn suggest(&mut self, orig_stem: &str, content: &str) -> Result<Suggestion> {
        const MAX_NEW_TOKENS: usize = 48;
        const IM_END: u32 = 151645;
        const ENDOFTEXT: u32 = 151643;

        let prompt = Self::render(&messages(orig_stem, content, false, "", &[]));
        let enc = self.tokenizer.encode(prompt, true).map_err(anyhow::Error::msg)?;
        let mut ids = enc.get_ids().to_vec();
        let prompt_tokens = ids.len();
        let mut generated: Vec<u32> = Vec::new();
        let t_start = Instant::now();
        let mut t_first = None;

        for idx in 0..MAX_NEW_TOKENS {
            let (slice, pos) = if idx == 0 { (&ids[..], 0) } else { (&ids[ids.len() - 1..], ids.len() - 1) };
            let input = Tensor::new(slice, &self.device)?.unsqueeze(0)?;
            let logits = self.model.forward(&input, pos)?.squeeze(0)?.to_dtype(DType::F32)?;
            let from = generated.len().saturating_sub(16);
            let logits = candle_transformers::utils::apply_repeat_penalty(&logits, 1.05, &generated[from..])?;
            let next = logits.argmax(candle_core::D::Minus1)?.to_scalar::<u32>()?;
            if t_first.is_none() {
                t_first = Some(t_start.elapsed());
            }

            if next == IM_END || next == ENDOFTEXT {
                break;
            }
            ids.push(next);
            generated.push(next);

            let piece = self.tokenizer.decode(&[next], false).unwrap_or_default();
            if piece.contains('\n') {
                break;
            }
        }
        let text = self.tokenizer.decode(&generated, true).map_err(anyhow::Error::msg)?;

        let total = t_start.elapsed().as_secs_f64();
        let prefill = t_first.map(|d| d.as_secs_f64()).unwrap_or(total);
        let decode = (total - prefill).max(1e-9);
        let stats = vec![
            format!("プロンプト: {} トークン / 処理(prefill) {:.1} 秒 ({:.0} tok/s)", prompt_tokens, prefill, prompt_tokens as f64 / prefill.max(1e-9)),
            format!("生成     : {} トークン / {:.1} 秒 ({:.1} tok/s)", generated.len(), decode, generated.len().saturating_sub(1) as f64 / decode),
        ];
        Ok(Suggestion { text, stats })
    }
}

// ---------------------------------------------------------------- Ollama

const VISION_SYSTEM_JSON: &str = "あなたは文書・画像整理の専門家です。添付画像（スキャンや写真）を見て、それが何か（路線図、地図、請求書、領収書、メニュー、チラシ、手書きメモ、写真など）と主題を踏まえ、次のJSONオブジェクトだけを出力してください（説明文やコードブロックは不要）。\n\
{\"title\": 題名, \"type\": 文書や画像の種類, \"date\": 日付, \"org\": 発行元, \"org_kind\": 発行元の種類, \"place\": 場所, \"amount\": 金額, \"summary\": 要約, \"confidence\": 確信度}\n\
各項目: title=内容が一目で分かる簡潔な題名（10〜25文字程度。画像に写っているものや主題を反映する）/ type=請求書・領収書・健康診断結果・路線図・地図・メニュー・手書きメモ・写真・スクリーンショットなど（不明なら空文字）/ date=画像内の日付や撮影日を YYYYMMDD 形式で（不明なら空文字）/ org=発行元の会社名・団体名・医療機関名・役所名・人名（なければ空文字）/ org_kind=発行元の種類を「医療機関」「官公庁・自治体」「学校」「企業」「個人」「その他」から1つ（発行元がなければ空文字）/ amount=請求額・合計など主な金額を書かれたとおりに（なければ空文字）/ summary=何の画像・文書かを30字以内の1文で / place=【撮影情報】に撮影場所がある場合のみ、日本語の市区町村名などで（それ以外は必ず空文字。文書や画像から場所を推測しない）/ confidence=題名の確かさ。high=何の画像・文書かはっきり分かる、medium=推測を含む、low=ぼやけている・断片的で読み取れない。\n\
OCRテキストは誤りを含む参考情報なので、画像を優先する。\n\
ルール: 【出力言語】で指定された言語で書く（日本語の漢字は日本の字体を使い、中国語や簡体字は絶対に使わない）。元のファイル名に有用な情報があれば活かし、scan001・IMG_1234 のような意味のない名前は無視する。\n\
【撮影情報】がある場合: date はその撮影日にする。撮影場所は英語表記なので日本語の地名（市区町村・地区名レベル）に直して place に入れる。場所が「付近」と書かれているときは、より広い地名（都市名など）にとどめる。";

pub struct Ollama {
    url: String,
    model: String,
    vision_model: Option<String>,
    /// 命名テンプレート（題名に含めない要素をモデルに伝えるために保持）
    template: String,
    type_choices: Vec<String>,
}

impl Ollama {
    pub fn new(url: &str, model: &str, vision_model: Option<&str>, template: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            vision_model: vision_model.map(str::to_string),
            template: template.to_string(),
            type_choices: Vec::new(),
        }
    }

    /// 実行中モデルが GPU/CPU どちらに載っているかを /api/ps から取得
    fn processor(&self, model: &str) -> String {
        let v: Option<serde_json::Value> =
            ureq::get(&format!("{}/api/ps", self.url)).call().ok().and_then(|r| r.into_json().ok());
        let Some(m) = v.as_ref().and_then(|v| v["models"].as_array()).and_then(|a| {
            a.iter().find(|m| m["name"].as_str().map_or(false, |n| n == model || n.starts_with(model)) || m["model"].as_str() == Some(model))
        }) else {
            return "不明（/api/ps に該当モデルなし）".into();
        };
        let size = m["size"].as_f64().unwrap_or(0.0);
        let vram = m["size_vram"].as_f64().unwrap_or(0.0);
        let gb = |x: f64| x / 1024.0 / 1024.0 / 1024.0;
        if vram <= 0.0 {
            format!("CPU のみ（モデル {:.1} GB）", gb(size))
        } else if vram >= size * 0.999 {
            format!("GPU 100%（VRAM {:.1} GB）", gb(vram))
        } else {
            format!("GPU {:.0}% / CPU {:.0}%（VRAM {:.1} GB / 全体 {:.1} GB）", vram / size * 100.0, (1.0 - vram / size) * 100.0, gb(vram), gb(size))
        }
    }

    fn chat(&self, model: &str, msgs: Vec<serde_json::Value>) -> Result<Suggestion> {
        let body = serde_json::json!({
            "model": model,
            "messages": msgs,
            "stream": false,
            "format": "json",
            // Qwen3 系などの「思考」モードは命名には不要で遅いので切る（非対応モデルでは無視される）
            "think": false,
            "options": {"temperature": 0, "num_predict": 320, "num_ctx": 4096}
        });
        let resp = match ureq::post(&format!("{}/api/chat", self.url))
            .timeout(std::time::Duration::from_secs(600))
            .send_json(body)
        {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let detail = r.into_string().unwrap_or_default();
                anyhow::bail!("Ollamaがエラーを返しました (HTTP {}): {}", code, detail);
            }
            Err(e) => return Err(anyhow::Error::new(e).context("Ollamaへの接続に失敗（起動していますか？モデルは pull 済みですか？）")),
        };
        let resp: serde_json::Value = resp.into_json()?;
        let text = resp["message"]["content"].as_str().map(str::to_string).context("Ollamaの応答が不正です")?;

        let ns = |k: &str| resp[k].as_f64().unwrap_or(0.0) / 1e9;
        let n = |k: &str| resp[k].as_u64().unwrap_or(0);
        let stats = vec![
            format!("モデル   : {}", model),
            format!("実行先   : {}", self.processor(model)),
            format!("プロンプト: {} トークン / {:.1} 秒 (モデルロード {:.1} 秒)", n("prompt_eval_count"), ns("prompt_eval_duration"), ns("load_duration")),
            format!("生成     : {} トークン / {:.1} 秒 ({:.1} tok/s)", n("eval_count"), ns("eval_duration"), n("eval_count") as f64 / ns("eval_duration").max(1e-9)),
        ];
        Ok(Suggestion { text, stats })
    }
}

impl Namer for Ollama {
    fn describe(&self) -> Vec<String> {
        vec![
            "backend: Ollama".to_string(),
            format!("url    : {}", self.url),
            format!("model  : {}", self.model),
            format!("vision : {}", self.vision_model.as_deref().unwrap_or("なし（スキャン/画像はOCRテキストのみ）")),
            "device : （各リクエスト後に GPU/CPU を表示）".to_string(),
        ]
    }

    fn vision_model(&self) -> Option<&str> {
        self.vision_model.as_deref()
    }

    fn set_type_choices(&mut self, choices: Vec<String>) {
        self.type_choices = choices;
    }

    fn suggest(&mut self, orig_stem: &str, content: &str) -> Result<Suggestion> {
        let msgs: Vec<_> = messages(orig_stem, content, true, &self.template, &self.type_choices)
            .into_iter()
            .map(|(r, c)| serde_json::json!({"role": r, "content": c}))
            .collect();
        self.chat(&self.model, msgs)
    }

    fn suggest_image(&mut self, orig_stem: &str, ocr_text: &str, images: &[Vec<u8>], meta: &str) -> Result<Suggestion> {
        use base64::Engine;
        let model = self.vision_model.clone().context("画像モデル未指定")?;
        let lang = if ocr_text.is_empty() { "日本語" } else { output_language(ocr_text) };
        let ocr = if ocr_text.is_empty() { "（文字なし）" } else { ocr_text };
        let mut user = format!(
            "【出力言語】{}（中国語・簡体字は使用禁止）\n【元のファイル名】\n{}\n【OCRテキスト（誤りを含む参考情報）】\n{}",
            lang, orig_stem, ocr
        );
        if !meta.is_empty() {
            user.push_str(&format!("\n【撮影情報】\n{}", meta));
        }
        let imgs: Vec<String> = images.iter().map(|b| base64::engine::general_purpose::STANDARD.encode(b)).collect();
        let system = json_system(&self.template, ocr_text, VISION_SYSTEM_JSON, &self.type_choices);
        let msgs = vec![
            serde_json::json!({"role": "system", "content": system}),
            serde_json::json!({"role": "user", "content": user, "images": imgs}),
        ];
        self.chat(&model, msgs)
    }
}




// ---------------------------------------------------------------- 同梱エンジン（llama.cpp の llama-server）

/// llama-server（OpenAI 互換 API）。アプリに同梱し、このPCの中だけで動かす。
/// 画像を読むには、起動時に --mmproj（画像用の追加ファイル）を渡しておく
pub struct LlamaServer {
    url: String,
    /// 画面表示用のモデル名
    model: String,
    vision: bool,
    template: String,
    type_choices: Vec<String>,
}

impl LlamaServer {
    pub fn new(url: &str, model: &str, vision: bool, template: &str) -> Self {
        Self { url: url.trim_end_matches('/').to_string(), model: model.to_string(), vision, template: template.to_string(), type_choices: Vec::new() }
    }

    fn chat(&self, msgs: Vec<serde_json::Value>) -> Result<Suggestion> {
        let body = serde_json::json!({
            "messages": msgs,
            "temperature": 0,
            "max_tokens": 320,
            "response_format": {"type": "json_object"},
            // Qwen3.5 などの「思考」モードは命名には不要で遅いので切る
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let resp = match ureq::post(&format!("{}/v1/chat/completions", self.url))
            .timeout(std::time::Duration::from_secs(600))
            .send_json(body)
        {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let detail = r.into_string().unwrap_or_default();
                anyhow::bail!("ローカルエンジンがエラーを返しました (HTTP {}): {}", code, detail.chars().take(300).collect::<String>());
            }
            Err(e) => return Err(anyhow::Error::new(e).context("ローカルエンジンへの接続に失敗")),
        };
        let resp: serde_json::Value = resp.into_json()?;
        let text = resp["choices"][0]["message"]["content"].as_str().map(str::to_string).context("ローカルエンジンの応答が不正です")?;
        let t = &resp["timings"];
        let f = |k: &str| t[k].as_f64().unwrap_or(0.0);
        let stats = vec![
            format!("モデル   : {}", self.model),
            format!("プロンプト: {} トークン / {:.1} 秒", f("prompt_n") as u64, f("prompt_ms") / 1000.0),
            format!("生成     : {} トークン / {:.1} 秒 ({:.1} tok/s)", f("predicted_n") as u64, f("predicted_ms") / 1000.0, f("predicted_per_second")),
        ];
        Ok(Suggestion { text, stats })
    }
}

impl Namer for LlamaServer {
    fn describe(&self) -> Vec<String> {
        vec![
            "backend: 同梱エンジン（llama.cpp）".to_string(),
            format!("url    : {}", self.url),
            format!("model  : {}", self.model),
            format!("vision : {}", if self.vision { "あり" } else { "なし（スキャン/画像はOCRテキストのみ）" }),
        ]
    }

    fn vision_model(&self) -> Option<&str> {
        self.vision.then_some(self.model.as_str())
    }

    fn set_type_choices(&mut self, choices: Vec<String>) {
        self.type_choices = choices;
    }

    fn suggest(&mut self, orig_stem: &str, content: &str) -> Result<Suggestion> {
        let msgs: Vec<_> = messages(orig_stem, content, true, &self.template, &self.type_choices)
            .into_iter()
            .map(|(r, c)| serde_json::json!({"role": r, "content": c}))
            .collect();
        self.chat(msgs)
    }

    fn suggest_image(&mut self, orig_stem: &str, ocr_text: &str, images: &[Vec<u8>], meta: &str) -> Result<Suggestion> {
        use base64::Engine;
        if !self.vision {
            anyhow::bail!("画像用の追加ファイル（mmproj）がありません");
        }
        let lang = if ocr_text.is_empty() { "日本語" } else { output_language(ocr_text) };
        let ocr = if ocr_text.is_empty() { "（文字なし）" } else { ocr_text };
        let mut user = format!(
            "【出力言語】{}（中国語・簡体字は使用禁止）\n【元のファイル名】\n{}\n【OCRテキスト（誤りを含む参考情報）】\n{}",
            lang, orig_stem, ocr
        );
        if !meta.is_empty() {
            user.push_str(&format!("\n【撮影情報】\n{}", meta));
        }
        let mut parts = vec![serde_json::json!({"type": "text", "text": user})];
        for b in images {
            let url = format!("data:{};base64,{}", image_media_type(b), base64::engine::general_purpose::STANDARD.encode(b));
            parts.push(serde_json::json!({"type": "image_url", "image_url": {"url": url}}));
        }
        let system = json_system(&self.template, ocr_text, VISION_SYSTEM_JSON, &self.type_choices);
        self.chat(vec![serde_json::json!({"role": "system", "content": system}), serde_json::json!({"role": "user", "content": parts})])
    }
}

/// 命名以外の用途（ルールの提案など）で、OpenAI 互換の窓口（同梱エンジン・Ollama）に JSON を答えさせる
pub fn chat_json(base_url: &str, model: &str, system: &str, user: &str, max_tokens: u32) -> Result<String> {
    let body = serde_json::json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "temperature": 0,
        "max_tokens": max_tokens,
        "response_format": {"type": "json_object"},
        "chat_template_kwargs": {"enable_thinking": false},
    });
    let resp = ureq::post(&format!("{}/v1/chat/completions", base_url.trim_end_matches('/')))
        .timeout(std::time::Duration::from_secs(300))
        .send_json(body)
        .map_err(|e| anyhow::anyhow!("推論エンジンに問い合わせできません: {}", e))?;
    let resp: serde_json::Value = resp.into_json()?;
    resp["choices"][0]["message"]["content"].as_str().map(str::to_string).context("推論エンジンの応答が不正です")
}

// ---------------------------------------------------------------- Claude API

#[cfg(feature = "dev")]
pub const CLAUDE_MODELS: &[(&str, &str)] = &[
    ("claude-haiku-5-5", "Haiku 5.5（最安・高速。約$0.1/1,000件）"),
    ("claude-sonnet-5-5", "Sonnet 5.5（バランス。約$2.5/1,000件）"),
    ("claude-opus-5-5", "Opus 5.5（高精度。約$5/1,000件）"),
];

/// 入力/出力の料金（USD / 100万トークン）。未知のモデルは None
#[cfg(feature = "dev")]
fn claude_price(model: &str) -> Option<(f64, f64)> {
    if model.contains("haiku-5-5") {
        Some((0.10, 0.50))
    } else if model.contains("sonnet-5-5") {
        Some((2.0, 10.0))
    } else if model.contains("opus-5-5") {
        Some((4.0, 20.0))
    } else {
        None
    }
}

fn image_media_type(b: &[u8]) -> &'static str {
    if b.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if b.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if b.starts_with(b"GIF8") {
        "image/gif"
    } else {
        "image/png"
    }
}

#[cfg(feature = "dev")]
pub struct Claude {
    key: String,
    model: String,
    template: String,
    type_choices: Vec<String>,
    /// この実行での累計の概算料金 (USD)
    total_usd: f64,
}

#[cfg(feature = "dev")]
impl Claude {
    pub fn new(key: &str, model: &str, template: &str) -> Self {
        Self {
            key: key.to_string(),
            model: model.to_string(),
            template: template.to_string(),
            type_choices: Vec::new(),
            total_usd: 0.0,
        }
    }

    /// キーの有効性を確認する（Models API。トークンは消費しない）
    pub fn check_key(key: &str) -> Result<()> {
        match ureq::get("https://api.anthropic.com/v1/models?limit=1")
            .set("x-api-key", key)
            .set("anthropic-version", "2023-06-01")
            .timeout(std::time::Duration::from_secs(15))
            .call()
        {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(401, _)) | Err(ureq::Error::Status(403, _)) => anyhow::bail!("APIキーが無効です"),
            Err(ureq::Error::Status(code, _)) => anyhow::bail!("APIがエラーを返しました (HTTP {})", code),
            Err(e) => Err(anyhow::Error::new(e).context("api.anthropic.com に接続できません")),
        }
    }

    fn schema() -> serde_json::Value {
        let s = serde_json::json!({"type": "string"});
        serde_json::json!({
            "type": "object",
            "properties": {
                "title": s, "type": s, "date": s, "org": s, "place": s,
                "org_kind": s, "amount": s, "summary": s,
                "confidence": {"type": "string", "enum": ["high", "medium", "low"]}
            },
            "required": ["title", "type", "date", "org", "org_kind", "place", "amount", "summary", "confidence"],
            "additionalProperties": false
        })
    }

    fn call(&mut self, system: String, messages: Vec<serde_json::Value>) -> Result<Suggestion> {
        let mut body = serde_json::json!({
            "model": self.model,
            "max_tokens": 4096,
            "system": system,
            "messages": messages,
            // 命名は軽いタスクなので思考量は最小にする。出力は JSON スキーマで保証する
            "output_config": {"effort": "low", "format": {"type": "json_schema", "schema": Self::schema()}},
        });
        // 安全分類器の誤検知で拒否されたとき、サーバー側で別モデルに切り替えさせる
        let fallbacks = self.model.contains("opus-5-5") || self.model.contains("sonnet-5-5");
        if fallbacks {
            body["fallbacks"] = serde_json::json!("default");
        }

        let mut attempt = 0;
        let resp: serde_json::Value = loop {
            attempt += 1;
            let mut req = ureq::post("https://api.anthropic.com/v1/messages")
                .set("x-api-key", &self.key)
                .set("anthropic-version", "2023-06-01")
                .timeout(std::time::Duration::from_secs(180));
            if fallbacks {
                req = req.set("anthropic-beta", "server-side-fallback-2026-07-01");
            }
            match req.send_json(body.clone()) {
                Ok(r) => break r.into_json()?,
                Err(ureq::Error::Status(code, r)) => {
                    let text = r.into_string().unwrap_or_default();
                    let msg = serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                        .unwrap_or(text);
                    // 混雑・レート制限は少し待って再試行する
                    if matches!(code, 429 | 500 | 502 | 503 | 529) && attempt < 3 {
                        std::thread::sleep(std::time::Duration::from_secs(2 * attempt as u64));
                        continue;
                    }
                    match code {
                        401 | 403 => anyhow::bail!("APIキーが無効、または権限がありません"),
                        429 => anyhow::bail!("Claude API のレート制限に達しました。しばらく待ってください"),
                        _ => anyhow::bail!("Claude API エラー (HTTP {}): {}", code, msg),
                    }
                }
                Err(e) => return Err(anyhow::Error::new(e).context("api.anthropic.com に接続できません")),
            }
        };

        if resp["stop_reason"].as_str() == Some("refusal") {
            let cat = resp["stop_details"]["category"].as_str().unwrap_or("不明");
            anyhow::bail!("Claude が安全上の理由で応答しませんでした（分類: {}）", cat);
        }
        let text = resp["content"]
            .as_array()
            .and_then(|a| a.iter().find(|b| b["type"].as_str() == Some("text")))
            .and_then(|b| b["text"].as_str())
            .map(str::to_string)
            .context("Claude の応答にテキストがありません")?;

        let u = &resp["usage"];
        let (inp, out) = (u["input_tokens"].as_u64().unwrap_or(0), u["output_tokens"].as_u64().unwrap_or(0));
        let mut stats = vec![
            format!("モデル   : {}（Claude API / 外部サーバー）", resp["model"].as_str().unwrap_or(&self.model)),
            format!("トークン : 入力 {} / 出力 {}", inp, out),
        ];
        if let Some((pi, po)) = claude_price(&self.model) {
            let usd = (inp as f64 * pi + out as f64 * po) / 1e6;
            self.total_usd += usd;
            stats.push(format!(
                "概算料金 : ${:.5}（約{:.2}円）/ 今回の累計 ${:.4}（約{:.1}円）※1ドル150円で換算",
                usd,
                usd * 150.0,
                self.total_usd,
                self.total_usd * 150.0
            ));
        }
        Ok(Suggestion { text, stats })
    }
}

#[cfg(feature = "dev")]
impl Namer for Claude {
    fn describe(&self) -> Vec<String> {
        vec![
            "backend: Claude API（api.anthropic.com）".to_string(),
            format!("model  : {}", self.model),
            "※ 文書の本文・画像・撮影情報が Anthropic のサーバーに送信されます".to_string(),
        ]
    }

    /// Claude は画像を直接読めるので、スキャン/画像のページ画像も送る
    fn vision_model(&self) -> Option<&str> {
        Some(&self.model)
    }

    fn set_type_choices(&mut self, choices: Vec<String>) {
        self.type_choices = choices;
    }

    fn suggest(&mut self, orig_stem: &str, content: &str) -> Result<Suggestion> {
        let mut msgs = messages(orig_stem, content, true, &self.template, &self.type_choices).into_iter();
        let system = msgs.next().map(|(_, s)| s).unwrap_or_default();
        let rest: Vec<_> = msgs.map(|(r, c)| serde_json::json!({"role": r, "content": c})).collect();
        self.call(system, rest)
    }

    fn suggest_image(&mut self, orig_stem: &str, ocr_text: &str, images: &[Vec<u8>], meta: &str) -> Result<Suggestion> {
        use base64::Engine;
        let lang = if ocr_text.is_empty() { "日本語" } else { output_language(ocr_text) };
        let ocr = if ocr_text.is_empty() { "（文字なし）" } else { ocr_text };
        let mut text = format!(
            "【出力言語】{}（中国語・簡体字は使用禁止）\n【元のファイル名】\n{}\n【OCRテキスト（誤りを含む参考情報）】\n{}",
            lang, orig_stem, ocr
        );
        if !meta.is_empty() {
            text.push_str(&format!("\n【撮影情報】\n{}", meta));
        }
        let mut content: Vec<serde_json::Value> = images
            .iter()
            .map(|b| {
                serde_json::json!({
                    "type": "image",
                    "source": {"type": "base64", "media_type": image_media_type(b), "data": base64::engine::general_purpose::STANDARD.encode(b)}
                })
            })
            .collect();
        content.push(serde_json::json!({"type": "text", "text": text}));
        let system = json_system(&self.template, ocr_text, VISION_SYSTEM_JSON, &self.type_choices);
        self.call(system, vec![serde_json::json!({"role": "user", "content": content})])
    }
}
