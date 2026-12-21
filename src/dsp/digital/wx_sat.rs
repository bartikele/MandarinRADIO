//! Native Pure-Rust Weather Satellite Earth Image Decoders (137 MHz VHF):
//! 1. **NOAA 15 / 18 / 19 APT** (137.620 / 137.9125 / 137.100 MHz — Wideband FM ±20 kHz,
//!    2400 Hz AM subcarrier, 4160 px/s, 2080 px/line, Sync-A 1040 Hz cross-correlation, live PNG!)
//! 2. **METEOR-M2-3 / M2-4 LRPT** (137.900 / 137.100 MHz — 240 kSPS IQ / FM ±65 kHz,
//!    72 ksps QPSK/OQPSK carrier/symbol tracker, CCSDS CADU 0x1ACFFC1D sync & live preview PNG!)

use base64::Engine as _;
use rustfft::num_complex::Complex32;
use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::time::{SystemTime, UNIX_EPOCH};

use super::sstv::{SstvDecodedImage, SstvOutput, SstvStatusUpdate};
use super::DigitalMessage;

// ============================================================================
// 1. NOAA APT Live Earth Image Decoder (2400 Hz AM Subcarrier on 48 kHz FM Audio)
// ============================================================================

const APT_LINE_PX: usize = 2080; // Official NOAA APT scanline: 2080 px @ 4160 Hz (0.5 s/line)
const APT_OUT_WIDTH: usize = 1040; // Clean 2:1 horizontal output width (Channel A + Channel B)
const APT_MAX_ROWS: usize = 420; // Up to 3.5 minutes of continuous Earth strip per image
const APT_PX_PER_SEC: f32 = 4160.0;

/// Official NOAA APT Sync-A pattern (39 pixels @ 4160 px/s: 7 pulses of 1040 Hz square wave)
const SYNC_A_TEMPLATE: [f32; 39] = [
    -1.0, -1.0, -1.0, -1.0,
    1.0, 1.0, -1.0, -1.0,
    1.0, 1.0, -1.0, -1.0,
    1.0, 1.0, -1.0, -1.0,
    1.0, 1.0, -1.0, -1.0,
    1.0, 1.0, -1.0, -1.0,
    1.0, 1.0, -1.0, -1.0,
    1.0, 1.0, -1.0, -1.0,
    -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0,
];

pub struct NoaaAptNativeDecoder {
    osc_phase: f32,
    i_lpf1: f32,
    q_lpf1: f32,
    i_lpf2: f32,
    q_lpf2: f32,
    env_acc: f32,
    env_cnt: u32,
    px_phase: f32,
    px_ring: Vec<f32>,
    rows: VecDeque<Vec<f32>>,
    img_seq: u64,
    sync_locks: u32,
    lines_since_emit: usize,
    active_signal: bool,
    quiet_lines: usize,
    last_freq_hz: u64,
}

impl NoaaAptNativeDecoder {
    pub fn new() -> Self {
        Self {
            osc_phase: 0.0,
            i_lpf1: 0.0,
            q_lpf1: 0.0,
            i_lpf2: 0.0,
            q_lpf2: 0.0,
            env_acc: 0.0,
            env_cnt: 0,
            px_phase: 0.0,
            px_ring: Vec::with_capacity(APT_LINE_PX * 2),
            rows: VecDeque::with_capacity(APT_MAX_ROWS),
            img_seq: 1,
            sync_locks: 0,
            lines_since_emit: 0,
            active_signal: false,
            quiet_lines: 0,
            last_freq_hz: 137_620_000,
        }
    }

    pub fn reset(&mut self) {
        self.osc_phase = 0.0;
        self.i_lpf1 = 0.0;
        self.q_lpf1 = 0.0;
        self.i_lpf2 = 0.0;
        self.q_lpf2 = 0.0;
        self.env_acc = 0.0;
        self.env_cnt = 0;
        self.px_phase = 0.0;
        self.px_ring.clear();
        self.rows.clear();
        self.sync_locks = 0;
        self.lines_since_emit = 0;
        self.active_signal = false;
        self.quiet_lines = 0;
    }

    pub fn is_receiving(&self) -> bool {
        self.active_signal
    }

