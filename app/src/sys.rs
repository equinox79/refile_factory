//! OS まわりの小物（空き容量・GPU・子プロセスの後始末）

use std::path::Path;

pub fn human(bytes: u64) -> String {
    let gb = bytes as f64 / 1024f64.powi(3);
    if gb >= 1.0 {
        format!("{:.1} GB", gb)
    } else {
        format!("{:.0} MB", bytes as f64 / 1024f64.powi(2))
    }
}

/// そのフォルダがあるドライブの空き容量（バイト）
#[cfg(windows)]
pub fn free_bytes(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, free_total: *mut u64) -> i32;
    }
    // まだないフォルダなら、あるところまでさかのぼる
    let mut p = p.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total, mut all) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut all) };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
pub fn free_bytes(_: &Path) -> Option<u64> {
    None
}

/// そのフォルダがあるドライブの空き容量（例: 412.6 GB）
pub fn free_space_label(p: &Path) -> String {
    free_bytes(p).map(human).unwrap_or_else(|| "—".into())
}

#[derive(Clone, Default, Debug)]
pub struct Gpu {
    pub name: String,
    /// 専用メモリ（MB）。内蔵GPUは 0 に近い
    pub vram_mb: u64,
}

/// いちばん専用メモリの多い GPU（ソフトウェア描画のものは除く）
#[cfg(windows)]
pub fn best_gpu() -> Option<Gpu> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut best: Option<Gpu> = None;
    for i in 0.. {
        let Ok(a) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let Ok(d) = (unsafe { a.GetDesc1() }) else { continue };
        if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let len = d.Description.iter().position(|c| *c == 0).unwrap_or(d.Description.len());
        let g = Gpu { name: String::from_utf16_lossy(&d.Description[..len]).trim().to_string(), vram_mb: d.DedicatedVideoMemory as u64 / (1024 * 1024) };
        if best.as_ref().map_or(true, |b| g.vram_mb > b.vram_mb) {
            best = Some(g);
        }
    }
    best
}

#[cfg(not(windows))]
pub fn best_gpu() -> Option<Gpu> {
    None
}

/// 子プロセスを「このアプリが終わったら一緒に終わる」ようにする。
/// アプリが異常終了しても、推論エンジンが裏に残り続けないようにするため
#[cfg(windows)]
pub fn kill_with_app(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    // ジョブはアプリが終わるまで閉じない（閉じたときに中のプロセスが終わる）
    static JOB: OnceLock<Option<isize>> = OnceLock::new();
    let job = JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .ok()?;
        Some(job.0 as isize)
    });
    if let Some(job) = job {
        unsafe {
            let _ = AssignProcessToJobObject(HANDLE(*job as _), HANDLE(child.as_raw_handle() as _));
        }
    }
}

#[cfg(not(windows))]
pub fn kill_with_app(_: &std::process::Child) {}
