//! 解析ワーカー: 依頼を1件ずつ順に、ローカルLLMで読み取って提案を作る。

use std::sync::mpsc::Receiver;
use std::sync::Arc;

use autoname::llm::{LlamaServer, Namer, Ollama};
use autoname::naming::DateStyle;
use autoname::plan::{self, PlanOpts, Status};

use crate::core::Core;

fn is_connection_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    ["connection", "connect", "refused", "timed out", "接続", "dns"].iter().any(|k| m.contains(k))
}

/// 解析を終える（いま解析中の印を外してから結果を入れる）
fn finish(core: &Core, id: u64, st: Status) {
    core.lock().current = None;
    core.finish_job(id, st);
}

pub fn run(core: Arc<Core>, rx: Receiver<u64>) {
    // 解析（文字の抽出・OCR・PDF の描画）はバックグラウンドの優先度で。CPU とディスクをほかのアプリに譲る
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
    for id in rx {
        let Some((path, s, rules, vision, mut taken)) = core.job_input(id) else { continue };
        core.set_current(Some(id));
        // インストーラー（.exe / .msi など）はモデルを使わないので、エンジンを待たない
        if autoname::installer::is_candidate(&path) {
            let opts = PlanOpts { rules: Some(&rules), auto_create: s.auto_mkdir, ..Default::default() };
            let t = std::time::Instant::now();
            let mut steps: Vec<String> = Vec::new();
            if let Some(st) = plan::plan_installer(&path, &opts, &mut taken, &mut |l| steps.push(l)) {
                if s.analysis_log {
                    crate::alog::analyzed(&path, "", "", &st, steps, t.elapsed().as_millis());
                }
                finish(&core, id, st);
                continue;
            }
        }
        // エンジンが使えないと分かっているなら、すぐ「失敗（もう一度解析できる）」にする
        let mut eng = core.lock().engine.clone();
        if !eng.ready() {
            eng = core.refresh_engine();
            // 内蔵エンジンは起動に少しかかる。読み込みが終わるのを待つ
            let t = std::time::Instant::now();
            while eng.starting && t.elapsed() < std::time::Duration::from_secs(300) {
                std::thread::sleep(std::time::Duration::from_secs(1));
                eng = core.engine_status();
            }
            if !eng.ready() {
                eng = core.refresh_engine();
            }
            if !eng.ready() {
                finish(&core, id, Status::Failed(eng.message));
                continue;
            }
        }
        let template = s.template();
        let mut namer: Box<dyn Namer> = if s.engine == crate::engine::OLLAMA {
            Box::new(Ollama::new(&s.ollama_url, &s.model, vision.then_some(s.model.as_str()), &template))
        } else {
            let Some(url) = crate::engine::builtin_url(&s.local_model) else {
                let eng = core.refresh_engine();
                finish(&core, id, Status::Failed(if eng.message.is_empty() { "推論エンジンが動いていません".into() } else { eng.message }));
                continue;
            };
            Box::new(LlamaServer::new(&url, &eng.model, vision, &template))
        };
        namer.set_type_choices(rules.type_choices());
        let opts = PlanOpts {
            max_chars: 600,
            template: &template,
            date_style: DateStyle::Hyphen,
            rules: Some(&rules),
            auto_create: s.auto_mkdir,
            skip_conforming: s.skip_conforming,
            max_bytes: s.max_bytes(),
        };
        let t = std::time::Instant::now();
        let mut steps: Vec<String> = Vec::new();
        let st = plan::plan_one(&path, namer.as_mut(), &opts, &mut taken, &mut |l| steps.push(l));
        if s.analysis_log {
            let model = if s.engine == crate::engine::OLLAMA { s.model.clone() } else { eng.model.clone() };
            crate::alog::analyzed(&path, &s.engine, &model, &st, steps, t.elapsed().as_millis());
        }
        if let Status::Failed(m) = &st {
            if is_connection_error(m) {
                core.refresh_engine();
            }
        }
        finish(&core, id, st);
    }
}