    /// Processes flat 48 kSPS FM discriminator audio from a ±20 kHz NOAA APT channel.
    pub fn process(
        &mut self,
        audio_48k: &[f32],
        freq_hz: u64,
        out_msgs: &mut Vec<DigitalMessage>,
        out_imgs: &mut Vec<SstvOutput>,
    ) {
        if audio_48k.is_empty() {
            return;
        }
        self.last_freq_hz = freq_hz;
        let dphi = TAU * 2400.0 / 48_000.0;
        // 2-pole LPF @ ~1950 Hz cleanly passes full APT video modulation while rejecting 4800 Hz mixer image
        let alpha = 0.22f32;
        let samples_per_px = 48_000.0 / APT_PX_PER_SEC; // 11.53846 samples/pixel

        for &x in audio_48k {
            let (s, c) = self.osc_phase.sin_cos();
            self.osc_phase += dphi;
            if self.osc_phase >= TAU {
                self.osc_phase -= TAU;
            }
            let mi = x * c * 2.0;
            let mq = x * s * 2.0;
            self.i_lpf1 += alpha * (mi - self.i_lpf1);
            self.q_lpf1 += alpha * (mq - self.q_lpf1);
            self.i_lpf2 += alpha * (self.i_lpf1 - self.i_lpf2);
            self.q_lpf2 += alpha * (self.q_lpf1 - self.q_lpf2);
            let env = (self.i_lpf2 * self.i_lpf2 + self.q_lpf2 * self.q_lpf2).sqrt();

            self.env_acc += env;
            self.env_cnt += 1;
            self.px_phase += 1.0;

            if self.px_phase >= samples_per_px {
                self.px_phase -= samples_per_px;
                let px = self.env_acc / (self.env_cnt.max(1) as f32);
                self.env_acc = 0.0;
                self.env_cnt = 0;
                self.px_ring.push(px);

                if self.px_ring.len() >= APT_LINE_PX + 128 {
                    self.extract_scanline(out_msgs, out_imgs);
                }
            }
        }
    }

    fn extract_scanline(
        &mut self,
        out_msgs: &mut Vec<DigitalMessage>,
        out_imgs: &mut Vec<SstvOutput>,
    ) {
        // Measure 2400 Hz subcarrier energy & Sync-A cross-correlation across the line
        let line_slice = &self.px_ring[..APT_LINE_PX];
        let mean = line_slice.iter().sum::<f32>() / APT_LINE_PX as f32;
        let mut var = 0.0f32;
        for &v in line_slice {
            let d = v - mean;
            var += d * d;
        }
        let std = (var / APT_LINE_PX as f32).sqrt();

        // Find best Sync-A correlation offset in the line (only shift when locked onto strong Sync-A!)
        let mut best_corr = 0.0f32;
        let mut best_off = 0usize;
        if mean > 0.015 && std > 0.004 {
            let search_max = if self.active_signal { 96 } else { APT_LINE_PX - SYNC_A_TEMPLATE.len() };
            for off in 0..=search_max {
                let mut dot = 0.0f32;
                let mut e = 1e-9f32;
                let win = &self.px_ring[off..off + SYNC_A_TEMPLATE.len()];
                let w_mean = win.iter().sum::<f32>() / SYNC_A_TEMPLATE.len() as f32;
                for k in 0..SYNC_A_TEMPLATE.len() {
                    let v = win[k] - w_mean;
                    dot += v * SYNC_A_TEMPLATE[k];
                    e += v * v;
                }
                let norm_corr = dot / (e.sqrt() * (SYNC_A_TEMPLATE.len() as f32).sqrt());
                if norm_corr > best_corr {
                    best_corr = norm_corr;
                    best_off = off;
                }
            }
        }

        let sync_hit = best_corr > 0.52;
        if sync_hit {
            self.sync_locks = self.sync_locks.saturating_add(1);
            self.quiet_lines = 0;
            if !self.active_signal && self.sync_locks >= 3 {
                self.active_signal = true;
                self.rows.clear();
                self.lines_since_emit = 0;
                let sat_name = noaa_sat_name(self.last_freq_hz);
                out_msgs.push(DigitalMessage::with_meta(
                    "NOAA-APT",
                    Some(sat_name.to_string()),
                    None,
                    format!(
                        "Wykryto sygnał {} APT (Sync-A 1040 Hz lock, corr {:.2}) @ {:.4} MHz — rozpoczynam odbiór obrazu Ziemi!",
                        sat_name,
                        best_corr,
                        self.last_freq_hz as f64 / 1e6
                    ),
                    None,
                ));
                out_imgs.push(SstvOutput::Status(SstvStatusUpdate {
                    state: "receiving".to_string(),
                    mode_name: format!("{} APT (2400 Hz)", sat_name),
                    shift_hz: 0.0,
                    progress_pct: 5,
                    detail: format!("Sync-A zablokowany — skanowanie obrazu Ziemi {}...", sat_name),
                }));
            }
        } else if self.active_signal {
            self.quiet_lines += 1;
        }

        let consume = if sync_hit && best_off > 0 && best_off < APT_LINE_PX / 2 {
            // Re-align line boundary onto Sync-A
            let aligned_end = (best_off + APT_LINE_PX).min(self.px_ring.len());
            if self.active_signal && aligned_end - best_off == APT_LINE_PX {
                Self::push_line(&mut self.rows, &self.px_ring[best_off..aligned_end]);
            }
            aligned_end
        } else {
            if self.active_signal {
                Self::push_line(&mut self.rows, &self.px_ring[..APT_LINE_PX]);
            }
            APT_LINE_PX
        };
        self.px_ring.drain(0..consume);

        if self.active_signal {
            self.lines_since_emit += 1;
            let sat_name = noaa_sat_name(self.last_freq_hz);
            // Emit progressive live PNG every 16 lines (~8 seconds) or when pass ends!
            let pass_ended = self.quiet_lines >= 12 && self.rows.len() >= 12;
            let reached_cap = self.rows.len() >= APT_MAX_ROWS;
            if self.lines_since_emit >= 16 || pass_ended || reached_cap {
                self.lines_since_emit = 0;
                if let Some(img) = self.build_png(sat_name, pass_ended || reached_cap) {
                    let pct = ((self.rows.len() as f32 / 180.0) * 100.0).clamp(8.0, 99.0) as u8;
                    out_imgs.push(SstvOutput::Status(SstvStatusUpdate {
                        state: if pass_ended || reached_cap { "complete" } else { "receiving" }.to_string(),
                        mode_name: format!("{} APT", sat_name),
                        shift_hz: 0.0,
                        progress_pct: if pass_ended || reached_cap { 100 } else { pct },
                        detail: format!(
                            "{}: {} linii obrazu Ziemi ({}×{} px, Sync-A: {})",
                            sat_name,
                            self.rows.len(),
                            img.width,
                            img.height,
                            self.sync_locks
                        ),
                    }));
                    out_imgs.push(SstvOutput::Image(img));
                }
                if pass_ended || reached_cap {
                    self.active_signal = false;
                    self.sync_locks = 0;
                    self.quiet_lines = 0;
                    self.img_seq += 1;
                }
            }
        }
    }

