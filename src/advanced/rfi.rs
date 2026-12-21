//! RFI, Interference & Spectrum Hunting Engine (all 8 Poszukiwanie Zakłóceń + Spectrum Explorer + Carrier/Jamming Detectors).

use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;
use std::sync::Arc;

use super::meters::{downsample_vec, goertzel_db, param_f64, param_str};
use super::{AdvFrame, AdvMetric, AdvTelemetry, AdvVisual};

pub struct RfiHunterEngine {
    fft_size: usize,
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    // Per-bin running statistics for occupancy, birdies & spectral kurtosis
    frame_count: u64,
    occ_hits: Vec<u64>,
    m2_sum: Vec<f64>,
    m4_sum: Vec<f64>,
    // Frequency hopper tracker
    last_peak_bin: Option<usize>,
    hop_count: u64,
    hop_channels: VecDeque<f64>,
    // Burst tracker
    burst_active: bool,
    burst_samples: u32,
    burst_peak_db: f32,
    burst_count: u32,
    blocks_seen: u64,
}

impl RfiHunterEngine {
    pub fn new() -> Self {
        let fft_size = 512;
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(fft_size);
        let window: Vec<f32> = (0..fft_size)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / (fft_size - 1) as f32).cos())
            .collect();
        Self {
            fft_size,
            fft,
            window,
            frame_count: 0,
            occ_hits: vec![0; fft_size],
            m2_sum: vec![0.0; fft_size],
            m4_sum: vec![0.0; fft_size],
            last_peak_bin: None,
            hop_count: 0,
            hop_channels: VecDeque::with_capacity(32),
            burst_active: false,
            burst_samples: 0,
            burst_peak_db: -120.0,
            burst_count: 0,
            blocks_seen: 0,
        }
    }

    pub fn reset(&mut self) {
        self.frame_count = 0;
        self.occ_hits.fill(0);
        self.m2_sum.fill(0.0);
        self.m4_sum.fill(0.0);
        self.last_peak_bin = None;
        self.hop_count = 0;
        self.hop_channels.clear();
        self.burst_active = false;
        self.burst_count = 0;
        self.blocks_seen = 0;
    }

    pub fn process(
        &mut self,
        feature_id: &str,
        profile: &str,
        params: &HashMap<String, Value>,
        baseband_iq: &[Complex32],
        baseband_rate: f32,
        raw_iq_u8: &[u8],
        center_freq_hz: u64,
        raw_sample_rate: u32,
        tune_freq_hz: u64,
    ) -> Option<AdvTelemetry> {
        self.blocks_seen += 1;
        let thresh_db = param_f64(params, "threshold_db", 10.0) as f32;

        // Compute wideband FFT from raw IQ when available, else baseband IQ
        let (spec_db, spec_pwr, span_hz, ref_center_hz) = if raw_iq_u8.len() >= self.fft_size * 2 {
            let (db, pwr) = self.fft_from_raw_u8(raw_iq_u8);
            (db, pwr, raw_sample_rate as f32, center_freq_hz)
        } else {
            let (db, pwr) = self.fft_from_complex(baseband_iq);
            (db, pwr, baseband_rate, tune_freq_hz)
        };

        let mut sorted = spec_db.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let floor_db = sorted.get(sorted.len() / 4).copied().unwrap_or(-110.0);
        let det_level = floor_db + thresh_db;

        self.frame_count += 1;
        for i in 0..self.fft_size {
            if spec_db[i] >= det_level {
                self.occ_hits[i] += 1;
            }
            let p = spec_pwr[i] as f64;
            self.m2_sum[i] += p;
            self.m4_sum[i] += p * p;
        }

        // Prevent runaway overflow on very long sessions
        if self.frame_count > 10_000 {
            self.frame_count /= 2;
            for i in 0..self.fft_size {
                self.occ_hits[i] /= 2;
                self.m2_sum[i] *= 0.5;
                self.m4_sum[i] *= 0.5;
            }
        }

        let bin_hz = span_hz / self.fft_size as f32;
        let bin_to_hz = |b: usize| -> f64 {
            ref_center_hz as f64 + (b as f64 - self.fft_size as f64 * 0.5) * bin_hz as f64
        };

        // Burst detection on every block
        let mut frames = Vec::new();
        if profile == "burst" && !baseband_iq.is_empty() {
            let avg_p = baseband_iq.iter().map(|c| c.norm_sqr()).sum::<f32>() / baseband_iq.len() as f32;
            let blk_db = 10.0 * (avg_p + 1e-12).log10();
            if blk_db > floor_db + thresh_db {
                self.burst_active = true;
                self.burst_samples += baseband_iq.len() as u32;
                self.burst_peak_db = self.burst_peak_db.max(blk_db);
            } else if self.burst_active {
                let dur_ms = self.burst_samples as f32 * 1000.0 / baseband_rate.max(1.0);
                self.burst_count += 1;
                frames.push(AdvFrame::new(
                    "BURST",
                    format!(
                        "Paczka RF #{}: czas {:.1} ms • szczyt {:.1} dB @ {:.4} MHz",
                        self.burst_count,
                        dur_ms,
                        self.burst_peak_db,
                        tune_freq_hz as f64 / 1e6
                    ),
                    None,
                ));
                self.burst_active = false;
                self.burst_samples = 0;
                self.burst_peak_db = -120.0;
            }
        }

        // Hopper detection on every block
        if profile == "hopper" {
            let (pk_bin, pk_db) = spec_db
                .iter()
                .enumerate()
                .fold((0usize, -140.0f32), |best, (i, &v)| if v > best.1 { (i, v) } else { best });
            let min_hop_bins = ((param_f64(params, "min_hop_khz", 50.0) * 1000.0) / bin_hz.max(1.0) as f64).max(2.0) as usize;
            if pk_db > det_level {
                if let Some(prev) = self.last_peak_bin {
                    if pk_bin.abs_diff(prev) >= min_hop_bins {
                        self.hop_count += 1;
                        let f_mhz = bin_to_hz(pk_bin) / 1e6;
                        if self.hop_channels.len() >= 24 {
                            self.hop_channels.pop_front();
                        }
                        self.hop_channels.push_back(f_mhz);
                    }
                }
                self.last_peak_bin = Some(pk_bin);
            }
        }

        if self.blocks_seen % 5 != 0 && frames.is_empty() {
            return None;
        }

        let mut metrics = Vec::new();
        let visual: Option<AdvVisual>;

        match profile {
            "powerline" => {
                let mains = param_str(params, "mains_hz", "50").parse::<f32>().unwrap_or(50.0);
                let env: Vec<f32> = baseband_iq.iter().map(|c| c.norm()).collect();
                let h1 = goertzel_db(&env, baseband_rate, mains);
                let h2 = goertzel_db(&env, baseband_rate, mains * 2.0);
                let h3 = goertzel_db(&env, baseband_rate, mains * 3.0);
                let h4 = goertzel_db(&env, baseband_rate, mains * 4.0);
                let base_ref = goertzel_db(&env, baseband_rate, mains * 2.5);
                let comb_snr = ((h2.max(h1) + h4.max(h3)) * 0.5 - base_ref).max(0.0);
                let score = (comb_snr * 4.5).clamp(0.0, 100.0);
                metrics.push(AdvMetric::new("Indeks zakłóceń sieciowych", format!("{:.0}", score), "%", if score > 45.0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new(format!("Składowa {:.0} Hz", mains), format!("{:.1}", h1), "dB", "info"));
                metrics.push(AdvMetric::new(format!("2. harm. ({:.0} Hz)", mains * 2.0), format!("{:.1}", h2), "dB", "info"));
                metrics.push(AdvMetric::new("Zapas grzebienia", format!("{:.1}", comb_snr), "dB", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: format!("Obwiednia AM — korelacja sieci {:.0}/{:.0} Hz", mains, mains * 2.0),
                    points: super::meters::sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "kurtosis" => {
                let sk_thresh = param_f64(params, "sk_thresh", 1.8) as f32;
                let n = self.frame_count.max(1) as f64;
                let mut sk_bins = vec![1.0f32; self.fft_size];
                let mut rfi_bins = 0usize;
                let mut max_sk = 1.0f32;
                let mut max_sk_bin = self.fft_size / 2;
                for i in 0..self.fft_size {
                    let m2 = (self.m2_sum[i] / n).max(1e-18);
                    let m4 = self.m4_sum[i] / n;
                    let sk = ((m4 / (m2 * m2)) as f32).clamp(0.5, 25.0);
                    sk_bins[i] = sk;
                    if sk > sk_thresh {
                        rfi_bins += 1;
                    }
                    if sk > max_sk {
                        max_sk = sk;
                        max_sk_bin = i;
                    }
                }
                metrics.push(AdvMetric::new("Maks. Kurtoza (SK)", format!("{:.2}", max_sk), "(Gauss ≈ 1.0)", if max_sk > sk_thresh { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Kanały z RFI", format!("{}", rfi_bins), "binów", if rfi_bins > 0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Najsilniejsze RFI", format!("{:.4}", bin_to_hz(max_sk_bin) / 1e6), "MHz", "info"));
                metrics.push(AdvMetric::new("Tło szumu", format!("{:.1}", floor_db), "dBFS", "info"));
                if max_sk > sk_thresh && self.blocks_seen % 25 == 0 {
                    frames.push(AdvFrame::new(
                        "SK-RFI",
                        format!("Wykryto zakłócenie nie-Gaussowskie SK={:.2} @ {:.4} MHz", max_sk, bin_to_hz(max_sk_bin) / 1e6),
                        None,
                    ));
                }
                visual = Some(AdvVisual::Spectrum {
                    title: "Kurtoza widmowa (SK) w paśmie".to_string(),
                    bins: downsample_vec(&sk_bins, 128),
                    span_hz,
                });
            }
            "intermod" => {
                let peaks = find_local_peaks(&spec_db, det_level, 8);
                let mut im_found = Vec::new();
                for i in 0..peaks.len() {
                    for j in (i + 1)..peaks.len() {
                        let a = peaks[i].0 as isize;
                        let b = peaks[j].0 as isize;
                        for prod in [2 * a - b, 2 * b - a] {
                            if prod >= 1 && prod < (self.fft_size as isize - 1) {
                                let pb = prod as usize;
                                if spec_db[pb] >= det_level - 2.0 {
                                    im_found.push((pb, peaks[i].0, peaks[j].0, spec_db[pb]));
                                }
                            }
                        }
                    }
                }
                metrics.push(AdvMetric::new("Silne nośne", format!("{}", peaks.len()), "szczytów", "info"));
                metrics.push(AdvMetric::new("Podejrzane IM3", format!("{}", im_found.len()), "produktów", if im_found.is_empty() { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Tło widma", format!("{:.1}", floor_db), "dBFS", "info"));
                if let Some(&(pb, f1, f2, lvl)) = im_found.first() {
                    if self.blocks_seen % 20 == 0 {
                        frames.push(AdvFrame::new(
                            "IM3",
                            format!(
                                "Produkt IM3 @ {:.4} MHz ({:.1} dB) z {:.4} + {:.4} MHz",
                                bin_to_hz(pb) / 1e6,
                                lvl,
                                bin_to_hz(f1) / 1e6,
                                bin_to_hz(f2) / 1e6
                            ),
                            None,
                        ));
                    }
                }
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo RF (analiza intermodulacji IM3)".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz,
                });
            }
            "spur_image" => {
                let peaks = find_local_peaks(&spec_db, det_level, 10);
                let mut mirrors = 0usize;
                for &(b, lvl) in &peaks {
                    let mirror = self.fft_size.saturating_sub(1).saturating_sub(b);
                    if b.abs_diff(mirror) > 6 && spec_db[mirror] >= det_level - 3.0 {
                        mirrors += 1;
                        if self.blocks_seen % 25 == 0 {
                            frames.push(AdvFrame::new(
                                "IMAGE",
                                format!(
                                    "Para lustrzana {:.4} MHz ↔ {:.4} MHz (różnica {:.1} dB)",
                                    bin_to_hz(b) / 1e6,
                                    bin_to_hz(mirror) / 1e6,
                                    (lvl - spec_db[mirror]).abs()
                                ),
                                None,
                            ));
                        }
                    }
                }
                metrics.push(AdvMetric::new("Wykryte prążki", format!("{}", peaks.len()), "", "info"));
                metrics.push(AdvMetric::new("Pary lustrzane I/Q", format!("{}", mirrors / 2), "par", if mirrors > 0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Tło szumu", format!("{:.1}", floor_db), "dBFS", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo RF (spurs & odbicia lustrzane)".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz,
                });
            }
            "hopper" => {
                let unique_ch = self.hop_channels.len();
                metrics.push(AdvMetric::new("Wykryte przeskoki", format!("{}", self.hop_count), "hopów", "ok"));
                metrics.push(AdvMetric::new("Ostatnie kanały", format!("{}", unique_ch), "pozycji", "info"));
                if let Some(&last_mhz) = self.hop_channels.back() {
                    metrics.push(AdvMetric::new("Ostatni kanał", format!("{:.4}", last_mhz), "MHz", "info"));
                }
                visual = Some(AdvVisual::Spectrum {
                    title: "Aktywność FHSS w paśmie".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz,
                });
            }
            "birdie" => {
                let n = self.frame_count.max(1) as f32;
                let mut birdies = Vec::new();
                for i in 2..self.fft_size - 2 {
                    let pct = 100.0 * self.occ_hits[i] as f32 / n;
                    if pct > 80.0 && i.abs_diff(self.fft_size / 2) > 2 {
                        birdies.push((i, pct, spec_db[i]));
                    }
                }
                metrics.push(AdvMetric::new("Stałe nośne (Birdies)", format!("{}", birdies.len()), "szt.", if birdies.is_empty() { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Przebiegów analizy", format!("{}", self.frame_count), "ramek", "info"));
                if let Some(&(b, pct, lvl)) = birdies.first() {
                    metrics.push(AdvMetric::new("Główna nośna", format!("{:.4}", bin_to_hz(b) / 1e6), "MHz", "warn"));
                    if self.blocks_seen % 30 == 0 {
                        frames.push(AdvFrame::new(
                            "BIRDIE",
                            format!("Stała nośna {:.4} MHz (trwałość {:.0}%, {:.1} dB)", bin_to_hz(b) / 1e6, pct, lvl),
                            None,
                        ));
                    }
                }
                visual = Some(AdvVisual::Spectrum {
                    title: "Wykryte stałe nośne (Birdies)".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz,
                });
            }
            "burst" => {
                metrics.push(AdvMetric::new("Zarejestrowane paczki", format!("{}", self.burst_count), "szt.", "ok"));
                metrics.push(AdvMetric::new("Próg detekcji", format!("{:.1}", det_level), "dBFS", "info"));
                metrics.push(AdvMetric::new("Stan", if self.burst_active { "IMPULS!" } else { "Nasłuch" }, "", if self.burst_active { "ok" } else { "info" }));
                visual = Some(AdvVisual::Waveform {
                    title: "Obwiednia detektora paczek RF".to_string(),
                    points: super::meters::sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            _ => {
                // Spectrum occupancy monitor
                let n = self.frame_count.max(1) as f32;
                let occ_pct: Vec<f32> = self.occ_hits.iter().map(|&h| 100.0 * h as f32 / n).collect();
                let active_bins = occ_pct.iter().filter(|&&p| p >= 5.0).count();
                let band_occ = 100.0 * active_bins as f32 / self.fft_size as f32;
                let busiest = occ_pct
                    .iter()
                    .enumerate()
                    .fold((0usize, 0.0f32), |best, (i, &p)| if p > best.1 { (i, p) } else { best });
                metrics.push(AdvMetric::new("Zajętość pasma", format!("{:.1}", band_occ), "%", "ok"));
                metrics.push(AdvMetric::new("Aktywnych kanałów", format!("{}", active_bins), "binów", "info"));
                metrics.push(AdvMetric::new("Najczęstszy sygnał", format!("{:.4}", bin_to_hz(busiest.0) / 1e6), "MHz", "info"));
                metrics.push(AdvMetric::new("Obciążenie szczytu", format!("{:.0}", busiest.1), "% czasu", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Zajętość widma (% czasu aktywności)".to_string(),
                    bins: downsample_vec(&occ_pct, 128),
                    span_hz,
                });
            }
        }

        Some(AdvTelemetry {
            feature_id: feature_id.to_string(),
            status: format!("Skaner RFI aktywny ({:.3} MHz ± {:.0} kHz)", ref_center_hz as f64 / 1e6, span_hz / 2000.0),
            metrics,
            frames,
            visual,
        })
    }

    fn fft_from_raw_u8(&self, raw: &[u8]) -> (Vec<f32>, Vec<f32>) {
        let n = self.fft_size;
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        for i in 0..n {
            let re = (raw[i * 2] as f32 - 127.5) / 127.5;
            let im = (raw[i * 2 + 1] as f32 - 127.5) / 127.5;
            buf[i] = Complex32::new(re * self.window[i], im * self.window[i]);
        }
        self.run_fft(buf)
    }

    fn fft_from_complex(&self, iq: &[Complex32]) -> (Vec<f32>, Vec<f32>) {
        let n = self.fft_size;
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        for (i, &c) in iq.iter().take(n).enumerate() {
            buf[i] = c * self.window[i];
        }
        self.run_fft(buf)
    }

    fn run_fft(&self, mut buf: Vec<Complex32>) -> (Vec<f32>, Vec<f32>) {
        let n = self.fft_size;
        self.fft.process(&mut buf);
        let scale = 1.0 / (n as f32 * 0.5);
        let mut db = vec![-120.0f32; n];
        let mut pwr = vec![1e-12f32; n];
        for i in 0..n {
            let s = (i + n / 2) % n;
            let p = (buf[i].norm_sqr() * scale * scale).max(1e-12);
            pwr[s] = p;
            db[s] = 10.0 * p.log10();
        }
        (db, pwr)
    }
}

fn find_local_peaks(spec_db: &[f32], thresh_db: f32, max_count: usize) -> Vec<(usize, f32)> {
    let mut peaks = Vec::new();
    for i in 2..spec_db.len().saturating_sub(2) {
        if spec_db[i] >= thresh_db && spec_db[i] > spec_db[i - 1] && spec_db[i] >= spec_db[i + 1] {
            peaks.push((i, spec_db[i]));
        }
    }
    peaks.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    peaks.truncate(max_count);
    peaks
}
