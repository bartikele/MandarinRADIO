//! Sub-Audible Tone Squelch & Live Detector:
//! - **CTCSS** (all 50 standard EIA/TIA tones, 67.0 Hz – 254.1 Hz) via 500 ms Hann-windowed
//!   Goertzel bank (250 ms hop, 2 Hz resolution) with Parseval tonal-purity rejection.
//! - **DCS / CDCSS** (all 104 standard octal codes 023 – 754, Normal `N` & Inverted `I`)
//!   at 134.4 bps using exact TIA/EIA-603 Golay(23,12) codewords (`g(x) = x^11+x^9+x^7+x^6+x^5+x+1`)
//!   with zero-crossing clock recovery and 2-frame lock verification.

use std::sync::LazyLock;

use crate::dsp::{Biquad, DcBlocker};

/// All 50 standard EIA/TIA CTCSS tones (Hz)
pub const CTCSS_TONES: &[f32] = &[
    67.0, 69.3, 71.9, 74.4, 77.0, 79.7, 82.5, 85.4, 88.5, 91.5,
    94.8, 97.4, 100.0, 103.5, 107.2, 110.9, 114.8, 118.8, 123.0, 127.3,
    131.8, 136.5, 141.3, 146.2, 151.4, 156.7, 159.8, 162.2, 165.5, 167.9,
    171.3, 173.8, 177.3, 179.9, 183.5, 186.2, 189.9, 192.8, 196.6, 199.5,
    203.5, 206.5, 210.7, 218.1, 225.7, 229.1, 233.6, 241.8, 250.3, 254.1,
];

/// All 104 standard TIA/EIA-603 DCS (CDCSS / DPL) octal codes (stored as decimal digits of the octal code, e.g. `23` = `023`, `754` = `754`)
pub const DCS_CODES: &[u16] = &[
    23, 25, 26, 31, 32, 36, 43, 47, 51, 53, 54, 65, 71, 72, 73, 74,
    114, 115, 116, 122, 125, 131, 132, 134, 143, 145, 152, 155, 156, 162, 165, 172, 174,
    205, 212, 223, 225, 226, 243, 244, 245, 246, 251, 252, 255, 261, 263, 265, 266, 271, 274,
    306, 311, 315, 325, 331, 332, 343, 346, 351, 356, 364, 365, 371,
    411, 412, 413, 423, 431, 432, 445, 446, 452, 454, 455, 462, 464, 465, 466,
    503, 506, 516, 523, 526, 532, 546, 565,
    606, 612, 624, 627, 631, 632, 654, 662, 664,
    703, 712, 723, 731, 732, 734, 743, 754,
];

const SUB_RATE: f32 = 3_000.0; // 48_000 / 16
const DECIM_FACTOR: usize = 16;
const CTCSS_WIN: usize = 1_500; // 500 ms @ 3 kSPS (2 Hz resolution)
const CTCSS_HOP: usize = 750;   // 250 ms hop (50% overlap)
const DCS_BITRATE: f32 = 134.4;
const DCS_SAMPLES_PER_BIT: f32 = SUB_RATE / DCS_BITRATE; // 22.321428

/// Golay(23,12) generator polynomial: g(x) = x^11 + x^9 + x^7 + x^6 + x^5 + x + 1
const GOLAY_GEN: u32 = 0b1010_1110_0011; // 0xAE3

/// Converts a 3-digit decimal-encoded octal DCS label (e.g. `23` -> `0o023 = 19`, `754` -> `0o754`)
/// into its 9-bit binary octal value.
#[inline]
pub fn dcs_label_to_octal_bits(code_label: u16) -> Option<u16> {
    let d2 = code_label / 100;
    let d1 = (code_label / 10) % 10;
    let d0 = code_label % 10;
    if d2 > 7 || d1 > 7 || d0 > 7 {
        return None;
    }
    Some((d2 << 6) | (d1 << 3) | d0)
}

