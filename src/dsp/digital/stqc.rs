//! Pure-Rust Polish STQC (DSP-50 / Digitex) Fire Brigade (OSP/PSP) Selective Calling Decoder.
//!
//! Decodes standard Polish STQC tone sequences transmitted on VHF NFM (typically 148–150 MHz):
//! - Tone 0:  980 Hz (covers 980–983 Hz)
//! - Tone 1: 1197 Hz (covers 1197–1210 Hz)
//! - Tone 2: 1446 Hz (covers 1444–1446 Hz)
//! - Tone 3: 1795 Hz (covers 1795–1798 Hz)
//! - Tone 4: 2105 Hz (repeat / separator tone replacing consecutive identical base-4 digits)
//!
//! Supports both:
//! - Full Digitex DSP-50 two-block frames (7-tone address + ~200 ms pause + 8-tone command)
//! - Single-block STQC selective calls (classic 3-tone, 5-tone, 7-tone, or 8..16-tone sequences)

use std::f32::consts::TAU;

use crate::dsp::digital::DigitalMessage;

/// Exact Polish STQC (Digitex DSP-50) tone center frequencies in Hz.
pub const STQC_TONES_HZ: [f32; 5] = [980.0, 1197.0, 1446.0, 1795.0, 2105.0];

const WINDOW_SAMPLES: usize = 960; // 20 ms @ 48 kHz (50 Hz main lobe -> tolerates +/-15 Hz TX drift)
const HOP_SAMPLES: usize = 480; // 10 ms hop (50% overlap for sharp tone transitions)
const MIN_CONFIRM_HOPS: u16 = 3; // >= 30 ms confirms a valid STQC tone (nominal 100 ms)
const BLOCK_GAP_HOPS: u16 = 12; // 120 ms silence closes current tone block (DSP-50 inter-block pause ~200 ms)
const PAIR_WAIT_HOPS: u16 = 55; // 550 ms wait for DSP-50 2nd (command) block before emitting address-only

pub struct StqcDecoder {
    sample_rate: f32,
    coeffs: [f32; 5],
    ring: [f32; WINDOW_SAMPLES],
    ring_idx: usize,
    hop_cnt: usize,

    // Tone debouncer state
    cand_tone: Option<u8>,
    cand_hops: u16,
    active_tone: Option<u8>,
    silence_hops: u16,

    // Block assembly state
    cur_block: Vec<u8>,
    pending_addr: Option<(Vec<u8>, u16)>, // (tones, wait_hops_elapsed)
    last_emit_key: String,
    last_emit_hops_ago: u32,
}

impl StqcDecoder {
    pub fn new(sample_rate: f32) -> Self {
        let mut coeffs = [0.0f32; 5];
        for (i, &f) in STQC_TONES_HZ.iter().enumerate() {
            coeffs[i] = 2.0 * (TAU * f / sample_rate).cos();
        }
        Self {
            sample_rate,
            coeffs,
            ring: [0.0; WINDOW_SAMPLES],
            ring_idx: 0,
            hop_cnt: 0,
            cand_tone: None,
            cand_hops: 0,
            active_tone: None,
            silence_hops: 0,
            cur_block: Vec::with_capacity(20),
            pending_addr: None,
            last_emit_key: String::new(),
            last_emit_hops_ago: 1000,
        }
    }

    pub fn reset(&mut self) {
        self.ring = [0.0; WINDOW_SAMPLES];
        self.ring_idx = 0;
        self.hop_cnt = 0;
        self.cand_tone = None;
        self.cand_hops = 0;
        self.active_tone = None;
        self.silence_hops = 0;
        self.cur_block.clear();
        self.pending_addr = None;
    }

    pub fn process(&mut self, audio_f32: &[f32], out: &mut Vec<DigitalMessage>) {
        for &s in audio_f32 {
            self.ring[self.ring_idx] = s;
            self.ring_idx = (self.ring_idx + 1) % WINDOW_SAMPLES;
            self.hop_cnt += 1;
            if self.hop_cnt >= HOP_SAMPLES {
                self.hop_cnt = 0;
                self.evaluate_window(out);
            }
        }
    }

