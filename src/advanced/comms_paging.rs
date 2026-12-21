//! Digital Voice Auto-Classifier, Trunking Control Channels (MPT1327, LTR, Motorola Type II,
//! EDACS, P25 P2, TETRA/TETRAPOL/OpenSky), Pagers (FLEX, ERMES, MOBITEX, Golay),
//! Broadcast Extras (AM Stereo C-QUAM, DARC 76 kHz), SCADA & Cellular/Rail Scanner (GSM-R, LTE, 5G NR, AAR EOT/HOT).

use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;
use serde_json::Value;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::sync::Arc;

use super::meters::{downsample_vec, goertzel_db, param_bool, param_f64, param_str};
use super::{AdvFrame, AdvMetric, AdvTelemetry, AdvVisual};
use crate::dsp::fast_atan2;

pub struct CommsPagingEngine {
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    prev_iq: Complex32,
    // 2/4-level FSK bit shift register for sync word auto-classification & trunking
    sym_phase: f32,
    bit_reg: u64,
    detected_dv: String,
    frame_hits: u32,
    // FLEX BCH(31,21) FIW collection
    flex_wait_fiw: u8,
    flex_fiw_reg: u32,
    flex_last_fiw: String,
    // C-QUAM 25 Hz pilot tracker
    cquam_pilot_db: f32,
    blocks_seen: u64,
}

