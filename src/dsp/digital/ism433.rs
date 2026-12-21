//! Pure-Rust ISM 433 MHz / LPD433 OOK/ASK Wireless Weather & Telemetry Sensor Decoder.
//!
//! Decodes real-world European 433.92 MHz & LPD433 (433.05–434.79 MHz) sensors directly
//! from wideband RTL-SDR IQ (200 kSPS shifted envelope, tolerating ±60 kHz SAW drift) or
//! 48 kSPS baseband IQ:
//! - Nexus / TFA / Sencor / Solight / FreeTec (36-bit PPM, temp + humidity + battery + channel)
//! - Rubicson / TFA 30.3197 (36-bit PPM + CRC-8 poly 0x31)
//! - Prologue / Technoline / Auriol / Lidl (36-bit long-gap PPM)
//! - Alecto V1 / Auriol Z31130 / Ventus / Hama (36-bit LSB-first nibble checksum)
//! - Bresser 3CH Thermo-Hygro (40-bit byte checksum)
//! - Oregon Scientific v2.1 (THGR122N / THN132N / THGR810 Manchester 1024 bps + checksum)
//! - EV1527 / PT2262 / SC2262 (24-bit PWM door/window/PIR/remote sensors)
//! - Generic repeated OOK-433 telemetry fallback (24–96 bits, >=2 matching frames per burst)

use rustfft::num_complex::Complex32;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::f32::consts::TAU;

use super::DigitalMessage;

pub const LPD433_MIN_HZ: u64 = 433_050_000;
pub const LPD433_MAX_HZ: u64 = 434_790_000;
pub const ISM433_CENTER_HZ: u64 = 433_920_000;

/// Structured live reading from an ISM 433 / LPD433 sensor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ism433Reading {
    pub key: String,
    pub protocol: String,
    pub sensor_id: String,
    pub channel: Option<u8>,
    pub temperature_c: Option<f32>,
    pub humidity_pct: Option<u8>,
    pub battery_ok: Option<bool>,
    pub pressure_hpa: Option<f32>,
    pub wind_ms: Option<f32>,
    pub rain_mm: Option<f32>,
    pub extra: Option<String>,
    pub raw_hex: String,
    pub freq_hz: u64,
    pub snr_db: f32,
    pub timestamp_ms: u64,
    pub count: u32,
}

impl Ism433Reading {
    pub fn to_digital_message(&self) -> DigitalMessage {
        let mut parts = Vec::new();
        if let Some(ch) = self.channel {
            parts.push(format!("CH{}", ch));
        }
        if let Some(t) = self.temperature_c {
            parts.push(format!("{:.1} °C", t));
        }
        if let Some(h) = self.humidity_pct {
            parts.push(format!("{}% RH", h));
        }
        if let Some(w) = self.wind_ms {
            parts.push(format!("Wiatr {:.1} m/s", w));
        }
        if let Some(r) = self.rain_mm {
            parts.push(format!("Deszcz {:.1} mm", r));
        }
        if let Some(p) = self.pressure_hpa {
            parts.push(format!("{:.1} hPa", p));
        }
        if let Some(ok) = self.battery_ok {
            parts.push(if ok { "BAT OK".to_string() } else { "BAT LOW".to_string() });
        }
        if let Some(ref ex) = self.extra {
            if !ex.is_empty() {
                parts.push(ex.clone());
            }
        }
        parts.push(format!("HEX {}", self.raw_hex));

        let src = format!("{} #{}", self.protocol, self.sensor_id);
        DigitalMessage::with_meta(
            "ISM433",
            Some(src),
            Some(format!("{:.3} MHz", self.freq_hz as f64 / 1e6)),
            parts.join(" • "),
            Some(self.snr_db),
        )
    }
}

/// Adaptive OOK envelope slicer that turns an amplitude stream into microsecond `(high_us, low_us)` bursts.
struct OokPulseDetector {
    noise_floor: f32,
    peak_env: f32,
    smooth_env: f32,
    is_high: bool,
    high_samples: u32,
    low_samples: u32,
    cur_high_us: f32,
    pulses: Vec<(f32, f32)>,
    burst_peak: f32,
    burst_noise: f32,
    sample_count: u64,
}

impl OokPulseDetector {
    fn new() -> Self {
        Self {
            noise_floor: 0.01,
            peak_env: 0.02,
            smooth_env: 0.01,
            is_high: false,
            high_samples: 0,
            low_samples: 0,
            cur_high_us: 0.0,
            pulses: Vec::with_capacity(256),
            burst_peak: 0.0,
            burst_noise: 0.01,
            sample_count: 0,
        }
    }

    fn reset(&mut self) {
        self.is_high = false;
        self.high_samples = 0;
        self.low_samples = 0;
        self.cur_high_us = 0.0;
        self.pulses.clear();
        self.burst_peak = 0.0;
    }

    fn feed_envelope(
        &mut self,
        env_samples: &[f32],
        sample_rate_hz: f32,
        freq_hz: u64,
        out: &mut Vec<Ism433Reading>,
    ) {
        if env_samples.is_empty() || sample_rate_hz < 10_000.0 {
            return;
        }
        let us_per_sample = 1_000_000.0 / sample_rate_hz;
        // 40 µs envelope smoothing filter (suppresses impulse noise while preserving 250+ µs OOK edges)
        let alpha_smooth = (1.0 - (-us_per_sample / 40.0).exp()).clamp(0.15, 0.85);
        // Fast decay on noise floor drop, very slow rise so bursts do not drag the noise floor up
        let alpha_noise_down = (us_per_sample / 5_000.0).clamp(0.0005, 0.02);
        let alpha_noise_up = (us_per_sample / 250_000.0).clamp(0.00001, 0.001);
        let alpha_peak_decay = (us_per_sample / 60_000.0).clamp(0.00005, 0.005);

        let gap_end_samples = ((13_500.0 / us_per_sample).round() as u32).max(16);

        for &raw_mag in env_samples {
            self.sample_count += 1;
            self.smooth_env += alpha_smooth * (raw_mag - self.smooth_env);
            let env = self.smooth_env;

            if self.sample_count <= 32 {
                self.noise_floor = self.noise_floor * 0.85 + env * 0.15;
                self.peak_env = self.peak_env.max(env);
                continue;
            }

            if env < self.noise_floor {
                self.noise_floor += alpha_noise_down * (env - self.noise_floor);
            } else if !self.is_high {
                self.noise_floor += alpha_noise_up * (env - self.noise_floor);
            }
            let nf = self.noise_floor.max(1e-6);

            if env > self.peak_env {
                self.peak_env = self.peak_env * 0.45 + env * 0.55;
            } else {
                self.peak_env += alpha_peak_decay * (nf - self.peak_env);
            }

            let mid_thresh = (nf * 2.2).max(nf + (self.peak_env - nf) * 0.42);
            let on_thresh = mid_thresh * 1.12;
            let off_thresh = mid_thresh * 0.85;

            if !self.is_high {
                if env > on_thresh && self.peak_env > nf * 2.3 {
                    // Rising edge: finalize preceding low gap if we had a preceding high pulse
                    if self.cur_high_us > 0.0 {
                        let low_us = self.low_samples as f32 * us_per_sample;
                        self.pulses.push((self.cur_high_us, low_us));
                        if self.pulses.len() >= 512 {
                            self.finalize_burst(freq_hz, out);
                        }
                    }
                    self.is_high = true;
                    self.high_samples = 1;
                    self.low_samples = 0;
                    self.burst_peak = self.burst_peak.max(env);
                    self.burst_noise = nf;
                } else {
                    self.low_samples = self.low_samples.saturating_add(1);
                    if self.cur_high_us > 0.0 && self.low_samples >= gap_end_samples {
                        let low_us = self.low_samples as f32 * us_per_sample;
                        self.pulses.push((self.cur_high_us, low_us));
                        self.cur_high_us = 0.0;
                        self.finalize_burst(freq_hz, out);
                    }
                }
            } else {
                self.burst_peak = self.burst_peak.max(env);
                if env < off_thresh {
                    let hi_us = self.high_samples as f32 * us_per_sample;
                    self.is_high = false;
                    self.low_samples = 1;
                    self.high_samples = 0;
                    // Ignore tiny sub-120µs noise glitches
                    if hi_us >= 120.0 && hi_us <= 12_000.0 {
                        self.cur_high_us = hi_us;
                    } else if self.cur_high_us > 0.0 {
                        // Treat tiny glitch as part of low gap
                        self.low_samples = self.low_samples.saturating_add(1);
                    }
                } else {
                    self.high_samples = self.high_samples.saturating_add(1);
                    // Guard against continuous carrier (AM voice / unmodulated carrier)
                    if (self.high_samples as f32 * us_per_sample) > 15_000.0 {
                        self.cur_high_us = 0.0;
                        self.pulses.clear();
                        self.burst_peak = 0.0;
                    }
                }
            }
        }
    }