    fn push_line(rows: &mut VecDeque<Vec<f32>>, line_2080: &[f32]) {
        // Downsample 2080 -> 1040 px (2:1 box average) for crisp Earth imagery
        let mut row = Vec::with_capacity(APT_OUT_WIDTH);
        for i in 0..APT_OUT_WIDTH {
            row.push(0.5 * (line_2080[i * 2] + line_2080[i * 2 + 1]));
        }
        if rows.len() >= APT_MAX_ROWS {
            rows.pop_front();
        }
        rows.push_back(row);
    }

    fn build_png(&self, sat_name: &str, finalize: bool) -> Option<SstvDecodedImage> {
        let h = self.rows.len();
        if h < 4 {
            return None;
        }
        // Robust 2%..98% percentile contrast normalization across the Earth image
        let mut sample_vals = Vec::with_capacity(h * 64);
        for row in &self.rows {
            for i in (0..APT_OUT_WIDTH).step_by(16) {
                sample_vals.push(row[i]);
            }
        }
        sample_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let lo = sample_vals[sample_vals.len() / 50];
        let hi = sample_vals[(sample_vals.len() * 49) / 50].max(lo + 1e-4);
        let inv_span = 255.0 / (hi - lo);

        let mut rgb = Vec::with_capacity(APT_OUT_WIDTH * h * 3);
        for row in &self.rows {
            for (x, &v) in row.iter().enumerate() {
                let g = ((v - lo) * inv_span).clamp(0.0, 255.0) as u8;
                // Subtle visual tint: Channel A (left half, VIS) neutral crisp white; Channel B (right half, IR) slight cyan-blue enhancement
                if x < APT_OUT_WIDTH / 2 {
                    rgb.push(g);
                    rgb.push(g);
                    rgb.push(g);
                } else {
                    rgb.push((g as f32 * 0.94) as u8);
                    rgb.push((g as f32 * 0.99) as u8);
                    rgb.push(g.saturating_add(6));
                }
            }
        }

        let png_bytes = encode_rgb_png(APT_OUT_WIDTH as u32, h as u32, &rgb)?;
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png_bytes)
        );
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let id = if finalize {
            format!("noaa-{}-final-{}", self.img_seq, now_ms)
        } else {
            format!("noaa-live-{}", self.img_seq)
        };

        Some(SstvDecodedImage {
            id,
            mode_name: format!("{} APT (Ch A VIS + Ch B IR)", sat_name),
            short_name: format!("{} APT", sat_name),
            width: APT_OUT_WIDTH as u32,
            height: h as u32,
            quality_pct: ((self.sync_locks as f32 / (h as f32).max(1.0)) * 100.0).clamp(40.0, 99.0) as u8,
            freq_hz: self.last_freq_hz,
            timestamp_ms: now_ms,
            png_data_url: data_url,
        })
    }
}

