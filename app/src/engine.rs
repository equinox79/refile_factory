//! ローカルエンジンの状態確認と起動。
//! 既定は同梱の推論エンジン（llama.cpp の llama-server）。Ollama は使いたい人だけの選択肢。
//! ここ以外はエンジンの種類をほとんど知らない（worker が呼び方を切り替えるだけ）。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::models::{self, ModelDef};

pub const BUILTIN: &str = "builtin";
pub const OLLAMA: &str = "ollama";

#[derive(Clone, Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    /// 一度でも確認したか
    pub checked: bool,
    /// 動いていて呼べるか
    pub ok: bool,
    /// "builtin" / "ollama"
    pub kind: String,
    /// 画面に出す名前（内蔵エンジン / Ollama）
    pub backend: String,
    /// 内蔵エンジンが GPU と CPU のどちらで動いているか（例: GPU / CPU）
    pub device: String,
    pub model: String,
    /// 選択中のモデルが入っているか
    pub model_installed: bool,
    /// 選択中のモデルが画像を読めるか
    pub vision: bool,
    /// 入っているモデル（Ollama のみ）
    pub models: Vec<String>,
    /// 起動中（モデルを読み込んでいる）
    pub starting: bool,
    /// 画面に出す一言（例: 動作中 / モデルが入っていません）
    pub message: String,
    pub latency_ms: u64,
}

impl EngineStatus {
    pub fn ready(&self) -> bool {
        self.ok && self.model_installed
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(2)).timeout(Duration::from_secs(8)).build()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- 内蔵エンジン（llama-server）

struct Server {
    child: Child,
    port: u16,
    model: String,
    /// "vulkan" / "cpu"
    variant: &'static str,
}

static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static STARTING: AtomicBool = AtomicBool::new(false);
/// 起動に失敗したモデルと理由（同じモデルでは自動で何度も試さない）
static FAILED: Mutex<Option<(String, String)>> = Mutex::new(None);
static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 同梱ファイルの置き場所（Tauri のリソースフォルダ）を教える
pub fn set_resource_dir(p: PathBuf) {
    let _ = RESOURCE_DIR.set(p);
}

/// llama-server の実行ファイル。GPU（Vulkan）版を先に、だめなら CPU 版
fn server_exes() -> Vec<(&'static str, PathBuf)> {
    let mut bases: Vec<PathBuf> = Vec::new();
    if let Some(r) = RESOURCE_DIR.get() {
        bases.push(r.join("engine"));
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        bases.push(d.join("engine"));
    }
    // 開発中（cargo run）は app/engine を使う
    bases.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("engine"));
    let mut out = Vec::new();
    for v in ["vulkan", "cpu"] {
        if let Some(p) = bases.iter().map(|b| b.join(v).join("llama-server.exe")).find(|p| p.is_file()) {
            out.push((v, p));
        }
    }
    out
}

pub fn engine_bundled() -> bool {
    !server_exes().is_empty()
}

fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok().map(|a| a.port())
}

fn log_path() -> PathBuf {
    autoname::data_dir().join("logs").join("engine.log")
}

/// 推論エンジンに使わせるスレッド数（論理コアの半分。最低2）
fn cpu_threads() -> usize {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    (n / 2).max(2)
}