    fn evaluate_window(&mut self, out: &mut Vec<DigitalMessage>) {
        self.last_emit_hops_ago = self.last_emit_hops_ago.saturating_add(1);

        // Remove mean DC and measure AC energy in the 20 ms window
        let mut mean = 0.0f32;
        for &x in &self.ring {
            mean += x;
        }
        mean /= WINDOW_SAMPLES as f32;

        let mut total_e = 0.0f32;
        let mut s1 = [0.0f32; 5];
        let mut s2 = [0.0f32; 5];

        // Iterate in chronological order starting at self.ring_idx
        for i in 0..WINDOW_SAMPLES {
            let x = self.ring[(self.ring_idx + i) % WINDOW_SAMPLES] - mean;
            total_e += x * x;
            for k in 0..5 {
                let s0 = x + self.coeffs[k] * s1[k] - s2[k];
                s2[k] = s1[k];
                s1[k] = s0;
            }
        }

        let rms = (total_e / WINDOW_SAMPLES as f32).sqrt();
        let mut detected: Option<u8> = None;

        if rms > 0.012 && total_e > 1e-6 {
            let mut best_k = 0usize;
            let mut best_p = 0.0f32;
            let mut second_p = 0.0f32;
            for k in 0..5 {
                let mag_sq = s1[k] * s1[k] + s2[k] * s2[k] - self.coeffs[k] * s1[k] * s2[k];
                // Exact Parseval-normalized single-tone energy fraction
                let tone_e = (2.0 * mag_sq.max(0.0)) / (WINDOW_SAMPLES as f32);
                if tone_e > best_p {
                    second_p = best_p;
                    best_p = tone_e;
                    best_k = k;
                } else if tone_e > second_p {
                    second_p = tone_e;
                }
            }
            let purity = best_p / total_e;
            let dominance = best_p / (second_p + 1e-9);
            // Strict spectral purity rejects human speech and white FM noise
            if purity >= 0.36 && dominance >= 3.2 {
                detected = Some(best_k as u8);
            }
        }

        match detected {
            Some(tone) => {
                self.silence_hops = 0;
                if self.cand_tone == Some(tone) {
                    self.cand_hops = self.cand_hops.saturating_add(1);
                } else {
                    self.cand_tone = Some(tone);
                    self.cand_hops = 1;
                }
                if self.cand_hops >= MIN_CONFIRM_HOPS && self.active_tone != Some(tone) {
                    self.active_tone = Some(tone);
                    if self.cur_block.len() < 24 {
                        self.cur_block.push(tone);
                    }
                }
            }
            None => {
                self.cand_tone = None;
                self.cand_hops = 0;
                self.silence_hops = self.silence_hops.saturating_add(1);
                // Short inter-tone gap (>= 40 ms) releases active_tone so even repeated raw tones can re-trigger
                if self.silence_hops >= 4 {
                    self.active_tone = None;
                }
                // Inter-block pause (>= 120 ms) finalizes current block
                if self.silence_hops >= BLOCK_GAP_HOPS && !self.cur_block.is_empty() {
                    let block = std::mem::take(&mut self.cur_block);
                    self.handle_completed_block(block, out);
                }
            }
        }

        // Check timeout on pending DSP-50 address block waiting for its 2nd (command) block
        if let Some((_, ref mut wait_hops)) = self.pending_addr {
            if self.cur_block.is_empty() {
                *wait_hops = wait_hops.saturating_add(1);
                if *wait_hops >= PAIR_WAIT_HOPS {
                    if let Some((addr_block, _)) = self.pending_addr.take() {
                        self.emit_single_block(&addr_block, out);
                    }
                }
            }
        }
    }

    fn handle_completed_block(&mut self, block: Vec<u8>, out: &mut Vec<DigitalMessage>) {
        if block.len() < 3 {
            return;
        }
        // If we already have a pending 7-tone DSP-50 address block, pair it with this command block!
        if let Some((addr_block, _)) = self.pending_addr.take() {
            if (4..=12).contains(&block.len()) {
                self.emit_dsp50_pair(&addr_block, &block, out);
                return;
            } else {
                self.emit_single_block(&addr_block, out);
            }
        }

        // Standard Digitex DSP-50 address block is 7 tones followed by ~200 ms pause + 8-tone command
        if block.len() == 7 {
            self.pending_addr = Some((block, 0));
            return;
        }

        self.emit_single_block(&block, out);
    }

