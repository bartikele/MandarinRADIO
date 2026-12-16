//! Cross-platform real-time System Resources Monitor (Windows & Raspberry Pi 4 Linux).
//!
//! Tracks total & per-core CPU %, RAM & Swap, RustSDR process CPU/RAM, CPU temperature
//! (especially useful on Raspberry Pi 4!), and live DSP/USB IQ throughput.

use parking_lot::RwLock;
use serde::Serialize;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use sysinfo::{Components, Pid, ProcessesToUpdate, System};

use crate::config::AppConfig;
use crate::sdr::HardwareState;

#[derive(Debug, Clone, Serialize)]
pub struct SystemMetrics {
    pub os_name: String,
    pub host_name: String,
    pub arch: String,
    pub simd_info: String,
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub cpu_usage_pct: f32,
    pub per_core_pct: Vec<f32>,
    pub ram_used_mb: f32,
    pub ram_total_mb: f32,
    pub ram_usage_pct: f32,
    pub swap_used_mb: f32,
    pub swap_total_mb: f32,
    pub proc_cpu_pct: f32,
    pub proc_ram_mb: f32,
    pub cpu_temp_c: Option<f32>,
    pub uptime_secs: u64,
    pub iq_throughput_mb_s: f32,
    pub sample_rate: u32,
    pub blocks_per_sec: f32,
    pub dropped_blocks: u64,
    pub active_clients: usize,
    pub fft_size: usize,
    pub target_fps: u32,
}

impl Default for SystemMetrics {
    fn default() -> Self {
        Self {
            os_name: std::env::consts::OS.to_string(),
            host_name: "localhost".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            simd_info: detect_simd_info(),
            cpu_brand: "Detecting...".to_string(),
            cpu_cores: 1,
            cpu_usage_pct: 0.0,
            per_core_pct: vec![],
            ram_used_mb: 0.0,
            ram_total_mb: 0.0,
            ram_usage_pct: 0.0,
            swap_used_mb: 0.0,
            swap_total_mb: 0.0,
            proc_cpu_pct: 0.0,
            proc_ram_mb: 0.0,
            cpu_temp_c: None,
            uptime_secs: 0,
            iq_throughput_mb_s: 0.0,
            sample_rate: 2_048_000,
            blocks_per_sec: 0.0,
            dropped_blocks: 0,
            active_clients: 0,
            fft_size: 4096,
            target_fps: 30,
        }
    }
}

fn detect_simd_info() -> String {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx2") {
            return "x86_64 AVX2 + FMA".to_string();
        }
        if std::is_x86_feature_detected!("avx") {
            return "x86_64 AVX".to_string();
        }
        if std::is_x86_feature_detected!("sse4.1") {
            return "x86_64 SSE4.1".to_string();
        }
        "x86_64 SSE2".to_string()
    }
    #[cfg(target_arch = "aarch64")]
    {
        "ARM64 NEON (Cortex-A72)".to_string()
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    {
        std::env::consts::ARCH.to_string()
    }
}

fn read_cpu_temp(components: &mut Components) -> Option<f32> {
    components.refresh(true);

    // Direct Linux / Raspberry Pi 4 thermal zone fallback (always accurate on Pi 4!)
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp") {
            if let Ok(milli_c) = raw.trim().parse::<f32>() {
                if milli_c > 1000.0 {
                    return Some(milli_c / 1000.0);
                }
            }
        }
    }

    for comp in components.list() {
        let lbl = comp.label().to_ascii_lowercase();
        if let Some(t) = comp.temperature() {
            if t > 5.0 && t < 125.0 && (lbl.contains("cpu") || lbl.contains("core") || lbl.contains("package") || lbl.contains("thermal")) {
                return Some(t);
            }
        }
    }
    for comp in components.list() {
        if let Some(t) = comp.temperature() {
            if t > 5.0 && t < 125.0 {
                return Some(t);
            }
        }
    }
    None
}

pub async fn run_system_monitor(
    metrics_out: Arc<RwLock<SystemMetrics>>,
    hw_state: Arc<RwLock<HardwareState>>,
    app_cfg: Arc<RwLock<AppConfig>>,
    client_count: Arc<AtomicUsize>,
) {
    let start_time = Instant::now();
    let pid = Pid::from_u32(std::process::id());
    let mut sys = System::new_all();
    let mut components = Components::new_with_refreshed_list();
    let os_name = format!(
        "{} {}",
        System::name().unwrap_or_else(|| std::env::consts::OS.to_string()),
        System::os_version().unwrap_or_default()
    )
    .trim()
    .to_string();
    let host_name = System::host_name().unwrap_or_else(|| "rustsdr".to_string());
    let simd_info = detect_simd_info();

    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        interval.tick().await;

        sys.refresh_cpu_usage();
        sys.refresh_memory();
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);

        let cpu_cores = sys.cpus().len().max(1);
        let cpu_brand = sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| std::env::consts::ARCH.to_string());
        let cpu_usage_pct = sys.global_cpu_usage();
        let per_core_pct: Vec<f32> = sys.cpus().iter().map(|c| c.cpu_usage()).collect();

        let ram_total_mb = sys.total_memory() as f32 / (1024.0 * 1024.0);
        let ram_used_mb = sys.used_memory() as f32 / (1024.0 * 1024.0);
        let ram_usage_pct = if ram_total_mb > 0.0 {
            (ram_used_mb / ram_total_mb) * 100.0
        } else {
            0.0
        };
        let swap_total_mb = sys.total_swap() as f32 / (1024.0 * 1024.0);
        let swap_used_mb = sys.used_swap() as f32 / (1024.0 * 1024.0);

        let (proc_cpu_pct, proc_ram_mb) = sys
            .process(pid)
            .map(|p| {
                (
                    p.cpu_usage() / cpu_cores as f32,
                    p.memory() as f32 / (1024.0 * 1024.0),
                )
            })
            .unwrap_or((0.0, 0.0));

        let cpu_temp_c = read_cpu_temp(&mut components);
        let hw = hw_state.read().clone();
        let cfg = app_cfg.read().clone();

        // Each IQ pair = 2 bytes (u8 I + u8 Q)
        let iq_throughput_mb_s = (hw.sample_rate as f32 * 2.0) / (1024.0 * 1024.0);

        *metrics_out.write() = SystemMetrics {
            os_name: os_name.clone(),
            host_name: host_name.clone(),
            arch: std::env::consts::ARCH.to_string(),
            simd_info: simd_info.clone(),
            cpu_brand,
            cpu_cores,
            cpu_usage_pct,
            per_core_pct,
            ram_used_mb,
            ram_total_mb,
            ram_usage_pct,
            swap_used_mb,
            swap_total_mb,
            proc_cpu_pct,
            proc_ram_mb,
            cpu_temp_c,
            uptime_secs: start_time.elapsed().as_secs(),
            iq_throughput_mb_s,
            sample_rate: hw.sample_rate,
            blocks_per_sec: hw.blocks_per_sec,
            dropped_blocks: hw.dropped_blocks,
            active_clients: client_count.load(Ordering::Relaxed),
            fft_size: cfg.fft_size,
            target_fps: cfg.waterfall_fps,
        };
    }
}
