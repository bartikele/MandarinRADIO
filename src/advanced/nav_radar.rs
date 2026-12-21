//! Aviation Navigation (VOR, ILS, Markers, NDB, SELCAL, DME, GBAS, eLoran),
//! Radar Pulse Analyser (SSR 1030, Mode S Uplink, Marine/Weather/CODAR),
//! Maritime (AIS 9600 GMSK, NAVTEX, DSC, ATIS, WEFAX 120 LPM), SAR (ELT 121.5, COSPAS-SARSAT 406),
//! Tone Signaling (DTMF, 5-Tone, MDC-1200, FleetSync) and Real-Time Voice Inversion Scrambler.

use rustfft::num_complex::Complex32;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::f32::consts::{PI, TAU};

use super::meters::{goertzel_db, param_bool, param_f64, param_str, sample_envelope_points};
use super::{AdvFrame, AdvMetric, AdvTelemetry, AdvVisual};
use crate::dsp::fast_atan2;

const SELCAL_TONES: [(char, f32); 16] = [
    ('A', 312.6), ('B', 346.7), ('C', 384.6), ('D', 426.6),
    ('E', 473.2), ('F', 524.8), ('G', 582.1), ('H', 645.7),
    ('J', 716.1), ('K', 794.3), ('L', 881.0), ('M', 977.2),
    ('P', 1083.9), ('Q', 1202.3), ('R', 1333.5), ('S', 1479.1),
];

const DTMF_ROWS: [f32; 4] = [697.0, 770.0, 852.0, 941.0];
const DTMF_COLS: [f32; 4] = [1209.0, 1336.0, 1477.0, 1633.0];
const DTMF_MAP: [[char; 4]; 4] = [
    ['1', '2', '3', 'A'],
    ['4', '5', '6', 'B'],
    ['7', '8', '9', 'C'],
    ['*', '0', '#', 'D'],
];

pub struct NavRadarEngine {
    // Voice inversion real-time oscillator & LPF
    inv_phase: f32,
    inv_lpf1: f32,
    inv_lpf2: f32,
    // Tone decoders
    last_dtmf: Option<char>,
    dtmf_buf: String,
    selcal_first_pair: Option<(char, char)>,
    // MDC-1200 1200 bps MSK decoder
    mdc_prev_hi: bool,
    mdc_shift40: u64,
    mdc_collecting: bool,
    mdc_bits: Vec<u8>,
    mdc_packets: u32,
    // AIS 9600 GMSK state
    ais_prev_iq: Complex32,
    ais_phase: f32,
    ais_prev_bit: u8,
    ais_shift: u8,
    ais_ones: u8,
    ais_in_frame: bool,
    ais_bits: Vec<u8>,
    ais_packets: u32,
    // WEFAX live raster lines (width 180 preview pixels)
    wefax_phase: f32,
    wefax_line: Vec<u8>,
    wefax_rows: VecDeque<Vec<u8>>,
    // Radar pulse tracker
    pulse_hist_us: VecDeque<f32>,
    pri_hist_ms: VecDeque<f32>,
    // VOR phase smoothing
    vor_bearing_deg: f32,
    // ELT 121.5 sweep detector
    elt_prev_peak_hz: f32,
    elt_sweeps: u32,
    blocks_seen: u64,
}

impl NavRadarEngine {
    pub fn new() -> Self {
        Self {
            inv_phase: 0.0,
            inv_lpf1: 0.0,
            inv_lpf2: 0.0,
            last_dtmf: None,
            dtmf_buf: String::new(),
            selcal_first_pair: None,
            mdc_prev_hi: false,
            mdc_shift40: 0,
            mdc_collecting: false,
            mdc_bits: Vec::with_capacity(112),
            mdc_packets: 0,
            ais_prev_iq: Complex32::new(1.0, 0.0),
            ais_phase: 0.0,
            ais_prev_bit: 0,
            ais_shift: 0,
            ais_ones: 0,
            ais_in_frame: false,
            ais_bits: Vec::with_capacity(512),
            ais_packets: 0,
            wefax_phase: 0.0,
            wefax_line: Vec::with_capacity(180),
            wefax_rows: VecDeque::with_capacity(96),
            pulse_hist_us: VecDeque::with_capacity(64),
            pri_hist_ms: VecDeque::with_capacity(64),
            vor_bearing_deg: 0.0,
            elt_prev_peak_hz: 0.0,
            elt_sweeps: 0,
            blocks_seen: 0,
        }
    }

    pub fn reset(&mut self) {
        self.last_dtmf = None;
        self.dtmf_buf.clear();
        self.selcal_first_pair = None;
        self.ais_in_frame = false;
        self.ais_bits.clear();
        self.wefax_line.clear();
        self.wefax_rows.clear();
        self.pulse_hist_us.clear();
        self.pri_hist_ms.clear();
        self.elt_sweeps = 0;
        self.blocks_seen = 0;
    }

