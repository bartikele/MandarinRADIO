//! Real-time RF Metrology & Measurement Engine (all 17 Mierniki + FM/AM Modulation Monitors + Signal Workbench).

use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;
use std::sync::Arc;

use super::{AdvFrame, AdvMetric, AdvTelemetry, AdvVisual};
use crate::dsp::fast_atan2;

pub struct RfMetersEngine {
    fft_size: usize,
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    iq_ring: VecDeque<Complex32>,
    prev_iq: Complex32,
    // SINAD notch state
    notch_x1: f32,
    notch_x2: f32,
    notch_y1: f32,
    notch_y2: f32,
    // Stability & noise floor history
    freq_hist: VecDeque<f32>,
    noise_hist: VecDeque<f32>,
    // PTT / duty cycle tracking
    ptt_active: bool,
    ptt_total_blocks: u64,
    ptt_active_blocks: u64,
    ptt_events: u32,
    // Y-factor noise figure calibration
    y_cold_pwr: Option<f64>,
    y_hot_pwr: Option<f64>,
    // Glitch detection
    prev_raw_tail: Option<(u8, u8)>,
    glitch_count: u64,
    // CW keying tracker
    cw_high: bool,
    cw_run: u32,
    cw_dots: VecDeque<f32>,
    cw_dashes: VecDeque<f32>,
    // Peak hold
    peak_val: f32,
    blocks_seen: u64,
}

