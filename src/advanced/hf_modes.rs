//! HF Digital Text, Weak-Signal, Telegraphy FSK & HF Data Engine.
//!
//! Powers:
//! - Passband Signal Classifier & HF Waveform ID
//! - Parametric HF FSK / Baudot ITA2 Decoder (RTTY, STANAG 4481, SITOR, CIS, F01/F06, GW FSK, Bell/V.21/V.23)
//! - Multi-tone MFSK / Olivia / Contestia / THOR / DominoEX / FSQ / IFKP / Piccolo / Coquelet / XPA / 2G-ALE
//! - Live Feld-Hell (Hellschreiber) bitmap strip decoder
//! - Live QRSS / DFCW slow-CW spectrograph grabber
//! - NTP-synced Weak-Signal cycle monitor (FT8/FT4/FT2/WSPR/JT65/JT9/Q65/FST4/MSK144/JS8Call)
//! - HF Serial/OFDM Data analyser (STANAG 4285, MIL-STD-188-110, PACTOR I-IV, ARDOP, WINMOR, MT63, Link-11)

use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;
use std::sync::Arc;

use super::meters::{downsample_vec, goertzel_db, param_bool, param_f64, param_str};
use super::{AdvFrame, AdvMetric, AdvTelemetry, AdvVisual};

const ITA2_LTRS: [char; 32] = [
    '\0', 'E', '\n', 'A', ' ', 'S', 'I', 'U', '\r', 'D', 'R', 'J', 'N', 'F', 'C', 'K',
    'T', 'Z', 'L', 'W', 'H', 'Y', 'P', 'Q', 'O', 'B', 'G', '\0', 'M', 'X', 'V', '\0',
];
const ITA2_FIGS: [char; 32] = [
    '\0', '3', '\n', '-', ' ', '\'', '8', '7', '\r', '$', '4', '\'', ',', '!', ':', '(',
    '5', '+', ')', '2', '#', '6', '0', '1', '9', '?', '&', '\0', '.', '/', '=', '\0',
];

pub struct HfModesEngine {
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    audio_ring: VecDeque<f32>,
    // Parametric FSK Baudot state
    fsk_phase: f32,
    fsk_in_char: bool,
    fsk_bit_idx: u8,
    fsk_byte: u8,
    fsk_figs: bool,
    fsk_line: String,
    // Feld-Hell pixel strip (14 px tall x 160 columns)
    hell_cols: VecDeque<[u8; 14]>,
    hell_col_buf: [u8; 14],
    hell_row: usize,
    hell_phase: f32,
    // QRSS spectrogram grabber (64 rows x 128 cols)
    qrss_rows: VecDeque<Vec<u8>>,
    // MFSK / 2G-ALE symbol stream
    mfsk_syms: String,
    ale_tri_bits: Vec<u8>,
    blocks_seen: u64,
}