    fn finalize_burst(&mut self, freq_hz: u64, out: &mut Vec<Ism433Reading>) {
        if self.pulses.len() < 16 {
            self.pulses.clear();
            self.burst_peak = 0.0;
            return;
        }
        let snr_lin = (self.burst_peak / self.burst_noise.max(1e-6)).max(1.0);
        let snr_db = (20.0 * snr_lin.log10()).clamp(0.0, 55.0);

        let decoded = decode_ook_burst(&self.pulses, freq_hz, snr_db);
        out.extend(decoded);

        self.pulses.clear();
        self.burst_peak = 0.0;
    }
}

/// Lightweight raw-IQ frequency-shift + boxcar decimator to ~200 kSPS envelope.
struct WidebandOokChannel {
    target_freq_hz: u64,
    phase: f32,
    detector: OokPulseDetector,
    env_buf: Vec<f32>,
}

impl WidebandOokChannel {
    fn new(target_freq_hz: u64) -> Self {
        Self {
            target_freq_hz,
            phase: 0.0,
            detector: OokPulseDetector::new(),
            env_buf: Vec::with_capacity(8192),
        }
    }

    fn set_target(&mut self, target_freq_hz: u64) {
        if self.target_freq_hz != target_freq_hz {
            self.target_freq_hz = target_freq_hz;
            self.detector.reset();
        }
    }

    fn process_raw_iq(
        &mut self,
        raw_iq_u8: &[u8],
        center_freq_hz: u64,
        raw_sample_rate: u32,
        out: &mut Vec<Ism433Reading>,
    ) {
        if raw_iq_u8.len() < 64 || raw_sample_rate < 200_000 {
            return;
        }
        let offset_hz = self.target_freq_hz as f64 - center_freq_hz as f64;
        if offset_hz.abs() > raw_sample_rate as f64 * 0.45 {
            return;
        }

        // Target ~200 kSPS envelope (5 µs resolution, ±100 kHz passband for SAW drift)
        let decim = ((raw_sample_rate as usize) / 200_000).max(1);
        let out_rate = raw_sample_rate as f32 / decim as f32;
        let dphi = (-TAU as f64 * offset_hz / raw_sample_rate as f64) as f32;

        // Precompute step rotation (cos(dphi), sin(dphi)) to avoid sin/cos per sample!
        let (step_sin, step_cos) = dphi.sin_cos();
        let (mut osc_im, mut osc_re) = self.phase.sin_cos();

        let n_iq = raw_iq_u8.len() / 2;
        self.env_buf.clear();
        self.env_buf.reserve(n_iq / decim + 1);

        let inv_decim = 1.0 / (decim as f32 * 127.5);
        let mut acc_re = 0.0f32;
        let mut acc_im = 0.0f32;
        let mut cnt = 0usize;

        for pair in raw_iq_u8.chunks_exact(2) {
            let i = pair[0] as f32 - 127.5;
            let q = pair[1] as f32 - 127.5;
            // Complex mix: (i + j q) * (osc_re + j osc_im)
            acc_re += i * osc_re - q * osc_im;
            acc_im += i * osc_im + q * osc_re;

            let next_re = osc_re * step_cos - osc_im * step_sin;
            let next_im = osc_re * step_sin + osc_im * step_cos;
            osc_re = next_re;
            osc_im = next_im;

            cnt += 1;
            if cnt == decim {
                let re = acc_re * inv_decim;
                let im = acc_im * inv_decim;
                self.env_buf.push((re * re + im * im).sqrt());
                acc_re = 0.0;
                acc_im = 0.0;
                cnt = 0;
            }
        }

        self.phase = osc_im.atan2(osc_re);
        self.detector
            .feed_envelope(&self.env_buf, out_rate, self.target_freq_hz, out);
    }
}

/// Top-level ISM 433 / LPD433 decoder engine with automatic 433.92 MHz + tuned-channel monitoring
/// and burst deduplication.
pub struct Ism433Decoder {
    wb_ism_default: WidebandOokChannel,
    wb_tuned: WidebandOokChannel,
    bb_detector: OokPulseDetector,
    bb_env_buf: Vec<f32>,
    dedup_ms: HashMap<String, u64>,
}

impl Ism433Decoder {
    pub fn new() -> Self {
        Self {
            wb_ism_default: WidebandOokChannel::new(ISM433_CENTER_HZ),
            wb_tuned: WidebandOokChannel::new(ISM433_CENTER_HZ),
            bb_detector: OokPulseDetector::new(),
            bb_env_buf: Vec::with_capacity(4096),
            dedup_ms: HashMap::new(),
        }
    }

    pub fn reset(&mut self) {
        self.wb_ism_default.detector.reset();
        self.wb_tuned.detector.reset();
        self.bb_detector.reset();
    }

    pub fn is_in_433_band(freq_hz: u64) -> bool {
        (LPD433_MIN_HZ..=LPD433_MAX_HZ).contains(&freq_hz)
    }