impl RfMetersEngine {
    pub fn new() -> Self {
        let fft_size = 1024;
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(fft_size);
        let window: Vec<f32> = (0..fft_size)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / (fft_size - 1) as f32).cos())
            .collect();
        Self {
            fft_size,
            fft,
            window,
            iq_ring: VecDeque::with_capacity(2048),
            prev_iq: Complex32::new(1.0, 0.0),
            notch_x1: 0.0,
            notch_x2: 0.0,
            notch_y1: 0.0,
            notch_y2: 0.0,
            freq_hist: VecDeque::with_capacity(120),
            noise_hist: VecDeque::with_capacity(240),
            ptt_active: false,
            ptt_total_blocks: 0,
            ptt_active_blocks: 0,
            ptt_events: 0,
            y_cold_pwr: None,
            y_hot_pwr: None,
            prev_raw_tail: None,
            glitch_count: 0,
            cw_high: false,
            cw_run: 0,
            cw_dots: VecDeque::with_capacity(40),
            cw_dashes: VecDeque::with_capacity(40),
            peak_val: -120.0,
            blocks_seen: 0,
        }
    }

    pub fn reset(&mut self) {
        self.iq_ring.clear();
        self.freq_hist.clear();
        self.noise_hist.clear();
        self.ptt_active = false;
        self.ptt_total_blocks = 0;
        self.ptt_active_blocks = 0;
        self.ptt_events = 0;
        self.glitch_count = 0;
        self.cw_dots.clear();
        self.cw_dashes.clear();
        self.peak_val = -120.0;
        self.blocks_seen = 0;
    }

    pub fn process(
        &mut self,
        feature_id: &str,
        profile: &str,
        params: &HashMap<String, Value>,
        baseband_iq: &[Complex32],
        baseband_rate: f32,
        audio_f32: &[f32],
        raw_iq_u8: &[u8],
        tune_freq_hz: u64,
        s_meter_db: f32,
    ) -> Option<AdvTelemetry> {
        self.blocks_seen += 1;
        for &c in baseband_iq {
            if self.iq_ring.len() >= self.fft_size {
                self.iq_ring.pop_front();
            }
            self.iq_ring.push_back(c);
        }

        // Throttle UI telemetry emission to ~6 Hz so WebSocket stays ultra-light
        if self.blocks_seen % 4 != 0 && self.blocks_seen > 2 {
            return None;
        }

        let ref_db = param_f64(params, "ref_level_db", 0.0) as f32;
        let mut metrics = Vec::new();
        let mut frames = Vec::new();
        let visual: Option<AdvVisual>;

        // Shared FFT power spectrum of baseband IQ
        let spec_db = self.compute_spectrum_db();
        let (peak_bin, peak_db, noise_db) = spectrum_stats(&spec_db);
        let bin_hz = baseband_rate / self.fft_size as f32;
        let carrier_off_hz = (peak_bin as f32 - (self.fft_size as f32 * 0.5)) * bin_hz;
        let snr_db = (peak_db - noise_db).max(0.0);

        match profile {
            "sdr_health" | "glitch" => {
                let (clip_pct, dc_i, dc_q, iq_imb_db, iq_phase_deg, glitches) =
                    self.analyze_raw_adc(raw_iq_u8);
                metrics.push(AdvMetric::new("ADC Clipping", format!("{:.2}", clip_pct), "%", if clip_pct > 0.5 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Offset DC (I / Q)", format!("{:+.2} / {:+.2}", dc_i, dc_q), "% FS", if dc_i.abs() > 3.0 || dc_q.abs() > 3.0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Balans I/Q", format!("{:+.2}", iq_imb_db), "dB", if iq_imb_db.abs() > 0.8 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Błąd fazy I/Q", format!("{:+.1}", iq_phase_deg), "°", "info"));
                metrics.push(AdvMetric::new("Glitche / uskoki", format!("{}", glitches), "zdarzeń", if glitches > 0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Moc sygnału", format!("{:.1}", s_meter_db + ref_db), "dBFS", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Obwiednia próbek strumienia ADC".to_string(),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "sinad" => {
                let tone_hz = param_f64(params, "tone_hz", 1000.0) as f32;
                let (sinad_db, thdn_pct) = self.compute_sinad(audio_f32, 48_000.0, tone_hz);
                if sinad_db > self.peak_val {
                    self.peak_val = sinad_db;
                }
                metrics.push(AdvMetric::new("FM SINAD", format!("{:.1}", sinad_db), "dB", if sinad_db >= 12.0 { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("THD + N", format!("{:.2}", thdn_pct), "%", if thdn_pct < 25.0 { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Ton referencyjny", format!("{:.0}", tone_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("Szczyt SINAD", format!("{:.1}", self.peak_val.max(0.0)), "dB", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db + ref_db), "dB", "info"));
                visual = Some(AdvVisual::Gauge {
                    label: "SINAD (12 dB = próg czułości)".to_string(),
                    value: sinad_db,
                    min: 0.0,
                    max: 40.0,
                    unit: "dB".to_string(),
                });
            }
            "fm_dev" => {
                let (peak_dev_hz, rms_dev_hz, ctcss_dev_hz) =
                    self.compute_fm_deviation(baseband_iq, baseband_rate);
                let target_khz = param_f64(params, "target_mod_khz", 5.0) as f32;
                let peak_khz = peak_dev_hz / 1000.0;
                metrics.push(AdvMetric::new("Dewiacja szczytowa", format!("{:.2}", peak_khz), "kHz", if peak_khz > target_khz * 1.15 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Dewiacja RMS", format!("{:.2}", rms_dev_hz / 1000.0), "kHz", "info"));
                metrics.push(AdvMetric::new("Dewiacja CTCSS/Sub", format!("{:.0}", ctcss_dev_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("Odstrojenie nośnej", format!("{:+.0}", carrier_off_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("SNR pasma", format!("{:.1}", snr_db), "dB", "ok"));
                visual = Some(AdvVisual::Gauge {
                    label: format!("Dewiacja FM (limit ±{:.1} kHz)", target_khz),
                    value: peak_khz,
                    min: 0.0,
                    max: (target_khz * 1.5).max(5.0),
                    unit: "kHz".to_string(),
                });
            }
            "am_mod" => {
                let (pos_pct, neg_pct, asym_pct) = compute_am_modulation(baseband_iq);
                metrics.push(AdvMetric::new("Modulacja +m", format!("{:.1}", pos_pct), "%", if pos_pct > 105.0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Modulacja -m", format!("{:.1}", neg_pct), "%", if neg_pct > 99.0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Asymetria nośnej", format!("{:+.1}", asym_pct), "%", "info"));
                metrics.push(AdvMetric::new("Poziom nośnej", format!("{:.1}", s_meter_db + ref_db), "dBFS", "info"));
                visual = Some(AdvVisual::Gauge {
                    label: "Głębokość modulacji AM".to_string(),
                    value: pos_pct.max(neg_pct),
                    min: 0.0,
                    max: 120.0,
                    unit: "%".to_string(),
                });
            }
            "carrier_acc" | "tx_stab" => {
                if self.freq_hist.len() >= 120 {
                    self.freq_hist.pop_front();
                }
                self.freq_hist.push_back(carrier_off_hz);
                let ppm = if tune_freq_hz > 0 {
                    carrier_off_hz as f64 / (tune_freq_hz as f64 / 1e6)
                } else {
                    0.0
                };
                let (min_f, max_f, drift_hz) = hist_stats(&self.freq_hist);
                metrics.push(AdvMetric::new("Błąd częstotliwości", format!("{:+.1}", carrier_off_hz), "Hz", if carrier_off_hz.abs() > 250.0 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Odchyłka PPM", format!("{:+.2}", ppm), "ppm", "info"));
                metrics.push(AdvMetric::new("Rozrzut (P-P)", format!("{:.1}", max_f - min_f), "Hz", "info"));
                metrics.push(AdvMetric::new("Dryft (okno)", format!("{:+.1}", drift_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("SNR nośnej", format!("{:.1}", snr_db), "dB", "ok"));
                visual = Some(AdvVisual::Waveform {
                    title: "Stabilność częstotliwości nośnej (Hz)".to_string(),
                    points: self.freq_hist.iter().copied().collect(),
                    min_y: (min_f - 50.0).min(-100.0),
                    max_y: (max_f + 50.0).max(100.0),
                });
            }
            "mer" | "workbench" => {
                let (mer_db, evm_pct, pts) = compute_mer_constellation(baseband_iq);
                let (obw_hz, bw26_hz) = compute_obw(&spec_db, bin_hz, 0.99);
                let (papr_db, _, _, _) = compute_papr_ccdf(baseband_iq);
                metrics.push(AdvMetric::new("MER", format!("{:.1}", mer_db), "dB", if mer_db >= 14.0 { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("EVM RMS", format!("{:.1}", evm_pct), "%", "info"));
                metrics.push(AdvMetric::new("99% OBW", format!("{:.2}", obw_hz / 1000.0), "kHz", "info"));
                metrics.push(AdvMetric::new("PAPR", format!("{:.1}", papr_db), "dB", "info"));
                metrics.push(AdvMetric::new("Szerokość -26 dB", format!("{:.2}", bw26_hz / 1000.0), "kHz", "info"));
                metrics.push(AdvMetric::new("Odstrojenie", format!("{:+.0}", carrier_off_hz), "Hz", "info"));
                visual = Some(AdvVisual::Constellation {
                    title: "Konstelacja I/Q pasma podstawowego".to_string(),
                    points: pts,
                });
            }
            "obw" => {
                let pct = (param_f64(params, "pct", 99.0) / 100.0).clamp(0.80, 0.999) as f32;
                let (obw_hz, bw26_hz) = compute_obw(&spec_db, bin_hz, pct);
                metrics.push(AdvMetric::new(format!("{:.1}% OBW", pct * 100.0), format!("{:.2}", obw_hz / 1000.0), "kHz", "ok"));
                metrics.push(AdvMetric::new("Szerokość -26 dB", format!("{:.2}", bw26_hz / 1000.0), "kHz", "info"));
                metrics.push(AdvMetric::new("Szczyt widma", format!("{:.1}", peak_db + ref_db), "dBFS", "info"));
                metrics.push(AdvMetric::new("Tło szumu", format!("{:.1}", noise_db + ref_db), "dBFS", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo pasma kanału (OBW)".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz: baseband_rate,
                });
            }
            "papr" => {
                let (papr_db, ccdf_10, ccdf_1, ccdf_01) = compute_papr_ccdf(baseband_iq);
                metrics.push(AdvMetric::new("Crest Factor (PAPR)", format!("{:.2}", papr_db), "dB", "ok"));
                metrics.push(AdvMetric::new("CCDF 10%", format!("{:.2}", ccdf_10), "dB", "info"));
                metrics.push(AdvMetric::new("CCDF 1%", format!("{:.2}", ccdf_1), "dB", "info"));
                metrics.push(AdvMetric::new("CCDF 0.1%", format!("{:.2}", ccdf_01), "dB", "info"));
                visual = Some(AdvVisual::Gauge {
                    label: "PAPR (0 dB = FM/CW, ~10 dB = OFDM)".to_string(),
                    value: papr_db,
                    min: 0.0,
                    max: 16.0,
                    unit: "dB".to_string(),
                });
            }
            "phase_noise" => {
                let off_hz = param_str(params, "offset_hz", "10000").parse::<f32>().unwrap_or(10_000.0);
                let pn1 = phase_noise_at(&spec_db, peak_bin, bin_hz, 1_000.0);
                let pn5 = phase_noise_at(&spec_db, peak_bin, bin_hz, 5_000.0);
                let pn10 = phase_noise_at(&spec_db, peak_bin, bin_hz, 10_000.0);
                let pn_sel = phase_noise_at(&spec_db, peak_bin, bin_hz, off_hz);
                metrics.push(AdvMetric::new(format!("Szum fazowy @{:.0}k", off_hz / 1000.0), format!("{:.1}", pn_sel), "dBc/Hz", "ok"));
                metrics.push(AdvMetric::new("@ 1 kHz", format!("{:.1}", pn1), "dBc/Hz", "info"));
                metrics.push(AdvMetric::new("@ 5 kHz", format!("{:.1}", pn5), "dBc/Hz", "info"));
                metrics.push(AdvMetric::new("@ 10 kHz", format!("{:.1}", pn10), "dBc/Hz", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo boczne szumu fazowego (dBFS)".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz: baseband_rate,
                });
            }
            "ssb_tx" => {
                let (papr_db, _, _, _) = compute_papr_ccdf(baseband_iq);
                let (imd3_dbc, carrier_sup_dbc) = estimate_ssb_imd(&spec_db, self.fft_size);
                metrics.push(AdvMetric::new("IMD3 (dwutonowy)", format!("{:.1}", imd3_dbc), "dBc", if imd3_dbc < -25.0 { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Tłumienie nośnej", format!("{:.1}", carrier_sup_dbc), "dBc", "info"));
                metrics.push(AdvMetric::new("PEP / AVG (PAPR)", format!("{:.1}", papr_db), "dB", "info"));
                metrics.push(AdvMetric::new("Poziom szczytowy", format!("{:.1}", peak_db + ref_db), "dBFS", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo nadajnika SSB (IMD)".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz: baseband_rate,
                });
            }
            "fsk_analyser" => {
                let (shift_hz, est_baud, center_hz) = analyze_fsk(baseband_iq, baseband_rate);
                metrics.push(AdvMetric::new("Shift FSK", format!("{:.0}", shift_hz), "Hz", "ok"));
                metrics.push(AdvMetric::new("Szacowana prędkość", format!("{:.1}", est_baud), "Bd", "ok"));
                metrics.push(AdvMetric::new("Środek FSK", format!("{:+.0}", center_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("SNR pasma", format!("{:.1}", snr_db), "dB", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo FSK (dwa piki Mark/Space)".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz: baseband_rate,
                });
            }
            "afsk_tuner" => {
                let mark_hz = param_f64(params, "mark_hz", 1200.0) as f32;
                let space_hz = param_f64(params, "space_hz", 2200.0) as f32;
                let m_db = goertzel_db(audio_f32, 48_000.0, mark_hz);
                let s_db = goertzel_db(audio_f32, 48_000.0, space_hz);
                let twist = m_db - s_db;
                metrics.push(AdvMetric::new(format!("MARK ({:.0} Hz)", mark_hz), format!("{:.1}", m_db), "dB", "ok"));
                metrics.push(AdvMetric::new(format!("SPACE ({:.0} Hz)", space_hz), format!("{:.1}", s_db), "dB", "ok"));
                metrics.push(AdvMetric::new("Twist (M - S)", format!("{:+.1}", twist), "dB", if twist.abs() > 4.0 { "warn" } else { "ok" }));
                visual = Some(AdvVisual::Gauge {
                    label: "Bilans AFSK Twist (ideał = 0 dB)".to_string(),
                    value: twist.clamp(-12.0, 12.0),
                    min: -12.0,
                    max: 12.0,
                    unit: "dB".to_string(),
                });
            }
            "y_factor" => {
                let enr_db = param_f64(params, "enr_db", 15.0);
                let state_str = param_str(params, "state", "cold");
                let lin_pwr = baseband_iq.iter().map(|c| (c.re * c.re + c.im * c.im) as f64).sum::<f64>()
                    / baseband_iq.len().max(1) as f64;
                if state_str == "hot" {
                    self.y_hot_pwr = Some(lin_pwr.max(1e-12));
                } else {
                    self.y_cold_pwr = Some(lin_pwr.max(1e-12));
                }
                let (y_db, nf_db) = match (self.y_hot_pwr, self.y_cold_pwr) {
                    (Some(h), Some(c)) if h > c * 1.01 => {
                        let y = h / c;
                        let nf = enr_db - 10.0 * (y - 1.0).log10();
                        (10.0 * y.log10(), nf)
                    }
                    _ => (0.0, 0.0),
                };
                metrics.push(AdvMetric::new("Noise Figure (NF)", if y_db > 0.05 { format!("{:.2}", nf_db) } else { "Zmierz COLD→HOT".to_string() }, "dB", "ok"));
                metrics.push(AdvMetric::new("Y-Factor", format!("{:.2}", y_db), "dB", "info"));
                metrics.push(AdvMetric::new("ENR źródła", format!("{:.1}", enr_db), "dB", "info"));
                metrics.push(AdvMetric::new("Stan", state_str.to_uppercase(), "", "info"));
                visual = Some(AdvVisual::Gauge {
                    label: "Współczynnik szumów (Noise Figure)".to_string(),
                    value: nf_db as f32,
                    min: 0.0,
                    max: 20.0,
                    unit: "dB".to_string(),
                });
            }
            "cw_keying" => {
                let (wpm, ratio) = self.update_cw_keying(baseband_iq, baseband_rate);
                metrics.push(AdvMetric::new("Prędkość CW", format!("{:.1}", wpm), "WPM", "ok"));
                metrics.push(AdvMetric::new("Proporcja kreska/kropka", format!("{:.2}:1", ratio), "(norma 3.0)", if (ratio - 3.0).abs() < 0.6 { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Odstrojenie", format!("{:+.0}", carrier_off_hz), "Hz", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Obwiednia kluczowania CW".to_string(),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "ptt_duty" => {
                let thresh = param_f64(params, "thresh_db", -65.0) as f32;
                self.ptt_total_blocks += 1;
                let now_active = s_meter_db > thresh;
                if now_active {
                    self.ptt_active_blocks += 1;
                }
                if now_active && !self.ptt_active {
                    self.ptt_events += 1;
                    frames.push(AdvFrame::new(
                        "PTT",
                        format!("Wykryto nadawanie PTT #{} ({:.1} dBFS @ {:.4} MHz)", self.ptt_events, s_meter_db, tune_freq_hz as f64 / 1e6),
                        None,
                    ));
                }
                self.ptt_active = now_active;
                let duty = 100.0 * self.ptt_active_blocks as f32 / self.ptt_total_blocks.max(1) as f32;
                if self.noise_hist.len() >= 120 {
                    self.noise_hist.pop_front();
                }
                self.noise_hist.push_back(s_meter_db);
                metrics.push(AdvMetric::new("Stan kanału", if now_active { "TX AKTYWNY" } else { "CISZA / RX" }, "", if now_active { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Duty Cycle", format!("{:.1}", duty), "%", "ok"));
                metrics.push(AdvMetric::new("Liczba PTT", format!("{}", self.ptt_events), "zdarzeń", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Poziom sygnału w czasie (dBFS)".to_string(),
                    points: self.noise_hist.iter().copied().collect(),
                    min_y: -120.0,
                    max_y: 0.0,
                });
            }
            _ => {
                // Noise floor logger / default meter
                if self.noise_hist.len() >= 180 {
                    self.noise_hist.pop_front();
                }
                self.noise_hist.push_back(noise_db + ref_db);
                let (mn, mx, _) = hist_stats(&self.noise_hist);
                let avg: f32 = self.noise_hist.iter().sum::<f32>() / self.noise_hist.len().max(1) as f32;
                metrics.push(AdvMetric::new("Tło szumowe (bieżące)", format!("{:.1}", noise_db + ref_db), "dBFS", "ok"));
                metrics.push(AdvMetric::new("Średnia", format!("{:.1}", avg), "dBFS", "info"));
                metrics.push(AdvMetric::new("Min / Max", format!("{:.1} / {:.1}", mn, mx), "dBFS", "info"));
                metrics.push(AdvMetric::new("SNR szczytu", format!("{:.1}", snr_db), "dB", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Historia poziomu tła szumowego (dBFS)".to_string(),
                    points: self.noise_hist.iter().copied().collect(),
                    min_y: (mn - 10.0).min(-120.0),
                    max_y: (mx + 10.0).max(-20.0),
                });
            }
        }

        Some(AdvTelemetry {
            feature_id: feature_id.to_string(),
            status: format!("Pomiar aktywny ({:.4} MHz)", tune_freq_hz as f64 / 1e6),
            metrics,
            frames,
            visual,
        })
    }

    fn compute_spectrum_db(&self) -> Vec<f32> {
        let n = self.fft_size;
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        let avail = self.iq_ring.len();
        let offset = n.saturating_sub(avail);
        for (i, &c) in self.iq_ring.iter().enumerate() {
            if offset + i < n {
                buf[offset + i] = c * self.window[offset + i];
            }
        }
        self.fft.process(&mut buf);
        let scale = 1.0 / (n as f32 * 0.5);
        let mut out = vec![-120.0f32; n];
        for i in 0..n {
            let shifted = (i + n / 2) % n;
            let p = (buf[i].norm_sqr() * scale * scale).max(1e-12);
            out[shifted] = 10.0 * p.log10();
        }
        out
    }

    fn analyze_raw_adc(&mut self, raw: &[u8]) -> (f32, f32, f32, f32, f32, u64) {
        if raw.len() < 64 {
            return (0.0, 0.0, 0.0, 0.0, 0.0, self.glitch_count);
        }
        let step = (raw.len() / 2 / 4096).max(1);
        let mut n = 0usize;
        let mut clips = 0usize;
        let mut sum_i = 0.0f64;
        let mut sum_q = 0.0f64;
        let mut sq_i = 0.0f64;
        let mut sq_q = 0.0f64;
        let mut cross = 0.0f64;

        if let Some((pi, pq)) = self.prev_raw_tail {
            let di = (raw[0] as i32 - pi as i32).abs();
            let dq = (raw[1] as i32 - pq as i32).abs();
            if di > 180 && dq > 180 {
                self.glitch_count += 1;
            }
        }
        let last = raw.len() - 2;
        self.prev_raw_tail = Some((raw[last], raw[last + 1]));

        for pair in raw.chunks_exact(2).step_by(step) {
            let bi = pair[0];
            let bq = pair[1];
            if bi <= 1 || bi >= 254 || bq <= 1 || bq >= 254 {
                clips += 1;
            }
            let fi = (bi as f64 - 127.5) / 127.5;
            let fq = (bq as f64 - 127.5) / 127.5;
            sum_i += fi;
            sum_q += fq;
            sq_i += fi * fi;
            sq_q += fq * fq;
            cross += fi * fq;
            n += 1;
        }
        let nf = n.max(1) as f64;
        let mi = sum_i / nf;
        let mq = sum_q / nf;
        let vi = (sq_i / nf - mi * mi).max(1e-9);
        let vq = (sq_q / nf - mq * mq).max(1e-9);
        let cov = cross / nf - mi * mq;
        let imb_db = (5.0 * (vi / vq).log10()) as f32;
        let phase_deg = ((cov / (vi * vq).sqrt()).clamp(-1.0, 1.0).asin() * 180.0 / std::f64::consts::PI) as f32;
        (
            100.0 * clips as f32 / n.max(1) as f32,
            (mi * 100.0) as f32,
            (mq * 100.0) as f32,
            imb_db,
            phase_deg,
            self.glitch_count,
        )
    }

    fn compute_sinad(&mut self, audio: &[f32], fs: f32, tone_hz: f32) -> (f32, f32) {
        if audio.len() < 64 {
            return (0.0, 100.0);
        }
        let w0 = TAU * (tone_hz.clamp(200.0, 4000.0)) / fs;
        let r = 0.96f32;
        let b0 = 1.0f32;
        let b1 = -2.0 * w0.cos();
        let b2 = 1.0f32;
        let a1 = -2.0 * r * w0.cos();
        let a2 = r * r;

        let mut pwr_tot = 0.0f64;
        let mut pwr_notch = 0.0f64;
        for &x in audio {
            let y = b0 * x + b1 * self.notch_x1 + b2 * self.notch_x2 - a1 * self.notch_y1 - a2 * self.notch_y2;
            self.notch_x2 = self.notch_x1;
            self.notch_x1 = x;
            self.notch_y2 = self.notch_y1;
            self.notch_y1 = y;
            pwr_tot += (x * x) as f64;
            pwr_notch += (y * y) as f64;
        }
        let ratio = (pwr_tot / pwr_notch.max(1e-12)).max(1.0);
        let sinad_db = (10.0 * ratio.log10()).clamp(0.0, 50.0) as f32;
        let thdn_pct = (100.0 / ratio.sqrt()).clamp(0.0, 100.0) as f32;
        (sinad_db, thdn_pct)
    }

    fn compute_fm_deviation(&mut self, iq: &[Complex32], fs: f32) -> (f32, f32, f32) {
        if iq.len() < 16 {
            return (0.0, 0.0, 0.0);
        }
        let scale = fs / TAU;
        let mut peak = 0.0f32;
        let mut sum_sq = 0.0f64;
        let mut sub_lpf = 0.0f32;
        let mut sub_sq = 0.0f64;
        let alpha = (TAU * 280.0 / fs).clamp(0.005, 0.25);

        for &c in iq {
            let prod = c * self.prev_iq.conj();
            self.prev_iq = c;
            let freq_hz = fast_atan2(prod.im, prod.re) * scale;
            let af = freq_hz.abs();
            if af > peak {
                peak = af;
            }
            sum_sq += (freq_hz * freq_hz) as f64;
            sub_lpf += alpha * (freq_hz - sub_lpf);
            sub_sq += (sub_lpf * sub_lpf) as f64;
        }
        let n = iq.len() as f64;
        let rms = (sum_sq / n).sqrt() as f32;
        let sub_peak = ((sub_sq / n).sqrt() * std::f64::consts::SQRT_2) as f32;
        (peak.min(fs * 0.45), rms.min(fs * 0.45), sub_peak.min(5000.0))
    }

    fn update_cw_keying(&mut self, iq: &[Complex32], fs: f32) -> (f32, f32) {
        if iq.is_empty() {
            return (0.0, 3.0);
        }
        let max_m = iq.iter().map(|c| c.norm()).fold(0.0f32, f32::max);
        let thresh = max_m * 0.45;
        if max_m < 1e-4 {
            return (0.0, 3.0);
        }
        for c in iq {
            let hi = c.norm() > thresh;
            if hi == self.cw_high {
                self.cw_run += 1;
            } else {
                let ms = self.cw_run as f32 * 1000.0 / fs;
                if self.cw_high && (15.0..=600.0).contains(&ms) {
                    if ms < 110.0 {
                        if self.cw_dots.len() >= 30 { self.cw_dots.pop_front(); }
                        self.cw_dots.push_back(ms);
                    } else {
                        if self.cw_dashes.len() >= 30 { self.cw_dashes.pop_front(); }
                        self.cw_dashes.push_back(ms);
                    }
                }
                self.cw_high = hi;
                self.cw_run = 1;
            }
        }
        let avg_dot = if !self.cw_dots.is_empty() {
            self.cw_dots.iter().sum::<f32>() / self.cw_dots.len() as f32
        } else {
            60.0
        };
        let avg_dash = if !self.cw_dashes.is_empty() {
            self.cw_dashes.iter().sum::<f32>() / self.cw_dashes.len() as f32
        } else {
            avg_dot * 3.0
        };
        let wpm = (1200.0 / avg_dot.max(15.0)).clamp(3.0, 60.0);
        let ratio = (avg_dash / avg_dot.max(1.0)).clamp(1.0, 6.0);
        (wpm, ratio)
    }
}

pub fn param_f64(params: &HashMap<String, Value>, key: &str, def: f64) -> f64 {
    params
        .get(key)
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok())))
        .unwrap_or(def)
}

pub fn param_bool(params: &HashMap<String, Value>, key: &str, def: bool) -> bool {
    params
        .get(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(def)
}

pub fn param_str<'a>(params: &'a HashMap<String, Value>, key: &str, def: &'a str) -> &'a str {
    params
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(def)
}

fn spectrum_stats(spec_db: &[f32]) -> (usize, f32, f32) {
    let mut peak_bin = spec_db.len() / 2;
    let mut peak_db = -140.0f32;
    for (i, &v) in spec_db.iter().enumerate() {
        if v > peak_db {
            peak_db = v;
            peak_bin = i;
        }
    }
    let mut sorted = spec_db.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let noise_db = sorted.get(sorted.len() / 5).copied().unwrap_or(-110.0);
    (peak_bin, peak_db, noise_db)
}

fn compute_am_modulation(iq: &[Complex32]) -> (f32, f32, f32) {
    if iq.len() < 16 {
        return (0.0, 0.0, 0.0);
    }
    let mut sum = 0.0f32;
    let mut mn = f32::MAX;
    let mut mx = 0.0f32;
    for c in iq {
        let m = c.norm();
        sum += m;
        if m < mn { mn = m; }
        if m > mx { mx = m; }
    }
    let carrier = (sum / iq.len() as f32).max(1e-6);
    let pos = ((mx - carrier) / carrier * 100.0).clamp(0.0, 150.0);
    let neg = ((carrier - mn) / carrier * 100.0).clamp(0.0, 100.0);
    (pos, neg, pos - neg)
}

fn compute_mer_constellation(iq: &[Complex32]) -> (f32, f32, Vec<[f32; 2]>) {
    if iq.len() < 16 {
        return (0.0, 100.0, Vec::new());
    }
    let rms = (iq.iter().map(|c| c.norm_sqr()).sum::<f32>() / iq.len() as f32).sqrt().max(1e-6);
    let step = (iq.len() / 160).max(1);
    let mut pts = Vec::with_capacity(160);
    let mut err_sq = 0.0f32;
    let mut ref_sq = 0.0f32;
    let ideal_mag = std::f32::consts::FRAC_1_SQRT_2;

    for c in iq.iter().step_by(step).take(160) {
        let x = (c.re / rms).clamp(-1.8, 1.8);
        let y = (c.im / rms).clamp(-1.8, 1.8);
        pts.push([x, y]);
        let ix = if x >= 0.0 { ideal_mag } else { -ideal_mag };
        let iy = if y >= 0.0 { ideal_mag } else { -ideal_mag };
        err_sq += (x - ix) * (x - ix) + (y - iy) * (y - iy);
        ref_sq += ix * ix + iy * iy;
    }
    let mer = (10.0 * (ref_sq / err_sq.max(1e-6)).log10()).clamp(0.0, 40.0);
    let evm = (100.0 * (err_sq / ref_sq.max(1e-6)).sqrt()).clamp(0.0, 100.0);
    (mer, evm, pts)
}

fn compute_obw(spec_db: &[f32], bin_hz: f32, fraction: f32) -> (f32, f32) {
    let lin: Vec<f32> = spec_db.iter().map(|&d| 10.0f32.powf(d / 10.0)).collect();
    let total: f32 = lin.iter().sum();
    if total <= 1e-12 {
        return (0.0, 0.0);
    }
    let edge = total * (1.0 - fraction) * 0.5;
    let mut acc = 0.0f32;
    let mut lo = 0usize;
    for (i, &p) in lin.iter().enumerate() {
        acc += p;
        if acc >= edge {
            lo = i;
            break;
        }
    }
    acc = 0.0;
    let mut hi = lin.len().saturating_sub(1);
    for (i, &p) in lin.iter().enumerate().rev() {
        acc += p;
        if acc >= edge {
            hi = i;
            break;
        }
    }
    let obw_hz = (hi.saturating_sub(lo) as f32) * bin_hz;
    let peak = spec_db.iter().copied().fold(-140.0f32, f32::max);
    let th26 = peak - 26.0;
    let lo26 = spec_db.iter().position(|&v| v >= th26).unwrap_or(lo);
    let hi26 = spec_db.iter().rposition(|&v| v >= th26).unwrap_or(hi);
    let bw26 = (hi26.saturating_sub(lo26) as f32) * bin_hz;
    (obw_hz, bw26)
}

fn compute_papr_ccdf(iq: &[Complex32]) -> (f32, f32, f32, f32) {
    if iq.len() < 16 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let mut pwrs: Vec<f32> = iq.iter().map(|c| c.norm_sqr()).collect();
    let avg = (pwrs.iter().sum::<f32>() / pwrs.len() as f32).max(1e-12);
    pwrs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = pwrs.len();
    let to_db = |idx: usize| (10.0 * (pwrs[idx.min(n - 1)] / avg).max(1e-6).log10()).max(0.0);
    (
        to_db(n - 1),
        to_db((n * 90) / 100),
        to_db((n * 99) / 100),
        to_db((n * 999) / 1000),
    )
}

fn phase_noise_at(spec_db: &[f32], peak_bin: usize, bin_hz: f32, offset_hz: f32) -> f32 {
    let shift = (offset_hz / bin_hz.max(1.0)).round() as usize;
    let carrier = spec_db.get(peak_bin).copied().unwrap_or(-60.0);
    let mut samples = Vec::new();
    if peak_bin >= shift {
        samples.push(spec_db[peak_bin - shift]);
    }
    if peak_bin + shift < spec_db.len() {
        samples.push(spec_db[peak_bin + shift]);
    }
    if samples.is_empty() {
        return -90.0;
    }
    let avg = samples.iter().sum::<f32>() / samples.len() as f32;
    let rbw_corr = 10.0 * (bin_hz * 1.5).max(1.0).log10();
    (avg - carrier - rbw_corr).clamp(-140.0, 0.0)
}

fn estimate_ssb_imd(spec_db: &[f32], n: usize) -> (f32, f32) {
    let mut peaks: Vec<(usize, f32)> = Vec::new();
    for i in 2..n.saturating_sub(2) {
        if spec_db[i] > spec_db[i - 1] && spec_db[i] >= spec_db[i + 1] {
            peaks.push((i, spec_db[i]));
        }
    }
    peaks.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let carrier_bin = n / 2;
    let top_db = peaks.first().map(|p| p.1).unwrap_or(-80.0);
    let carrier_sup = (spec_db[carrier_bin] - top_db).clamp(-90.0, 0.0);
    if peaks.len() >= 2 {
        let p1 = peaks[0].0 as isize;
        let p2 = peaks[1].0 as isize;
        let diff = (p1 - p2).abs();
        if diff >= 3 {
            let im_lo = (p1.min(p2) - diff).clamp(0, (n - 1) as isize) as usize;
            let im_hi = (p1.max(p2) + diff).clamp(0, (n - 1) as isize) as usize;
            let im_db = spec_db[im_lo].max(spec_db[im_hi]);
            return ((im_db - top_db).clamp(-80.0, 0.0), carrier_sup);
        }
    }
    (-35.0, carrier_sup)
}

fn analyze_fsk(iq: &[Complex32], fs: f32) -> (f32, f32, f32) {
    if iq.len() < 32 {
        return (0.0, 0.0, 0.0);
    }
    let scale = fs / TAU;
    let mut freqs = Vec::with_capacity(iq.len() - 1);
    for w in iq.windows(2) {
        let p = w[1] * w[0].conj();
        freqs.push(fast_atan2(p.im, p.re) * scale);
    }
    let mean = freqs.iter().sum::<f32>() / freqs.len() as f32;
    let mut pos_sum = 0.0f32;
    let mut pos_n = 0usize;
    let mut neg_sum = 0.0f32;
    let mut neg_n = 0usize;
    let mut zc = 0usize;
    for i in 0..freqs.len() {
        let d = freqs[i] - mean;
        if d >= 0.0 {
            pos_sum += d;
            pos_n += 1;
        } else {
            neg_sum += -d;
            neg_n += 1;
        }
        if i > 0 && ((freqs[i] >= mean) != (freqs[i - 1] >= mean)) {
            zc += 1;
        }
    }
    let shift = (pos_sum / pos_n.max(1) as f32) + (neg_sum / neg_n.max(1) as f32);
    let dur_s = freqs.len() as f32 / fs;
    let est_baud = (zc as f32 / dur_s.max(1e-4) * 1.4).clamp(10.0, 24000.0);
    (shift.clamp(0.0, fs * 0.45), est_baud, mean)
}

pub fn goertzel_db(samples: &[f32], fs: f32, target_hz: f32) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let w = TAU * target_hz / fs;
    let coeff = 2.0 * w.cos();
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    for &x in samples {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0) / (samples.len() as f32).powi(2);
    (10.0 * (power + 1e-12).log10()).clamp(-120.0, 10.0)
}

fn hist_stats(h: &VecDeque<f32>) -> (f32, f32, f32) {
    if h.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mut mn = f32::MAX;
    let mut mx = f32::MIN;
    for &v in h {
        if v < mn { mn = v; }
        if v > mx { mx = v; }
    }
    let drift = h.back().copied().unwrap_or(0.0) - h.front().copied().unwrap_or(0.0);
    (mn, mx, drift)
}

pub fn sample_envelope_points(iq: &[Complex32], max_pts: usize) -> Vec<f32> {
    if iq.is_empty() {
        return Vec::new();
    }
    let step = (iq.len() / max_pts.max(1)).max(1);
    let mut pts: Vec<f32> = iq.iter().step_by(step).take(max_pts).map(|c| c.norm()).collect();
    let mx = pts.iter().copied().fold(1e-6f32, f32::max);
    for v in &mut pts {
        *v = (*v / mx).clamp(0.0, 1.0);
    }
    pts
}

pub fn downsample_vec(src: &[f32], out_len: usize) -> Vec<f32> {
    if src.is_empty() || out_len == 0 {
        return Vec::new();
    }
    if src.len() <= out_len {
        return src.to_vec();
    }
    let chunk = src.len() as f32 / out_len as f32;
    (0..out_len)
        .map(|i| {
            let a = (i as f32 * chunk) as usize;
            let b = (((i + 1) as f32 * chunk) as usize).min(src.len()).max(a + 1);
            src[a..b].iter().copied().fold(-140.0f32, f32::max)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_meters_sinad_and_fm_deviation_accuracy() {
        let mut eng = RfMetersEngine::new();
        let fs = 48_000.0f32;
        // 1 kHz pure tone with small noise -> high SINAD (> 25 dB)
        let audio: Vec<f32> = (0..4096)
            .map(|i| 0.5 * (TAU * 1000.0 * i as f32 / fs).sin() + 0.005 * ((i as f32 * 0.73).cos()))
            .collect();
        let (sinad, thdn) = eng.compute_sinad(&audio, fs, 1000.0);
        assert!(sinad > 20.0, "Expected SINAD > 20 dB, got {}", sinad);
        assert!(thdn < 10.0, "Expected THD+N < 10%, got {}", thdn);

        // FM modulated complex IQ with ±3.0 kHz peak deviation
        let mut ph = 0.0f32;
        let iq: Vec<Complex32> = (0..2048)
            .map(|i| {
                let inst_f = 3000.0 * (TAU * 400.0 * i as f32 / fs).sin();
                ph += TAU * inst_f / fs;
                Complex32::new(ph.cos(), ph.sin())
            })
            .collect();
        let (peak_hz, _rms_hz, _) = eng.compute_fm_deviation(&iq, fs);
        assert!((peak_hz - 3000.0).abs() < 200.0, "Expected ~3000 Hz peak dev, got {}", peak_hz);
    }
}