    fn emit_dsp50_pair(&mut self, addr_tones: &[u8], cmd_tones: &[u8], out: &mut Vec<DigitalMessage>) {
        let addr_q = decode_stqc_quaternary(addr_tones);
        let cmd_q = decode_stqc_quaternary(cmd_tones);
        let addr_dec = quaternary_to_decimal(&addr_q);
        let cmd_dec = quaternary_to_decimal(&cmd_q);
        let cmd_label = describe_stqc_command(&cmd_q, cmd_dec);

        let key = format!("PAIR:{}:{}", addr_q, cmd_q);
        if self.is_duplicate(&key) {
            return;
        }

        let raw_addr = format_tones(addr_tones);
        let raw_cmd = format_tones(cmd_tones);
        let text = format!(
            "STQC DSP-50 (OSP/PSP) • Adres: {} (4-kowy: {}, tony: {}) • Rozkaz: {} [{} / 4-kowy: {}, tony: {}]",
            addr_dec, addr_q, raw_addr, cmd_label, cmd_dec, cmd_q, raw_cmd
        );
        out.push(DigitalMessage::with_meta(
            "STQC",
            Some(format!("STQC #{}", addr_dec)),
            Some(cmd_label.to_string()),
            text,
            None,
        ));
    }

    fn emit_single_block(&mut self, tones: &[u8], out: &mut Vec<DigitalMessage>) {
        if tones.len() < 3 {
            return;
        }
        let q = decode_stqc_quaternary(tones);
        let dec = quaternary_to_decimal(&q);
        let key = format!("BLK:{}:{}", tones.len(), q);
        if self.is_duplicate(&key) {
            return;
        }

        let variant = match tones.len() {
            3 => "STQC 3-ton (OSP/PSP)",
            5 => "STQC 5-ton",
            7 => "STQC DSP-50 (Adres 7-ton)",
            8 => "STQC DSP-50 (Rozkaz 8-ton)",
            _ => "STQC (Sekwencja tonów)",
        };
        let raw = format_tones(tones);
        let text = format!(
            "{} • Kod: {} • Czwórkowy: {} • Tony ({}): {}",
            variant,
            dec,
            q,
            tones.len(),
            raw
        );
        out.push(DigitalMessage::with_meta(
            "STQC",
            Some(format!("STQC #{}", dec)),
            Some(variant.to_string()),
            text,
            None,
        ));
    }

    fn is_duplicate(&mut self, key: &str) -> bool {
        // Ignore exact duplicate within 1.5 s (150 hops @ 10 ms)
        if self.last_emit_key == key && self.last_emit_hops_ago < 150 {
            return true;
        }
        self.last_emit_key = key.to_string();
        self.last_emit_hops_ago = 0;
        false
    }

    #[allow(dead_code)]
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }
}

/// Decodes STQC tones (`0..=4`) into base-4 (quaternary) digits (`'0'..='3'`),
/// replacing repeat tone `4` (2105 Hz) with the previous digit.
pub fn decode_stqc_quaternary(tones: &[u8]) -> String {
    let mut out = String::with_capacity(tones.len());
    let mut prev: u8 = 0;
    for &t in tones {
        let d = if t == 4 { prev } else { t.min(3) };
        prev = d;
        out.push((b'0' + d) as char);
    }
    out
}

/// Encodes base-4 digits (`0..=3`) into STQC tones (`0..=4`), replacing consecutive identical digits with Tone 4.
#[cfg(test)]
fn encode_stqc_quaternary(digits: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(digits.len());
    let mut prev: Option<u8> = None;
    for &d in digits {
        let d = d.min(3);
        if prev == Some(d) {
            out.push(4);
        } else {
            out.push(d);
        }
        prev = Some(d);
    }
    out
}

pub fn quaternary_to_decimal(q: &str) -> u64 {
    u64::from_str_radix(q, 4).unwrap_or(0)
}

fn format_tones(tones: &[u8]) -> String {
    tones
        .iter()
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join("-")
}