    /// Process live SDR block when in `Ism433` mode or passively tuned inside LPD433 / ISM 433.
    pub fn process(
        &mut self,
        baseband_iq: &[Complex32],
        raw_iq_u8: &[u8],
        center_freq_hz: u64,
        raw_sample_rate: u32,
        tune_freq_hz: u64,
        msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<Ism433Reading> {
        let mut raw_readings = Vec::new();

        if !raw_iq_u8.is_empty() && raw_sample_rate >= 1_000_000 {
            // 1. Always monitor 433.920 MHz whenever it is inside the current RF passband
            let ism_in_passband = (ISM433_CENTER_HZ as i64 - center_freq_hz as i64).abs()
                <= (raw_sample_rate as i64 * 44 / 100);
            if ism_in_passband {
                self.wb_ism_default.process_raw_iq(
                    raw_iq_u8,
                    center_freq_hz,
                    raw_sample_rate,
                    &mut raw_readings,
                );
            }
            // 2. If tuned to a different LPD433 frequency (> 70 kHz away from 433.920 MHz), monitor that too!
            if (tune_freq_hz as i64 - ISM433_CENTER_HZ as i64).abs() > 70_000 {
                self.wb_tuned.set_target(tune_freq_hz);
                self.wb_tuned.process_raw_iq(
                    raw_iq_u8,
                    center_freq_hz,
                    raw_sample_rate,
                    &mut raw_readings,
                );
            }
        } else if !baseband_iq.is_empty() {
            // Fallback: 48 kSPS DDC baseband IQ envelope
            self.process_baseband_iq_into(baseband_iq, 48_000.0, tune_freq_hz, &mut raw_readings);
        }

        self.deduplicate_and_emit(raw_readings, msgs)
    }

    /// Direct 48 kSPS (or arbitrary sample rate) IQ baseband processing (used by unit tests).
    #[cfg(test)]
    pub fn process_baseband_iq(
        &mut self,
        baseband_iq: &[Complex32],
        sample_rate_hz: f32,
        freq_hz: u64,
        msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<Ism433Reading> {
        let mut raw_readings = Vec::new();
        self.process_baseband_iq_into(baseband_iq, sample_rate_hz, freq_hz, &mut raw_readings);
        self.deduplicate_and_emit(raw_readings, msgs)
    }

    fn process_baseband_iq_into(
        &mut self,
        baseband_iq: &[Complex32],
        sample_rate_hz: f32,
        freq_hz: u64,
        out: &mut Vec<Ism433Reading>,
    ) {
        self.bb_env_buf.clear();
        self.bb_env_buf.reserve(baseband_iq.len());
        for c in baseband_iq {
            self.bb_env_buf.push((c.re * c.re + c.im * c.im).sqrt());
        }
        self.bb_detector
            .feed_envelope(&self.bb_env_buf, sample_rate_hz, freq_hz, out);
    }

    fn deduplicate_and_emit(
        &mut self,
        raw_readings: Vec<Ism433Reading>,
        msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<Ism433Reading> {
        let mut accepted = Vec::new();
        let now = DigitalMessage::now_ms();
        for r in raw_readings {
            let dedup_key = format!("{}|{}", r.key, r.raw_hex);
            if let Some(&prev_ms) = self.dedup_ms.get(&dedup_key) {
                if now.saturating_sub(prev_ms) < 1_500 {
                    continue;
                }
            }
            self.dedup_ms.insert(dedup_key, now);
            msgs.push(r.to_digital_message());
            accepted.push(r);
        }
        if self.dedup_ms.len() > 256 {
            self.dedup_ms.retain(|_, ts| now.saturating_sub(*ts) < 60_000);
        }
        accepted
    }
}

// ============================================================================
// OOK Burst -> Protocol Decoders
// ============================================================================

fn decode_ook_burst(pulses: &[(f32, f32)], freq_hz: u64, snr_db: f32) -> Vec<Ism433Reading> {
    let mut results = Vec::new();

    // 1. Pulse-Distance Profile A: short gap ~1000 µs (0), long gap ~2000 µs (1), sync >= 2850 µs
    //    Covers Nexus / TFA / Rubicson / Solight / Sencor / Bresser 3CH / GT-WT-02
    let frames_a = extract_ppm_frames(pulses, 160.0, 950.0, 650.0, 1450.0, 1500.0, 2750.0, 2850.0);
    for (bits, reps) in collapse_duplicate_frames(&frames_a) {
        if let Some(r) = try_decode_profile_a(&bits, reps, freq_hz, snr_db)
            .or_else(|| try_decode_profile_b(&bits, reps, freq_hz, snr_db))
        {
            results.push(r);
        }
    }
    if !results.is_empty() {
        return results;
    }

    // 2. Pulse-Distance Profile B: short gap ~2000 µs (0), long gap ~4000 µs (1), sync >= 5800 µs
    //    Covers Prologue / Technoline / Auriol / Lidl / Alecto V1 / Ventus / Hama (and stretched Nexus/GT-WT-02)
    let frames_b = extract_ppm_frames(pulses, 180.0, 1000.0, 1350.0, 2750.0, 2850.0, 5400.0, 5800.0);
    for (bits, reps) in collapse_duplicate_frames(&frames_b) {
        if let Some(r) = try_decode_profile_b(&bits, reps, freq_hz, snr_db)
            .or_else(|| try_decode_profile_a(&bits, reps, freq_hz, snr_db))
        {
            results.push(r);
        }
    }
    if !results.is_empty() {
        return results;
    }

    // 3. Oregon Scientific v2.1 Manchester (1024 bps, ~488 µs half-bit / ~976 µs full-bit)
    if let Some(r) = try_decode_oregon_v21(pulses, freq_hz, snr_db) {
        results.push(r);
        return results;
    }

    // 4. EV1527 / PT2262 24-bit PWM (contact/door/window/PIR/remote)
    let pwm_frames = extract_pwm_frames(pulses);
    for (bits, reps) in collapse_duplicate_frames(&pwm_frames) {
        if bits.len() == 24 && reps >= 2 {
            if let Some(r) = decode_ev1527_24(&bits, freq_hz, snr_db) {
                results.push(r);
            }
        }
    }
    if !results.is_empty() {
        return results;
    }

    // 5. Generic Repeated OOK-433 Telemetry Fallback (requires >= 2 identical frames, 24..=96 bits)
    for frames in [&frames_a, &frames_b, &pwm_frames] {
        for (bits, reps) in collapse_duplicate_frames(frames) {
            if reps >= 2 && (24..=96).contains(&bits.len()) && is_nontrivial_bits(&bits) {
                let hex = bits_to_hex(&bits);
                let id_short = hex.chars().take(4).collect::<String>();
                results.push(Ism433Reading {
                    key: format!("OOK-{}-{}", bits.len(), id_short),
                    protocol: "OOK-433 (Czujnik/Pilot)".to_string(),
                    sensor_id: format!("0x{}", id_short),
                    channel: None,
                    temperature_c: None,
                    humidity_pct: None,
                    battery_ok: None,
                    pressure_hpa: None,
                    wind_ms: None,
                    rain_mm: None,
                    extra: Some(format!("{} bit (×{})", bits.len(), reps)),
                    raw_hex: hex,
                    freq_hz,
                    snr_db,
                    timestamp_ms: DigitalMessage::now_ms(),
                    count: 1,
                });
                return results;
            }
        }
    }

    results
}

fn extract_ppm_frames(
    pulses: &[(f32, f32)],
    hi_min: f32,
    hi_max: f32,
    zero_min: f32,
    zero_max: f32,
    one_min: f32,
    one_max: f32,
    sync_min: f32,
) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut cur: Vec<u8> = Vec::with_capacity(64);

    for &(hi, lo) in pulses {
        if hi < hi_min || hi > hi_max {
            if cur.len() >= 24 {
                frames.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            continue;
        }
        if lo >= sync_min {
            if cur.len() >= 24 {
                frames.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        } else if lo >= zero_min && lo <= zero_max {
            cur.push(0);
        } else if lo >= one_min && lo <= one_max {
            cur.push(1);
        } else {
            if cur.len() >= 24 {
                frames.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 24 {
        frames.push(cur);
    }
    frames
}

fn extract_pwm_frames(pulses: &[(f32, f32)]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut cur: Vec<u8> = Vec::with_capacity(32);

    for &(hi, lo) in pulses {
        if lo > 4_000.0 {
            // Sync / inter-frame gap
            if hi >= 150.0 && hi <= 1_400.0 && cur.len() >= 20 {
                frames.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            continue;
        }
        let period = hi + lo;
        if !(550.0..=2_800.0).contains(&period) {
            if cur.len() >= 20 {
                frames.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            continue;
        }
        let ratio = hi / lo.max(1.0);
        if (0.18..=0.55).contains(&ratio) {
            cur.push(0);
        } else if (1.8..=5.5).contains(&ratio) {
            cur.push(1);
        } else {
            if cur.len() >= 20 {
                frames.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 20 {
        frames.push(cur);
    }
    frames
}

fn collapse_duplicate_frames(frames: &[Vec<u8>]) -> Vec<(Vec<u8>, usize)> {
    let mut counts: Vec<(Vec<u8>, usize)> = Vec::new();
    for f in frames {
        if let Some(entry) = counts.iter_mut().find(|(b, _)| b == f) {
            entry.1 += 1;
        } else {
            counts.push((f.clone(), 1));
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    counts
}

fn bits_to_u64(bits: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bits.iter().take(64) {
        v = (v << 1) | ((b & 1) as u64);
    }
    v
}

fn bits_to_hex(bits: &[u8]) -> String {
    let mut out = String::with_capacity((bits.len() + 3) / 4);
    for chunk in bits.chunks(4) {
        let mut nib = 0u8;
        for &b in chunk {
            nib = (nib << 1) | (b & 1);
        }
        if chunk.len() < 4 {
            nib <<= 4 - chunk.len();
        }
        out.push_str(&format!("{:X}", nib));
    }
    out
}

fn is_nontrivial_bits(bits: &[u8]) -> bool {
    let ones = bits.iter().filter(|&&b| b != 0).count();
    ones * 5 >= bits.len() && ones * 5 <= bits.len() * 4
}

fn sign_extend_12(raw: u16) -> i16 {
    if (raw & 0x800) != 0 {
        (raw | 0xF000) as i16
    } else {
        raw as i16
    }
}

/// CRC-8 with polynomial 0x31 (used by Rubicson / TFA / Solight TE44 36-bit sensors).
fn crc8_poly31(data: &[u8], init: u8) -> u8 {
    let mut crc = init;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x31;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Profile A (1000µs / 2000µs): Nexus, Rubicson/TFA, Solight, Sencor, Bresser 3CH, GT-WT-02.
fn try_decode_profile_a(
    bits: &[u8],
    reps: usize,
    freq_hz: u64,
    snr_db: f32,
) -> Option<Ism433Reading> {
    // 1. Bresser 3CH Thermo-Hygro (40 bits, or 41 bits with trailing/leading stop bit; additive checksum)
    if bits.len() == 40 || bits.len() == 41 {
        let windows: &[&[u8]] = if bits.len() == 40 {
            &[bits]
        } else {
            &[&bits[..40], &bits[1..41]]
        };
        for &w in windows {
            let v = bits_to_u64(w);
            let b0 = ((v >> 32) & 0xFF) as u8;
            let b1 = ((v >> 24) & 0xFF) as u8;
            let b2 = ((v >> 16) & 0xFF) as u8;
            let b3 = ((v >> 8) & 0xFF) as u8;
            let b4 = (v & 0xFF) as u8;
            if b4 == b0.wrapping_add(b1).wrapping_add(b2).wrapping_add(b3)
                && (b0 != 0 || b1 != 0 || b2 != 0)
            {
                let ch = (b1 >> 4) & 0x03;
                let batt_ok = (b1 & 0x80) != 0;
                let temp_raw = (((b1 & 0x0F) as u16) << 8) | (b2 as u16);
                let temp_f = (temp_raw as f32 - 900.0) / 10.0;
                let temp_c = ((temp_f - 32.0) * 5.0 / 9.0 * 10.0).round() / 10.0;
                let hum = b3;
                if (1..=3).contains(&ch) && (-45.0..=70.0).contains(&temp_c) && hum <= 100 {
                    let id_str = format!("{:02X}", b0);
                    return Some(Ism433Reading {
                        key: format!("Bresser-{}-CH{}", id_str, ch),
                        protocol: "Bresser 3CH".to_string(),
                        sensor_id: id_str,
                        channel: Some(ch),
                        temperature_c: Some(temp_c),
                        humidity_pct: Some(hum),
                        battery_ok: Some(batt_ok),
                        pressure_hpa: None,
                        wind_ms: None,
                        rain_mm: None,
                        extra: None,
                        raw_hex: bits_to_hex(bits),
                        freq_hz,
                        snr_db,
                        timestamp_ms: DigitalMessage::now_ms(),
                        count: 1,
                    });
                }
            }
        }
    }

    // 2. Nexus / Rubicson / TFA / Sencor / Solight / GreenBlue (36 bits, or 37 bits with trailing/leading stop bit!)
    //    Example real 37-bit capture: E38050F5A0 -> ID=E3, BAT=OK, CH=1, Temp=+8.0°C (0x050), Marker=0xF, Hum=90% (0x5A) + stop 0
    if bits.len() == 36 || bits.len() == 37 {
        let windows: &[&[u8]] = if bits.len() == 36 {
            &[bits]
        } else {
            &[&bits[..36], &bits[1..37]]
        };
        for &w in windows {
            let v = bits_to_u64(w);
            let id = ((v >> 28) & 0xFF) as u8;
            let batt_ok = ((v >> 27) & 1) != 0;
            let zero_bit = ((v >> 26) & 1) as u8;
            let ch_raw = ((v >> 24) & 0x03) as u8;
            let temp_raw = ((v >> 12) & 0x0FFF) as u16;
            let const_nib = ((v >> 8) & 0x0F) as u8;
            let tail = (v & 0xFF) as u8;

            let temp_tenths = sign_extend_12(temp_raw);
            let temp_c = temp_tenths as f32 / 10.0;

            // 2a. Rubicson / TFA 30.3197 CRC-8 variant (tail == CRC8(b0..b3) over first 28 bits)
            if const_nib == 0x0F && (-45.0..=70.0).contains(&temp_c) {
                let b0 = ((v >> 28) & 0xFF) as u8;
                let b1 = ((v >> 20) & 0xFF) as u8;
                let b2 = ((v >> 12) & 0xFF) as u8;
                let b3 = ((v >> 4) & 0xFF) as u8;
                let crc_ok = crc8_poly31(&[b0, b1, b2, b3 & 0xF0], 0x6C) == tail
                    || crc8_poly31(&[b0, b1, b2], 0x6C) == tail
                    || crc8_poly31(&[b0, b1, b2], 0x00) == tail;
                if crc_ok && tail > 100 {
                    let ch = (ch_raw + 1).min(3);
                    let id_str = format!("{:02X}", id);
                    return Some(Ism433Reading {
                        key: format!("Rubicson-{}-CH{}", id_str, ch),
                        protocol: "Rubicson / TFA".to_string(),
                        sensor_id: id_str,
                        channel: Some(ch),
                        temperature_c: Some(temp_c),
                        humidity_pct: None,
                        battery_ok: Some(batt_ok),
                        pressure_hpa: None,
                        wind_ms: None,
                        rain_mm: None,
                        extra: Some("CRC-8 OK".to_string()),
                        raw_hex: bits_to_hex(bits),
                        freq_hz,
                        snr_db,
                        timestamp_ms: DigitalMessage::now_ms(),
                        count: 1,
                    });
                }
            }

            // 2b. Standard Nexus / TFA / Sencor / Solight / FreeTec (const nibble 0xF, hum 0..100 or 0xFF)
            if const_nib == 0x0F
                && (zero_bit == 0 || reps >= 3)
                && ch_raw <= 2
                && (-45.0..=70.0).contains(&temp_c)
                && (tail <= 100 || tail == 0xFF)
                && (reps >= 2 || (tail > 0 && tail <= 100))
            {
                let ch = ch_raw + 1;
                let id_str = format!("{:02X}", id);
                let hum = if tail <= 100 && tail > 0 {
                    Some(tail)
                } else {
                    None
                };
                return Some(Ism433Reading {
                    key: format!("Nexus-{}-CH{}", id_str, ch),
                    protocol: "Nexus / TFA".to_string(),
                    sensor_id: id_str,
                    channel: Some(ch),
                    temperature_c: Some(temp_c),
                    humidity_pct: hum,
                    battery_ok: Some(batt_ok),
                    pressure_hpa: None,
                    wind_ms: None,
                    rain_mm: None,
                    extra: if zero_bit != 0 {
                        Some("Przycisk TX".to_string())
                    } else {
                        None
                    },
                    raw_hex: bits_to_hex(bits),
                    freq_hz,
                    snr_db,
                    timestamp_ms: DigitalMessage::now_ms(),
                    count: 1,
                });
            }
        }
    }

    // 3. Globaltronics GT-WT-02 (37 bits: ID[8] B[1] Btn[1] CH[2] Temp[12] Hum[7] Checksum[6])
    if bits.len() == 37 && reps >= 2 {
        let v = bits_to_u64(bits);
        let id = ((v >> 29) & 0xFF) as u8;
        let batt_low = ((v >> 28) & 1) != 0;
        let btn = ((v >> 27) & 1) != 0;
        let ch_raw = ((v >> 25) & 0x03) as u8;
        let temp_raw = ((v >> 13) & 0x0FFF) as u16;
        let hum_raw = ((v >> 6) & 0x7F) as u8;
        let rx_chk = (v & 0x3F) as u8;
        // GT-WT-02 6-bit checksum: sum of 4-bit nibbles over bits 0..31 (aligned to 4-bit boundary)
        let b0 = ((v >> 29) & 0xFF) as u8;
        let b1 = ((v >> 21) & 0xFF) as u8;
        let b2 = ((v >> 13) & 0xFF) as u8;
        let b3 = ((v >> 5) & 0xFF) as u8;
        let nib_sum = ((b0 >> 4) + (b0 & 0x0F) + (b1 >> 4) + (b1 & 0x0F)
            + (b2 >> 4) + (b2 & 0x0F) + (b3 >> 4) + ((b3 >> 1) & 0x07))
            & 0x3F;
        let temp_c = sign_extend_12(temp_raw) as f32 / 10.0;
        if ch_raw <= 2
            && (-45.0..=70.0).contains(&temp_c)
            && (hum_raw <= 100 || hum_raw == 10 || hum_raw == 110)
            && (rx_chk == nib_sum || rx_chk == (nib_sum.wrapping_add(1) & 0x3F))
        {
            let ch = ch_raw + 1;
            let id_str = format!("{:02X}", id);
            return Some(Ism433Reading {
                key: format!("GTWT02-{}-CH{}", id_str, ch),
                protocol: "GT-WT-02 (Globaltronics)".to_string(),
                sensor_id: id_str,
                channel: Some(ch),
                temperature_c: Some(temp_c),
                humidity_pct: if hum_raw <= 100 { Some(hum_raw) } else { None },
                battery_ok: Some(!batt_low),
                pressure_hpa: None,
                wind_ms: None,
                rain_mm: None,
                extra: if btn { Some("Przycisk TX".to_string()) } else { None },
                raw_hex: bits_to_hex(bits),
                freq_hz,
                snr_db,
                timestamp_ms: DigitalMessage::now_ms(),
                count: 1,
            });
        }
    }

    None
}

/// Profile B (2000µs / 4000µs): Prologue / Technoline / Auriol and Alecto V1 / Ventus / Hama.
fn try_decode_profile_b(
    bits: &[u8],
    reps: usize,
    freq_hz: u64,
    snr_db: f32,
) -> Option<Ism433Reading> {
    if bits.len() != 36 && bits.len() != 37 {
        return None;
    }
    let windows: &[&[u8]] = if bits.len() == 36 {
        &[bits]
    } else {
        &[&bits[..36], &bits[1..37]]
    };

    for &w in windows {
        if let Some(r) = try_decode_profile_b_36(w, bits, reps, freq_hz, snr_db) {
            return Some(r);
        }
    }
    None
}

fn try_decode_profile_b_36(
    bits: &[u8],
    orig_bits: &[u8],
    reps: usize,
    freq_hz: u64,
    snr_db: f32,
) -> Option<Ism433Reading> {
    let raw_hex = bits_to_hex(orig_bits);

    // 1. Alecto V1 / Auriol Z31130 / Ventus / Hama (9 LSB-first nibbles with strict checksum!)
    let mut nibs = [0u8; 9];
    for (i, nib) in nibs.iter_mut().enumerate() {
        let mut val = 0u8;
        for b in 0..4 {
            val |= (bits[i * 4 + b] & 1) << b;
        }
        *nib = val;
    }
    let sum_first8: u8 = nibs[0..8].iter().copied().fold(0u8, |a, x| a.wrapping_add(x)) & 0x0F;
    let inv_sum8: u8 = 0x0Fu8.wrapping_sub(sum_first8) & 0x0F;
    let is_alecto_th = sum_first8 == nibs[8] && !(nibs[0] == 0 && nibs[1] == 0 && nibs[3] == 0);
    let is_alecto_inv = inv_sum8 == nibs[8] && (nibs[2] & 0x03) == 0x03;

    if is_alecto_th && (nibs[2] & 0x03) <= 2 {
        let id = (nibs[1] << 4) | nibs[0];
        let batt_ok = (nibs[2] & 0x08) == 0;
        let ch = (nibs[2] & 0x03) + 1;
        let temp_raw = ((nibs[5] as u16) << 8) | ((nibs[4] as u16) << 4) | (nibs[3] as u16);
        let temp_c = sign_extend_12(temp_raw) as f32 / 10.0;
        let hum_tens = nibs[7];
        let hum_ones = nibs[6];
        let hum = if hum_tens <= 9 && hum_ones <= 9 {
            let h = hum_tens * 10 + hum_ones;
            if h <= 100 { Some(h) } else { None }
        } else {
            None
        };
        if (-45.0..=70.0).contains(&temp_c) {
            let id_str = format!("{:02X}", id);
            return Some(Ism433Reading {
                key: format!("Alecto-{}-CH{}", id_str, ch),
                protocol: "Alecto / Auriol".to_string(),
                sensor_id: id_str,
                channel: Some(ch),
                temperature_c: Some(temp_c),
                humidity_pct: hum,
                battery_ok: Some(batt_ok),
                pressure_hpa: None,
                wind_ms: None,
                rain_mm: None,
                extra: Some("Suma kontrolna OK".to_string()),
                raw_hex,
                freq_hz,
                snr_db,
                timestamp_ms: DigitalMessage::now_ms(),
                count: 1,
            });
        }
    } else if is_alecto_inv {
        // Alecto V1 wind / rain frame
        let id = (nibs[1] << 4) | nibs[0];
        let batt_ok = (nibs[2] & 0x08) == 0;
        let sub = nibs[3] & 0x07;
        let id_str = format!("{:02X}", id);
        if sub == 0x01 {
            // Wind speed (0.2 m/s per unit in nibs[6..8])
            let speed_raw = (nibs[7] << 4) | nibs[6];
            let wind_ms = speed_raw as f32 * 0.2;
            return Some(Ism433Reading {
                key: format!("AlectoWind-{}", id_str),
                protocol: "Alecto / Ventus (Wiatr)".to_string(),
                sensor_id: id_str,
                channel: None,
                temperature_c: None,
                humidity_pct: None,
                battery_ok: Some(batt_ok),
                pressure_hpa: None,
                wind_ms: Some(wind_ms),
                rain_mm: None,
                extra: None,
                raw_hex,
                freq_hz,
                snr_db,
                timestamp_ms: DigitalMessage::now_ms(),
                count: 1,
            });
        } else if sub == 0x03 {
            // Rain gauge (0.25 mm per tip in 16-bit nibs[4..8])
            let rain_raw = ((nibs[7] as u16) << 12)
                | ((nibs[6] as u16) << 8)
                | ((nibs[5] as u16) << 4)
                | (nibs[4] as u16);
            let rain_mm = rain_raw as f32 * 0.25;
            return Some(Ism433Reading {
                key: format!("AlectoRain-{}", id_str),
                protocol: "Alecto / Ventus (Deszcz)".to_string(),
                sensor_id: id_str,
                channel: None,
                temperature_c: None,
                humidity_pct: None,
                battery_ok: Some(batt_ok),
                pressure_hpa: None,
                wind_ms: None,
                rain_mm: Some(rain_mm),
                extra: None,
                raw_hex,
                freq_hz,
                snr_db,
                timestamp_ms: DigitalMessage::now_ms(),
                count: 1,
            });
        }
    }

    // 2. Prologue / Technoline / Lidl Auriol (36-bit MSB-first)
    let v = bits_to_u64(bits);
    let ptype = ((v >> 32) & 0x0F) as u8;
    let id = ((v >> 24) & 0xFF) as u8;
    let batt_ok = ((v >> 23) & 1) != 0;
    let btn = ((v >> 22) & 1) != 0;
    let ch_raw = ((v >> 20) & 0x03) as u8;
    let temp_raw = ((v >> 8) & 0x0FFF) as u16;
    let hum_raw = (v & 0xFF) as u8;
    let temp_c = sign_extend_12(temp_raw) as f32 / 10.0;

    if (ptype == 0x09 || ptype == 0x05)
        && ch_raw <= 2
        && (-45.0..=70.0).contains(&temp_c)
        && (hum_raw <= 100 || hum_raw == 0xCC)
        && reps >= 2
    {
        let ch = ch_raw + 1;
        let id_str = format!("{:02X}", id);
        let hum = if hum_raw <= 100 && hum_raw > 0 {
            Some(hum_raw)
        } else {
            None
        };
        return Some(Ism433Reading {
            key: format!("Prologue-{}-CH{}", id_str, ch),
            protocol: "Prologue / Technoline".to_string(),
            sensor_id: id_str,
            channel: Some(ch),
            temperature_c: Some(temp_c),
            humidity_pct: hum,
            battery_ok: Some(batt_ok),
            pressure_hpa: None,
            wind_ms: None,
            rain_mm: None,
            extra: if btn { Some("Przycisk TX".to_string()) } else { None },
            raw_hex,
            freq_hz,
            snr_db,
            timestamp_ms: DigitalMessage::now_ms(),
            count: 1,
        });
    }

    None
}

/// EV1527 / PT2262 24-bit PWM door/window/PIR/remote decoder.
fn decode_ev1527_24(bits: &[u8], freq_hz: u64, snr_db: f32) -> Option<Ism433Reading> {
    if bits.len() != 24 || !is_nontrivial_bits(bits) {
        return None;
    }
    let v = bits_to_u64(bits);
    let addr = ((v >> 4) & 0x0F_FFFF) as u32;
    let code = (v & 0x0F) as u8;
    if addr == 0 || addr == 0x0F_FFFF {
        return None;
    }
    let id_str = format!("{:05X}", addr);
    Some(Ism433Reading {
        key: format!("EV1527-{}", id_str),
        protocol: "EV1527 / PT2262".to_string(),
        sensor_id: id_str,
        channel: None,
        temperature_c: None,
        humidity_pct: None,
        battery_ok: None,
        pressure_hpa: None,
        wind_ms: None,
        rain_mm: None,
        extra: Some(format!("Stan/Kod: 0x{:X} ({:04b})", code, code)),
        raw_hex: bits_to_hex(bits),
        freq_hz,
        snr_db,
        timestamp_ms: DigitalMessage::now_ms(),
        count: 1,
    })
}

/// Oregon Scientific v2.1 Manchester 1024 bps decoder (THGR122N / THN132N / THGR810).
fn try_decode_oregon_v21(
    pulses: &[(f32, f32)],
    freq_hz: u64,
    snr_db: f32,
) -> Option<Ism433Reading> {
    if pulses.len() < 80 {
        return None;
    }
    // Build half-bit stream (short ~300..720 µs = 1 half-bit, long ~720..1400 µs = 2 half-bits)
    let mut half_bits: Vec<u8> = Vec::with_capacity(pulses.len() * 3);
    for &(hi, lo) in pulses {
        if (260.0..=720.0).contains(&hi) {
            half_bits.push(1);
        } else if (720.0..=1_450.0).contains(&hi) {
            half_bits.push(1);
            half_bits.push(1);
        } else {
            half_bits.clear();
            continue;
        }
        if (260.0..=720.0).contains(&lo) {
            half_bits.push(0);
        } else if (720.0..=1_450.0).contains(&lo) {
            half_bits.push(0);
            half_bits.push(0);
        } else {
            if let Some(r) = decode_oregon_halfbits(&half_bits, freq_hz, snr_db) {
                return Some(r);
            }
            half_bits.clear();
        }
    }
    decode_oregon_halfbits(&half_bits, freq_hz, snr_db)
}

fn decode_oregon_halfbits(
    half_bits: &[u8],
    freq_hz: u64,
    snr_db: f32,
) -> Option<Ism433Reading> {
    if half_bits.len() < 240 {
        return None;
    }
    // Oregon v2.1 sends each data bit twice (complement + true), so 4 half-bits per data bit.
    // Preamble is 16x '1' bits followed by sync nibble 0xA (LSB-first: 0,1,0,1).
    for phase in 0..2 {
        let mut m_bits = Vec::with_capacity(half_bits.len() / 2);
        let mut i = phase;
        while i + 1 < half_bits.len() {
            let a = half_bits[i];
            let b = half_bits[i + 1];
            if a == 0 && b == 1 {
                m_bits.push(1u8);
            } else if a == 1 && b == 0 {
                m_bits.push(0u8);
            } else {
                m_bits.push(2u8); // violation
            }
            i += 2;
        }
        // Extract v2.1 data bits (take every second Manchester bit where pair is (inv, bit))
        for start in 0..m_bits.len().saturating_sub(128) {
            // Check sync nibble 0xA (LSB-first: 0,1,0,1) encoded as (1,0), (0,1), (1,0), (0,1)
            if m_bits[start..start + 8] != [1, 0, 0, 1, 1, 0, 0, 1] {
                continue;
            }
            // Verify preamble before sync had mostly (0,1) pairs
            if start >= 12 {
                let mut pre_ok = 0;
                for p in (start - 12..start).step_by(2) {
                    if m_bits[p] == 0 && m_bits[p + 1] == 1 {
                        pre_ok += 1;
                    }
                }
                if pre_ok < 4 {
                    continue;
                }
            }
            let mut nibs = Vec::with_capacity(20);
            let mut pos = start + 8;
            let mut ok = true;
            while pos + 8 <= m_bits.len() && nibs.len() < 20 {
                let mut nib = 0u8;
                for bit_i in 0..4 {
                    let b0 = m_bits[pos + bit_i * 2];
                    let b1 = m_bits[pos + bit_i * 2 + 1];
                    if b0 > 1 || b1 > 1 || b0 == b1 {
                        ok = false;
                        break;
                    }
                    nib |= b1 << bit_i;
                }
                if !ok {
                    break;
                }
                nibs.push(nib);
                pos += 8;
            }
            // Standard Oregon THGR122N (0x1D20) / THN132N (0xEC40): 16 nibbles (n0..n13 data, n14..n15 checksum)
            if nibs.len() >= 16 {
                let sensor_type = ((nibs[0] as u16) << 12)
                    | ((nibs[1] as u16) << 8)
                    | ((nibs[2] as u16) << 4)
                    | (nibs[3] as u16);
                let cs_len = if sensor_type == 0xEC40 { 12 } else { 15 };
                if nibs.len() >= cs_len + 2 {
                    let sum: u8 = nibs[0..cs_len]
                        .iter()
                        .copied()
                        .fold(0u8, |a, x| a.wrapping_add(x));
                    let expected = nibs[cs_len] | (nibs[cs_len + 1] << 4);
                    if sum == expected && (sensor_type == 0x1D20 || sensor_type == 0xEC40 || sensor_type == 0xF824) {
                        let ch = match nibs[4] {
                            1 => 1,
                            2 => 2,
                            4 => 3,
                            c => c.min(3),
                        };
                        let rolling_id = (nibs[6] << 4) | nibs[5];
                        let batt_ok = (nibs[7] & 0x04) == 0;
                        let t_tenths = nibs[8];
                        let t_ones = nibs[9];
                        let t_tens = nibs[10];
                        if t_tenths <= 9 && t_ones <= 9 && t_tens <= 9 {
                            let mut temp_c =
                                (t_tens as f32 * 10.0) + (t_ones as f32) + (t_tenths as f32 * 0.1);
                            if nibs[11] != 0 {
                                temp_c = -temp_c;
                            }
                            let hum = if sensor_type != 0xEC40 && nibs.len() >= 14 {
                                let h_ones = nibs[12];
                                let h_tens = nibs[13];
                                if h_ones <= 9 && h_tens <= 9 {
                                    Some(h_tens * 10 + h_ones)
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            let id_str = format!("{:02X}", rolling_id);
                            let raw_hex: String =
                                nibs[..cs_len + 2].iter().map(|n| format!("{:X}", n)).collect();
                            return Some(Ism433Reading {
                                key: format!("Oregon-{:04X}-{}-CH{}", sensor_type, id_str, ch),
                                protocol: format!("Oregon v2.1 ({:04X})", sensor_type),
                                sensor_id: id_str,
                                channel: Some(ch),
                                temperature_c: Some((temp_c * 10.0).round() / 10.0),
                                humidity_pct: hum,
                                battery_ok: Some(batt_ok),
                                pressure_hpa: None,
                                wind_ms: None,
                                rain_mm: None,
                                extra: Some("Checksum OK".to_string()),
                                raw_hex,
                                freq_hz,
                                snr_db,
                                timestamp_ms: DigitalMessage::now_ms(),
                                count: 1,
                            });
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_ook_iq(pulses_us: &[(f32, f32)], sample_rate: f32) -> Vec<Complex32> {
        let mut iq = Vec::new();
        // Leading quiet noise floor (20 ms)
        let lead = (0.020 * sample_rate) as usize;
        for i in 0..lead {
            let n = 0.01 * ((i as f32 * 0.37).sin());
            iq.push(Complex32::new(n, n * 0.5));
        }
        let mut phase = 0.0f32;
        for &(hi_us, lo_us) in pulses_us {
            let hi_n = ((hi_us * 1e-6) * sample_rate).round() as usize;
            let lo_n = ((lo_us * 1e-6) * sample_rate).round() as usize;
            for _ in 0..hi_n {
                phase += 0.15;
                iq.push(Complex32::new(0.85 * phase.cos(), 0.85 * phase.sin()));
            }
            for i in 0..lo_n {
                let n = 0.01 * ((i as f32 * 0.53).cos());
                iq.push(Complex32::new(n, -n * 0.5));
            }
        }
        // Trailing silence (25 ms) so burst finalizes
        let tail = (0.025 * sample_rate) as usize;
        for i in 0..tail {
            let n = 0.01 * ((i as f32 * 0.29).sin());
            iq.push(Complex32::new(n, n * 0.3));
        }
        iq
    }

    fn encode_ppm_burst(bits: &[u8], reps: usize, hi_us: f32, z_us: f32, o_us: f32, sync_us: f32) -> Vec<(f32, f32)> {
        let mut p = Vec::new();
        for _ in 0..reps {
            p.push((hi_us, sync_us));
            for &b in bits {
                p.push((hi_us, if b != 0 { o_us } else { z_us }));
            }
            p.push((hi_us, sync_us));
        }
        p
    }

    fn u64_to_bits(val: u64, n: usize) -> Vec<u8> {
        (0..n).rev().map(|i| ((val >> i) & 1) as u8).collect()
    }

    #[test]
    fn test_ism433_nexus_weather_sensor_end_to_end() {
        // Nexus 36-bit: ID=0xA5, Batt=1 (OK), 0, CH=1 (raw 0), Temp=+23.4°C (234 = 0x0EA), Const=0xF, Hum=56% (0x38)
        let frame: u64 = (0xA5u64 << 28)
            | (1u64 << 27)
            | (0u64 << 26)
            | (0u64 << 24)
            | (234u64 << 12)
            | (0xFu64 << 8)
            | 56u64;
        let bits = u64_to_bits(frame, 36);
        let pulses = encode_ppm_burst(&bits, 3, 500.0, 1000.0, 2000.0, 4000.0);
        let iq = synth_ook_iq(&pulses, 48_000.0);

        let mut dec = Ism433Decoder::new();
        let mut msgs = Vec::new();
        let readings = dec.process_baseband_iq(&iq, 48_000.0, 433_920_000, &mut msgs);

        assert_eq!(readings.len(), 1, "Expected 1 deduplicated Nexus sensor reading");
        let r = &readings[0];
        assert_eq!(r.protocol, "Nexus / TFA");
        assert_eq!(r.sensor_id, "A5");
        assert_eq!(r.channel, Some(1));
        assert!((r.temperature_c.unwrap() - 23.4).abs() < 0.05);
        assert_eq!(r.humidity_pct, Some(56));
        assert_eq!(r.battery_ok, Some(true));
        assert!(!msgs.is_empty());
    }

    #[test]
    fn test_ism433_alecto_and_prologue_negative_temp_end_to_end() {
        // Alecto V1 36-bit LSB-first nibbles:
        // ID=0x73 (n0=3, n1=7), batt_ok=true ch=2 (n2=1), temp=-5.2°C (-52 = 0xFCC -> n3=C, n4=C, n5=F), hum=68% (n6=8, n7=6)
        let mut nibs = [0x3u8, 0x7, 0x1, 0xC, 0xC, 0xF, 0x8, 0x6, 0x0];
        nibs[8] = nibs[0..8].iter().copied().fold(0u8, |a, x| a.wrapping_add(x)) & 0xF;
        let mut bits = Vec::with_capacity(36);
        for &n in &nibs {
            for b in 0..4 {
                bits.push((n >> b) & 1);
            }
        }
        let pulses = encode_ppm_burst(&bits, 3, 500.0, 2000.0, 4000.0, 9000.0);
        let iq = synth_ook_iq(&pulses, 48_000.0);

        let mut dec = Ism433Decoder::new();
        let mut msgs = Vec::new();
        let readings = dec.process_baseband_iq(&iq, 48_000.0, 433_920_000, &mut msgs);

        assert_eq!(readings.len(), 1, "Expected 1 Alecto V1 reading");
        let r = &readings[0];
        assert_eq!(r.protocol, "Alecto / Auriol");
        assert_eq!(r.sensor_id, "73");
        assert_eq!(r.channel, Some(2));
        assert!((r.temperature_c.unwrap() - (-5.2)).abs() < 0.05);
        assert_eq!(r.humidity_pct, Some(68));
        assert_eq!(r.battery_ok, Some(true));
    }

    #[test]
    fn test_ism433_bresser_and_ev1527_wideband_raw_iq() {
        // Synthesize Bresser 3CH 40-bit at +45 kHz offset from 433.920 MHz in 2.4 MSPS raw u8 IQ
        // ID=0x4B, Batt=1, CH=3 -> b1 hi=0xB; Temp=20.0°C = 68.0°F -> raw = 900+680 = 1580 = 0x62C -> b1=0xB6, b2=0x2C; Hum=47% (0x2F)
        let b0 = 0x4Bu8;
        let b1 = 0xB6u8;
        let b2 = 0x2Cu8;
        let b3 = 0x2Fu8;
        let b4 = b0.wrapping_add(b1).wrapping_add(b2).wrapping_add(b3);
        let frame = ((b0 as u64) << 32)
            | ((b1 as u64) << 24)
            | ((b2 as u64) << 16)
            | ((b3 as u64) << 8)
            | (b4 as u64);
        let bits = u64_to_bits(frame, 40);
        let pulses = encode_ppm_burst(&bits, 3, 500.0, 1000.0, 2000.0, 4000.0);

        let fs = 2_400_000.0f32;
        let offset_hz = 45_000.0f32; // +45 kHz SAW crystal drift!
        let mut raw = Vec::new();
        let lead = (0.015 * fs) as usize;
        for _ in 0..lead {
            raw.push(128u8);
            raw.push(128u8);
        }
        let mut ph = 0.0f32;
        let dph = TAU * offset_hz / fs;
        for &(hi_us, lo_us) in &pulses {
            let hi_n = ((hi_us * 1e-6) * fs).round() as usize;
            let lo_n = ((lo_us * 1e-6) * fs).round() as usize;
            for _ in 0..hi_n {
                let i = (127.5 + 85.0 * ph.cos()).clamp(0.0, 255.0) as u8;
                let q = (127.5 + 85.0 * ph.sin()).clamp(0.0, 255.0) as u8;
                raw.push(i);
                raw.push(q);
                ph = (ph + dph) % TAU;
            }
            for _ in 0..lo_n {
                raw.push(128u8);
                raw.push(128u8);
            }
        }
        let tail = (0.020 * fs) as usize;
        for _ in 0..tail {
            raw.push(128u8);
            raw.push(128u8);
        }

        let mut dec = Ism433Decoder::new();
        let mut msgs = Vec::new();
        let readings = dec.process(&[], &raw, 433_920_000, 2_400_000, 433_920_000, &mut msgs);
        assert_eq!(readings.len(), 1, "Expected wideband Bresser 3CH decode despite +45 kHz drift");
        let r = &readings[0];
        assert_eq!(r.protocol, "Bresser 3CH");
        assert_eq!(r.channel, Some(3));
        assert!((r.temperature_c.unwrap() - 20.0).abs() < 0.15);
        assert_eq!(r.humidity_pct, Some(47));
    }

    #[test]
    fn test_ism433_37bit_nexus_e38050f5a0_real_capture() {
        // Real-world 37-bit OOK-433 capture from user: HEX E38050F5A0 (36-bit Nexus + trailing 0 stop bit)
        // E3 = ID, 8 = BAT OK + CH1, 050 = +8.0 C, F = marker, 5A = 90% RH, 0 = trailing stop bit
        let bits37 = u64_to_bits(0xE38050F5A0u64 >> 3, 37);
        assert_eq!(bits_to_hex(&bits37), "E38050F5A0");
        let pulses = encode_ppm_burst(&bits37, 4, 500.0, 1000.0, 2000.0, 4000.0);
        let iq = synth_ook_iq(&pulses, 48_000.0);
        let mut dec = Ism433Decoder::new();
        let mut msgs = Vec::new();
        let readings = dec.process_baseband_iq(&iq, 48_000.0, 433_920_000, &mut msgs);
        assert_eq!(readings.len(), 1, "Expected 37-bit E38050F5A0 to decode as Nexus / TFA");
        let r = &readings[0];
        assert_eq!(r.protocol, "Nexus / TFA");
        assert_eq!(r.sensor_id, "E3");
        assert_eq!(r.channel, Some(1));
        assert_eq!(r.battery_ok, Some(true));
        assert!((r.temperature_c.unwrap() - 8.0).abs() < 0.05);
        assert_eq!(r.humidity_pct, Some(90));
    }
}