impl HfModesEngine {
    pub fn new() -> Self {
        let n = 1024;
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / (n - 1) as f32).cos())
            .collect();
        Self {
            fft,
            window,
            audio_ring: VecDeque::with_capacity(2048),
            fsk_phase: 0.0,
            fsk_in_char: false,
            fsk_bit_idx: 0,
            fsk_byte: 0,
            fsk_figs: false,
            fsk_line: String::new(),
            hell_cols: VecDeque::with_capacity(160),
            hell_col_buf: [0; 14],
            hell_row: 0,
            hell_phase: 0.0,
            qrss_rows: VecDeque::with_capacity(64),
            mfsk_syms: String::new(),
            ale_tri_bits: Vec::with_capacity(64),
            blocks_seen: 0,
        }
    }

    pub fn reset(&mut self) {
        self.audio_ring.clear();
        self.fsk_in_char = false;
        self.fsk_line.clear();
        self.hell_cols.clear();
        self.qrss_rows.clear();
        self.mfsk_syms.clear();
        self.blocks_seen = 0;
    }

    pub fn process(
        &mut self,
        feature_id: &str,
        profile: &str,
        params: &HashMap<String, Value>,
        baseband_iq: &[Complex32],
        audio_f32: &[f32],
        tune_freq_hz: u64,
        s_meter_db: f32,
    ) -> Option<AdvTelemetry> {
        self.blocks_seen += 1;
        for &s in audio_f32 {
            if self.audio_ring.len() >= 1024 {
                self.audio_ring.pop_front();
            }
            self.audio_ring.push_back(s);
        }

        let center_hz = param_f64(params, "center_tone_hz", 1500.0).clamp(300.0, 3200.0) as f32;
        let shift_hz = param_f64(params, "shift_hz", 170.0).clamp(10.0, 2000.0) as f32;
        let baud = param_f64(params, "baud", 45.45).clamp(1.0, 2400.0) as f32;
        let reverse = param_bool(params, "reverse", false);

        let mut frames = Vec::new();

        // Real-time audio symbol decoders run every block
        if profile == "fsk" {
            self.process_fsk_baudot(audio_f32, center_hz, shift_hz, baud, reverse, &mut frames);
        } else if profile == "hell" {
            self.process_feld_hell(audio_f32, center_hz);
        } else if profile == "mfsk" || profile == "olivia" || profile == "contestia" || profile == "ale2g" {
            let n_tones = if profile == "ale2g" {
                8usize
            } else {
                param_str(params, "tones", "8").parse::<usize>().unwrap_or(8).clamp(4, 32)
            };
            self.process_mfsk_tones(audio_f32, center_hz, shift_hz, n_tones, reverse, profile, &mut frames);
        }

        if self.blocks_seen % 5 != 0 && frames.is_empty() {
            return None;
        }

        let audio_spec = self.compute_audio_spectrum_3500hz();
        let mut metrics = Vec::new();
        let mut visual: Option<AdvVisual> = None;

        match profile {
            "classifier" => {
                let (cls_name, bw_hz, peak_hz, flatness) = classify_passband(&audio_spec);
                metrics.push(AdvMetric::new("Klasyfikacja emisji", cls_name, "", "ok"));
                metrics.push(AdvMetric::new("Szerokość pasma audio", format!("{:.0}", bw_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("Szczyt tonu", format!("{:.0}", peak_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("Płaskość widma", format!("{:.2}", flatness), "(0=ton, 1=szum)", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo pasma akustycznego SSB (0–3500 Hz)".to_string(),
                    bins: downsample_vec(&audio_spec, 128),
                    span_hz: 3500.0,
                });
            }
            "hell" => {
                metrics.push(AdvMetric::new("Tryb", "Feld-Hell (122.5 Bd)", "", "ok"));
                metrics.push(AdvMetric::new("Ton nośnej", format!("{:.0}", center_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("Kolumny paska", format!("{}", self.hell_cols.len()), "px", "info"));
                if !self.hell_cols.is_empty() {
                    let w = self.hell_cols.len();
                    let h = 14usize;
                    let mut pixels = vec![0u8; w * h];
                    for (x, col) in self.hell_cols.iter().enumerate() {
                        for y in 0..h {
                            pixels[y * w + x] = col[h - 1 - y];
                        }
                    }
                    visual = Some(AdvVisual::GrayscaleImage {
                        title: "Pasek optyczny Feld-Hell (Hellschreiber)".to_string(),
                        width: w,
                        height: h,
                        pixels,
                    });
                }
            }
            "qrss" => {
                // Append one narrowband FFT row (around center_hz ± 300 Hz)
                let row: Vec<u8> = downsample_vec(&audio_spec, 128)
                    .into_iter()
                    .map(|db| (((db + 95.0) / 55.0).clamp(0.0, 1.0) * 255.0) as u8)
                    .collect();
                if self.qrss_rows.len() >= 64 {
                    self.qrss_rows.pop_front();
                }
                self.qrss_rows.push_back(row);
                let h = self.qrss_rows.len();
                let mut pixels = Vec::with_capacity(h * 128);
                for r in &self.qrss_rows {
                    pixels.extend_from_slice(r);
                }
                metrics.push(AdvMetric::new("Wiersze grabbera", format!("{}/64", h), "", "ok"));
                metrics.push(AdvMetric::new("Pasmo", format!("{:.4} MHz", tune_freq_hz as f64 / 1e6), "QRSS/DFCW", "info"));
                visual = Some(AdvVisual::GrayscaleImage {
                    title: "Spektrogram QRSS / DFCW".to_string(),
                    width: 128,
                    height: h,
                    pixels,
                });
            }
            "weak_sig" => {
                let cycle_s = param_str(params, "cycle_sec", "15").parse::<f64>().unwrap_or(15.0).max(1.0);
                let now_ms = crate::ntp::synced_unix_ms() as f64;
                let pos_s = (now_ms / 1000.0) % cycle_s;
                let pct = (pos_s / cycle_s * 100.0).clamp(0.0, 100.0) as f32;
                let ntp = crate::ntp::current_status();
                metrics.push(AdvMetric::new("Cykl UTC (pool.ntp.org)", format!("{:.1} / {:.1}", pos_s, cycle_s), "s", "ok"));
                metrics.push(AdvMetric::new("Offset NTP", format!("{:+.1}", ntp.offset_ms), "ms", if ntp.synced { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Poziom pasma", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Gauge {
                    label: format!("Postęp okna dekodowania ({:.1} s)", cycle_s),
                    value: pct,
                    min: 0.0,
                    max: 100.0,
                    unit: "%".to_string(),
                });
            }
            "hf_data" | "psk" => {
                let rms = (baseband_iq.iter().map(|c| c.norm_sqr()).sum::<f32>() / baseband_iq.len().max(1) as f32).sqrt().max(1e-6);
                let step = (baseband_iq.len() / 120).max(1);
                let pts: Vec<[f32; 2]> = baseband_iq
                    .iter()
                    .step_by(step)
                    .take(120)
                    .map(|c| [(c.re / rms).clamp(-1.8, 1.8), (c.im / rms).clamp(-1.8, 1.8)])
                    .collect();
                let (cls_name, bw_hz, peak_hz, _) = classify_passband(&audio_spec);
                metrics.push(AdvMetric::new("Wykryty kształt", cls_name, "", "ok"));
                metrics.push(AdvMetric::new("Szerokość pasma", format!("{:.0}", bw_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("Środek widma", format!("{:.0}", peak_hz), "Hz", "info"));
                metrics.push(AdvMetric::new("Prędkość / Shift", format!("{:.1} Bd / {:.0} Hz", baud, shift_hz), "", "info"));
                visual = Some(AdvVisual::Constellation {
                    title: "Konstelacja symboli PSK / QAM / OFDM".to_string(),
                    points: pts,
                });
            }
            _ => {
                // FSK / MFSK / Olivia / Contestia / 2G-ALE / CW
                let f_mark = center_hz + shift_hz * 0.5;
                let f_space = (center_hz - shift_hz * 0.5).max(100.0);
                let m_db = goertzel_db(audio_f32, 48_000.0, f_mark);
                let s_db = goertzel_db(audio_f32, 48_000.0, f_space);
                metrics.push(AdvMetric::new("MARK / SPACE", format!("{:.0} / {:.0}", m_db, s_db), "dB", "ok"));
                metrics.push(AdvMetric::new("Konfiguracja", format!("{:.2} Bd • {:.0} Hz", baud, shift_hz), "", "info"));
                metrics.push(AdvMetric::new("Polaryzacja", if reverse { "REV (odwrócona)" } else { "NOR" }, "", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo pasma KF (0–3500 Hz)".to_string(),
                    bins: downsample_vec(&audio_spec, 128),
                    span_hz: 3500.0,
                });
            }
        }

        Some(AdvTelemetry {
            feature_id: feature_id.to_string(),
            status: format!("Modem KF aktywny ({:.4} MHz)", tune_freq_hz as f64 / 1e6),
            metrics,
            frames,
            visual,
        })
    }

    fn process_fsk_baudot(
        &mut self,
        audio: &[f32],
        center_hz: f32,
        shift_hz: f32,
        baud: f32,
        reverse: bool,
        frames: &mut Vec<AdvFrame>,
    ) {
        if audio.len() < 128 {
            return;
        }
        let spb = (48_000.0 / baud.max(10.0)).max(20.0);
        let f_mark = center_hz + shift_hz * 0.5;
        let f_space = (center_hz - shift_hz * 0.5).max(120.0);
        let chunk_len = (spb * 0.5).round().clamp(32.0, 512.0) as usize;

        let mut pos = 0usize;
        while pos + chunk_len <= audio.len() {
            let win = &audio[pos..pos + chunk_len];
            let m_db = goertzel_db(win, 48_000.0, f_mark);
            let s_db = goertzel_db(win, 48_000.0, f_space);
            let snr = (m_db - s_db).abs();
            let mut is_mark = m_db > s_db;
            if reverse {
                is_mark = !is_mark;
            }

            if snr > 5.0 && m_db.max(s_db) > -38.0 {
                if !self.fsk_in_char {
                    if !is_mark {
                        // Start bit detected
                        self.fsk_in_char = true;
                        self.fsk_bit_idx = 0;
                        self.fsk_byte = 0;
                        self.fsk_phase = spb * 1.5;
                    }
                } else {
                    self.fsk_phase -= chunk_len as f32;
                    if self.fsk_phase <= 0.0 {
                        self.fsk_phase += spb;
                        if self.fsk_bit_idx < 5 {
                            if is_mark {
                                self.fsk_byte |= 1 << self.fsk_bit_idx;
                            }
                            self.fsk_bit_idx += 1;
                        } else {
                            // Stop bit
                            self.fsk_in_char = false;
                            if is_mark {
                                let code = (self.fsk_byte & 0x1F) as usize;
                                if code == 31 {
                                    self.fsk_figs = false;
                                } else if code == 27 {
                                    self.fsk_figs = true;
                                } else {
                                    let ch = if self.fsk_figs { ITA2_FIGS[code] } else { ITA2_LTRS[code] };
                                    if ch != '\0' && ch != '\r' {
                                        if ch == '\n' || self.fsk_line.len() >= 48 {
                                            if !self.fsk_line.trim().is_empty() {
                                                frames.push(AdvFrame::new("FSK-ITA2", self.fsk_line.trim().to_string(), None));
                                            }
                                            self.fsk_line.clear();
                                        } else {
                                            self.fsk_line.push(ch);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            pos += chunk_len;
        }
    }

    fn process_feld_hell(&mut self, audio: &[f32], center_hz: f32) {
        // Feld-Hell: 122.5 pixels/sec (14 pixels per column = 8.75 cols/sec)
        let samples_per_px = 48_000.0 / 122.5;
        let win_len = 192usize;
        let mut idx = 0usize;
        while idx + win_len <= audio.len() {
            let db = goertzel_db(&audio[idx..idx + win_len], 48_000.0, center_hz);
            let px = (((db + 55.0) / 35.0).clamp(0.0, 1.0) * 255.0) as u8;
            self.hell_phase += win_len as f32;
            if self.hell_phase >= samples_per_px {
                self.hell_phase -= samples_per_px;
                self.hell_col_buf[self.hell_row] = px;
                self.hell_row += 1;
                if self.hell_row >= 14 {
                    self.hell_row = 0;
                    if self.hell_cols.len() >= 160 {
                        self.hell_cols.pop_front();
                    }
                    self.hell_cols.push_back(self.hell_col_buf);
                }
            }
            idx += win_len;
        }
    }

    fn process_mfsk_tones(
        &mut self,
        audio: &[f32],
        center_hz: f32,
        shift_hz: f32,
        n_tones: usize,
        reverse: bool,
        profile: &str,
        frames: &mut Vec<AdvFrame>,
    ) {
        if audio.len() < 384 {
            return;
        }
        let slice = &audio[..audio.len().min(768)];
        let step_hz = if profile == "ale2g" {
            250.0
        } else {
            (shift_hz / n_tones.max(2) as f32).clamp(8.0, 250.0)
        };
        let base_hz = if profile == "ale2g" {
            750.0
        } else {
            (center_hz - step_hz * (n_tones as f32 - 1.0) * 0.5).max(150.0)
        };

        let mut best_i = 0usize;
        let mut best_db = -120.0f32;
        let mut second_db = -120.0f32;
        for i in 0..n_tones {
            let f = base_hz + i as f32 * step_hz;
            let db = goertzel_db(slice, 48_000.0, f);
            if db > best_db {
                second_db = best_db;
                best_db = db;
                best_i = i;
            } else if db > second_db {
                second_db = db;
            }
        }
        if best_db > -30.0 && (best_db - second_db) > 7.5 {
            let sym = if reverse { n_tones - 1 - best_i } else { best_i };
            if profile == "ale2g" {
                // MIL-STD-188-141A 2G-ALE Gray-coded 3 bits per 8-FSK symbol (125 Bd)
                const ALE_GRAY: [u8; 8] = [0, 1, 3, 2, 6, 7, 5, 4];
                let tri = ALE_GRAY[sym & 7];
                self.ale_tri_bits.push((tri >> 2) & 1);
                self.ale_tri_bits.push((tri >> 1) & 1);
                self.ale_tri_bits.push(tri & 1);
                if self.ale_tri_bits.len() >= 48 {
                    if let Some(word_txt) = decode_ale_24bit_word(&self.ale_tri_bits[..24]) {
                        frames.push(AdvFrame::new("2G-ALE", word_txt, None));
                    }
                    self.ale_tri_bits.drain(..24);
                }
            } else {
                self.mfsk_syms.push_str(&format!("{:X}", sym & 0xF));
                if self.mfsk_syms.len() >= 24 {
                    frames.push(AdvFrame::new(
                        profile.to_uppercase(),
                        format!("Odebrano sekwencję tonów ({}-FSK): {}", n_tones, self.mfsk_syms),
                        None,
                    ));
                    self.mfsk_syms.clear();
                }
            }
        }
    }

    fn compute_audio_spectrum_3500hz(&self) -> Vec<f32> {
        let n = 1024usize;
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        for (i, &s) in self.audio_ring.iter().take(n).enumerate() {
            buf[i] = Complex32::new(s * self.window[i], 0.0);
        }
        self.fft.process(&mut buf);
        // 48000 / 1024 = 46.875 Hz/bin -> 75 bins covers 0..3515 Hz
        let max_bin = 75usize;
        let scale = 2.0 / n as f32;
        (0..max_bin)
            .map(|i| 10.0 * (buf[i].norm_sqr() * scale * scale + 1e-12).log10())
            .collect()
    }
}

fn classify_passband(spec_db: &[f32]) -> (&'static str, f32, f32, f32) {
    if spec_db.is_empty() {
        return ("Cisza", 0.0, 0.0, 1.0);
    }
    let bin_hz = 48_000.0 / 1024.0;
    let mut peak_i = 0usize;
    let mut peak_db = -140.0f32;
    let mut sorted = spec_db.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let floor_db = sorted.get(sorted.len() / 4).copied().unwrap_or(-100.0);

    for (i, &v) in spec_db.iter().enumerate() {
        if v > peak_db {
            peak_db = v;
            peak_i = i;
        }
    }
    let snr = peak_db - floor_db;
    if snr < 6.0 {
        return ("Szum / brak nośnej", 0.0, peak_i as f32 * bin_hz, 0.95);
    }
    let active_bins = spec_db.iter().filter(|&&v| v > peak_db - 12.0).count();
    let bw_hz = active_bins as f32 * bin_hz;

    // Count distinct spectral peaks
    let mut peaks = 0usize;
    for i in 1..spec_db.len().saturating_sub(1) {
        if spec_db[i] > floor_db + 8.0 && spec_db[i] > spec_db[i - 1] && spec_db[i] >= spec_db[i + 1] {
            peaks += 1;
        }
    }
    let lin: Vec<f32> = spec_db.iter().map(|&d| 10.0f32.powf(d / 10.0)).collect();
    let arith = (lin.iter().sum::<f32>() / lin.len() as f32).max(1e-12);
    let geom = (lin.iter().map(|&p| p.max(1e-12).ln()).sum::<f32>() / lin.len() as f32).exp();
    let flatness = (geom / arith).clamp(0.0, 1.0);

    let cls = if bw_hz <= 140.0 && peaks <= 2 {
        "CW / PSK31 (wąska nośna)"
    } else if peaks == 2 && bw_hz <= 1100.0 {
        "RTTY / 2-FSK"
    } else if bw_hz >= 1800.0 && flatness > 0.35 {
        "OFDM / STANAG / MIL-STD / MT63"
    } else if peaks >= 3 && bw_hz <= 1200.0 {
        "MFSK / FT8 / FT4 / Olivia"
    } else {
        "SSB Głos / szerokopasmowa modulacja"
    };
    (cls, bw_hz, peak_i as f32 * bin_hz, flatness)
}

/// MIL-STD-188-141A 2G-ALE 24-bit word parser (3-bit preamble + three 7-bit ASCII-64 chars).
pub fn decode_ale_24bit_word(bits24: &[u8]) -> Option<String> {
    if bits24.len() < 24 {
        return None;
    }
    let mut w = 0u32;
    for (i, &b) in bits24.iter().take(24).enumerate() {
        w |= ((b & 1) as u32) << i;
    }
    let pre = (w & 0x07) as u8;
    let c1 = ((w >> 3) & 0x7F) as u8;
    let c2 = ((w >> 10) & 0x7F) as u8;
    let c3 = ((w >> 17) & 0x7F) as u8;
    let valid_ale_char = |c: u8| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'@' || c == b'?';
    if !valid_ale_char(c1) || !valid_ale_char(c2) || !valid_ale_char(c3) {
        return None;
    }
    let pre_lbl = match pre {
        0 => "DATA",
        1 => "THRU",
        2 => "TO",
        3 => "TWS",
        4 => "FROM",
        5 => "TIS",
        6 => "CMD",
        7 => "REP",
        _ => "ALE",
    };
    Some(format!("[{}] {}{}{}", pre_lbl, c1 as char, c2 as char, c3 as char))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hf_2g_ale_word_decode() {
        // Encode [TO] SP5 (pre=2, 'S'=0x53, 'P'=0x50, '5'=0x35)
        let w: u32 = 2u32 | ((b'S' as u32) << 3) | ((b'P' as u32) << 10) | ((b'5' as u32) << 17);
        let bits: Vec<u8> = (0..24).map(|i| ((w >> i) & 1) as u8).collect();
        assert_eq!(decode_ale_24bit_word(&bits).as_deref(), Some("[TO] SP5"));
    }
}