fn server_args(m: &ModelDef, port: u16, variant: &str) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-m".into(),
        models::model_path(m).display().to_string(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
        // 命名には短い文脈で足りる（画像1枚＋本文600字程度）。小さいほどメモリが少なくて済む
        "-c".into(),
        "8192".into(),
        "-np".into(),
        "1".into(),
        "--jinja".into(),
        "--no-webui".into(),
        // 命名に「思考」はいらない（遅くなるだけ）
        "--reasoning".into(),
        "off".into(),
        // 会話を続けないので、プロンプトのキャッシュ（既定は最大8GBのメモリ）は使わない
        "--cache-ram".into(),
        "0".into(),
    ];
    // 常駐アプリなので CPU を使い切らない。既定（全コア）ではなく論理コアの半分まで
    // （GPU に載っていれば文章の生成にはほとんど効かない。CPU 版や、画像用ファイルを CPU に置くときに効く）
    let threads = cpu_threads().to_string();
    a.extend(["-t".into(), threads.clone(), "-tb".into(), threads]);
    // 常駐アプリなので、しばらく使わなければモデルをメモリから降ろす（次の依頼で数秒かけて自動で戻る）
    a.push("--sleep-idle-seconds".into());
    a.push("300".into());
    // GPU に載せる層の数は llama-server が空きメモリを見て決める（--fit が既定で on）。
    // 既定の余白（約2GB）だと 8GB の GPU で 9B が一部 CPU に回って数倍遅くなるので、余白を小さめにする
    a.push("--fit-target".into());
    a.push("768".into());
    if models::has_mmproj(m) {
        a.push("--mmproj".into());
        a.push(models::mmproj_path(m).display().to_string());
        // GPU のメモリがモデルに対してぎりぎりなら、画像用ファイルは CPU に置いて本体を GPU に収める
        // （RTX 5050 8GB + 9B で、画像1枚 52秒 → 27秒、文章は 8 → 45 トークン/秒）
        let need_mb = (m.model.size + m.mmproj.size) / (1024 * 1024) + 2048;
        if variant != "cpu" && crate::core::gpu().vram_mb < need_mb {
            a.push("--no-mmproj-offload".into());
        }
        // 画像を粗く読むと日付などの細かい文字を落とすので、少なくともこれだけのトークンで読む
        a.push("--image-min-tokens".into());
        a.push("1024".into());
    }
    a
}

/// 子プロセスが生きていれば true（終わっていたら片付ける）
fn alive(g: &mut Option<Server>) -> bool {
    match g.as_mut().map(|s| s.child.try_wait()) {
        Some(Ok(None)) => true,
        Some(_) => {
            *g = None;
            false
        }
        None => false,
    }
}