/// Computes the exact TIA/EIA-603 23-bit DCS transmitted codeword (bit 22 = first bit sent, bit 0 = last bit sent).
///
/// Bit layout transmitted over air (first -> last):
/// - 9 bits: octal DCS code LSB-first
/// - 3 bits: fixed sync signature `0, 0, 1` (i.e. bits 11..9 = `100` in standard MSB-first diagram)
/// - 11 bits: Golay(23,12) parity remainder modulo `g(x) = x^11 + x^9 + x^7 + x^6 + x^5 + x + 1`
pub fn dcs_tx_codeword_23(code_label: u16) -> u32 {
    let oct = dcs_label_to_octal_bits(code_label).unwrap_or(0) as u32;
    // Standard 12-bit info word: bits 11..9 = 100, bits 8..0 = octal code
    let info12 = (0b100u32 << 9) | (oct & 0x1FF);
    // Reverse the 12 bits so bit 0 of info12 is transmitted first (placed at bit 11 of tx12)
    let mut tx12 = 0u32;
    for i in 0..12 {
        if (info12 >> i) & 1 != 0 {
            tx12 |= 1 << (11 - i);
        }
    }
    let mut rem = tx12 << 11;
    for bit in (11..23).rev() {
        if (rem >> bit) & 1 != 0 {
            rem ^= GOLAY_GEN << (bit - 11);
        }
    }
    ((tx12 << 11) | (rem & 0x7FF)) & 0x7F_FFFF
}

#[derive(Debug, Clone, Copy)]
struct DcsTableEntry {
    code: u16,
    inverted: bool,
    tx_word: u32,
}

static DCS_TABLE: LazyLock<Vec<DcsTableEntry>> = LazyLock::new(|| {
    let mut v = Vec::with_capacity(DCS_CODES.len() * 2);
    for &code in DCS_CODES {
        let cw = dcs_tx_codeword_23(code);
        v.push(DcsTableEntry {
            code,
            inverted: false,
            tx_word: cw,
        });
        v.push(DcsTableEntry {
            code,
            inverted: true,
            tx_word: cw ^ 0x7F_FFFF,
        });
    }
    v
});

struct GoertzelTable {
    coeffs: Vec<f32>,
    hann: Vec<f32>,
    hann_sum: f32,
    hann_sq_sum: f32,
}

static GOERTZEL_TABLE: LazyLock<GoertzelTable> = LazyLock::new(|| {
    let coeffs = CTCSS_TONES
        .iter()
        .map(|&f| 2.0 * (std::f32::consts::TAU * f / SUB_RATE).cos())
        .collect();
    let mut hann = Vec::with_capacity(CTCSS_WIN);
    let mut hann_sum = 0.0f32;
    let mut hann_sq_sum = 0.0f32;
    let denom = (CTCSS_WIN - 1) as f32;
    for n in 0..CTCSS_WIN {
        let w = 0.5 * (1.0 - (std::f32::consts::TAU * n as f32 / denom).cos());
        hann.push(w);
        hann_sum += w;
        hann_sq_sum += w * w;
    }
    GoertzelTable {
        coeffs,
        hann,
        hann_sum,
        hann_sq_sum,
    }
});

#[derive(Debug, Clone, PartialEq)]
pub enum ToneSquelchMode {
    Off,
    Ctcss(f32),
    Dcs { code: u16, inverted: bool },
}