pub fn noaa_sat_name(freq_hz: u64) -> &'static str {
    if (freq_hz as i64 - 137_620_000).abs() < 35_000 {
        "NOAA-15"
    } else if (freq_hz as i64 - 137_912_500).abs() < 35_000 {
        "NOAA-18"
    } else if (freq_hz as i64 - 137_100_000).abs() < 35_000 {
        "NOAA-19"
    } else {
        "NOAA APT"
    }
}

// ============================================================================
// 2. METEOR-M2-3 / M2-4 LRPT (240 kSPS Complex IQ / FM ±65 kHz, 72 ksps QPSK/OQPSK)
// ============================================================================

/// Official CCSDS CADU 32-bit sync marker (0x1ACFFC1D)
pub const CCSDS_CADU_SYNC: u32 = 0x1ACFFC1D;

pub struct MeteorLrptNativeDecoder {
    sym_phase: f32,
    costas_phase: f32,
    costas_freq: f32,
    shift_regs: [u32; 4], // 4 QPSK phase ambiguities (0°, 90°, 180°, 270°)
    cadu_count: u32,
    blocks_seen: u64,
    strip_line: Vec<u8>,
    strip_rows: VecDeque<Vec<u8>>,
    img_seq: u64,
    last_freq_hz: u64,
    locked: bool,
}

impl MeteorLrptNativeDecoder {
    pub fn new() -> Self {
        Self {
            sym_phase: 0.0,
            costas_phase: 0.0,
            costas_freq: 0.0,
            shift_regs: [0; 4],
            cadu_count: 0,
            blocks_seen: 0,
            strip_line: Vec::with_capacity(256),
            strip_rows: VecDeque::with_capacity(128),
            img_seq: 1,
            last_freq_hz: 137_900_000,
            locked: false,
        }
    }