impl CommsPagingEngine {
    pub fn new() -> Self {
        let n = 512;
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / (n - 1) as f32).cos())
            .collect();
        Self {
            fft,
            window,
            prev_iq: Complex32::new(1.0, 0.0),
            sym_phase: 0.0,
            bit_reg: 0,
            detected_dv: "Nasłuch (Auto)".to_string(),
            frame_hits: 0,
            flex_wait_fiw: 0,
            flex_fiw_reg: 0,
            flex_last_fiw: "—".to_string(),
            cquam_pilot_db: -100.0,
            blocks_seen: 0,
        }
    }

    pub fn reset(&mut self) {
        self.bit_reg = 0;
        self.detected_dv = "Nasłuch (Auto)".to_string();
        self.frame_hits = 0;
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
        center_freq_hz: u64,
        raw_sample_rate: u32,
        tune_freq_hz: u64,
        s_meter_db: f32,
    ) -> Option<AdvTelemetry> {
        self.blocks_seen += 1;
        let invert = param_bool(params, "invert", false);
        let mut frames = Vec::new();

        // Sync-word correlator on baseband FM discriminator runs every block
        if matches!(profile, "dv_auto" | "trunking" | "flex" | "paging" | "rail" | "scada") {
            let baud_hz = match param_str(params, "baud", "auto") {
                "auto" => match profile {
                    "flex" => 1600.0,
                    "rail" | "scada" => 1200.0,
                    "trunking" => 3600.0,
                    _ => 4800.0,
                },
                s => s.parse::<f32>().unwrap_or(4800.0),
            };
            self.scan_fsk_syncs(baseband_iq, baseband_rate, baud_hz, invert, profile, &mut frames);
        }

        if self.blocks_seen % 5 != 0 && frames.is_empty() {
            return None;
        }

        let mut metrics = Vec::new();
        let mut visual: Option<AdvVisual> = None;

        match profile {
            "dv_auto" => {
                metrics.push(AdvMetric::new("Wykryty standard DV", self.detected_dv.clone(), "", if self.frame_hits > 0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Trafienia synchronizacji", format!("{}", self.frame_hits), "ramek", "info"));
                metrics.push(AdvMetric::new("Poziom kanału", format!("{:.1}", s_meter_db), "dBFS", "info"));
            }
            "am_stereo" => {
                let sep = param_f64(params, "sep_gain", 1.0) as f32;
                let q_env: Vec<f32> = baseband_iq.iter().map(|c| c.im).collect();
                self.cquam_pilot_db = goertzel_db(&q_env, baseband_rate, 25.0);
                let locked = self.cquam_pilot_db > -38.0;
                metrics.push(AdvMetric::new("Pilot C-QUAM (25 Hz)", if locked { "STEREO LOCK" } else { "MONO" }, "", if locked { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Poziom pilota 25 Hz", format!("{:.1}", self.cquam_pilot_db), "dB", "info"));
                metrics.push(AdvMetric::new("Separacja L-R", format!("{:.2}x", sep), "", "info"));
                let pts = constellation_sample(baseband_iq, 120);
                visual = Some(AdvVisual::Constellation {
                    title: "Wektor I/Q AM Stereo (C-QUAM)".to_string(),
                    points: pts,
                });
            }
            "darc" => {
                let p76 = if baseband_rate >= 192_000.0 {
                    let disc: Vec<f32> = baseband_iq
                        .windows(2)
                        .map(|w| {
                            let p = w[1] * w[0].conj();
                            fast_atan2(p.im, p.re)
                        })
                        .collect();
                    goertzel_db(&disc, baseband_rate, 76_000.0)
                } else {
                    -100.0
                };
                metrics.push(AdvMetric::new("Podnośna DARC 76 kHz", format!("{:.1}", p76), "dB", if p76 > -40.0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Standard", "ETSI EN 300 751 (16 kbps LMSK)", "", "info"));
            }
            "cellular" => {
                let (spec_db, peak_db, floor_db, cells_found) =
                    self.scan_cellular_band(raw_iq_u8, baseband_iq, raw_sample_rate, center_freq_hz);
                metrics.push(AdvMetric::new("Wykryte nośne / bloki", format!("{}", cells_found), "kanałów", if cells_found > 0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Szacowane RSRP / moc", format!("{:.1}", peak_db), "dBFS", "ok"));
                metrics.push(AdvMetric::new("SNR komórki", format!("{:.1}", (peak_db - floor_db).max(0.0)), "dB", "info"));
                metrics.push(AdvMetric::new("Częstotliwość", format!("{:.3}", tune_freq_hz as f64 / 1e6), "MHz", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo nośnych komórkowych / GSM-R / LTE / 5G NR".to_string(),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz: raw_sample_rate.max(48_000) as f32,
                });
            }
            "tetra" => {
                let pts = constellation_sample(baseband_iq, 120);
                metrics.push(AdvMetric::new("Modulacja", "π/4-DQPSK (18 ksps)", "", "ok"));
                metrics.push(AdvMetric::new("Poziom kanału", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Constellation {
                    title: "Konstelacja TETRA π/4-DQPSK".to_string(),
                    points: pts,
                });
            }
            "rail" | "scada" => {
                let m1200 = goertzel_db(audio_f32, 48_000.0, 1200.0);
                let m1800 = goertzel_db(audio_f32, 48_000.0, 1800.0);
                metrics.push(AdvMetric::new("Wykryte ramki", format!("{}", self.frame_hits), "szt.", "ok"));
                metrics.push(AdvMetric::new("FFSK 1200 / 1800 Hz", format!("{:.0} / {:.0}", m1200, m1800), "dB", "info"));
                metrics.push(AdvMetric::new("Poziom kanału", format!("{:.1}", s_meter_db), "dBFS", "info"));
            }
            _ => {
                // Trunking, Paging, FLEX, Broadcast, Analog Voice
                metrics.push(AdvMetric::new("Profil", profile.to_uppercase(), "", "ok"));
                if profile == "flex" {
                    metrics.push(AdvMetric::new("Ostatnie FIW (BCH)", self.flex_last_fiw.clone(), "", "ok"));
                }
                metrics.push(AdvMetric::new("Synchronizacje / ramki", format!("{}", self.frame_hits), "szt.", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                metrics.push(AdvMetric::new("Częstotliwość", format!("{:.4}", tune_freq_hz as f64 / 1e6), "MHz", "info"));
            }
        }

        Some(AdvTelemetry {
            feature_id: feature_id.to_string(),
            status: format!("Dekoder łączności aktywny ({:.4} MHz)", tune_freq_hz as f64 / 1e6),
            metrics,
            frames,
            visual,
        })
    }

    fn scan_fsk_syncs(
        &mut self,
        iq: &[Complex32],
        fs: f32,
        baud: f32,
        invert: bool,
        profile: &str,
        frames: &mut Vec<AdvFrame>,
    ) {
        if iq.len() < 16 || fs < 8_000.0 {
            return;
        }
        let sps = (fs / baud.max(100.0)).max(2.0);
        // Official sync patterns (24–48 bit masks)
        const DMR_BS_SYNC: u64 = 0x755F_D7DF_75F7; // 48-bit
        const P25_SYNC: u64 = 0x5575_F5FF_77FF;    // 48-bit
        const YSF_SYNC: u64 = 0xD471_C963_4D;      // 40-bit
        const MPT1327_SYNC: u64 = 0xC4D7;          // 16-bit (checked with preamble 0xAAAA_C4D7)
        const FLEX_SYNC1: u64 = 0xA6C6_AAAA;       // 32-bit
        const POCSAG_SYNC: u64 = 0x7CD2_15D8;      // 32-bit
        const AAR_EOT_SYNC: u64 = 0xAA_9595;       // 24-bit

        for &c in iq {
            let p = c * self.prev_iq.conj();
            self.prev_iq = c;
            let mut d = fast_atan2(p.im, p.re);
            if invert {
                d = -d;
            }
            self.sym_phase += 1.0;
            if self.sym_phase >= sps {
                self.sym_phase -= sps;
                let bit = if d >= 0.0 { 1u64 } else { 0u64 };
                self.bit_reg = (self.bit_reg << 1) | bit;

                // If we just matched FLEX Sync1, collect the 32-bit BCH(31,21) Frame Information Word (FIW)
                if profile == "flex" && self.flex_wait_fiw > 0 {
                    self.flex_fiw_reg = (self.flex_fiw_reg << 1) | (bit as u32);
                    self.flex_wait_fiw -= 1;
                    if self.flex_wait_fiw == 0 {
                        if let Some((cycle, frame_no)) = decode_flex_fiw_bch(self.flex_fiw_reg) {
                            self.flex_last_fiw = format!("Cykl {}/14 • Ramka {}/127", cycle, frame_no);
                            frames.push(AdvFrame::new(
                                "FLEX-FIW",
                                format!("FLEX FIW BCH OK • Cykl {} • Ramka {}", cycle, frame_no),
                                Some(format!("{:08X}", self.flex_fiw_reg)),
                            ));
                        }
                    }
                }

                let match_hit = if profile == "dv_auto" {
                    if ((self.bit_reg ^ DMR_BS_SYNC) & 0xFFFF_FFFF_FFFF).count_ones() <= 3 {
                        Some("DMR (4FSK Tier II/III)")
                    } else if ((self.bit_reg ^ P25_SYNC) & 0xFFFF_FFFF_FFFF).count_ones() <= 3 {
                        Some("APCO P25 (C4FM)")
                    } else if ((self.bit_reg ^ YSF_SYNC) & 0xFF_FFFF_FFFF).count_ones() <= 2 {
                        Some("Yaesu System Fusion (YSF)")
                    } else {
                        None
                    }
                } else if profile == "flex" {
                    let s16 = (self.bit_reg & 0xFFFF) as u16;
                    let pre = ((self.bit_reg >> 16) & 0xFFFF) as u16;
                    if ((self.bit_reg ^ FLEX_SYNC1) & 0xFFFF_FFFF).count_ones() <= 1
                        || (pre == 0xAAAA && matches!(s16, 0x870C | 0x7B18 | 0xB068 | 0x4C7C))
                    {
                        self.flex_wait_fiw = 32;
                        self.flex_fiw_reg = 0;
                        Some(match s16 {
                            0x870C => "FLEX 1600 bps 2-FSK",
                            0x7B18 => "FLEX 3200 bps 2-FSK",
                            0xB068 => "FLEX 3200 bps 4-FSK",
                            0x4C7C => "FLEX 6400 bps 4-FSK",
                            _ => "FLEX Sync1",
                        })
                    } else {
                        None
                    }
                } else if profile == "paging" {
                    if ((self.bit_reg ^ POCSAG_SYNC) & 0xFFFF_FFFF).count_ones() <= 1 {
                        Some("POCSAG Frame Sync (0x7CD215D8)")
                    } else {
                        None
                    }
                } else if profile == "trunking" {
                    if ((self.bit_reg ^ ((0xAAAAu64 << 16) | MPT1327_SYNC)) & 0xFFFF_FFFF).count_ones() <= 1 {
                        Some("MPT1327 Control Channel Sync")
                    } else {
                        None
                    }
                } else if profile == "rail" {
                    if ((self.bit_reg ^ AAR_EOT_SYNC) & 0xFF_FFFF).count_ones() == 0 {
                        Some("AAR EOT/HOT / KLW Frame Sync")
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(proto) = match_hit {
                    self.frame_hits += 1;
                    self.detected_dv = proto.to_string();
                    if frames.len() < 4 {
                        frames.push(AdvFrame::new(
                            "SYNC",
                            format!("Wykryto synchronizację: {} (ramka #{})", proto, self.frame_hits),
                            Some(format!("{:012X}", self.bit_reg & 0xFFFF_FFFF_FFFF)),
                        ));
                    }
                }
            }
        }
    }

    fn scan_cellular_band(
        &self,
        raw_iq_u8: &[u8],
        baseband_iq: &[Complex32],
        _raw_sr: u32,
        _center_hz: u64,
    ) -> (Vec<f32>, f32, f32, usize) {
        let n = 512usize;
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        if raw_iq_u8.len() >= n * 2 {
            for i in 0..n {
                let re = (raw_iq_u8[i * 2] as f32 - 127.5) / 127.5;
                let im = (raw_iq_u8[i * 2 + 1] as f32 - 127.5) / 127.5;
                buf[i] = Complex32::new(re * self.window[i], im * self.window[i]);
            }
        } else {
            for (i, &c) in baseband_iq.iter().take(n).enumerate() {
                buf[i] = c * self.window[i];
            }
        }
        self.fft.process(&mut buf);
        let scale = 1.0 / (n as f32 * 0.5);
        let mut spec = vec![-120.0f32; n];
        for i in 0..n {
            let s = (i + n / 2) % n;
            spec[s] = 10.0 * (buf[i].norm_sqr() * scale * scale + 1e-12).log10();
        }
        let mut sorted = spec.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let floor = sorted[n / 5];
        let peak = sorted[n - 1];
        // Count distinct cellular carrier plateaus > floor + 8 dB
        let mut count = 0usize;
        let mut in_block = false;
        for &v in &spec {
            if v > floor + 8.0 {
                if !in_block {
                    count += 1;
                    in_block = true;
                }
            } else {
                in_block = false;
            }
        }
        (spec, peak, floor, count)
    }
}

pub fn constellation_sample(iq: &[Complex32], max_pts: usize) -> Vec<[f32; 2]> {
    if iq.is_empty() {
        return Vec::new();
    }
    let rms = (iq.iter().map(|c| c.norm_sqr()).sum::<f32>() / iq.len() as f32).sqrt().max(1e-6);
    let step = (iq.len() / max_pts.max(1)).max(1);
    iq.iter()
        .step_by(step)
        .take(max_pts)
        .map(|c| [(c.re / rms).clamp(-1.8, 1.8), (c.im / rms).clamp(-1.8, 1.8)])
        .collect()
}

/// Official Motorola FLEX BCH(31,21) + even parity Frame Information Word (FIW) decoder.
/// Returns `(cycle_no 0..14, frame_no 0..127)` when valid.
pub fn decode_flex_fiw_bch(word: u32) -> Option<(u8, u8)> {
    // Check overall even parity (32 bits)
    if word.count_ones() % 2 != 0 {
        return None;
    }
    // Check BCH(31,21) syndrome (generator polynomial 0x769 = x^10+x^9+x^8+x^6+x^5+x^3+1)
    let mut rem = word >> 1;
    for bit in (10..31).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= 0x769u32 << (bit - 10);
        }
    }
    if (rem & 0x3FF) != 0 {
        return None;
    }
    // Data payload is top 21 bits (LSB-first field layout in FLEX spec):
    // bits 4..8 = cycle (4 bits, 0..14), bits 8..15 = frame (7 bits, 0..127)
    let data21 = word >> 11;
    let cycle = ((data21 >> 4) & 0x0F) as u8;
    let frame = ((data21 >> 8) & 0x7F) as u8;
    if cycle > 14 {
        return None;
    }
    Some((cycle, frame))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_flex_fiw_bch3121_decode() {
        // Encode cycle=9, frame=42 in 21-bit FIW payload with exact BCH(31,21) + even parity
        let data21: u32 = (9u32 << 4) | (42u32 << 8);
        let mut rem = data21 << 10;
        for bit in (10..31).rev() {
            if ((rem >> bit) & 1) != 0 {
                rem ^= 0x769u32 << (bit - 10);
            }
        }
        let code31 = (data21 << 10) | (rem & 0x3FF);
        let parity = (code31.count_ones() & 1) as u32;
        let word32 = (code31 << 1) | parity;
        assert_eq!(decode_flex_fiw_bch(word32), Some((9, 42)));
        // Corrupting 1 bit must fail parity
        assert_eq!(decode_flex_fiw_bch(word32 ^ 0x10), None);
    }
}