impl ToneSquelchMode {
    pub fn from_params(mode: &str, ctcss_hz: f32, dcs_code: u16, dcs_inverted: bool) -> Self {
        match mode.to_ascii_lowercase().as_str() {
            "ctcss" => Self::Ctcss(ctcss_hz),
            "dcs" => Self::Dcs {
                code: dcs_code,
                inverted: dcs_inverted,
            },
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToneDetectState {
    pub ctcss_hz: Option<f32>,
    pub dcs_code: Option<u16>,
    pub dcs_inverted: bool,
    pub dcs_label: Option<String>,
}

impl Default for ToneDetectState {
    fn default() -> Self {
        Self {
            ctcss_hz: None,
            dcs_code: None,
            dcs_inverted: false,
            dcs_label: None,
        }
    }
}

/// Real-time 48 kSPS sub-audible CTCSS + DCS detector & tone-squelch gate.
pub struct ToneDecoder {
    // 48 kSPS -> 3 kSPS anti-alias & decimation
    aa_lpf1: Biquad,
    aa_lpf2: Biquad,
    decim_cnt: usize,

    // CTCSS branch @ 3 kSPS
    ctcss_hpf: Biquad,
    ctcss_ring: Vec<f32>,
    ctcss_pos: usize,
    ctcss_hop_cnt: usize,
    ctcss_filled: usize,
    ctcss_candidate_idx: Option<usize>,
    ctcss_candidate_hits: u8,
    ctcss_active_hz: Option<f32>,
    ctcss_hang_hops: u8,

    // DCS branch @ 3 kSPS
    dcs_lpf: Biquad,
    dcs_dc: DcBlocker,
    dcs_prev_sign: bool,
    dcs_phase: f32,
    dcs_env: f32,
    dcs_sr: u32,
    dcs_bits_seen: u64,
    dcs_last_bit: Vec<u64>,
    dcs_active: Option<(u16, bool)>,
    dcs_active_all: Vec<(u16, bool)>,
    dcs_hang_samples: u32,

    // Change notification tracking
    last_reported: ToneDetectState,
    dirty: bool,
}

impl ToneDecoder {
    pub fn new() -> Self {
        // Force LazyLock initialization eagerly on first Demodulator creation
        let _ = &*DCS_TABLE;
        let _ = &*GOERTZEL_TABLE;
        Self {
            aa_lpf1: Biquad::lowpass(48_000.0, 275.0, 0.707),
            aa_lpf2: Biquad::lowpass(48_000.0, 275.0, 0.707),
            decim_cnt: 0,

            ctcss_hpf: Biquad::highpass(SUB_RATE, 52.0, 0.707),
            ctcss_ring: vec![0.0; CTCSS_WIN],
            ctcss_pos: 0,
            ctcss_hop_cnt: 0,
            ctcss_filled: 0,
            ctcss_candidate_idx: None,
            ctcss_candidate_hits: 0,
            ctcss_active_hz: None,
            ctcss_hang_hops: 0,

            dcs_lpf: Biquad::lowpass(SUB_RATE, 155.0, 0.707),
            dcs_dc: DcBlocker::new(0.996),
            dcs_prev_sign: false,
            dcs_phase: 0.0,
            dcs_env: 0.0,
            dcs_sr: 0,
            dcs_bits_seen: 0,
            dcs_last_bit: vec![0; DCS_TABLE.len()],
            dcs_active: None,
            dcs_active_all: Vec::new(),
            dcs_hang_samples: 0,

            last_reported: ToneDetectState::default(),
            dirty: false,
        }
    }

    pub fn reset(&mut self) {
        self.ctcss_ring.fill(0.0);
        self.ctcss_pos = 0;
        self.ctcss_hop_cnt = 0;
        self.ctcss_filled = 0;
        self.ctcss_candidate_idx = None;
        self.ctcss_candidate_hits = 0;
        self.ctcss_active_hz = None;
        self.ctcss_hang_hops = 0;
        self.dcs_sr = 0;
        self.dcs_bits_seen = 0;
        self.dcs_last_bit.fill(0);
        self.dcs_active = None;
        self.dcs_active_all.clear();
        self.dcs_hang_samples = 0;
        self.update_dirty();
    }

    /// Feeds one raw flat 48 kSPS NFM discriminator sample (pre-HPF).
    #[inline]
    pub fn process_sample_48k(&mut self, raw_discrim: f32) {
        let lp = self.aa_lpf2.process(self.aa_lpf1.process(raw_discrim));
        self.decim_cnt += 1;
        if self.decim_cnt >= DECIM_FACTOR {
            self.decim_cnt = 0;
            self.process_sub_3k(lp);
        }
    }

    fn process_sub_3k(&mut self, x: f32) {
        // ---- 1. CTCSS Goertzel branch ----
        let c_in = self.ctcss_hpf.process(x);
        self.ctcss_ring[self.ctcss_pos] = c_in;
        self.ctcss_pos = (self.ctcss_pos + 1) % CTCSS_WIN;
        if self.ctcss_filled < CTCSS_WIN {
            self.ctcss_filled += 1;
        }
        self.ctcss_hop_cnt += 1;
        if self.ctcss_hop_cnt >= CTCSS_HOP && self.ctcss_filled >= CTCSS_WIN {
            self.ctcss_hop_cnt = 0;
            self.run_ctcss_bank();
        }

        // ---- 2. DCS 134.4 bps Golay(23,12) branch ----
        let d_in = self.dcs_dc.process(self.dcs_lpf.process(x));
        self.dcs_env = self.dcs_env * 0.995 + d_in.abs() * 0.005;

        if self.dcs_hang_samples > 0 {
            self.dcs_hang_samples -= 1;
            if self.dcs_hang_samples == 0 {
                self.dcs_active = None;
                self.dcs_active_all.clear();
                self.update_dirty();
            }
        }

        let sign = d_in >= 0.0;
        if sign != self.dcs_prev_sign {
            self.dcs_prev_sign = sign;
            // Gentle early/late phase nudge so sampling stays centered in each 134.4 bps bit
            let err = self.dcs_phase - DCS_SAMPLES_PER_BIT * 0.5;
            self.dcs_phase -= err * 0.28;
        }

        self.dcs_phase += 1.0;
        if self.dcs_phase >= DCS_SAMPLES_PER_BIT {
            self.dcs_phase -= DCS_SAMPLES_PER_BIT;
            if self.dcs_env > 0.006 {
                let bit = if d_in >= 0.0 { 1u32 } else { 0u32 };
                self.dcs_sr = ((self.dcs_sr << 1) | bit) & 0x7F_FFFF;
                self.dcs_bits_seen += 1;
                if self.dcs_bits_seen >= 23 {
                    self.match_dcs_shift_register();
                }
            }
        }
    }

    fn run_ctcss_bank(&mut self) {
        let tbl = &*GOERTZEL_TABLE;
        // Build contiguous Hann-windowed buffer and measure total sub-audible energy
        let mut win = [0.0f32; CTCSS_WIN];
        let mut energy = 0.0f32;
        let start = self.ctcss_pos; // oldest sample
        for i in 0..CTCSS_WIN {
            let idx = (start + i) % CTCSS_WIN;
            let s = self.ctcss_ring[idx] * tbl.hann[i];
            win[i] = s;
            energy += s * s;
        }

        let rms = (energy / tbl.hann_sq_sum).sqrt();
        if rms < 0.007 || self.dcs_active.is_some() {
            if self.ctcss_hang_hops > 0 {
                self.ctcss_hang_hops -= 1;
                if self.ctcss_hang_hops == 0 {
                    self.ctcss_active_hz = None;
                    self.ctcss_candidate_idx = None;
                    self.ctcss_candidate_hits = 0;
                    self.update_dirty();
                }
            }
            return;
        }

        let mut best_idx = 0usize;
        let mut best_pwr = 0.0f32;
        for (ti, &coeff) in tbl.coeffs.iter().enumerate() {
            let mut s1 = 0.0f32;
            let mut s2 = 0.0f32;
            for &sample in &win {
                let s0 = sample + coeff * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let pwr = s1 * s1 + s2 * s2 - coeff * s1 * s2;
            if pwr > best_pwr {
                best_pwr = pwr;
                best_idx = ti;
            }
        }

        // Parseval normalized tonal purity (pure sine -> ~1.0, wideband noise/DCS -> <0.2)
        let purity = (2.0 * best_pwr * tbl.hann_sq_sum)
            / (energy * tbl.hann_sum * tbl.hann_sum + 1e-12);

        if purity > 0.42 {
            if self.ctcss_candidate_idx == Some(best_idx) {
                self.ctcss_candidate_hits = self.ctcss_candidate_hits.saturating_add(1);
            } else {
                self.ctcss_candidate_idx = Some(best_idx);
                self.ctcss_candidate_hits = 1;
            }
            // Fast lock on very pure tone (1 frame) or 2 consecutive hops for noisy signals
            if self.ctcss_candidate_hits >= 2 || purity > 0.72 {
                self.ctcss_active_hz = Some(CTCSS_TONES[best_idx]);
                self.ctcss_hang_hops = 3; // ~750 ms holdover
                self.update_dirty();
            }
        } else if self.ctcss_hang_hops > 0 {
            self.ctcss_hang_hops -= 1;
            if self.ctcss_hang_hops == 0 {
                self.ctcss_active_hz = None;
                self.ctcss_candidate_idx = None;
                self.ctcss_candidate_hits = 0;
                self.update_dirty();
            }
        }
    }

    fn match_dcs_shift_register(&mut self) {
        let sr = self.dcs_sr;
        let now_bit = self.dcs_bits_seen;
        let table = &*DCS_TABLE;
        let mut best: Option<(usize, u16, bool, u32)> = None;
        for (idx, entry) in table.iter().enumerate() {
            let dist = (sr ^ entry.tx_word).count_ones();
            if dist <= 1 {
                if best.map_or(true, |b| dist < b.3) {
                    best = Some((idx, entry.code, entry.inverted, dist));
                    if dist == 0 {
                        break;
                    }
                }
            }
        }

        if let Some((idx, code, inverted, _dist)) = best {
            let prev_bit = self.dcs_last_bit[idx];
            self.dcs_last_bit[idx] = now_bit;
            if prev_bit > 0 {
                let delta = now_bit.saturating_sub(prev_bit);
                // Require 2 consecutive matching words spaced by 23 bits (or 46 bits if 1 word lost)
                if delta == 23 || delta == 46 {
                    if !self.dcs_active_all.contains(&(code, inverted)) {
                        if self.dcs_active_all.len() >= 4 {
                            self.dcs_active_all.clear();
                        }
                        self.dcs_active_all.push((code, inverted));
                    }
                    // Prefer Normal ('N') label when a cyclic-equivalent Inverted ('I') code also matches
                    let preferred = self
                        .dcs_active_all
                        .iter()
                        .copied()
                        .find(|&(_, inv)| !inv)
                        .unwrap_or((code, inverted));
                    self.dcs_active = Some(preferred);
                    self.ctcss_active_hz = None;
                    self.dcs_hang_samples = (SUB_RATE * 0.75) as u32; // 750 ms holdover
                    self.update_dirty();
                }
            }
        }
    }

    pub fn current_state(&self) -> ToneDetectState {
        let (dcs_code, dcs_inverted, dcs_label) = match self.dcs_active {
            Some((code, inv)) => (
                Some(code),
                inv,
                Some(format!("{:03}{}", code, if inv { "I" } else { "N" })),
            ),
            None => (None, false, None),
        };
        ToneDetectState {
            ctcss_hz: self.ctcss_active_hz,
            dcs_code,
            dcs_inverted,
            dcs_label,
        }
    }

    /// Returns true if audio squelch should open for the requested tone squelch mode.
    pub fn matches_squelch(&self, filter: &ToneSquelchMode) -> bool {
        match *filter {
            ToneSquelchMode::Off => true,
            ToneSquelchMode::Ctcss(target_hz) => self
                .ctcss_active_hz
                .map_or(false, |det| (det - target_hz).abs() < 0.25),
            ToneSquelchMode::Dcs { code, inverted } => self
                .dcs_active_all
                .iter()
                .any(|&(c, inv)| c == code && inv == inverted),
        }
    }

    fn update_dirty(&mut self) {
        let cur = self.current_state();
        if cur != self.last_reported {
            self.last_reported = cur;
            self.dirty = true;
        }
    }

    /// Returns `Some(state)` whenever detected CTCSS or DCS changes.
    pub fn take_update(&mut self) -> Option<ToneDetectState> {
        if self.dirty {
            self.dirty = false;
            Some(self.last_reported.clone())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dcs_023_matches_tia603_vector() {
        let tx = dcs_tx_codeword_23(23);
        // Official TIA-603 DCS 023 (bits 22..0 MSB-first): 11101100011_100_000010011
        // Reversed (transmitted LSB-first): 110010000001_11000110111
        assert_eq!(tx, 0b110010000001_11000110111);
    }

    #[test]
    fn test_ctcss_detect_with_voice_interference() {
        let mut dec = ToneDecoder::new();
        let fs = 48_000.0f32;
        let tone_hz = 88.5f32;
        // Feed 1.2 seconds of 88.5 Hz CTCSS (15% deviation) + strong 1000 Hz speech tone (60% deviation)
        for n in 0..(48_000 * 6 / 5) {
            let t = n as f32 / fs;
            let sample = 0.15 * (std::f32::consts::TAU * tone_hz * t).sin()
                + 0.60 * (std::f32::consts::TAU * 1000.0 * t).sin();
            dec.process_sample_48k(sample);
        }
        let st = dec.current_state();
        assert_eq!(st.ctcss_hz, Some(88.5));
        assert!(dec.matches_squelch(&ToneSquelchMode::Ctcss(88.5)));
        assert!(!dec.matches_squelch(&ToneSquelchMode::Ctcss(100.0)));
    }

    #[test]
    fn test_dcs_detect_normal_and_inverted() {
        let fs = 48_000.0f32;
        for &(code, inv, expected_label) in &[(23u16, false, "023N"), (71u16, true, "071I")] {
            let mut dec = ToneDecoder::new();
            let cw = dcs_tx_codeword_23(code) ^ if inv { 0x7F_FFFF } else { 0 };
            let samples_per_bit = fs / DCS_BITRATE;
            // Feed 6 repetitions of the 23-bit codeword (~1.03s) + strong 1200 Hz voice signal
            for n in 0..(48_000 * 11 / 10) {
                let bit_idx = ((n as f32 / samples_per_bit).floor() as usize) % 23;
                let bit = (cw >> (22 - bit_idx)) & 1;
                let dcs_val = if bit == 1 { 0.16f32 } else { -0.16f32 };
                let voice = 0.55 * (std::f32::consts::TAU * 1200.0 * n as f32 / fs).sin();
                dec.process_sample_48k(dcs_val + voice);
            }
            let st = dec.current_state();
            assert!(st.dcs_label.is_some(), "expected DCS detection for {}", expected_label);
            if !inv {
                assert_eq!(st.dcs_label.as_deref(), Some(expected_label));
            }
            assert!(dec.matches_squelch(&ToneSquelchMode::Dcs {
                code,
                inverted: inv
            }));
            assert!(!dec.matches_squelch(&ToneSquelchMode::Dcs {
                code,
                inverted: !inv
            }));
        }
    }
}