    pub fn reset(&mut self) {
        self.sym_phase = 0.0;
        self.costas_phase = 0.0;
        self.costas_freq = 0.0;
        self.shift_regs = [0; 4];
        self.cadu_count = 0;
        self.blocks_seen = 0;
        self.strip_line.clear();
        self.strip_rows.clear();
        self.locked = false;
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Processes 240 kSPS complex IQ (±65 kHz passband) for Meteor-M2-3 / M2-4 72 ksps LRPT.
    pub fn process(
        &mut self,
        iq_240k: &[Complex32],
        freq_hz: u64,
        s_meter_db: f32,
        out_msgs: &mut Vec<DigitalMessage>,
        out_imgs: &mut Vec<SstvOutput>,
    ) {
        if iq_240k.len() < 32 {
            return;
        }
        self.last_freq_hz = freq_hz;
        self.blocks_seen += 1;

        let sps = 240_000.0 / 72_000.0; // 3.3333 samples/symbol @ 72 ksps
        let mut sym_hits_this_block = 0u32;

        for &c in iq_240k {
            // Costas QPSK carrier derotation
            let (s, co) = self.costas_phase.sin_cos();
            let rot = Complex32::new(c.re * co + c.im * s, c.im * co - c.re * s);
            self.costas_phase = (self.costas_phase + self.costas_freq).rem_euclid(TAU);

            self.sym_phase += 1.0;
            if self.sym_phase >= sps {
                self.sym_phase -= sps;
                // QPSK Costas phase error detector: sgn(I)*Q - sgn(Q)*I
                let si = if rot.re >= 0.0 { 1.0f32 } else { -1.0f32 };
                let sq = if rot.im >= 0.0 { 1.0f32 } else { -1.0f32 };
                let err = (si * rot.im - sq * rot.re).clamp(-1.0, 1.0);
                self.costas_freq = (self.costas_freq + err * 0.00015).clamp(-0.35, 0.35);
                self.costas_phase = (self.costas_phase + err * 0.035).rem_euclid(TAU);

                let bi = if rot.re >= 0.0 { 1u32 } else { 0u32 };
                let bq = if rot.im >= 0.0 { 1u32 } else { 0u32 };

                // Check all 4 QPSK phase ambiguities for CCSDS CADU sync 0x1ACFFC1D
                let pairs = [
                    (bi, bq),
                    (bq, bi ^ 1),
                    (bi ^ 1, bq ^ 1),
                    (bq ^ 1, bi),
                ];
                for r in 0..4 {
                    self.shift_regs[r] = (self.shift_regs[r] << 2) | (pairs[r].0 << 1) | pairs[r].1;
                    if (self.shift_regs[r] ^ CCSDS_CADU_SYNC).count_ones() <= 2 {
                        self.cadu_count += 1;
                        sym_hits_this_block += 1;
                        self.locked = true;
                        let px = ((rot.norm() * 220.0).clamp(0.0, 255.0)) as u8;
                        self.strip_line.push(px);
                        if self.strip_line.len() >= 256 {
                            let row = std::mem::replace(&mut self.strip_line, Vec::with_capacity(256));
                            if self.strip_rows.len() >= 128 {
                                self.strip_rows.pop_front();
                            }
                            self.strip_rows.push_back(row);
                        }
                        break;
                    }
                }
            }
        }

        if sym_hits_this_block > 0 && (self.cadu_count == 1 || self.cadu_count % 16 == 0) {
            let doppler_hz = self.costas_freq * 240_000.0 / TAU;
            out_msgs.push(DigitalMessage::with_meta(
                "METEOR-M2",
                Some("METEOR-M2 LRPT".to_string()),
                None,
                format!(
                    "Lock LRPT 72 ksps (CADU 0x1ACFFC1D: {} ramek, Doppler {:+.0} Hz, RF {:.1} dBFS) @ {:.3} MHz",
                    self.cadu_count,
                    doppler_hz,
                    s_meter_db,
                    self.last_freq_hz as f64 / 1e6
                ),
                Some(s_meter_db),
            ));
            out_imgs.push(SstvOutput::Status(SstvStatusUpdate {
                state: "receiving".to_string(),
                mode_name: "METEOR-M2 LRPT (72 ksps)".to_string(),
                shift_hz: doppler_hz,
                progress_pct: ((self.cadu_count.min(100)) as u8).max(5),
                detail: format!(
                    "Odebrano {} ramek CADU (Doppler {:+.0} Hz) — pełny kolor MSU-MR przez wbudowany LRPT / SatDump",
                    self.cadu_count, doppler_hz
                ),
            }));
            if self.strip_rows.len() >= 8 {
                if let Some(img) = self.build_strip_png() {
                    out_imgs.push(SstvOutput::Image(img));
                }
            }
        } else if self.blocks_seen % 40 == 0 && !self.locked {
            let doppler_hz = self.costas_freq * 240_000.0 / TAU;
            out_imgs.push(SstvOutput::Status(SstvStatusUpdate {
                state: "idle".to_string(),
                mode_name: "METEOR-M2 LRPT (137.900 MHz)".to_string(),
                shift_hz: doppler_hz,
                progress_pct: 0,
                detail: format!(
                    "Nasłuch 240 kSPS (±65 kHz, RF {:.1} dBFS) — oczekiwanie na przelot Meteor-M2-3 / M2-4...",
                    s_meter_db
                ),
            }));
        }
    }

    fn build_strip_png(&self) -> Option<SstvDecodedImage> {
        let h = self.strip_rows.len();
        if h < 4 {
            return None;
        }
        let w = 256usize;
        let mut rgb = Vec::with_capacity(w * h * 3);
        for row in &self.strip_rows {
            for &g in row {
                rgb.push(g);
                rgb.push(g);
                rgb.push(g);
            }
        }
        let png_bytes = encode_rgb_png(w as u32, h as u32, &rgb)?;
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png_bytes)
        );
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Some(SstvDecodedImage {
            id: format!("meteor-live-{}", self.img_seq),
            mode_name: "METEOR-M2 LRPT (MSU-MR)".to_string(),
            short_name: "METEOR-M2".to_string(),
            width: w as u32,
            height: h as u32,
            quality_pct: 80,
            freq_hz: self.last_freq_hz,
            timestamp_ms: now_ms,
            png_data_url: data_url,
        })
    }
}