fn health(port: u16) -> Result<(), String> {
    match agent().get(&format!("http://127.0.0.1:{}/health", port)).call() {
        Ok(_) => Ok(()),
        // 503 はモデル読み込み中
        Err(ureq::Error::Status(503, _)) => Err("loading".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// 動いている内蔵エンジンの URL（そのモデルで動いていれば）
pub fn builtin_url(model_id: &str) -> Option<String> {
    let mut g = lock(&SERVER);
    if !alive(&mut g) {
        return None;
    }
    g.as_ref().filter(|s| s.model == model_id).map(|s| format!("http://127.0.0.1:{}", s.port))
}

pub fn builtin_status(model_id: &str) -> EngineStatus {
    let mut st = EngineStatus { checked: true, kind: BUILTIN.into(), backend: "内蔵エンジン".into(), ..Default::default() };
    let Some(m) = models::get(model_id) else {
        st.model = model_id.into();
        st.message = "知らないモデルです".into();
        return st;
    };
    st.model = m.name.into();
    if !engine_bundled() {
        st.message = "推論エンジンが見つかりません（再インストールしてください）".into();
        return st;
    }
    if !models::installed(m) {
        st.message = if models::downloading().as_deref() == Some(m.id) {
            "モデルをダウンロード中です".into()
        } else {
            "モデルが入っていません。設定の「ローカルエンジン」からダウンロードできます".into()
        };
        return st;
    }
    st.model_installed = true;
    st.vision = models::has_mmproj(m);
    let port = {
        let mut g = lock(&SERVER);
        if alive(&mut g) { g.as_ref().filter(|s| s.model == m.id).map(|s| (s.port, s.variant)) } else { None }
    };
    if let Some((port, variant)) = port {
        st.device = if variant == "cpu" { "CPU".into() } else { "GPU".into() };
        let t = Instant::now();
        match health(port) {
            Ok(()) => {
                st.ok = true;
                st.latency_ms = t.elapsed().as_millis() as u64;
                st.message = "動作中".into();
                return st;
            }
            Err(e) if e == "loading" => {
                st.starting = true;
                st.message = "モデルを読み込んでいます…".into();
                return st;
            }
            Err(_) => {}
        }
    }
    if STARTING.load(Ordering::SeqCst) {
        st.starting = true;
        st.message = "起動しています…".into();
    } else if let Some((id, why)) = lock(&FAILED).clone().filter(|(id, _)| id == m.id) {
        let _ = id;
        st.message = why;
    } else {
        st.message = "停止中".into();
    }
    st
}

/// 自動で起動してよいか（起動中・失敗済み・未導入なら false）
pub fn should_autostart(model_id: &str) -> bool {
    let Some(m) = models::get(model_id) else { return false };
    if STARTING.load(Ordering::SeqCst) || !models::installed(m) || !engine_bundled() {
        return false;
    }
    if lock(&FAILED).as_ref().map_or(false, |(id, _)| id == model_id) {
        return false;
    }
    builtin_url(model_id).is_none()
}

/// 失敗の記録を消す（接続テストやモデルの切り替えで、もう一度試すため）
pub fn clear_failure() {
    *lock(&FAILED) = None;
}

/// 裏で内蔵エンジンを起動する。終わったら（成否にかかわらず）done を呼ぶ
pub fn start_builtin(model_id: &str, done: impl FnOnce() + Send + 'static) {
    if STARTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let id = model_id.to_string();
    std::thread::spawn(move || {
        let r = launch(&id);
        if let Err(e) = r {
            *lock(&FAILED) = Some((id, e));
        }
        STARTING.store(false, Ordering::SeqCst);
        done();
    });
}

fn launch(model_id: &str) -> Result<(), String> {
    stop_builtin();
    let m = models::get(model_id).ok_or("知らないモデルです")?;
    let exes = server_exes();
    if exes.is_empty() {
        return Err("推論エンジンが見つかりません（再インストールしてください）".into());
    }
    let _ = std::fs::create_dir_all(log_path().parent().unwrap_or(Path::new(".")));
    let mut last_err = String::new();
    for (variant, exe) in exes {
        let Some(port) = free_port() else { return Err("空いているポートがありません".into()) };
        let log = std::fs::File::create(log_path()).ok();
        let mut cmd = Command::new(&exe);
        cmd.args(server_args(m, port, variant)).current_dir(exe.parent().unwrap_or(Path::new("."))).stdin(Stdio::null()).stdout(Stdio::null());
        match log {
            Some(f) => cmd.stderr(f),
            None => cmd.stderr(Stdio::null()),
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // ほかのアプリの操作を優先させる（解析は少し後回しになってよい）
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last_err = format!("推論エンジンを起動できませんでした: {}", e);
                continue;
            }
        };
        crate::sys::kill_with_app(&child);
        *lock(&SERVER) = Some(Server { child, port, model: m.id.into(), variant });
        // モデルの読み込みを待つ（遅いPCやCPUでは時間がかかる）
        let t = Instant::now();
        let mut ok = false;
        while t.elapsed() < Duration::from_secs(300) {
            std::thread::sleep(Duration::from_millis(500));
            if !alive(&mut lock(&SERVER)) {
                break;
            }
            if health(port).is_ok() {
                ok = true;
                break;
            }
        }
        if ok {
            return Ok(());
        }
        stop_builtin();
        last_err = format!("推論エンジンがモデルを読み込めませんでした（{}）", tail_of_log());
        // GPU 版がだめなら CPU 版で試す
    }
    Err(last_err)
}

/// ログの最後のエラーらしい行
fn tail_of_log() -> String {
    let s = std::fs::read_to_string(log_path()).unwrap_or_default();
    s.lines()
        .rev()
        .find(|l| {
            let l = l.to_lowercase();
            l.contains("error") || l.contains("failed") || l.contains("out of memory")
        })
        .map(|l| l.trim().chars().take(160).collect())
        .unwrap_or_else(|| "詳しくは logs\\engine.log".into())
}

pub fn stop_builtin() {
    if let Some(mut s) = lock(&SERVER).take() {
        let _ = s.child.kill();
        let _ = s.child.wait();
    }
}

// ---------------------------------------------------------------- Ollama（使いたい人だけ）

fn same_model(a: &str, b: &str) -> bool {
    let n = |s: &str| s.trim().trim_end_matches(":latest").to_lowercase();
    n(a) == n(b)
}

/// 接続とモデルの有無を確認する
pub fn ollama_status(url: &str, model: &str) -> EngineStatus {
    let url = url.trim_end_matches('/');
    let mut st = EngineStatus { checked: true, kind: OLLAMA.into(), backend: "Ollama".into(), model: model.into(), ..Default::default() };
    let t = Instant::now();
    let tags: serde_json::Value = match agent().get(&format!("{}/api/tags", url)).call().and_then(|r| Ok(r.into_json()?)) {
        Ok(v) => v,
        Err(_) => {
            st.message = if ollama_exe().is_some() { "Ollama が起動していません".into() } else { "Ollama が入っていません".into() };
            return st;
        }
    };
    st.latency_ms = t.elapsed().as_millis() as u64;
    st.ok = true;
    st.models = tags["models"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["name"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    st.model_installed = st.models.iter().any(|m| same_model(m, model));
    if !st.model_installed {
        st.message = format!("モデル {} が入っていません（ollama pull {} で入れられます）", model, model);
        return st;
    }
    // 画像対応か（対応していないモデルに画像を送ると毎回失敗するので、先に調べておく）
    if let Ok(v) = agent()
        .post(&format!("{}/api/show", url))
        .send_json(serde_json::json!({ "model": model }))
        .and_then(|r| Ok(r.into_json::<serde_json::Value>()?))
    {
        st.vision = v["capabilities"].as_array().map_or(false, |c| c.iter().any(|x| x == "vision"));
    }
    st.message = "接続OK".into();
    st
}

/// Ollama の実行ファイル（既定のインストール先か PATH）
fn ollama_exe() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("Ollama").join("ollama.exe"));
    if let Some(p) = local.filter(|p| p.is_file()) {
        return Some(p);
    }
    std::env::var_os("PATH")?.to_str()?.split(';').map(|d| PathBuf::from(d).join("ollama.exe")).find(|p| p.is_file())
}

/// 起動していなければ裏で起動する（ウィンドウは出さない）。起動を試みたら true
pub fn start_ollama() -> bool {
    let Some(exe) = ollama_exe() else { return false };
    let mut cmd = Command::new(exe);
    cmd.arg("serve").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    cmd.spawn().is_ok()
}

pub fn is_starting() -> bool {
    STARTING.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    /// 同じファイルを内蔵エンジンと Ollama で読み比べる（モデルと Ollama が要る）。
    /// AUTONAME_TEST_FILES=a.png;b.pdf cargo test -p autoname-app -- --ignored compare_engines --nocapture
    #[test]
    #[ignore]
    fn compare_engines() {
        use autoname::llm::{LlamaServer, Namer, Ollama};
        use autoname::plan::{self, PlanOpts};
        let files: Vec<std::path::PathBuf> = std::env::var("AUTONAME_TEST_FILES").unwrap().split(';').map(Into::into).collect();
        let rules = autoname::rules::RuleSet::defaults();
        let template = &crate::core::Settings::default().template();
        let opts = PlanOpts {
            max_chars: 600,
            template,
            date_style: autoname::naming::DateStyle::Hyphen,
            rules: Some(&rules),
            auto_create: false,
            skip_conforming: false,
            max_bytes: None,
        };
        let model = std::env::var("AUTONAME_TEST_MODEL").unwrap_or_else(|_| crate::models::STANDARD.into());
        let t = Instant::now();
        super::launch(&model).unwrap();
        eprintln!("起動 {:.1} 秒", t.elapsed().as_secs_f64());
        let url = super::builtin_url(&model).unwrap();
        let mut namers: Vec<(&str, Box<dyn Namer>)> = vec![("builtin", Box::new(LlamaServer::new(&url, &model, true, template)))];
        if std::env::var("AUTONAME_TEST_OLLAMA").is_ok() {
            namers.push(("ollama ", Box::new(Ollama::new("http://localhost:11434", "qwen3.5:4b", Some("qwen3.5:4b"), template))));
        }
        for f in &files {
            for (name, n) in namers.iter_mut() {
                n.set_type_choices(rules.type_choices());
                let mut taken = Default::default();
                let t = Instant::now();
                let p = plan::plan_one(f, n.as_mut(), &opts, &mut taken, &mut |_| {});
                eprint!("[{:.1}s] ", t.elapsed().as_secs_f64());
                let s = match p {
                    plan::Status::Rename(pr) => format!("{} | date={} org={} type={} title={}", pr.stem, pr.fields.date, pr.fields.org, pr.fields.doc_type, pr.fields.title),
                    plan::Status::Hold { reason, .. } => format!("HOLD {}", reason),
                    plan::Status::Failed(m) => format!("FAILED {}", m),
                    _ => "other".into(),
                };
                eprintln!("{} {}: {}", name, f.file_name().unwrap().to_string_lossy(), s);
            }
        }
        super::stop_builtin();
    }
}