fn describe_stqc_command(cmd_q: &str, cmd_dec: u64) -> &'static str {
    // Common Polish DSP-50 command classifications (low-order nibble / standard patterns)
    if cmd_q.ends_with("00") || cmd_dec == 0 {
        "Test / Kontrola cicha"
    } else if cmd_q.ends_with("01") || (cmd_dec & 0x0F) == 1 {
        "Alarm pożarowy (Syrena)"
    } else if cmd_q.ends_with("02") || (cmd_dec & 0x0F) == 2 {
        "Alarm ogólny / Powietrzny"
    } else if cmd_q.ends_with("03") || (cmd_dec & 0x0F) == 3 {
        "Odwołanie alarmu / Reset"
    } else {
        "Wywołanie selektywne / Sterowanie"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_stqc_audio(blocks: &[&[u8]], tone_ms: f32, pause_ms: f32, noise_amp: f32) -> Vec<f32> {
        let sr = 48_000.0f32;
        let mut out = vec![0.0f32; 9600]; // 200 ms lead silence
        let mut seed = 0x57C0_1234u32;
        let mut next_n = || -> f32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (((seed >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0) * noise_amp
        };
        let tone_n = ((tone_ms * 1e-3) * sr).round() as usize;
        let pause_n = ((pause_ms * 1e-3) * sr).round() as usize;

        for (bi, &blk) in blocks.iter().enumerate() {
            if bi > 0 {
                for _ in 0..pause_n {
                    out.push(next_n());
                }
            }
            for &t in blk {
                let f = STQC_TONES_HZ[t as usize];
                let dph = TAU * f / sr;
                let mut ph = 0.0f32;
                for _ in 0..tone_n {
                    out.push(0.45 * ph.sin() + next_n());
                    ph = (ph + dph) % TAU;
                }
            }
        }
        // 800 ms tail silence so block & pair timeouts flush cleanly
        for _ in 0..38_400 {
            out.push(next_n());
        }
        out
    }

    #[test]
    fn test_stqc_dsp50_two_block_and_repeat_tone4_end_to_end() {
        // Address: quaternary 0112310 -> tones [0, 1, 4, 2, 3, 1, 0] (decimal = 1460)
        // Command: quaternary 10223001 -> tones [1, 0, 2, 4, 3, 0, 4, 1] (ends with "01" -> Alarm pożarowy)
        let addr_digits = [0u8, 1, 1, 2, 3, 1, 0];
        let cmd_digits = [1u8, 0, 2, 2, 3, 0, 0, 1];
        let addr_tones = encode_stqc_quaternary(&addr_digits);
        let cmd_tones = encode_stqc_quaternary(&cmd_digits);
        assert_eq!(addr_tones, vec![0, 1, 4, 2, 3, 1, 0]);
        assert_eq!(cmd_tones, vec![1, 0, 2, 4, 3, 0, 4, 1]);

        let audio = synth_stqc_audio(&[&addr_tones, &cmd_tones], 100.0, 200.0, 0.04);
        let mut dec = StqcDecoder::new(48_000.0);
        let mut msgs = Vec::new();
        dec.process(&audio, &mut msgs);

        assert_eq!(msgs.len(), 1, "Expected 1 decoded DSP-50 STQC pair, got {:?}", msgs);
        assert_eq!(msgs[0].protocol, "STQC");
        assert_eq!(msgs[0].source.as_deref(), Some("STQC #1460"));
        assert!(msgs[0].text.contains("0112310"));
        assert!(msgs[0].text.contains("10223001"));
        assert!(msgs[0].text.contains("Alarm pożarowy"));
    }

    #[test]
    fn test_stqc_3tone_osp_and_noise_rejection() {
        // Classic 3-tone STQC call: quaternary 233 -> tones [2, 3, 4] (decimal = 47)
        let tones3 = encode_stqc_quaternary(&[2, 3, 3]);
        assert_eq!(tones3, vec![2, 3, 4]);
        let audio = synth_stqc_audio(&[&tones3], 100.0, 200.0, 0.03);
        let mut dec = StqcDecoder::new(48_000.0);
        let mut msgs = Vec::new();
        dec.process(&audio, &mut msgs);

        assert_eq!(msgs.len(), 1, "Expected 1 decoded 3-tone STQC call");
        assert_eq!(msgs[0].source.as_deref(), Some("STQC #47"));
        assert!(msgs[0].text.contains("STQC 3-ton"));

        // Pure wideband noise must NEVER produce false STQC triggers
        let noise_only = synth_stqc_audio(&[], 100.0, 200.0, 0.35);
        let mut dec_n = StqcDecoder::new(48_000.0);
        let mut msgs_n = Vec::new();
        dec_n.process(&noise_only, &mut msgs_n);
        assert!(msgs_n.is_empty(), "Noise must not trigger false STQC alerts!");
    }
}