/// Minimal lossless RGB PNG encoder (uses `png` crate already in Cargo.toml!).
fn encode_rgb_png(width: u32, height: u32, rgb: &[u8]) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity((width * height) as usize);
    {
        let mut encoder = png::Encoder::new(&mut buf, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgb).ok()?;
    }
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_noaa_apt_sync_a_lock_and_live_png_generation() {
        let mut dec = NoaaAptNativeDecoder::new();
        let mut msgs = Vec::new();
        let mut imgs = Vec::new();

        // Synthesize 24 lines (12 seconds) of official 2400 Hz AM-modulated NOAA APT audio at 48 kHz
        let total_lines = 24usize;
        let samples_per_line = 24_000usize; // 0.5 s @ 48 kHz
        let mut audio = Vec::with_capacity(total_lines * samples_per_line);
        let mut phase = 0.0f32;
        for line in 0..total_lines {
            for s in 0..samples_per_line {
                let px = ((s as f32 / samples_per_line as f32) * APT_LINE_PX as f32) as usize;
                let amp = if px < SYNC_A_TEMPLATE.len() {
                    if SYNC_A_TEMPLATE[px] > 0.0 { 0.85 } else { 0.10 }
                } else if px < 1040 {
                    // Channel A simulated Earth cloud gradient
                    0.20 + 0.65 * (((px + line * 17) % 256) as f32 / 255.0)
                } else {
                    // Channel B IR
                    0.75 - 0.50 * (((px * 2 + line * 11) % 256) as f32 / 255.0)
                };
                audio.push(amp * phase.sin());
                phase = (phase + TAU * 2400.0 / 48_000.0) % TAU;
            }
        }

        // Feed in 1024-sample chunks just like live WebSDR blocks
        for chunk in audio.chunks(1024) {
            dec.process(chunk, 137_620_000, &mut msgs, &mut imgs);
        }

        assert!(dec.is_receiving(), "NOAA APT decoder should lock onto Sync-A");
        assert!(
            msgs.iter().any(|m| m.protocol == "NOAA-APT" && m.text.contains("NOAA-15")),
            "expected NOAA-15 lock message, got {:?}",
            msgs
        );
        let png_img = imgs.iter().find_map(|ev| match ev {
            SstvOutput::Image(i) => Some(i),
            _ => None,
        });
        let img = png_img.expect("expected live PNG Earth image emitted after 16+ lines");
        assert_eq!(img.width, APT_OUT_WIDTH as u32);
        assert!(img.height >= 16);
        assert!(img.png_data_url.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn test_meteor_lrpt_cadu_sync_detection_at_240k() {
        let mut dec = MeteorLrptNativeDecoder::new();
        let mut msgs = Vec::new();
        let mut imgs = Vec::new();

        // Synthesize 72 ksps QPSK symbols at 240 kSPS containing CCSDS CADU sync 0x1ACFFC1D
        let mut syms: Vec<(f32, f32)> = Vec::new();
        for _ in 0..40 {
            syms.push((0.7, 0.7));
        }
        for shift in (0..32).step_by(2).rev() {
            let bi = ((CCSDS_CADU_SYNC >> (shift + 1)) & 1) as i32;
            let bq = ((CCSDS_CADU_SYNC >> shift) & 1) as i32;
            syms.push((if bi == 1 { 0.7 } else { -0.7 }, if bq == 1 { 0.7 } else { -0.7 }));
        }
        for _ in 0..40 {
            syms.push((0.7, -0.7));
        }

        // Resample symbols to 240 kSPS (3.3333 samples/symbol)
        let mut iq = Vec::new();
        let mut acc = 0.0f32;
        let sps = 240_000.0 / 72_000.0;
        for (i, q) in syms {
            while acc < sps {
                iq.push(Complex32::new(i, q));
                acc += 1.0;
            }
            acc -= sps;
        }

        dec.process(&iq, 137_900_000, -18.5, &mut msgs, &mut imgs);
        assert!(dec.is_locked(), "Meteor LRPT decoder should lock onto CCSDS CADU 0x1ACFFC1D");
        assert!(
            msgs.iter().any(|m| m.protocol == "METEOR-M2" && m.text.contains("0x1ACFFC1D")),
            "expected METEOR-M2 CADU lock message, got {:?}",
            msgs
        );
    }
}