    /// Processes live IQ / audio and optionally returns replacement descrambled PCM audio (for Voice Inversion Scrambler!).
    pub fn process(
        &mut self,
        feature_id: &str,
        profile: &str,
        params: &HashMap<String, Value>,
        baseband_iq: &[Complex32],
        baseband_rate: f32,
        audio_f32: &[f32],
        raw_iq_u8: &[u8],
        raw_sample_rate: u32,
        tune_freq_hz: u64,
        s_meter_db: f32,
    ) -> (Option<AdvTelemetry>, Option<Vec<i16>>) {
        self.blocks_seen += 1;
        let mut metrics = Vec::new();
        let mut frames = Vec::new();
        let mut visual: Option<AdvVisual> = None;
        let mut replacement_pcm: Option<Vec<i16>> = None;

        // Real-time Voice Inversion Scrambler audio processing runs on EVERY block!
        if profile == "voice_inv" {
            let enabled = param_bool(params, "inv_enable", true);
            let inv_hz = param_f64(params, "inv_freq_hz", 3023.0).clamp(1800.0, 4500.0) as f32;
            if enabled && !audio_f32.is_empty() {
                let dphi = TAU * inv_hz / 48_000.0;
                let alpha = (TAU * 3100.0 / 48_000.0).clamp(0.05, 0.7);
                let mut pcm = Vec::with_capacity(audio_f32.len());
                for &x in audio_f32 {
                    let mixed = x * 2.0 * self.inv_phase.cos();
                    self.inv_phase = (self.inv_phase + dphi) % TAU;
                    self.inv_lpf1 += alpha * (mixed - self.inv_lpf1);
                    self.inv_lpf2 += alpha * (self.inv_lpf1 - self.inv_lpf2);
                    pcm.push((self.inv_lpf2 * 24_000.0).clamp(-32768.0, 32767.0) as i16);
                }
                replacement_pcm = Some(pcm);
            }
            if self.blocks_seen % 6 != 0 {
                return (None, replacement_pcm);
            }
            metrics.push(AdvMetric::new("Inwersja mowy", if enabled { "AKTYWNA" } else { "BYPASS" }, "", if enabled { "ok" } else { "info" }));
            metrics.push(AdvMetric::new("Częstotliwość lustra", format!("{:.0}", inv_hz), "Hz", "ok"));
            metrics.push(AdvMetric::new("Poziom sygnału", format!("{:.1}", s_meter_db), "dBFS", "info"));
            return (
                Some(AdvTelemetry {
                    feature_id: feature_id.to_string(),
                    status: format!("Dekoder inwersji głosu ({:.0} Hz)", inv_hz),
                    metrics,
                    frames,
                    visual: None,
                }),
                replacement_pcm,
            );
        }

        // AIS 9600 bps GMSK NRZI + HDLC runs on every block!
        if profile == "ais" {
            self.process_ais_block(baseband_iq, baseband_rate, &mut frames);
        }

        // WEFAX 120 LPM runs on every block!
        if profile == "wefax" {
            let lpm = param_str(params, "lpm", "120").parse::<f32>().unwrap_or(120.0);
            self.process_wefax_block(audio_f32, 48_000.0, lpm);
        }

        // DTMF, MDC-1200 & SELCAL check every block so short tones/bursts are never missed
        if profile == "tones" {
            self.detect_dtmf(audio_f32, &mut frames);
        } else if profile == "mdc1200" || profile == "fleetsync" {
            self.process_mdc1200_audio(audio_f32, 48_000.0, &mut frames);
        } else if profile == "selcal" {
            self.detect_selcal(audio_f32, &mut frames);
        }

        if self.blocks_seen % 5 != 0 && frames.is_empty() {
            return (None, None);
        }

        match profile {
            "vor" => {
                let mag_var = param_f64(params, "mag_var_deg", 0.0) as f32;
                let env: Vec<f32> = baseband_iq.iter().map(|c| c.norm()).collect();
                let (ref_re, ref_im) = goertzel_complex(&env, baseband_rate, 30.0);
                let ref_phase = ref_im.atan2(ref_re);
                // Extract 9960 Hz FM subcarrier modulation envelope at 30 Hz
                let sub_30 = demod_vor_subcarrier(&env, baseband_rate);
                let (var_re, var_im) = goertzel_complex(&sub_30, baseband_rate / 16.0, 30.0);
                let var_phase = var_im.atan2(var_re);
                let mut bearing = ((ref_phase - var_phase) * 180.0 / PI + mag_var).rem_euclid(360.0);
                self.vor_bearing_deg = self.vor_bearing_deg * 0.7 + bearing * 0.3;
                bearing = self.vor_bearing_deg;
                let id_db = goertzel_db(audio_f32, 48_000.0, 1020.0);
                metrics.push(AdvMetric::new("Radial VOR", format!("{:05.1}", bearing), "°", "ok"));
                metrics.push(AdvMetric::new("Ton ID (1020 Hz)", format!("{:.1}", id_db), "dB", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Gauge {
                    label: "Radial VOR (0–360°)".to_string(),
                    value: bearing,
                    min: 0.0,
                    max: 360.0,
                    unit: "°".to_string(),
                });
            }
            "ils" => {
                let ils_type = param_str(params, "ils_type", "loc");
                let a90 = 10.0f32.powf(goertzel_db(audio_f32, 48_000.0, 90.0) / 20.0);
                let a150 = 10.0f32.powf(goertzel_db(audio_f32, 48_000.0, 150.0) / 20.0);
                let ddm = (a90 - a150) / (a90 + a150 + 1e-6);
                let dir = if ils_type == "gs" {
                    if ddm > 0.02 { "ZBYT WYSOKO (FLY DOWN)" } else if ddm < -0.02 { "ZBYT NISKO (FLY UP)" } else { "NA ŚCIEŻCE" }
                } else {
                    if ddm > 0.02 { "NA LEWO (FLY RIGHT)" } else if ddm < -0.02 { "NA PRAWO (FLY LEFT)" } else { "W OSI PASA" }
                };
                metrics.push(AdvMetric::new("DDM (90 vs 150 Hz)", format!("{:+.3}", ddm), "DDM", "ok"));
                metrics.push(AdvMetric::new("Wskazanie", dir, "", if ddm.abs() < 0.05 { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Ton 90 Hz / 150 Hz", format!("{:.0} / {:.0}", goertzel_db(audio_f32, 48_000.0, 90.0), goertzel_db(audio_f32, 48_000.0, 150.0)), "dB", "info"));
                visual = Some(AdvVisual::Gauge {
                    label: format!("Odchylenie ILS ({})", if ils_type == "gs" { "Glide Slope" } else { "Localizer" }),
                    value: (ddm * 100.0).clamp(-40.0, 40.0),
                    min: -40.0,
                    max: 40.0,
                    unit: "%".to_string(),
                });
            }
            "ils_marker" => {
                let db400 = goertzel_db(audio_f32, 48_000.0, 400.0);
                let db1300 = goertzel_db(audio_f32, 48_000.0, 1300.0);
                let db3000 = goertzel_db(audio_f32, 48_000.0, 3000.0);
                let active = if db400 > -35.0 && db400 > db1300 && db400 > db3000 {
                    "OUTER MARKER (400 Hz — niebieski)"
                } else if db1300 > -35.0 && db1300 > db3000 {
                    "MIDDLE MARKER (1300 Hz — bursztynowy)"
                } else if db3000 > -35.0 {
                    "INNER MARKER (3000 Hz — biały)"
                } else {
                    "Brak znacznika"
                };
                metrics.push(AdvMetric::new("Aktywny marker", active, "", if active != "Brak znacznika" { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("400 / 1300 / 3000 Hz", format!("{:.0} / {:.0} / {:.0}", db400, db1300, db3000), "dB", "info"));
            }
            "selcal" => {
                metrics.push(AdvMetric::new("Tryb", "ICAO 16-Tone SELCAL", "", "ok"));
                metrics.push(AdvMetric::new("Pierwsza para", self.selcal_first_pair.map(|(a, b)| format!("{}{}", a, b)).unwrap_or_else(|| "Oczekiwanie".to_string()), "", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
            }
            "tones" | "mdc1200" | "fleetsync" => {
                let m1200 = goertzel_db(audio_f32, 48_000.0, 1200.0);
                let m1800 = goertzel_db(audio_f32, 48_000.0, 1800.0);
                let t1750 = goertzel_db(audio_f32, 48_000.0, 1750.0);
                if profile == "mdc1200" || profile == "fleetsync" {
                    metrics.push(AdvMetric::new("Pakiety MDC-1200", format!("{}", self.mdc_packets), "CRC OK", if self.mdc_packets > 0 { "ok" } else { "info" }));
                }
                metrics.push(AdvMetric::new("Ostatnie DTMF", if self.dtmf_buf.is_empty() { "—".to_string() } else { self.dtmf_buf.clone() }, "", "ok"));
                metrics.push(AdvMetric::new("MSK 1200 / 1800 Hz", format!("{:.0} / {:.0}", m1200, m1800), "dB", "info"));
                metrics.push(AdvMetric::new("Ton przemiennika 1750 Hz", format!("{:.1}", t1750), "dB", if t1750 > -25.0 { "ok" } else { "info" }));
            }
            "radar" | "ssr" | "mode_s_up" | "dme" | "eloran" => {
                let (pw_us, pri_ms, prf_hz, class_lbl) =
                    self.analyze_radar_pulses(baseband_iq, baseband_rate, raw_iq_u8, raw_sample_rate, profile);
                metrics.push(AdvMetric::new("Szerokość impulsu (PW)", format!("{:.1}", pw_us), "µs", "ok"));
                metrics.push(AdvMetric::new("Okres PRI", format!("{:.2}", pri_ms), "ms", "info"));
                metrics.push(AdvMetric::new("Częstotliwość PRF", format!("{:.1}", prf_hz), "Hz", "ok"));
                metrics.push(AdvMetric::new("Klasyfikacja", class_lbl, "", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Obwiednia impulsów radarowych / DME / SSR".to_string(),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "ais" => {
                metrics.push(AdvMetric::new("Odebrane ramki AIS", format!("{}", self.ais_packets), "HDLC CRC OK", "ok"));
                metrics.push(AdvMetric::new("Kanał", format!("{:.3} MHz", tune_freq_hz as f64 / 1e6), "9600 GMSK", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
            }
            "wefax" => {
                metrics.push(AdvMetric::new("Odebrane linie WEFAX", format!("{}", self.wefax_rows.len()), "wierszy", "ok"));
                metrics.push(AdvMetric::new("Czarny / Biały (1500/2300 Hz)", format!("{:.0} / {:.0}", goertzel_db(audio_f32, 48_000.0, 1500.0), goertzel_db(audio_f32, 48_000.0, 2300.0)), "dB", "info"));
                if !self.wefax_rows.is_empty() {
                    let h = self.wefax_rows.len();
                    let mut pixels = Vec::with_capacity(h * 180);
                    for row in &self.wefax_rows {
                        pixels.extend_from_slice(row);
                    }
                    visual = Some(AdvVisual::GrayscaleImage {
                        title: "Podgląd mapy pogodowej WEFAX na żywo".to_string(),
                        width: 180,
                        height: h,
                        pixels,
                    });
                }
            }
            "elt121" => {
                // Detect swept siren 300..1600 Hz
                let lo_db = goertzel_db(audio_f32, 48_000.0, 600.0);
                let hi_db = goertzel_db(audio_f32, 48_000.0, 1300.0);
                let peak_f = if hi_db > lo_db { 1300.0 } else { 600.0 };
                if (peak_f - self.elt_prev_peak_hz).abs() > 400.0 && lo_db.max(hi_db) > -30.0 {
                    self.elt_sweeps += 1;
                    if self.elt_sweeps % 4 == 0 {
                        frames.push(AdvFrame::new("ELT-121.5", format!("Wykryto cykliczne przemiatanie syreny ELT 121.5 MHz (cykli: {})", self.elt_sweeps), None));
                    }
                }
                self.elt_prev_peak_hz = peak_f;
                metrics.push(AdvMetric::new("Wykryte przemiatania", format!("{}", self.elt_sweeps), "cykli", if self.elt_sweeps > 3 { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("600 Hz / 1300 Hz", format!("{:.0} / {:.0}", lo_db, hi_db), "dB", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Obwiednia audio ELT 121.5 MHz".to_string(),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            _ => {
                // Generic Nav / Maritime / SAR / GNSS monitor
                let avg_p = baseband_iq.iter().map(|c| c.norm_sqr()).sum::<f32>() / baseband_iq.len().max(1) as f32;
                let rms_db = 10.0 * (avg_p + 1e-12).log10();
                metrics.push(AdvMetric::new("Poziom kanału", format!("{:.1}", rms_db), "dBFS", "ok"));
                metrics.push(AdvMetric::new("Częstotliwość", format!("{:.4}", tune_freq_hz as f64 / 1e6), "MHz", "info"));
                metrics.push(AdvMetric::new("Status", "Nasłuch ramek / nośnej", "", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Obwiednia sygnału nawigacyjnego".to_string(),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
        }

        (
            Some(AdvTelemetry {
                feature_id: feature_id.to_string(),
                status: format!("Dekoder aktywny ({:.4} MHz)", tune_freq_hz as f64 / 1e6),
                metrics,
                frames,
                visual,
            }),
            replacement_pcm,
        )
    }

    fn detect_dtmf(&mut self, audio: &[f32], frames: &mut Vec<AdvFrame>) {
        if audio.len() < 512 {
            return;
        }
        let slice = &audio[..audio.len().min(1024)];
        let (mut r_idx, mut r_max, mut r_sec) = (0usize, -120.0f32, -120.0f32);
        for (i, &f) in DTMF_ROWS.iter().enumerate() {
            let db = goertzel_db(slice, 48_000.0, f);
            if db > r_max {
                r_sec = r_max;
                r_max = db;
                r_idx = i;
            } else if db > r_sec {
                r_sec = db;
            }
        }
        let (mut c_idx, mut c_max, mut c_sec) = (0usize, -120.0f32, -120.0f32);
        for (i, &f) in DTMF_COLS.iter().enumerate() {
            let db = goertzel_db(slice, 48_000.0, f);
            if db > c_max {
                c_sec = c_max;
                c_max = db;
                c_idx = i;
            } else if db > c_sec {
                c_sec = db;
            }
        }
        if r_max > -24.0 && c_max > -24.0 && (r_max - r_sec) > 8.0 && (c_max - c_sec) > 8.0 && (r_max - c_max).abs() < 8.0 {
            let ch = DTMF_MAP[r_idx][c_idx];
            if self.last_dtmf != Some(ch) {
                self.last_dtmf = Some(ch);
                self.dtmf_buf.push(ch);
                if self.dtmf_buf.len() > 24 {
                    self.dtmf_buf.remove(0);
                }
                frames.push(AdvFrame::new("DTMF", format!("Wykryto ton DTMF '{}' (ciąg: {})", ch, self.dtmf_buf), None));
            }
        } else {
            self.last_dtmf = None;
        }
    }

    fn detect_selcal(&mut self, audio: &[f32], frames: &mut Vec<AdvFrame>) {
        if audio.len() < 1024 {
            return;
        }
        let slice = &audio[..audio.len().min(2048)];
        let mut scores: Vec<(char, f32)> = SELCAL_TONES
            .iter()
            .map(|&(ch, hz)| (ch, goertzel_db(slice, 48_000.0, hz)))
            .collect();
        scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        if scores[0].1 > -24.0 && scores[1].1 > -24.0 && (scores[1].1 - scores[2].1) > 9.0 {
            let mut a = scores[0].0;
            let mut b = scores[1].0;
            if a > b {
                std::mem::swap(&mut a, &mut b);
            }
            if let Some((pa, pb)) = self.selcal_first_pair {
                if (pa, pb) != (a, b) {
                    let code = format!("{}{}-{}{}", pa, pb, a, b);
                    frames.push(AdvFrame::new("SELCAL", format!("Wywołanie lotnicze SELCAL: {}", code), None));
                    self.selcal_first_pair = None;
                }
            } else {
                self.selcal_first_pair = Some((a, b));
            }
        }
    }

    /// Pure-Rust AIS 9600 bps GMSK NRZI + HDLC + CRC-16 CCITT decoder.
    fn process_ais_block(&mut self, iq: &[Complex32], fs: f32, frames: &mut Vec<AdvFrame>) {
        if iq.len() < 16 || fs < 24_000.0 {
            return;
        }
        let sps = fs / 9_600.0;
        for &c in iq {
            let prod = c * self.ais_prev_iq.conj();
            self.ais_prev_iq = c;
            let disc = fast_atan2(prod.im, prod.re);
            self.ais_phase += 1.0;
            if self.ais_phase >= sps {
                self.ais_phase -= sps;
                let raw_bit = if disc >= 0.0 { 1u8 } else { 0u8 };
                // NRZI decode: transition = 0, no transition = 1
                let bit = if raw_bit == self.ais_prev_bit { 1u8 } else { 0u8 };
                self.ais_prev_bit = raw_bit;

                self.ais_shift = (self.ais_shift << 1) | bit;
                if self.ais_shift == 0x7E {
                    if self.ais_in_frame && self.ais_bits.len() >= 175 {
                        let clean_len = self.ais_bits.len().saturating_sub(7);
                        if let Some(summary) = decode_ais_hdlc_bits(&self.ais_bits[..clean_len]) {
                            self.ais_packets += 1;
                            frames.push(AdvFrame::new("AIS", summary, None));
                        }
                    }
                    self.ais_bits.clear();
                    self.ais_ones = 0;
                    self.ais_in_frame = true;
                } else if self.ais_in_frame {
                    if bit == 1 {
                        self.ais_ones += 1;
                        if self.ais_ones >= 7 {
                            self.ais_in_frame = false;
                            self.ais_bits.clear();
                        } else {
                            self.ais_bits.push(1);
                        }
                    } else {
                        if self.ais_ones == 5 {
                            // Bit-stuffing zero: discard
                        } else {
                            self.ais_bits.push(0);
                        }
                        self.ais_ones = 0;
                    }
                    if self.ais_bits.len() > 512 {
                        self.ais_in_frame = false;
                        self.ais_bits.clear();
                    }
                }
            }
        }
    }

    fn process_wefax_block(&mut self, audio: &[f32], fs: f32, lpm: f32) {
        if audio.len() < 64 {
            return;
        }
        let line_sec = 60.0 / lpm.clamp(60.0, 240.0);
        let samples_per_px = (fs * line_sec / 180.0).max(8.0);
        let mut idx = 0usize;
        while idx + 32 <= audio.len() {
            let chunk = &audio[idx..(idx + 32).min(audio.len())];
            // Zero-crossing instantaneous frequency estimate between 1500 Hz (black) and 2300 Hz (white)
            let mut zc = 0usize;
            for w in chunk.windows(2) {
                if (w[0] >= 0.0) != (w[1] >= 0.0) {
                    zc += 1;
                }
            }
            let est_hz = (zc as f32 * 0.5) * fs / chunk.len() as f32;
            let lum = (((est_hz - 1500.0) / 800.0).clamp(0.0, 1.0) * 255.0) as u8;
            self.wefax_phase += chunk.len() as f32;
            if self.wefax_phase >= samples_per_px {
                self.wefax_phase -= samples_per_px;
                self.wefax_line.push(lum);
                if self.wefax_line.len() >= 180 {
                    let row = std::mem::replace(&mut self.wefax_line, Vec::with_capacity(180));
                    if self.wefax_rows.len() >= 90 {
                        self.wefax_rows.pop_front();
                    }
                    self.wefax_rows.push_back(row);
                }
            }
            idx += 32;
        }
    }

    fn analyze_radar_pulses(
        &mut self,
        baseband_iq: &[Complex32],
        baseband_rate: f32,
        raw_iq_u8: &[u8],
        raw_sample_rate: u32,
        profile: &str,
    ) -> (f32, f32, f32, &'static str) {
        // Use raw wideband IQ when available for microsecond pulse accuracy
        let (env, fs): (Vec<f32>, f32) = if raw_iq_u8.len() >= 2048 && raw_sample_rate >= 1_000_000 {
            let n = (raw_iq_u8.len() / 2).min(16384);
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                let re = raw_iq_u8[i * 2] as f32 - 127.5;
                let im = raw_iq_u8[i * 2 + 1] as f32 - 127.5;
                v.push((re * re + im * im).sqrt());
            }
            (v, raw_sample_rate as f32)
        } else {
            (baseband_iq.iter().map(|c| c.norm()).collect(), baseband_rate)
        };

        if env.len() < 32 {
            return (0.0, 0.0, 0.0, "Brak impulsów");
        }
        let avg = env.iter().sum::<f32>() / env.len() as f32;
        let peak = env.iter().copied().fold(0.0f32, f32::max);
        let thresh = (avg * 2.5).max(avg + (peak - avg) * 0.45);
        let us_per = 1_000_000.0 / fs;

        let mut in_p = false;
        let mut start_idx = 0usize;
        let mut last_start: Option<usize> = None;
        for (i, &m) in env.iter().enumerate() {
            if !in_p && m > thresh && peak > avg * 2.6 {
                in_p = true;
                start_idx = i;
                if let Some(prev) = last_start {
                    let pri_ms = (i - prev) as f32 * us_per / 1000.0;
                    if pri_ms > 0.005 && pri_ms < 50.0 {
                        if self.pri_hist_ms.len() >= 40 { self.pri_hist_ms.pop_front(); }
                        self.pri_hist_ms.push_back(pri_ms);
                    }
                }
                last_start = Some(i);
            } else if in_p && m < thresh * 0.75 {
                in_p = false;
                let pw_us = (i - start_idx) as f32 * us_per;
                if pw_us >= 0.4 && pw_us <= 500.0 {
                    if self.pulse_hist_us.len() >= 40 { self.pulse_hist_us.pop_front(); }
                    self.pulse_hist_us.push_back(pw_us);
                }
            }
        }

        let pw_us = if !self.pulse_hist_us.is_empty() {
            self.pulse_hist_us.iter().sum::<f32>() / self.pulse_hist_us.len() as f32
        } else {
            0.0
        };
        let pri_ms = if !self.pri_hist_ms.is_empty() {
            self.pri_hist_ms.iter().sum::<f32>() / self.pri_hist_ms.len() as f32
        } else {
            0.0
        };
        let prf_hz = if pri_ms > 1e-4 { 1000.0 / pri_ms } else { 0.0 };
        let class_lbl = if pw_us <= 0.1 {
            "Nasłuch impulsów"
        } else if (profile == "ssr" || profile == "mode_s_up") && (pw_us - 0.8).abs() < 0.5 {
            "SSR / Mode S 1030 MHz (0.8 µs)"
        } else if profile == "dme" && (pw_us - 3.5).abs() < 1.5 {
            "DME para impulsów (3.5 µs)"
        } else if pw_us < 2.0 {
            "Radar krótkiego impulsu / SSR"
        } else if pw_us < 15.0 {
            "Radar dozorowy / morski"
        } else {
            "Radar długiego impulsu / Loran"
        };
        (pw_us, pri_ms, prf_hz, class_lbl)
    }
}

fn goertzel_complex(samples: &[f32], fs: f32, target_hz: f32) -> (f32, f32) {
    if samples.is_empty() {
        return (1.0, 0.0);
    }
    let w = TAU * target_hz / fs;
    let cw = w.cos();
    let sw = w.sin();
    let coeff = 2.0 * cw;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    for &x in samples {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 - s2 * cw, s2 * sw)
}

fn demod_vor_subcarrier(env: &[f32], fs: f32) -> Vec<f32> {
    if env.len() < 32 {
        return Vec::new();
    }
    let dphi = -TAU * 9960.0 / fs;
    let mut ph = 0.0f32;
    let mut prev = Complex32::new(1.0, 0.0);
    let mut out = Vec::with_capacity(env.len() / 16 + 1);
    let mut acc_re = 0.0f32;
    let mut acc_im = 0.0f32;
    let mut cnt = 0usize;
    for &x in env {
        let (s, c) = ph.sin_cos();
        ph = (ph + dphi) % TAU;
        acc_re += x * c;
        acc_im += x * s;
        cnt += 1;
        if cnt == 16 {
            let cur = Complex32::new(acc_re, acc_im);
            let p = cur * prev.conj();
            prev = cur;
            out.push(fast_atan2(p.im, p.re));
            acc_re = 0.0;
            acc_im = 0.0;
            cnt = 0;
        }
    }
    out
}

fn decode_ais_hdlc_bits(bits: &[u8]) -> Option<String> {
    if bits.len() < 168 || bits.len() % 8 != 0 {
        // Take full byte prefix
    }
    let n_bytes = bits.len() / 8;
    if n_bytes < 21 {
        return None;
    }
    let mut bytes = Vec::with_capacity(n_bytes);
    for i in 0..n_bytes {
        let mut b = 0u8;
        for j in 0..8 {
            b |= (bits[i * 8 + j] & 1) << j; // HDLC LSB-first
        }
        bytes.push(b);
    }
    // Check CRC-16-CCITT (X.25 / HDLC FCS = 0xF0B8 over payload + FCS)
    let mut crc = 0xFFFFu16;
    for &byte in &bytes {
        crc ^= byte as u16;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x8408;
            } else {
                crc >>= 1;
            }
        }
    }
    if crc != 0xF0B8 {
        return None;
    }
    // Extract AIS 6-bit fields MSB-first from payload bytes
    let payload = &bytes[..bytes.len() - 2];
    let get_bits = |start: usize, len: usize| -> u32 {
        let mut v = 0u32;
        for k in 0..len {
            let bi = (start + k) / 8;
            let bj = 7 - ((start + k) % 8);
            if bi < payload.len() {
                v = (v << 1) | (((payload[bi] >> bj) & 1) as u32);
            }
        }
        v
    };
    let msg_type = get_bits(0, 6);
    let mmsi = get_bits(8, 30);
    if matches!(msg_type, 1 | 2 | 3) && payload.len() >= 21 {
        let sog = get_bits(50, 10) as f32 / 10.0;
        let lon_raw = get_bits(61, 28);
        let lat_raw = get_bits(89, 27);
        let lon = if (lon_raw & (1 << 27)) != 0 { (lon_raw | 0xF000_0000) as i32 } else { lon_raw as i32 } as f64 / 600_000.0;
        let lat = if (lat_raw & (1 << 26)) != 0 { (lat_raw | 0xF800_0000) as i32 } else { lat_raw as i32 } as f64 / 600_000.0;
        return Some(format!(
            "AIS Typ {} • MMSI {:09} • {:.4}°, {:.4}° • {:.1} kn",
            msg_type, mmsi, lat, lon, sog
        ));
    }
    Some(format!("AIS Typ {} • MMSI {:09} ({} B)", msg_type, mmsi, payload.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dtmf_and_voice_inversion_live_dsp() {
        let mut eng = NavRadarEngine::new();
        let fs = 48_000.0f32;
        // Synthesize DTMF '5' (770 Hz + 1336 Hz)
        let audio: Vec<f32> = (0..1024)
            .map(|i| 0.35 * (TAU * 770.0 * i as f32 / fs).sin() + 0.35 * (TAU * 1336.0 * i as f32 / fs).sin())
            .collect();
        let mut frames = Vec::new();
        eng.detect_dtmf(&audio, &mut frames);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].text.contains("'5'"));

        // Voice inversion scrambler returns descrambled PCM of exact length
        let mut params = HashMap::new();
        params.insert("inv_enable".to_string(), serde_json::json!(true));
        params.insert("inv_freq_hz".to_string(), serde_json::json!(3023.0));
        let (_, pcm) = eng.process("com_voice_inv", "voice_inv", &params, &[], 48_000.0, &audio, &[], 0, 145_500_000, -50.0);
        assert_eq!(pcm.unwrap().len(), audio.len());
    }

    #[test]
    fn test_mdc1200_deinterleave_and_crc_decode() {
        // Build authentic MDC-1200 PTT-ID packet: op=0x01, arg=0x80, unit_id=0x1A2B
        let mut data = [0x01u8, 0x80, 0x1A, 0x2B, 0x00, 0x00, 0x00];
        let crc = mdc1200_crc16(&data[0..4]);
        data[4] = (crc & 0xFF) as u8;
        data[5] = (crc >> 8) as u8;
        // Pack 56 data bits + 56 parity bits (interleaved 14x8)
        let mut raw112 = [0u8; 112];
        for i in 0..7 {
            for b in 0..8 {
                raw112[i * 8 + b] = (data[i] >> b) & 1;
            }
        }
        // Interleave into 14x8 wire order (cols=8, rows=14)
        let mut wire = vec![0u8; 112];
        for row in 0..14 {
            for col in 0..8 {
                wire[col * 14 + row] = raw112[row * 8 + col];
            }
        }
        let decoded = decode_mdc1200_bits(&wire).expect("valid MDC-1200 packet");
        assert!(decoded.contains("PTT-ID"), "Got: {}", decoded);
        assert!(decoded.contains("1A2B"), "Got: {}", decoded);
    }
}

impl NavRadarEngine {
    fn process_mdc1200_audio(&mut self, audio: &[f32], fs: f32, frames: &mut Vec<AdvFrame>) {
        // 1200 bps MSK: 40 samples/bit at 48 kHz (1200 Hz vs 1800 Hz)
        const MDC_SYNC40: u64 = 0x0709_2A44_6F;
        let step = ((fs / 1200.0).round() as usize).max(8);
        let mut pos = 0usize;
        while pos + step <= audio.len() {
            let win = &audio[pos..pos + step];
            let p12 = goertzel_db(win, fs, 1200.0);
            let p18 = goertzel_db(win, fs, 1800.0);
            if p12.max(p18) > -38.0 && (p12 - p18).abs() > 3.5 {
                let hi = p18 > p12;
                let bit = if hi == self.mdc_prev_hi { 1u8 } else { 0u8 };
                self.mdc_prev_hi = hi;
                if !self.mdc_collecting {
                    self.mdc_shift40 = ((self.mdc_shift40 << 1) | (bit as u64)) & 0xFF_FFFF_FFFF;
                    if (self.mdc_shift40 ^ MDC_SYNC40).count_ones() <= 2 {
                        self.mdc_collecting = true;
                        self.mdc_bits.clear();
                    }
                } else {
                    self.mdc_bits.push(bit);
                    if self.mdc_bits.len() >= 112 {
                        self.mdc_collecting = false;
                        if let Some(txt) = decode_mdc1200_bits(&self.mdc_bits) {
                            self.mdc_packets += 1;
                            frames.push(AdvFrame::new("MDC-1200", txt, None));
                        }
                        self.mdc_bits.clear();
                    }
                }
            }
            pos += step;
        }
    }
}

fn mdc1200_crc16(data: &[u8]) -> u16 {
    let mut crc = 0x0000u16;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0x8408 } else { crc >> 1 };
        }
    }
    crc
}

pub fn decode_mdc1200_bits(wire: &[u8]) -> Option<String> {
    if wire.len() < 112 {
        return None;
    }
    let mut deint = [0u8; 112];
    for row in 0..14 {
        for col in 0..8 {
            deint[row * 8 + col] = wire[col * 14 + row] & 1;
        }
    }
    let mut data = [0u8; 7];
    for i in 0..7 {
        let mut b = 0u8;
        for k in 0..8 {
            b |= deint[i * 8 + k] << k;
        }
        data[i] = b;
    }
    let rx_crc = u16::from_le_bytes([data[4], data[5]]);
    if mdc1200_crc16(&data[0..4]) != rx_crc {
        return None;
    }
    let op = data[0];
    let arg = data[1];
    let unit_id = u16::from_be_bytes([data[2], data[3]]);
    let op_name = match op {
        0x00 => "ALARM EMERGENCY",
        0x01 => "PTT-ID (Pre/Post)",
        0x07 => "Status",
        0x20 => "Radio Check",
        0x23 => "Call Alert",
        0x2B => "Stun / Revive",
        _ => "Ramka MDC",
    };
    Some(format!(
        "{} (op=0x{:02X} arg=0x{:02X}) • Unit ID: {:04X}",
        op_name, op, arg, unit_id
    ))
}
