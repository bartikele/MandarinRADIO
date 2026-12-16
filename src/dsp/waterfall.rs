//! SIMD-accelerated shared FFT Waterfall engine using `rustfft` (AVX2 on x86_64, NEON on ARM64).
//!
//! Supports live hot-reconfiguration of FFT size, target FPS, and smoothing from Settings
//! without restarting the server!

use axum::body::Bytes;
use parking_lot::RwLock;
use rustfft::{num_complex::Complex32, FftPlanner};
use std::f32::consts::TAU;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

use crate::config::AppConfig;
use crate::dsp::IQ_LUT;
use crate::sdr::IqBlock;

pub const WATERFALL_FRAME_TAG: u8 = 0x01;
pub const MIN_DB: f32 = -115.0;
pub const MAX_DB: f32 = -5.0;

fn build_blackman_harris(fft_size: usize) -> (Vec<f32>, f32) {
    let mut window = vec![0.0f32; fft_size];
    let n_minus_1 = (fft_size - 1) as f32;
    let mut win_sum = 0.0f32;
    for (i, w) in window.iter_mut().enumerate() {
        let p = (i as f32) / n_minus_1;
        let val = 0.35875
            - 0.48829 * (TAU * p).cos()
            + 0.14128 * (2.0 * TAU * p).cos()
            - 0.01168 * (3.0 * TAU * p).cos();
        *w = val;
        win_sum += val;
    }
    let norm_db = -20.0 * win_sum.max(1.0).log10();
    (window, norm_db)
}

/// Runs the shared waterfall FFT loop. Produces zero-copy `Bytes` WebSocket frames shared across all clients.
pub async fn run_waterfall_engine(
    app_cfg: Arc<RwLock<AppConfig>>,
    mut iq_rx: broadcast::Receiver<IqBlock>,
    wf_tx: broadcast::Sender<Bytes>,
    paused: Arc<AtomicBool>,
) {
    let mut planner = FftPlanner::<f32>::new();
    let mut fft_size = app_cfg
        .read()
        .fft_size
        .next_power_of_two()
        .clamp(1024, 16384);
    let mut fft = planner.plan_fft_forward(fft_size);
    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
    let mut buffer = vec![Complex32::new(0.0, 0.0); fft_size];
    let (mut window, mut norm_db) = build_blackman_harris(fft_size);
    let mut avg_db = vec![-100.0f32; fft_size];

    let mut last_center_freq = 0u64;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let lut = &*IQ_LUT;
    let db_scale = 255.0 / (MAX_DB - MIN_DB);

    loop {
        let block = match iq_rx.recv().await {
            Ok(b) => b,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        };

        if paused.load(Ordering::Relaxed) || wf_tx.receiver_count() == 0 {
            continue;
        }

        // Read dynamic settings (FFT size, target FPS, smoothing)
        let (want_fft, target_fps, alpha) = {
            let c = app_cfg.read();
            (
                c.fft_size.next_power_of_two().clamp(1024, 16384),
                c.waterfall_fps.clamp(5, 60),
                c.waterfall_smoothing.clamp(0.05, 0.95),
            )
        };

        if want_fft != fft_size {
            fft_size = want_fft;
            fft = planner.plan_fft_forward(fft_size);
            scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
            buffer = vec![Complex32::new(0.0, 0.0); fft_size];
            let (w, ndb) = build_blackman_harris(fft_size);
            window = w;
            norm_db = ndb;
            avg_db = vec![-100.0f32; fft_size];
            last_center_freq = 0;
        }

        let min_interval = Duration::from_secs_f32(1.0 / target_fps as f32);
        let now = Instant::now();
        if now.duration_since(last_emit) < min_interval {
            continue;
        }
        last_emit = now;

        let raw = &block.samples;
        if raw.len() < fft_size * 2 {
            continue;
        }

        let mut mean_i = 0.0f32;
        let mut mean_q = 0.0f32;
        for i in 0..fft_size {
            mean_i += lut[raw[i * 2] as usize];
            mean_q += lut[raw[i * 2 + 1] as usize];
        }
        let inv_n = 1.0 / fft_size as f32;
        mean_i *= inv_n;
        mean_q *= inv_n;

        for i in 0..fft_size {
            let re = (lut[raw[i * 2] as usize] - mean_i) * window[i];
            let im = (lut[raw[i * 2 + 1] as usize] - mean_q) * window[i];
            buffer[i] = Complex32::new(re, im);
        }

        fft.process_with_scratch(&mut buffer, &mut scratch);

        let freq_changed = block.center_freq_hz != last_center_freq;
        last_center_freq = block.center_freq_hz;

        let mut frame = Vec::with_capacity(23 + fft_size);
        frame.push(WATERFALL_FRAME_TAG);
        frame.extend_from_slice(&block.center_freq_hz.to_le_bytes());
        frame.extend_from_slice(&block.sample_rate.to_le_bytes());
        frame.extend_from_slice(&(fft_size as u16).to_le_bytes());
        frame.extend_from_slice(&MIN_DB.to_le_bytes());
        frame.extend_from_slice(&MAX_DB.to_le_bytes());

        let half = fft_size / 2;
        for out_idx in 0..fft_size {
            let bin = (out_idx + half) & (fft_size - 1);
            let c = buffer[bin];
            let pwr = c.re * c.re + c.im * c.im + 1e-12;
            let db = 10.0 * pwr.log10() + norm_db;

            let smoothed = if freq_changed {
                avg_db[out_idx] = db;
                db
            } else {
                let s = avg_db[out_idx] * (1.0 - alpha) + db * alpha;
                avg_db[out_idx] = s;
                s
            };

            let q = ((smoothed - MIN_DB) * db_scale).clamp(0.0, 255.0) as u8;
            frame.push(q);
        }

        let _ = wf_tx.send(Bytes::from(frame));
    }
}
