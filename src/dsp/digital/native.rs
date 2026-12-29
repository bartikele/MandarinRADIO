//! 100% Pure-Rust Native Digital Decoders (zero external binaries required):
//! - CW (Adaptive WPM Morse code decoder)
//! - RDS (57 kHz BPSK Radio Data System PI/PS/RT decoder on WFM)
//! - RTTY (45.45 baud 170 Hz shift ITA2 Baudot decoder)
//! - PSK31 (31.25 baud BPSK Varicode decoder)
//! - POCSAG (512/1200/2400 baud 2-FSK pager decoder with sync + ASCII/Numeric)
//! - APRS / AX.25 (1200 baud Bell 202 AFSK + NRZI + HDLC + CRC-16 + AX.25 parser)
//! - M17 (4800 sym/s 4FSK sync word & LSF/base-40 callsign decoder)
//! - TETRA (pi/4-DQPSK burst/carrier analyzer)
//! - ADS-B (1090 MHz Mode-S DF17 preamble & ICAO/callsign decoder)

use rustfft::num_complex::Complex32;
use std::f32::consts::TAU;

use crate::dsp::digital::DigitalMessage;
use crate::dsp::Biquad;

// ============================================================================
// 1. CW / MORSE DECODER
// ============================================================================

pub struct CwDecoder {
    sample_rate: f32,
    tone_hz: f32,
    phase: f32,
    env_i: f32,
    env_q: f32,
    noise_floor: f32,
    peak_env: f32,
    key_down: bool,
    state_samples: u32,
    dot_samples: f32,
    cur_symbol: String,
    line_buf: String,
}

impl CwDecoder {
    pub fn new(sample_rate: f32, tone_hz: f32) -> Self {
        Self {
            sample_rate,
            tone_hz,
            phase: 0.0,
            env_i: 0.0,
            env_q: 0.0,
            noise_floor: 0.01,
            peak_env: 0.08,
            key_down: false,
            state_samples: 0,
            dot_samples: sample_rate * 0.065, // ~18 WPM initial guess
            cur_symbol: String::new(),
            line_buf: String::new(),
        }
    }

    pub fn process(&mut self, audio: &[f32], out: &mut Vec<DigitalMessage>) {
        let step = TAU * self.tone_hz / self.sample_rate;
        let alpha = 0.015f32;

        for &s in audio {
            let (si, co) = self.phase.sin_cos();
            self.phase = (self.phase + step) % TAU;
            self.env_i += alpha * (s * co - self.env_i);
            self.env_q += alpha * (s * si - self.env_q);
            let mag = (self.env_i * self.env_i + self.env_q * self.env_q).sqrt();

            // Track adaptive threshold
            if mag > self.peak_env {
                self.peak_env = self.peak_env * 0.98 + mag * 0.02;
            } else {
                self.peak_env = (self.peak_env * 0.99992).max(0.03);
            }
            if mag < self.noise_floor {
                self.noise_floor = self.noise_floor * 0.95 + mag * 0.05;
            } else {
                self.noise_floor = self.noise_floor * 0.9998 + mag * 0.0002;
            }

            let thresh = self.noise_floor + (self.peak_env - self.noise_floor) * 0.42;
            let now_down = mag > thresh && self.peak_env > self.noise_floor * 2.0;

            self.state_samples += 1;

            if now_down != self.key_down {
                let dur = self.state_samples as f32;
                let min_glitch = self.sample_rate * 0.018;
                if dur > min_glitch {
                    if self.key_down {
                        // Tone ended -> classify dot vs dash
                        if dur < self.dot_samples * 2.0 {
                            self.cur_symbol.push('.');
                            self.dot_samples = (self.dot_samples * 0.85 + dur * 0.15)
                                .clamp(self.sample_rate * 0.03, self.sample_rate * 0.18);
                        } else {
                            self.cur_symbol.push('-');
                            let est_dot = dur / 3.0;
                            self.dot_samples = (self.dot_samples * 0.90 + est_dot * 0.10)
                                .clamp(self.sample_rate * 0.03, self.sample_rate * 0.18);
                        }
                    } else {
                        // Silence ended -> check char or word gap
                        if dur > self.dot_samples * 2.2 && !self.cur_symbol.is_empty() {
                            if let Some(ch) = decode_morse(&self.cur_symbol) {
                                self.line_buf.push(ch);
                            }
                            self.cur_symbol.clear();
                        }
                        if dur > self.dot_samples * 5.5 && !self.line_buf.ends_with(' ') && !self.line_buf.is_empty() {
                            self.line_buf.push(' ');
                        }
                    }
                    self.key_down = now_down;
                    self.state_samples = 0;
                }
            } else if !self.key_down && !self.cur_symbol.is_empty() {
                // Flush trailing letter on pause
                if self.state_samples as f32 > self.dot_samples * 2.6 {
                    if let Some(ch) = decode_morse(&self.cur_symbol) {
                        self.line_buf.push(ch);
                    }
                    self.cur_symbol.clear();
                }
            }

            if self.line_buf.len() >= 16
                || (!self.key_down
                    && !self.line_buf.is_empty()
                    && self.state_samples as f32 > self.dot_samples * 10.0)
            {
                let text = self.line_buf.trim().to_string();
                self.line_buf.clear();
                if !text.is_empty() {
                    let wpm = (1.2 / (self.dot_samples / self.sample_rate)).round();
                    out.push(DigitalMessage::with_meta(
                        "CW",
                        Some(format!("{} WPM", wpm)),
                        None,
                        text,
                        None,
                    ));
                }
            }
        }
    }
}

fn decode_morse(code: &str) -> Option<char> {
    Some(match code {
        ".-" => 'A', "-..." => 'B', "-.-." => 'C', "-.." => 'D', "." => 'E',
        "..-." => 'F', "--." => 'G', "...." => 'H', ".." => 'I', ".---" => 'J',
        "-.-" => 'K', ".-.." => 'L', "--" => 'M', "-." => 'N', "---" => 'O',
        ".--." => 'P', "--.-" => 'Q', ".-." => 'R', "..." => 'S', "-" => 'T',
        "..-" => 'U', "...-" => 'V', ".--" => 'W', "-..-" => 'X', "-.--" => 'Y',
        "--.." => 'Z', "-----" => '0', ".----" => '1', "..---" => '2', "...--" => '3',
        "....-" => '4', "....." => '5', "-...." => '6', "--..." => '7', "---.." => '8',
        "----." => '9', "-..-." => '/', "..--.." => '?', ".-.-.-" => '.', "--..--" => ',',
        _ => return None,
    })
}

// ============================================================================
// 2. IEC 62106 RDS DECODER (57 kHz BPF -> Costas BPSK -> Biphase Clock -> CRC)
// ============================================================================

const RDS_PTY_PL: [&str; 32] = [
    "Brak", "Wiadomości", "Sprawy bieżące", "Informacje", "Sport", "Edukacja", "Teatr", "Kultura",
    "Nauka", "Rozrywka", "Muzyka Pop", "Muzyka Rock", "Easy Listening", "Klasyka lekka", "Klasyka",
    "Inna muzyka", "Pogoda", "Finanse", "Dla dzieci", "Społeczne", "Religia", "Telefon na żywo",
    "Podróże", "Czas wolny", "Jazz", "Country", "Muzyka narodowa", "Oldies", "Folk", "Dokument",
    "TEST alarmu", "ALARM!",
];

// IEC 62106 / EN 50067 standard 10-bit offset words
const RDS_OFFSET_A: u16 = 0x0FC;
const RDS_OFFSET_B: u16 = 0x198;
const RDS_OFFSET_C: u16 = 0x168;
const RDS_OFFSET_CP: u16 = 0x350;
const RDS_OFFSET_D: u16 = 0x1B4;

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RdsSnapshot {
    pub synced: bool,
    pub pi: Option<String>,
    pub ps: String,
    pub rt: String,
    pub pty_code: u8,
    pub pty_name: String,
    pub tp: bool,
    pub ta: bool,
    pub stereo: bool,
    pub af_mhz: Vec<f32>,
    pub groups_ok: u32,
}

pub struct RdsDecoder {
    sample_rate: f32,
    // Stage 1: 2-stage 57 kHz bandpass filter at 192 kSPS (kills L+R and stereo L-R)
    bpf1: Biquad,
    bpf2: Biquad,
// Stage 2: 57 kHz Costas NCO & integer decimation to 24 kSPS (10:1 @ 240 kSPS or 8:1 @ 192 kSPS)
    costas_phase: f32,
    costas_freq: f32,
    costas_freq_nom: f32,
    decim_factor: u8,
    decim_i: f32,
    decim_q: f32,
    decim_cnt: u8,
    // Stage 3: 24 kSPS sharp 2.4 kHz baseband LPF (I & Q)
    lpf_i1: Biquad,
    lpf_i2: Biquad,
    lpf_q1: Biquad,
    lpf_q2: Biquad,
    // Stage 4: Matched Manchester biphase filter (20 samples @ 24 kSPS = 1 RDS bit) + Early-Late clock
    bp_ring: [f32; 20],
    bp_pos: usize,
    bit_phase: f32,
    bit_step: f32,
    bp_prev1: f32,
    half_energy: f32,
    center_energy: f32,
    half_sampled: bool,
    pending_sample: bool,
    pending_early: f32,
    pending_center: f32,
    prev_raw_bit: u8,

    // Stage 5: IEC 62106 Block Sync & Group Decoder
    shift_reg: u32,
    synced: bool,
    cand_block: Option<u8>,
    cand_bits: u8,
    bit_count: u8,
    block_idx: u8,
    bad_blocks: u8,
    blocks: [u16; 4],
    block_valid: [bool; 4],
    block_clean: [bool; 4],

    // Decoded station metadata
    ps_chars: [u8; 8],
    ps_cand: [u8; 8],
    ps_seg_mask: u8,
    rt_chars: [u8; 64],
    rt_ab_flag: Option<bool>,
    last_pi: u16,
    pty_code: u8,
    tp: bool,
    ta: bool,
    af_list: Vec<f32>,
    groups_ok: u32,
    last_ps_sent: String,
    last_rt_sent: String,
    dirty: bool,
}

impl RdsDecoder {
    pub fn new(sample_rate: f32) -> Self {
        let decim_factor = (sample_rate / 24_000.0).round().clamp(1.0, 16.0) as u8;
        let decim_rate = sample_rate / decim_factor as f32; // Exact 24,000 Hz at 240 kSPS (10:1) or 192 kSPS (8:1)
        let nom = TAU * 57_000.0 / sample_rate;
        Self {
            sample_rate,
            bpf1: Biquad::bandpass(sample_rate, 57_000.0, 10.0),
            bpf2: Biquad::bandpass(sample_rate, 57_000.0, 10.0),
            costas_phase: 0.0,
            costas_freq: nom,
            costas_freq_nom: nom,
            decim_factor,
            decim_i: 0.0,
            decim_q: 0.0,
            decim_cnt: 0,
            lpf_i1: Biquad::lowpass(decim_rate, 2_400.0, 0.707),
            lpf_i2: Biquad::lowpass(decim_rate, 2_400.0, 0.707),
            lpf_q1: Biquad::lowpass(decim_rate, 2_400.0, 0.707),
            lpf_q2: Biquad::lowpass(decim_rate, 2_400.0, 0.707),
            bp_ring: [0.0; 20],
            bp_pos: 0,
            bit_phase: 0.0,
            bit_step: 1187.5 / decim_rate,
            bp_prev1: 0.0,
            half_energy: 0.0,
            center_energy: 0.0,
            half_sampled: false,
            pending_sample: false,
            pending_early: 0.0,
            pending_center: 0.0,
            prev_raw_bit: 0,
            shift_reg: 0,
            synced: false,
            cand_block: None,
            cand_bits: 0,
            bit_count: 0,
            block_idx: 0,
            bad_blocks: 0,
            blocks: [0; 4],
            block_valid: [false; 4],
            block_clean: [false; 4],
            ps_chars: *b"        ",
            ps_cand: [0; 8],
            ps_seg_mask: 0,
            rt_chars: [b' '; 64],
            rt_ab_flag: None,
            last_pi: 0,
            pty_code: 0,
            tp: false,
            ta: false,
            af_list: Vec::new(),
            groups_ok: 0,
            last_ps_sent: String::new(),
            last_rt_sent: String::new(),
            dirty: false,
        }
    }

    pub fn reset(&mut self) {
        self.costas_freq = self.costas_freq_nom;
        self.synced = false;
        self.cand_block = None;
        self.cand_bits = 0;
        self.bit_count = 0;
        self.block_idx = 0;
        self.bad_blocks = 0;
        self.block_valid = [false; 4];
        self.block_clean = [false; 4];
        self.ps_chars = *b"        ";
        self.ps_cand = [0; 8];
        self.ps_seg_mask = 0;
        self.rt_chars = [b' '; 64];
        self.rt_ab_flag = None;
        self.last_pi = 0;
        self.pty_code = 0;
        self.tp = false;
        self.ta = false;
        self.af_list.clear();
        self.groups_ok = 0;
        self.last_ps_sent.clear();
        self.last_rt_sent.clear();
        self.dirty = true;
    }

    pub fn take_snapshot_if_dirty(&mut self, stereo: bool) -> Option<RdsSnapshot> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        Some(self.snapshot(stereo))
    }

    pub fn has_sync(&self) -> bool {
        self.synced
    }

    pub fn has_complete_ps(&self) -> bool {
        self.ps_seg_mask == 0x0f
    }

    pub fn snapshot(&self, stereo: bool) -> RdsSnapshot {
        RdsSnapshot {
            synced: self.synced,
            pi: if self.last_pi != 0 {
                Some(format!("{:04X}", self.last_pi))
            } else {
                None
            },
            ps: decode_rds_string(&self.ps_chars).trim().to_string(),
            rt: decode_rds_string(&self.rt_chars).trim().to_string(),
            pty_code: self.pty_code,
            pty_name: RDS_PTY_PL
                .get(self.pty_code as usize)
                .copied()
                .unwrap_or("Brak")
                .to_string(),
            tp: self.tp,
            ta: self.ta,
            stereo,
            af_mhz: self.af_list.clone(),
            groups_ok: self.groups_ok,
        }
    }

    pub fn process_coherent(
        &mut self,
        mpx_192k: &[f32],
        _pilot_phases: &[f32],
        _stereo_pilot: bool,
        out: &mut Vec<DigitalMessage>,
    ) {
        let freq_limit = TAU * 180.0 / self.sample_rate; // +/- 180 Hz Costas capture range

        for &mpx in mpx_192k {
            // 1. Sharp 57 kHz Bandpass filter (rejects audio 0-15 kHz & stereo L-R 23-53 kHz)
            let bp57 = self.bpf2.process(self.bpf1.process(mpx));

            // 2. Mix down with Costas 57 kHz NCO
            let (si, co) = self.costas_phase.sin_cos();
            self.costas_phase = (self.costas_phase + self.costas_freq).rem_euclid(TAU);

            self.decim_i += bp57 * co;
            self.decim_q -= bp57 * si;
            self.decim_cnt += 1;

            // 3. Process baseband at 24 kSPS
            if self.decim_cnt == self.decim_factor {
                let inv_dec = 2.0 / self.decim_factor as f32;
                let raw_i = self.decim_i * inv_dec;
                let raw_q = self.decim_q * inv_dec;
                self.decim_i = 0.0;
                self.decim_q = 0.0;
                self.decim_cnt = 0;

                // 4th-order 2.4 kHz baseband LPF (kills 114 kHz double-freq term)
                let fi = self.lpf_i2.process(self.lpf_i1.process(raw_i));
                let fq = self.lpf_q2.process(self.lpf_q1.process(raw_q));

                // True normalized BPSK Costas loop: drives Q -> 0 so full BPSK signal sits on I!
                let pwr = fi * fi + fq * fq + 1e-7;
                let phase_err = (fi * fq) / pwr; // stable at 0 and pi
                self.costas_freq = (self.costas_freq + phase_err * 0.000018)
                    .clamp(self.costas_freq_nom - freq_limit, self.costas_freq_nom + freq_limit);
                self.costas_phase = (self.costas_phase + phase_err * 0.045).rem_euclid(TAU);

                // 4. Matched Manchester biphase filter (10 samples +1, 10 samples -1 @ 24 kSPS)
                self.bp_ring[self.bp_pos] = fi;
                self.bp_pos = (self.bp_pos + 1) % 20;

                let mut first_half = 0.0f32;
                let mut second_half = 0.0f32;
                for k in 0..10 {
                    first_half += self.bp_ring[(self.bp_pos + k) % 20];
                    second_half += self.bp_ring[(self.bp_pos + 10 + k) % 20];
                }
                let bp_out = first_half - second_half;

                // Finish Early-Late timing adjustment using the sample right after symbol tick:
                // If late > early, the true peak is LATER -> DECREASE bit_phase to delay next tick!
                if self.pending_sample {
                    self.pending_sample = false;
                    let late = bp_out.abs();
                    let early = self.pending_early.abs();
                    let center = self.pending_center.abs() + 1e-5;
                    let terr = ((late - early) / center).clamp(-0.6, 0.6);
                    self.bit_phase = (self.bit_phase - terr * 0.07).clamp(-0.25, 1.25);
                }

                self.bit_phase += self.bit_step;
                if !self.half_sampled && self.bit_phase >= 0.5 {
                    self.half_sampled = true;
                    self.half_energy = self.half_energy * 0.9 + bp_out.abs() * 0.1;
                }
                if self.bit_phase >= 1.0 {
                    self.bit_phase -= 1.0;
                    self.half_sampled = false;
                    self.center_energy = self.center_energy * 0.9 + bp_out.abs() * 0.1;

                    // If we accidentally locked onto the half-bit boundary, slip 0.5 bit onto the true symbol center!
                    if !self.synced && self.half_energy > self.center_energy * 1.18 && self.half_energy > 1e-4 {
                        self.bit_phase = (self.bit_phase + 0.5).rem_euclid(1.0);
                        self.half_energy = 0.0;
                        self.center_energy = 0.0;
                    }

                    let raw_bit = if bp_out >= 0.0 { 1u8 } else { 0u8 };
                    let diff_bit = raw_bit ^ self.prev_raw_bit;
                    self.prev_raw_bit = raw_bit;

                    self.pending_early = self.bp_prev1;
                    self.pending_center = bp_out;
                    self.pending_sample = true;

                    self.feed_bit(diff_bit, out);
                }

                self.bp_prev1 = bp_out;
            }
        }
    }

    fn feed_bit(&mut self, bit: u8, out: &mut Vec<DigitalMessage>) {
        self.shift_reg = ((self.shift_reg << 1) | (bit as u32)) & 0x03ff_ffff;

        if !self.synced {
            if let Some(prev_blk) = self.cand_block {
                self.cand_bits += 1;
                if self.cand_bits == 26 {
                    let expected_next = (prev_blk + 1) & 3;
                    let rem = rds_crc_remainder(self.shift_reg);
                    if offset_matches_block(rem, expected_next) {
                        // Two consecutive valid IEC 62106 blocks 26 bits apart -> LOCKED!
                        self.synced = true;
                        self.bad_blocks = 0;
                        self.blocks[expected_next as usize] = (self.shift_reg >> 10) as u16;
                        self.block_valid[expected_next as usize] = true;
                        self.block_clean[expected_next as usize] = true;
                        self.block_idx = (expected_next + 1) & 3;
                        self.bit_count = 0;
                        self.cand_block = None;
                        self.dirty = true;
                        if expected_next == 3 {
                            self.decode_group(out);
                            self.block_valid = [false; 4];
                            self.block_clean = [false; 4];
                        }
                        return;
                    } else {
                        self.cand_block = None;
                    }
                }
            }

            if self.cand_block.is_none() {
                let rem = rds_crc_remainder(self.shift_reg);
                if let Some(blk) = identify_offset_block(rem) {
                    self.cand_block = Some(blk);
                    self.cand_bits = 0;
                    self.blocks[blk as usize] = (self.shift_reg >> 10) as u16;
                    self.block_valid = [false; 4];
                    self.block_clean = [false; 4];
                    self.block_valid[blk as usize] = true;
                    self.block_clean[blk as usize] = true;
                }
            }
            return;
        }

        self.bit_count += 1;
        if self.bit_count == 26 {
            self.bit_count = 0;
            let corrected = rds_check_and_correct(self.shift_reg, self.block_idx);

            if let Some((info16, is_clean)) = corrected {
                self.bad_blocks = 0;
                self.blocks[self.block_idx as usize] = info16;
                self.block_valid[self.block_idx as usize] = true;
                self.block_clean[self.block_idx as usize] = is_clean;
            } else {
                self.bad_blocks += 1;
                self.block_valid[self.block_idx as usize] = false;
                self.block_clean[self.block_idx as usize] = false;
            }

            if self.block_idx == 3 {
                if self.block_valid[0] && self.block_valid[1] {
                    self.decode_group(out);
                }
                self.block_valid = [false; 4];
                self.block_clean = [false; 4];
            }
            self.block_idx = (self.block_idx + 1) & 3;

            if self.bad_blocks >= 24 {
                self.synced = false;
                self.cand_block = None;
                self.block_idx = 0;
                self.dirty = true;
            }
        }
    }

    fn decode_group(&mut self, out: &mut Vec<DigitalMessage>) {
        let pi = self.blocks[0];
        let b = self.blocks[1];
        let c = self.blocks[2];
        let d = self.blocks[3];
        let group_type = (b >> 12) & 0x0f;
        let version_b = (b & 0x0800) != 0;

        self.groups_ok = self.groups_ok.saturating_add(1);
        if pi != 0 {
            self.last_pi = pi;
        }
        self.tp = (b & 0x0400) != 0;
        self.pty_code = ((b >> 5) & 0x1f) as u8;
        self.dirty = true;

        match group_type {
            0 => {
                // Group 0A/0B: Program Service (PS), TA, and Alternative Frequencies (AF)
                self.ta = (b & 0x0010) != 0;
                if !version_b && self.block_valid[2] {
                    for code in [(c >> 8) as u8, (c & 0xff) as u8] {
                        if (1..=204).contains(&code) {
                            let mhz = 87.5 + (code as f32) * 0.1;
                            if !self.af_list.iter().any(|&f| (f - mhz).abs() < 0.05) && self.af_list.len() < 12 {
                                self.af_list.push((mhz * 10.0).round() / 10.0);
                            }
                        }
                    }
                }
                if self.block_valid[3] {
                    let seg = (b & 0x03) as usize;
                    let addr = seg * 2;
                    let c1 = ((d >> 8) & 0xff) as u8;
                    let c2 = (d & 0xff) as u8;
                    let valid_pair = is_valid_rds_char(c1) && is_valid_rds_char(c2);
                    if valid_pair {
                        // Accept immediately if Block B & D had zero bit errors;
                        // if FEC-corrected, require 2 consecutive matching reads to prevent false-FEC garbage!
                        let clean = self.block_clean[1] && self.block_clean[3];
                        let matched_prev =
                            self.ps_cand[addr] == c1 && self.ps_cand[addr + 1] == c2;
                        self.ps_cand[addr] = c1;
                        self.ps_cand[addr + 1] = c2;
                        if clean || matched_prev {
                            self.ps_chars[addr] = c1;
                            self.ps_chars[addr + 1] = c2;
                            self.ps_seg_mask |= 1 << seg;
                            let ps = decode_rds_string(&self.ps_chars).trim().to_string();
                            if ps.len() >= 2 && ps != self.last_ps_sent {
                                self.last_ps_sent = ps.clone();
                                out.push(DigitalMessage::with_meta(
                                    "RDS",
                                    Some(format!("PI:{:04X}", pi)),
                                    None,
                                    format!("Stacja: {} ({})", ps, RDS_PTY_PL[self.pty_code as usize]),
                                    None,
                                ));
                            }
                        }
                    }
                }
            }
            2 => {
                // Group 2A/2B: RadioText
                let ab = (b & 0x0010) != 0;
                if self.rt_ab_flag != Some(ab) {
                    self.rt_ab_flag = Some(ab);
                    self.rt_chars = [b' '; 64];
                }
                let seg = (b & 0x0f) as usize;
                let mut has_cr = false;
                if !version_b {
                    let base = seg * 4;
                    if self.block_valid[2] {
                        for (k, ch) in [(0, (c >> 8) as u8), (1, c as u8)] {
                            if ch == 0x0d {
                                has_cr = true;
                                for z in (base + k)..64 { self.rt_chars[z] = b' '; }
                                break;
                            } else if base + k < 64 && ch >= 0x20 {
                                self.rt_chars[base + k] = ch;
                            }
                        }
                    }
                    if !has_cr && self.block_valid[3] {
                        for (k, ch) in [(2, (d >> 8) as u8), (3, d as u8)] {
                            if ch == 0x0d {
                                has_cr = true;
                                for z in (base + k)..64 { self.rt_chars[z] = b' '; }
                                break;
                            } else if base + k < 64 && ch >= 0x20 {
                                self.rt_chars[base + k] = ch;
                            }
                        }
                    }
                } else if self.block_valid[3] {
                    let base = seg * 2;
                    for (k, ch) in [(0, (d >> 8) as u8), (1, d as u8)] {
                        if ch == 0x0d {
                            has_cr = true;
                            for z in (base + k)..64 { self.rt_chars[z] = b' '; }
                            break;
                        } else if base + k < 64 && ch >= 0x20 {
                            self.rt_chars[base + k] = ch;
                        }
                    }
                }
                let rt = decode_rds_string(&self.rt_chars).trim().to_string();
                if rt.len() >= 4 && rt != self.last_rt_sent && (seg == 15 || has_cr) {
                    self.last_rt_sent = rt.clone();
                    out.push(DigitalMessage::with_meta(
                        "RDS",
                        Some(format!("PI:{:04X}", pi)),
                        None,
                        format!("RadioText: {}", rt),
                        None,
                    ));
                }
            }
            _ => {}
        }
    }
}

/// Exact IEC 62106 / EN 50067 10-bit CRC remainder of a 26-bit RDS block.
/// Generator polynomial: g(x) = x^10 + x^8 + x^7 + x^5 + x^4 + x^3 + 1 = 0x5B9.
/// For any valid block XORed with offset word W (A=0x0FC, B=0x198, C=0x168, C'=0x350, D=0x1B4),
/// the 10-bit remainder equals W directly.
pub fn rds_crc_remainder(block26: u32) -> u16 {
    const POLY: u32 = 0x5B9;
    let mut rem = block26 & 0x03ff_ffff;
    for bit in (10..26).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= POLY << (bit - 10);
        }
    }
    (rem & 0x3ff) as u16
}

/// Precomputed IEC 62106 FEC table mapping a 10-bit error syndrome to a 26-bit error mask
/// for all 26 single-bit errors and all 25 adjacent 2-bit burst errors (all 51 are uniquely decodable!).
static RDS_FEC_LUT: std::sync::LazyLock<[u32; 1024]> = std::sync::LazyLock::new(|| {
    let mut lut = [0u32; 1024];
    // 1-bit errors across all 26 bit positions
    for b in 0..26 {
        let mask = 1u32 << b;
        let syn = rds_crc_remainder(mask) as usize;
        lut[syn] = mask;
    }
    // 2-bit adjacent burst errors across all 25 positions
    for b in 0..25 {
        let mask = 0b11u32 << b;
        let syn = rds_crc_remainder(mask) as usize;
        if lut[syn] == 0 {
            lut[syn] = mask;
        }
    }
    lut
});

/// Validates a 26-bit RDS block against the expected offset word for `block_idx`,
/// applying IEC 62106 single-bit & 2-bit burst Forward Error Correction when locked!
/// Returns `Some((info16, is_clean_zero_error))`.
fn rds_check_and_correct(block26: u32, block_idx: u8) -> Option<(u16, bool)> {
    let rem = rds_crc_remainder(block26);
    let offsets: &[u16] = match block_idx {
        0 => &[RDS_OFFSET_A],
        1 => &[RDS_OFFSET_B],
        2 => &[RDS_OFFSET_C, RDS_OFFSET_CP],
        3 => &[RDS_OFFSET_D],
        _ => return None,
    };
    for &off in offsets {
        if rem == off {
            return Some((((block26 >> 10) & 0xffff) as u16, true));
        }
    }
    // Attempt IEC 62106 1-bit / 2-bit burst FEC recovery
    let lut = &*RDS_FEC_LUT;
    for &off in offsets {
        let err_syn = (rem ^ off) as usize;
        let mask = lut[err_syn];
        if mask != 0 {
            let fixed = block26 ^ mask;
            return Some((((fixed >> 10) & 0xffff) as u16, false));
        }
    }
    None
}

fn is_valid_rds_char(b: u8) -> bool {
    matches!(
        b,
        0x20..=0x7e
            | 0x87
            | 0x91
            | 0x95
            | 0x97
            | 0x9c
            | 0xa1
            | 0xa5
            | 0xb5
            | 0xb7
            | 0xd1
            | 0xd3
            | 0xd5
            | 0xd7
            | 0xdc
            | 0xe1
            | 0xe5
            | 0xf3
            | 0xf5
            | 0xf7
    )
}

/// Canonical Polish FM station names by official ITU/UKE RDS PI code.
/// Prevents dynamic scrolling PS ads/song titles (e.g. "CAB FOR", "MOTO* 6w") from hiding the real station name!
pub fn lookup_polish_rds_pi(pi_hex: &str) -> Option<&'static str> {
    let pi = u16::from_str_radix(pi_hex.trim(), 16).ok()?;
    match pi {
        0x3211 => Some("PR Jedynka"),
        0x3222 => Some("PR Dwójka"),
        0x3233 => Some("PR Trójka"),
        0x3223 => Some("Polskie Radio 24"),
        0x3232 => Some("Radio Maryja"),
        0x3F44 => Some("RMF FM"),
        0x3201 => Some("RMF Classic"),
        0x32CC => Some("RMF MAXX"),
        0x3205 => Some("Radio ZET"),
        0x3225 => Some("Radio ESKA"),
        0x3218 => Some("TOK FM"),
        0x322F => Some("Antyradio"),
        0x322C => Some("Radio Złote Przeboje"),
        0x3294 => Some("VOX FM"),
        0x3207 => Some("Radio Plus"),
        0x3208 => Some("Meloradio"),
        0x3226 => Some("Radio Pogoda"),
        0x3219 => Some("Eska Rock"),
        0x3202 => Some("Chillizet"),
        0x3220 => Some("Radio WNET"),
        0x3240 => Some("Rock Radio"),
        0x3230 => Some("Radio SuperNova"),
        // Regional Polskie Radio Audytorium 17 stations
        0x3755 => Some("Radio Poznań"),
        0x3401 => Some("Radio Białystok"),
        0x3402 => Some("Radio PiK"),
        0x3403 => Some("Radio Gdańsk"),
        0x3404 => Some("Radio Katowice"),
        0x3405 => Some("Radio Kielce"),
        0x3406 => Some("Radio Koszalin"),
        0x3407 => Some("Radio Kraków"),
        0x3408 => Some("Radio Lublin"),
        0x3409 => Some("Radio Łódź"),
        0x340A => Some("Radio Olsztyn"),
        0x340B => Some("Radio Opole"),
        0x340C => Some("Radio Rzeszów"),
        0x340D => Some("Radio Szczecin"),
        0x340E => Some("Radio RDC"),
        0x340F => Some("Radio Wrocław"),
        0x3410 => Some("Radio Zachód"),
        _ => None,
    }
}

fn identify_offset_block(rem: u16) -> Option<u8> {
    match rem {
        RDS_OFFSET_A => Some(0),
        RDS_OFFSET_B => Some(1),
        RDS_OFFSET_C | RDS_OFFSET_CP => Some(2),
        RDS_OFFSET_D => Some(3),
        _ => None,
    }
}

fn offset_matches_block(rem: u16, block_idx: u8) -> bool {
    match block_idx {
        0 => rem == RDS_OFFSET_A,
        1 => rem == RDS_OFFSET_B,
        2 => rem == RDS_OFFSET_C || rem == RDS_OFFSET_CP,
        3 => rem == RDS_OFFSET_D,
        _ => false,
    }
}

fn decode_rds_string(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        let ch = match b {
            0x20..=0x7e => b as char,
            // Common IEC 62106 G0 Polish / European diacritics
            0x87 => 'ó',
            0x91 => 'ą',
            0x95 => 'ć',
            0x97 => 'ę',
            0x9c => 'ł',
            0xa1 => 'ń',
            0xa5 => 'ś',
            0xb5 => 'ź',
            0xb7 => 'ż',
            0xd1 => 'Ą',
            0xd5 => 'Ć',
            0xd7 => 'Ę',
            0xdc => 'Ł',
            0xe1 => 'Ń',
            0xe5 => 'Ś',
            0xf5 => 'Ź',
            0xf7 => 'Ż',
            0xf3 => 'ó',
            0xd3 => 'Ó',
            _ => ' ',
        };
        s.push(ch);
    }
    s
}

// ============================================================================
// 3. RTTY DECODER (45.45 baud, 170 Hz shift, ITA2 Baudot)
// ============================================================================

const BAUDOT_LTRS: [char; 32] = [
    '\0', 'E', '\n', 'A', ' ', 'S', 'I', 'U', '\r', 'D', 'R', 'J', 'N', 'F', 'C', 'K',
    'T', 'Z', 'L', 'W', 'H', 'Y', 'P', 'Q', 'O', 'B', 'G', '\0', 'M', 'X', 'V', '\0',
];
const BAUDOT_FIGS: [char; 32] = [
    '\0', '3', '\n', '-', ' ', '\'', '8', '7', '\r', '$', '4', '\'', ',', '!', ':', '(',
    '5', '"', ')', '2', '#', '6', '0', '1', '9', '?', '&', '\0', '.', '/', ';', '\0',
];

#[derive(Debug, Clone, Copy)]
struct RttyToneFilter {
    phase: f32,
    step: f32,
    i1: f32,
    q1: f32,
    i2: f32,
    q2: f32,
}

impl RttyToneFilter {
    fn new(freq_hz: f32, sample_rate: f32) -> Self {
        Self {
            phase: 0.0,
            step: TAU * freq_hz / sample_rate,
            i1: 0.0,
            q1: 0.0,
            i2: 0.0,
            q2: 0.0,
        }
    }

    fn reset(&mut self) {
        self.i1 = 0.0;
        self.q1 = 0.0;
        self.i2 = 0.0;
        self.q2 = 0.0;
    }

    #[inline]
    fn process(&mut self, x: f32, alpha: f32) -> f32 {
        let (s, c) = self.phase.sin_cos();
        self.phase += self.step;
        if self.phase >= TAU {
            self.phase -= TAU;
        }
        self.i1 += alpha * (x * c - self.i1);
        self.q1 += alpha * (x * s - self.q1);
        self.i2 += alpha * (self.i1 - self.i2);
        self.q2 += alpha * (self.q1 - self.q2);
        self.i2 * self.i2 + self.q2 * self.q2
    }
}

pub struct RttyDecoder {
    sample_rate: f32,
    lpf_alpha: f32,
    mark: RttyToneFilter,
    space: RttyToneFilter,
    /// Three in-band noise reference bins inside the 800–2600 Hz RTTY USB passband
    /// (outside the 2125/2295 Hz FSK pair) for AGC-independent SNR squelch.
    noise_refs: [RttyToneFilter; 3],
    sig_env: f32,
    noise_env: f32,
    squelch_open: bool,
    prev_is_mark: bool,
    bit_samples: f32,
    /// 0=idle (wait Mark->Space edge), 1=verify start bit at 0.5 bit, 2..=6=data bits 0..4, 7=stop bit
    state: u8,
    timer: f32,
    cur_byte: u8,
    eye_sum: f32,
    good_frames: u8,
    bad_frames: u8,
    locked: bool,
    figs: bool,
    pending_buf: String,
    line_buf: String,
    context_buf: String,
    idle_samples: u32,
}

impl RttyDecoder {
    pub fn new(sample_rate: f32) -> Self {
        // 2-stage cascaded 1-pole LPF: alpha=0.0065 @ 48 kHz => -3 dB @ ~32 Hz, -19 dB @ 170 Hz shift
        let lpf_alpha = (0.0065 * (48_000.0 / sample_rate)).clamp(0.001, 0.25);
        Self {
            sample_rate,
            lpf_alpha,
            mark: RttyToneFilter::new(2125.0, sample_rate),
            space: RttyToneFilter::new(2295.0, sample_rate),
            noise_refs: [
                RttyToneFilter::new(1625.0, sample_rate),
                RttyToneFilter::new(1895.0, sample_rate),
                RttyToneFilter::new(2485.0, sample_rate),
            ],
            sig_env: 0.0,
            noise_env: 1e-4,
            squelch_open: false,
            prev_is_mark: true,
            bit_samples: sample_rate / 45.45,
            state: 0,
            timer: 0.0,
            cur_byte: 0,
            eye_sum: 0.0,
            good_frames: 0,
            bad_frames: 0,
            locked: false,
            figs: false,
            pending_buf: String::new(),
            line_buf: String::new(),
            context_buf: String::new(),
            idle_samples: 0,
        }
    }

    pub fn reset(&mut self) {
        self.mark.reset();
        self.space.reset();
        for nr in &mut self.noise_refs {
            nr.reset();
        }
        self.sig_env = 0.0;
        self.noise_env = 1e-4;
        self.squelch_open = false;
        self.prev_is_mark = true;
        self.state = 0;
        self.timer = 0.0;
        self.cur_byte = 0;
        self.eye_sum = 0.0;
        self.good_frames = 0;
        self.bad_frames = 0;
        self.locked = false;
        self.figs = false;
        self.pending_buf.clear();
        self.line_buf.clear();
        self.context_buf.clear();
        self.idle_samples = 0;
    }

    fn flush_line(&mut self, out: &mut Vec<DigitalMessage>) {
        let txt = self.line_buf.trim().to_string();
        self.line_buf.clear();
        if txt.len() < 2 {
            return;
        }
        // Keep rolling context window so callsign ("DE SP9ABC") and grid ("JO90") split across
        // adjacent lines still pair up cleanly for live map plotting!
        if !self.context_buf.is_empty() {
            self.context_buf.push(' ');
        }
        self.context_buf.push_str(&txt);
        if self.context_buf.len() > 140 {
            let trim_at = self.context_buf.len() - 140;
            self.context_buf.drain(0..trim_at);
        }
        let src = extract_rtty_callsign(&self.context_buf);
        let snr_db = if self.noise_env > 1e-12 && self.sig_env > 1e-12 {
            Some(10.0 * (self.sig_env / self.noise_env).log10())
        } else {
            None
        };
        out.push(DigitalMessage::with_meta("RTTY", src, None, txt, snr_db));
    }

    fn drop_lock(&mut self, out: &mut Vec<DigitalMessage>) {
        self.locked = false;
        self.good_frames = 0;
        self.bad_frames = 0;
        self.pending_buf.clear();
        self.figs = false;
        if !self.line_buf.is_empty() {
            self.flush_line(out);
        }
    }

    fn emit_decoded_char(&mut self, ch: char, snr_ratio: f32, out: &mut Vec<DigitalMessage>) {
        if !self.locked {
            if ch != '\0' && ch != '\n' && ch != '\r' {
                self.pending_buf.push(ch);
            }
            let needed = if snr_ratio >= 14.0 { 2 } else { 3 };
            if self.good_frames >= needed {
                self.locked = true;
                let staged = std::mem::take(&mut self.pending_buf);
                self.line_buf.push_str(&staged);
                if ch == '\n' || ch == '\r' || self.line_buf.len() >= 48 {
                    self.flush_line(out);
                }
            }
            return;
        }
        if ch == '\n' || ch == '\r' || self.line_buf.len() >= 48 {
            self.flush_line(out);
        } else if ch != '\0' {
            self.line_buf.push(ch);
        }
    }

    pub fn process(&mut self, audio: &[f32], out: &mut Vec<DigitalMessage>) {
        let alpha = self.lpf_alpha;
        let sig_a = (1.0 / (self.sample_rate * 0.035)).min(0.05);
        let noise_a = (1.0 / (self.sample_rate * 0.12)).min(0.02);
        let idle_flush_limit = (self.sample_rate * 1.2) as u32;

        for &x in audio {
            let mark_pwr = self.mark.process(x, alpha);
            let space_pwr = self.space.process(x, alpha);

            // Measure noise floor from the 2 quietest of 3 in-band reference bins (immune to single adjacent QRM)
            let mut n0 = self.noise_refs[0].process(x, alpha);
            let mut n1 = self.noise_refs[1].process(x, alpha);
            let mut n2 = self.noise_refs[2].process(x, alpha);
            if n0 > n1 { std::mem::swap(&mut n0, &mut n1); }
            if n1 > n2 { std::mem::swap(&mut n1, &mut n2); }
            if n0 > n1 { std::mem::swap(&mut n0, &mut n1); }
            let cur_noise = 0.5 * (n0 + n1);

            let cur_sig = mark_pwr.max(space_pwr);
            self.sig_env += sig_a * (cur_sig - self.sig_env);
            self.noise_env += noise_a * (cur_noise - self.noise_env);

            let snr_ratio = self.sig_env / (self.noise_env + 1e-9);
            if self.squelch_open {
                if snr_ratio < 3.8 || self.sig_env < 5e-6 {
                    self.squelch_open = false;
                    self.state = 0;
                    self.drop_lock(out);
                }
            } else if snr_ratio >= 6.5 && self.sig_env >= 1.5e-5 {
                self.squelch_open = true;
            }

            let is_mark = mark_pwr >= space_pwr;
            let falling_edge = self.prev_is_mark && !is_mark;
            self.prev_is_mark = is_mark;

            if self.state == 0 {
                if self.squelch_open && falling_edge {
                    // Mark->Space transition: verify midpoint of start bit after 0.5 bit time
                    self.state = 1;
                    self.timer = self.bit_samples * 0.5;
                    self.cur_byte = 0;
                    self.eye_sum = 0.0;
                    self.idle_samples = 0;
                } else {
                    self.idle_samples = self.idle_samples.saturating_add(1);
                    if self.idle_samples >= idle_flush_limit {
                        self.idle_samples = 0;
                        if !self.line_buf.is_empty() {
                            self.flush_line(out);
                        }
                        if !self.squelch_open {
                            self.drop_lock(out);
                        }
                    }
                }
            } else {
                self.timer -= 1.0;
                if self.timer <= 0.0 {
                    if self.state == 1 {
                        // Start-bit midpoint confirmation: must still be clean Space with valid SNR!
                        let contrast = (space_pwr - mark_pwr) / (mark_pwr + space_pwr + 1e-12);
                        if !is_mark && self.squelch_open && contrast >= 0.30 {
                            self.state = 2;
                            self.timer = self.bit_samples;
                        } else {
                            self.state = 0;
                        }
                    } else if self.state <= 6 {
                        let bit_idx = self.state - 2;
                        if is_mark {
                            self.cur_byte |= 1 << bit_idx;
                        }
                        let contrast = (mark_pwr - space_pwr).abs() / (mark_pwr + space_pwr + 1e-12);
                        self.eye_sum += contrast;
                        self.state += 1;
                        self.timer = self.bit_samples;
                    } else {
                        // Stop bit (must be Mark with clean FSK eye contrast across the 5 data bits)
                        let avg_eye = self.eye_sum * 0.2;
                        if is_mark && self.squelch_open && avg_eye >= 0.45 {
                            self.bad_frames = 0;
                            self.good_frames = self.good_frames.saturating_add(1);
                            match self.cur_byte {
                                0x1b => self.figs = true,  // FIGS
                                0x1f => self.figs = false, // LTRS
                                0x04 => {
                                    // Unshift-On-Space (UOS): prevents stray FIGS noise from corrupting words
                                    self.figs = false;
                                    self.emit_decoded_char(' ', snr_ratio, out);
                                }
                                0x00 => {} // NUL
                                code => {
                                    let ch = if self.figs {
                                        BAUDOT_FIGS[code as usize]
                                    } else {
                                        BAUDOT_LTRS[code as usize]
                                    };
                                    self.emit_decoded_char(ch, snr_ratio, out);
                                }
                            }
                        } else {
                            // Framing error or poor FSK eye -> reject frame & reset unconfirmed noise burst
                            self.bad_frames = self.bad_frames.saturating_add(1);
                            if !self.locked || self.bad_frames >= 2 {
                                self.drop_lock(out);
                            }
                        }
                        self.state = 0;
                    }
                }
            }
        }
    }
}

/// Extracts transmitting amateur callsign from RTTY text (preferring token right after `DE` or `CQ`).
fn extract_rtty_callsign(text: &str) -> Option<String> {
    let toks: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '/')
        .filter(|t| !t.is_empty())
        .collect();
    let is_call = |t: &str| {
        (3..=10).contains(&t.len())
            && t.chars().any(|c| c.is_ascii_digit())
            && t.chars().any(|c| c.is_ascii_alphabetic())
            && !t.eq_ignore_ascii_case("RTTY")
            && !t.eq_ignore_ascii_case("599")
            && crate::map::maidenhead_to_lat_lon(t).is_none()
    };
    // Prefer the most recent "DE <CALL>" occurrence in rolling context!
    for w in toks.windows(2).rev() {
        if w[0].eq_ignore_ascii_case("DE") && is_call(w[1]) {
            return Some(w[1].to_ascii_uppercase());
        }
    }
    for w in toks.windows(2).rev() {
        if w[0].eq_ignore_ascii_case("CQ") && is_call(w[1]) {
            return Some(w[1].to_ascii_uppercase());
        }
    }
    toks.iter().rev().find(|&&t| is_call(t)).map(|t| t.to_ascii_uppercase())
}

// ============================================================================
// 4. PSK31 DECODER (31.25 baud BPSK Varicode)
// ============================================================================

pub struct Psk31Decoder {
    sample_rate: f32,
    phase: f32,
    lpf_i: f32,
    lpf_q: f32,
    prev_sym: Complex32,
    bit_acc: f32,
    code_buf: u16,
    zero_run: u8,
    line_buf: String,
}

impl Psk31Decoder {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sample_rate,
            phase: 0.0,
            lpf_i: 0.0,
            lpf_q: 0.0,
            prev_sym: Complex32::new(1.0, 0.0),
            bit_acc: 0.0,
            code_buf: 0,
            zero_run: 0,
            line_buf: String::new(),
        }
    }

    pub fn process(&mut self, audio: &[f32], out: &mut Vec<DigitalMessage>) {
        // Center carrier at 1500 Hz audio
        let step = TAU * 1500.0 / self.sample_rate;
        let bit_inc = 31.25 / self.sample_rate;

        for &x in audio {
            let (s, c) = self.phase.sin_cos();
            self.phase = (self.phase + step) % TAU;
            self.lpf_i += 0.004 * (x * c - self.lpf_i);
            self.lpf_q += 0.004 * (x * s - self.lpf_q);

            self.bit_acc += bit_inc;
            if self.bit_acc >= 1.0 {
                self.bit_acc -= 1.0;
                let sym = Complex32::new(self.lpf_i, self.lpf_q);
                let dot = sym.re * self.prev_sym.re + sym.im * self.prev_sym.im;
                let mag2 = sym.norm_sqr();
                self.prev_sym = sym;

                if mag2 < 1e-6 {
                    continue;
                }
                // No phase reversal => 1, phase reversal => 0
                let bit = if dot >= 0.0 { 1u16 } else { 0u16 };
                if bit == 0 {
                    self.zero_run += 1;
                    if self.zero_run == 2 && self.code_buf != 0 {
                        let code = self.code_buf >> 1;
                        if let Some(ch) = decode_varicode(code) {
                            if ch == '\n' || ch == '\r' || self.line_buf.len() >= 40 {
                                let txt = self.line_buf.trim().to_string();
                                self.line_buf.clear();
                                if !txt.is_empty() {
                                    out.push(DigitalMessage::decode("PSK31", txt));
                                }
                            } else {
                                self.line_buf.push(ch);
                            }
                        }
                        self.code_buf = 0;
                    } else if self.zero_run < 2 && self.code_buf != 0 {
                        self.code_buf <<= 1;
                    }
                } else {
                    self.zero_run = 0;
                    self.code_buf = (self.code_buf << 1) | 1;
                }
            }
        }
    }
}

fn decode_varicode(code: u16) -> Option<char> {
    Some(match code {
        0b1 => ' ', 0b11 => 'e', 0b101 => 't', 0b111 => 'o', 0b1011 => 'a',
        0b1101 => 'n', 0b1111 => 'i', 0b10101 => 's', 0b10111 => 'r', 0b11011 => 'h',
        0b11101 => 'l', 0b11111 => 'd', 0b101011 => 'c', 0b101101 => 'u', 0b101111 => 'm',
        0b110101 => 'f', 0b110111 => 'p', 0b111011 => 'g', 0b111101 => 'w', 0b111111 => 'y',
        0b1010101 => 'b', 0b1010111 => 'v', 0b1011011 => 'k', 0b1011101 => 'x',
        0b1110101 => 'T', 0b1110111 => 'E', 0b1101011 => 'S', 0b1101101 => 'A',
        0b10101011 => 'q', 0b10101101 => 'z', 0b1011111 => 'j',
        0b11101111 => '\n',
        _ => return None,
    })
}

// ============================================================================
// 5. POCSAG PAGER DECODER (512 / 1200 / 2400 baud 2-FSK)
// ============================================================================

const POCSAG_SYNC: u32 = 0x7CD2_15D8;
const POCSAG_IDLE: u32 = 0x7A89_C197;

pub struct PocsagDecoder {
    sample_rate: f32,
    baud: f32,
    dc_avg: f32,
    phase: f32,
    prev_sign: bool,
    shift_reg: u32,
    synced: bool,
    bit_idx: u8,
    word_idx: u8,
    cur_ric: u32,
    cur_func: u8,
    msg_bits: u32,
    msg_bit_cnt: u8,
    msg_text: String,
}

impl PocsagDecoder {
    pub fn new(sample_rate: f32, baud: f32) -> Self {
        Self {
            sample_rate,
            baud,
            dc_avg: 0.0,
            phase: 0.0,
            prev_sign: false,
            shift_reg: 0,
            synced: false,
            bit_idx: 0,
            word_idx: 0,
            cur_ric: 0,
            cur_func: 0,
            msg_bits: 0,
            msg_bit_cnt: 0,
            msg_text: String::new(),
        }
    }

    pub fn process(&mut self, fm_audio: &[f32], out: &mut Vec<DigitalMessage>) {
        let step = self.baud / self.sample_rate;
        for &s in fm_audio {
            self.dc_avg = self.dc_avg * 0.999 + s * 0.001;
            let sign = (s - self.dc_avg) >= 0.0;
            // Edge-aligned bit clock recovery
            if sign != self.prev_sign {
                self.prev_sign = sign;
                if self.phase < 0.5 {
                    self.phase += 0.08;
                } else {
                    self.phase -= 0.08;
                }
            }
            self.phase += step;
            if self.phase >= 1.0 {
                self.phase -= 1.0;
                let bit = if sign { 1u32 } else { 0u32 };
                self.shift_reg = (self.shift_reg << 1) | bit;
                self.handle_bit(out);
            }
        }
    }

    fn handle_bit(&mut self, out: &mut Vec<DigitalMessage>) {
        if !self.synced {
            if (self.shift_reg ^ POCSAG_SYNC).count_ones() <= 1
                || ((!self.shift_reg) ^ POCSAG_SYNC).count_ones() <= 1
            {
                self.synced = true;
                self.bit_idx = 0;
                self.word_idx = 0;
            }
            return;
        }

        self.bit_idx += 1;
        if self.bit_idx == 32 {
            self.bit_idx = 0;
            let word = self.shift_reg;
            if word == POCSAG_SYNC {
                self.word_idx = 0;
                return;
            }
            if word == POCSAG_IDLE {
                self.flush_msg(out);
            } else if (word & 0x8000_0000) == 0 {
                // Address codeword
                self.flush_msg(out);
                let frame = (self.word_idx / 2) as u32;
                let addr_hi = (word >> 13) & 0x3ffff;
                self.cur_ric = (addr_hi << 3) | (frame & 0x7);
                self.cur_func = ((word >> 11) & 0x3) as u8;
            } else {
                // Message codeword (20 data bits: bits 30..11)
                let data = (word >> 11) & 0x000f_ffff;
                for i in (0..20).rev() {
                    let b = (data >> i) & 1;
                    self.msg_bits |= b << self.msg_bit_cnt;
                    self.msg_bit_cnt += 1;
                    if self.msg_bit_cnt == 7 {
                        let ch = (self.msg_bits & 0x7f) as u8;
                        if ch.is_ascii_graphic() || ch == b' ' {
                            self.msg_text.push(ch as char);
                        }
                        self.msg_bits = 0;
                        self.msg_bit_cnt = 0;
                    }
                }
            }

            self.word_idx += 1;
            if self.word_idx >= 16 {
                self.flush_msg(out);
                self.synced = false;
            }
        }
    }

    fn flush_msg(&mut self, out: &mut Vec<DigitalMessage>) {
        if !self.msg_text.is_empty() && self.cur_ric != 0 {
            let txt = self.msg_text.trim().to_string();
            if !txt.is_empty() {
                out.push(DigitalMessage::with_meta(
                    "POCSAG",
                    Some(format!("RIC:{} F:{}", self.cur_ric, self.cur_func)),
                    None,
                    txt,
                    None,
                ));
            }
        }
        self.msg_text.clear();
        self.msg_bits = 0;
        self.msg_bit_cnt = 0;
    }
}

// ============================================================================
// 6. APRS / AX.25 1200 BAUD BELL 202 AFSK DECODER (Dire-Wolf-Style Multi-Slicer)
// ============================================================================

const APRS_DECIM: usize = 4; // 48 kHz -> 12 kHz (exact 10 samples/bit @ 1200 baud!)
const APRS_CORR_LEN: usize = 12; // 1.000 ms @ 12 kHz -> 1200 Hz & 2200 Hz exact orthogonal (df*T = 1.000)!
const APRS_TWIST_GAINS: [f32; 5] = [1.00, 0.54, 0.36, 0.74, 1.45];

struct AprsSlicer {
    space_gain: f32,
    lpf: Biquad,
    prev_tone: bool,
    bit_phase: f32,
    last_nrzi: bool,
    ones_cnt: u8,
    in_frame: bool,
    cur_byte: u8,
    cur_bit: u8,
    frame: Vec<u8>,
    bit_confs: Vec<f32>,
}

impl AprsSlicer {
    fn new(decim_rate: f32, space_gain: f32) -> Self {
        Self {
            space_gain,
            lpf: Biquad::lowpass(decim_rate, 850.0, 0.707),
            prev_tone: false,
            bit_phase: 0.0,
            last_nrzi: false,
            ones_cnt: 0,
            in_frame: false,
            cur_byte: 0,
            cur_bit: 0,
            frame: Vec::with_capacity(350),
            bit_confs: Vec::with_capacity(2800),
        }
    }

    fn reset(&mut self) {
        self.prev_tone = false;
        self.bit_phase = 0.0;
        self.last_nrzi = false;
        self.ones_cnt = 0;
        self.in_frame = false;
        self.cur_byte = 0;
        self.cur_bit = 0;
        self.frame.clear();
        self.bit_confs.clear();
    }

    /// Feed one 12 kHz matched-filter (mark_mag, space_mag) pair; returns decoded AX.25 frame bytes on valid FCS.
    fn push_mags(&mut self, mark_mag: f32, space_mag: f32, bit_step: f32) -> Option<Vec<u8>> {
        let sg = space_mag * self.space_gain;
        let norm_diff = (mark_mag - sg) / (mark_mag + sg + 1e-6);
        let smooth = self.lpf.process(norm_diff);
        let tone = smooth >= 0.0;

        // Proportional DPLL clock recovery (never hard-snaps on noisy zero-crossings!)
        if tone != self.prev_tone {
            self.prev_tone = tone;
            let err = 0.5 - self.bit_phase;
            let k = if self.in_frame { 0.25 } else { 0.55 };
            self.bit_phase = (self.bit_phase + err * k).clamp(0.0, 0.999);
        }

        self.bit_phase += bit_step;
        if self.bit_phase >= 1.0 {
            self.bit_phase -= 1.0;
            // NRZI: transition = 0, no transition = 1
            let bit = tone == self.last_nrzi;
            self.last_nrzi = tone;
            return self.handle_hdlc_bit(bit, smooth.abs());
        }
        None
    }

    fn handle_hdlc_bit(&mut self, bit: bool, conf: f32) -> Option<Vec<u8>> {
        if bit {
            self.ones_cnt += 1;
            if self.ones_cnt >= 7 {
                self.in_frame = false;
                self.frame.clear();
                self.bit_confs.clear();
                return None;
            }
        } else {
            if self.ones_cnt == 6 {
                // HDLC Flag 0x7E: its first 7 bits (0,1,1,1,1,1,1) sit in cur_byte (cur_bit == 7)
                // while all complete AX.25 payload + FCS bytes are already flushed into self.frame.
                let mut completed = None;
                if self.in_frame && self.frame.len() >= 18 && self.cur_bit == 7 {
                    completed = self.verify_or_fix_frame();
                }
                self.in_frame = true;
                self.frame.clear();
                self.bit_confs.clear();
                self.cur_byte = 0;
                self.cur_bit = 0;
                self.ones_cnt = 0;
                return completed;
            }
            if self.ones_cnt == 5 {
                // Stuffed zero -> discard
                self.ones_cnt = 0;
                return None;
            }
            self.ones_cnt = 0;
        }

        if self.in_frame {
            if self.frame.len() < 340 {
                if bit {
                    self.cur_byte |= 1 << self.cur_bit;
                }
                self.bit_confs.push(conf);
                self.cur_bit += 1;
                if self.cur_bit == 8 {
                    self.frame.push(self.cur_byte);
                    self.cur_byte = 0;
                    self.cur_bit = 0;
                }
            }
        }
        None
    }

    fn verify_or_fix_frame(&self) -> Option<Vec<u8>> {
        let len = self.frame.len();
        if len < 18 {
            return None;
        }
        let rx_fcs = u16::from_le_bytes([self.frame[len - 2], self.frame[len - 1]]);
        if crc16_ccitt(&self.frame[..len - 2]) == rx_fcs {
            return Some(self.frame.clone());
        }

        // Single-bit error recovery (Dire Wolf FIX_BITS=1) on lowest-confidence soft bits
        if len <= 330 && self.bit_confs.len() >= len * 8 {
            let total_bits = len * 8;
            let mut lowest: [(usize, f32); 4] = [(usize::MAX, f32::MAX); 4];
            for (idx, &c) in self.bit_confs[..total_bits].iter().enumerate() {
                if c < lowest[3].1 {
                    lowest[3] = (idx, c);
                    let mut j = 3;
                    while j > 0 && lowest[j].1 < lowest[j - 1].1 {
                        lowest.swap(j, j - 1);
                        j -= 1;
                    }
                }
            }
            let mut cand = self.frame.clone();
            for &(bit_pos, _) in &lowest {
                if bit_pos >= total_bits {
                    continue;
                }
                let byte_i = bit_pos / 8;
                let bit_i = bit_pos % 8;
                cand[byte_i] ^= 1 << bit_i;
                let fcs = u16::from_le_bytes([cand[len - 2], cand[len - 1]]);
                if crc16_ccitt(&cand[..len - 2]) == fcs && is_valid_ax25_header(&cand) {
                    return Some(cand);
                }
                cand[byte_i] ^= 1 << bit_i;
            }
        }
        None
    }
}

pub struct AprsDecoder {
    decim_rate: f32,
    hpf1: Biquad,
    hpf2: Biquad,
    lpf1: Biquad,
    lpf2: Biquad,
    decim_cnt: usize,
    ring: [f32; APRS_CORR_LEN],
    ring_idx: usize,
    cos1200: [f32; APRS_CORR_LEN],
    sin1200: [f32; APRS_CORR_LEN],
    cos2200: [f32; APRS_CORR_LEN],
    sin2200: [f32; APRS_CORR_LEN],
    slicers: Vec<AprsSlicer>,
    sample_clock: u64,
    recent_dedup: Vec<(u16, usize, u64)>,
}

impl AprsDecoder {
    pub fn new(sample_rate: f32) -> Self {
        let decim_rate = sample_rate / APRS_DECIM as f32;
        let mut cos1200 = [0.0f32; APRS_CORR_LEN];
        let mut sin1200 = [0.0f32; APRS_CORR_LEN];
        let mut cos2200 = [0.0f32; APRS_CORR_LEN];
        let mut sin2200 = [0.0f32; APRS_CORR_LEN];
        for k in 0..APRS_CORR_LEN {
            // Mild raised-cosine taper keeps exact 1200/2200 Hz orthogonality with low sidelobes
            let w = 0.85 - 0.15 * (TAU * k as f32 / (APRS_CORR_LEN - 1) as f32).cos();
            let a1 = TAU * 1200.0 * k as f32 / decim_rate;
            let a2 = TAU * 2200.0 * k as f32 / decim_rate;
            cos1200[k] = a1.cos() * w;
            sin1200[k] = a1.sin() * w;
            cos2200[k] = a2.cos() * w;
            sin2200[k] = a2.sin() * w;
        }
        let slicers = APRS_TWIST_GAINS
            .iter()
            .map(|&g| AprsSlicer::new(decim_rate, g))
            .collect();

        Self {
            decim_rate,
            // 4th-order Butterworth 680 Hz HPF + 2750 Hz LPF @ 48 kHz (strips DC, CTCSS & FM hiss)
            hpf1: Biquad::highpass(sample_rate, 680.0, 0.5412),
            hpf2: Biquad::highpass(sample_rate, 680.0, 1.3066),
            lpf1: Biquad::lowpass(sample_rate, 2_750.0, 0.5412),
            lpf2: Biquad::lowpass(sample_rate, 2_750.0, 1.3066),
            decim_cnt: 0,
            ring: [0.0; APRS_CORR_LEN],
            ring_idx: 0,
            cos1200,
            sin1200,
            cos2200,
            sin2200,
            slicers,
            sample_clock: 0,
            recent_dedup: Vec::with_capacity(16),
        }
    }

    pub fn reset(&mut self) {
        self.decim_cnt = 0;
        self.ring = [0.0; APRS_CORR_LEN];
        self.ring_idx = 0;
        for s in &mut self.slicers {
            s.reset();
        }
    }

    pub fn process(&mut self, fm_audio: &[f32], out: &mut Vec<DigitalMessage>) {
        let bit_step = 1200.0 / self.decim_rate;

        for &raw in fm_audio {
            // 4th-order 680-2750 Hz bandpass at 48 kHz before 4x decimation
            let hp = self.hpf2.process(self.hpf1.process(raw));
            let bp = self.lpf2.process(self.lpf1.process(hp));

            self.decim_cnt += 1;
            if self.decim_cnt < APRS_DECIM {
                continue;
            }
            self.decim_cnt = 0;
            self.sample_clock = self.sample_clock.wrapping_add(1);

            self.ring[self.ring_idx] = bp;
            self.ring_idx = (self.ring_idx + 1) % APRS_CORR_LEN;

            // Exact 1.0 ms quadrature matched filter for Mark (1200 Hz) and Space (2200 Hz)
            let mut m_i = 0.0f32;
            let mut m_q = 0.0f32;
            let mut s_i = 0.0f32;
            let mut s_q = 0.0f32;
            for k in 0..APRS_CORR_LEN {
                let s = self.ring[(self.ring_idx + k) % APRS_CORR_LEN];
                m_i += s * self.cos1200[k];
                m_q += s * self.sin1200[k];
                s_i += s * self.cos2200[k];
                s_q += s * self.sin2200[k];
            }
            let mark_mag = (m_i * m_i + m_q * m_q).sqrt();
            let space_mag = (s_i * s_i + s_q * s_q).sqrt();

            // Feed all 5 twist-equalized slicers in parallel and deduplicate identical AX.25 packets
            let mut decoded_frames: Vec<Vec<u8>> = Vec::new();
            for slicer in &mut self.slicers {
                if let Some(frame) = slicer.push_mags(mark_mag, space_mag, bit_step) {
                    decoded_frames.push(frame);
                }
            }
            for frame in decoded_frames {
                self.emit_ax25_dedup(&frame, out);
            }
        }
    }

    fn emit_ax25_dedup(&mut self, frame: &[u8], out: &mut Vec<DigitalMessage>) {
        let len = frame.len();
        if len < 18 {
            return;
        }
        let fcs = u16::from_le_bytes([frame[len - 2], frame[len - 1]]);
        let now = self.sample_clock;
        // Drop entries older than 1.5 seconds (18,000 samples @ 12 kHz)
        let dedup_win = (self.decim_rate * 1.5) as u64;
        self.recent_dedup
            .retain(|&(_, _, t)| now.saturating_sub(t) < dedup_win);
        if self
            .recent_dedup
            .iter()
            .any(|&(prev_fcs, prev_len, _)| prev_fcs == fcs && prev_len == len)
        {
            return;
        }
        if self.recent_dedup.len() >= 16 {
            self.recent_dedup.remove(0);
        }
        self.recent_dedup.push((fcs, len, now));

        parse_ax25_frame(frame, out);
    }
}

fn is_valid_ax25_header(frame: &[u8]) -> bool {
    let len = frame.len();
    if len < 18 {
        return false;
    }
    // Check dst & src callsign bytes are valid shifted uppercase ASCII or space
    for &b in frame[0..6].iter().chain(frame[7..13].iter()) {
        let ch = b >> 1;
        if !(ch == b' ' || ch.is_ascii_uppercase() || ch.is_ascii_digit()) {
            return false;
        }
    }
    // Walk address field to find end-of-address bit (LSB == 1)
    let mut idx = 14usize;
    let mut hops = 0usize;
    while (frame[idx - 1] & 1) == 0 {
        if idx + 7 > len - 2 || hops >= 8 {
            return false;
        }
        idx += 7;
        hops += 1;
    }
    if idx + 2 > len - 2 {
        return false;
    }
    // Standard APRS UI frame has Control = 0x03 (UI) and PID = 0xF0 (No Layer 3)
    let ctrl = frame[idx];
    let pid = frame[idx + 1];
    ctrl == 0x03 && (pid == 0xF0 || pid == 0xCF || pid == 0xCC)
}

fn parse_ax25_frame(frame: &[u8], out: &mut Vec<DigitalMessage>) {
    let len = frame.len();
    if len < 18 {
        return;
    }
    let dst = ax25_callsign(&frame[0..7]);
    let src = ax25_callsign(&frame[7..14]);
    if src.is_empty() || dst.is_empty() {
        return;
    }
    let mut via_list = Vec::new();
    let mut idx = 14;
    while idx + 7 <= len - 2 && (frame[idx - 1] & 1) == 0 {
        let digi = ax25_callsign(&frame[idx..idx + 7]);
        let heard = (frame[idx + 6] & 0x80) != 0;
        if !digi.is_empty() {
            via_list.push(if heard { format!("{}*", digi) } else { digi });
        }
        idx += 7;
    }
    let target_path = if via_list.is_empty() {
        dst
    } else {
        format!("{} via {}", dst, via_list.join(","))
    };
    // Skip Control + PID bytes
    if idx + 2 < len - 2 {
        let info = String::from_utf8_lossy(&frame[idx + 2..len - 2])
            .trim_end_matches(['\r', '\n', '\0'])
            .to_string();
        if !info.is_empty() {
            out.push(DigitalMessage::with_meta(
                "APRS",
                Some(src),
                Some(target_path),
                info,
                None,
            ));
        }
    }
}

fn ax25_callsign(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in &bytes[0..6] {
        let ch = (b >> 1) as char;
        if ch != ' ' && ch.is_ascii_alphanumeric() {
            s.push(ch);
        }
    }
    let ssid = (bytes[6] >> 1) & 0x0f;
    if ssid > 0 {
        s.push_str(&format!("-{}", ssid));
    }
    s
}

fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xffff;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x8408;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

// (M17 4FSK + Codec2 3200 full native voice decoder now lives in `src/dsp/digital/m17.rs`.)

// ============================================================================
// 8. TETRA pi/4-DQPSK BURST & SIGNAL ANALYZER
// ============================================================================

// (TETRA π/4-DQPSK PHY, TDMA 4-slot tracker & BSCH Colour Code decoder live in `src/dsp/digital/tetra.rs`)

// ============================================================================
// 9. ADS-B 1090 MHz MODE-S DF17 NATIVE DECODER
// ============================================================================

const ADSB_CHARSET: &[u8] = b"#ABCDEFGHIJKLMNOPQRSTUVWXYZ##### ###############0123456789######";

pub struct AdsbDecoder {
    mag_lut: Vec<u16>,
}

impl AdsbDecoder {
    pub fn new() -> Self {
        let mut mag_lut = vec![0u16; 256 * 256];
        for i in 0..256usize {
            for q in 0..256usize {
                let di = i as f32 - 127.5;
                let dq = q as f32 - 127.5;
                mag_lut[i * 256 + q] = (di * di + dq * dq).sqrt().round() as u16;
            }
        }
        Self { mag_lut }
    }

    pub fn process_raw_iq(&self, raw_iq: &[u8], out: &mut Vec<DigitalMessage>) {
        let n = raw_iq.len() / 2;
        if n < 260 {
            return;
        }
        let mut mag = Vec::with_capacity(n);
        for k in 0..n {
            let idx = (raw_iq[k * 2] as usize) * 256 + (raw_iq[k * 2 + 1] as usize);
            mag.push(self.mag_lut[idx]);
        }

        let mut i = 0;
        let limit = n.saturating_sub(240);
        while i < limit {
            // Mode-S 8 us preamble at 2 MSPS (16 samples): pulses at 0, 2, 7, 9
            if mag[i] > mag[i + 1]
                && mag[i + 1] < mag[i + 2]
                && mag[i + 2] > mag[i + 3]
                && mag[i + 3] < mag[i]
                && mag[i + 4] < mag[i]
                && mag[i + 5] < mag[i]
                && mag[i + 6] < mag[i]
                && mag[i + 7] > mag[i + 8]
                && mag[i + 8] < mag[i + 9]
                && mag[i + 9] > mag[i + 6]
            {
                let high = (mag[i] + mag[i + 2] + mag[i + 7] + mag[i + 9]) / 4;
                if high > 28
                    && mag[i + 11] < high / 2
                    && mag[i + 12] < high / 2
                    && mag[i + 13] < high / 2
                    && mag[i + 14] < high / 2
                {
                    let mut bytes = [0u8; 14];
                    for b in 0..112 {
                        let p = i + 16 + b * 2;
                        if mag[p] > mag[p + 1] {
                            bytes[b / 8] |= 1 << (7 - (b % 8));
                        }
                    }
                    let df = bytes[0] >> 3;
                    if df == 17 && adsb_crc24(&bytes) == 0 {
                        let icao = ((bytes[1] as u32) << 16)
                            | ((bytes[2] as u32) << 8)
                            | (bytes[3] as u32);
                        let tc = bytes[4] >> 3;
                        let info = if (1..=4).contains(&tc) {
                            let mut cs = String::with_capacity(8);
                            let c0 = (bytes[5] >> 2) & 0x3f;
                            let c1 = ((bytes[5] & 0x03) << 4) | (bytes[6] >> 4);
                            let c2 = ((bytes[6] & 0x0f) << 2) | (bytes[7] >> 6);
                            let c3 = bytes[7] & 0x3f;
                            let c4 = (bytes[8] >> 2) & 0x3f;
                            let c5 = ((bytes[8] & 0x03) << 4) | (bytes[9] >> 4);
                            let c6 = ((bytes[9] & 0x0f) << 2) | (bytes[10] >> 6);
                            let c7 = bytes[10] & 0x3f;
                            for c in [c0, c1, c2, c3, c4, c5, c6, c7] {
                                cs.push(ADSB_CHARSET[c as usize] as char);
                            }
                            format!("Aircraft Callsign: {}", cs.trim())
                        } else {
                            format!("DF17 TypeCode {} Frame", tc)
                        };
                        out.push(DigitalMessage::with_meta(
                            "ADS-B",
                            Some(format!("ICAO:{:06X}", icao)),
                            None,
                            info,
                            None,
                        ));
                        i += 240;
                        continue;
                    }
                }
            }
            i += 1;
        }
    }
}

fn adsb_crc24(msg: &[u8; 14]) -> u32 {
    const POLY: u32 = 0x01ff_f409;
    let mut crc: u32 = 0;
    for &b in msg {
        crc ^= (b as u32) << 16;
        for _ in 0..8 {
            if (crc & 0x80_0000) != 0 {
                crc = ((crc << 1) ^ POLY) & 0xff_ffff;
            } else {
                crc = (crc << 1) & 0xff_ffff;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_morse_and_ax25_helpers() {
        assert_eq!(decode_morse("-.-."), Some('C'));
        assert_eq!(decode_morse("--.-"), Some('Q'));
        assert_eq!(decode_morse("...--"), Some('3'));

        let call = [b'S' << 1, b'P' << 1, b'9' << 1, b'A' << 1, b'B' << 1, b'C' << 1, (9 << 1)];
        assert_eq!(ax25_callsign(&call), "SP9ABC-9");

        // Known valid ADS-B DF17 Mode-S frame (CRC24 == 0)
        let adsb_frame: [u8; 14] = [
            0x8D, 0x48, 0x40, 0xD6, 0x20, 0x2C, 0xC3, 0x71, 0xC3, 0x2C, 0xE0, 0x57, 0x60, 0x98,
        ];
        assert_eq!(adsb_crc24(&adsb_frame), 0);
    }

    #[test]
    fn test_rds_full_phy_and_iec62106_decode() {
        // Encode a valid 26-bit IEC 62106 RDS block: (info16 << 10) | (crc10 ^ offset)
        let encode_block = |info: u16, offset: u16| -> u32 {
            let shifted = (info as u32) << 10;
            let crc = rds_crc_remainder(shifted);
            shifted | ((crc ^ offset) as u32)
        };

        // Verify CRC offset words + IEC 62106 1-bit & 2-bit burst Forward Error Correction!
        let b_a = encode_block(0x3201, RDS_OFFSET_A);
        let b_b = encode_block(0x0540, RDS_OFFSET_B);
        let b_c = encode_block(0xE000, RDS_OFFSET_C);
        let b_d = encode_block(u16::from_be_bytes([b'M', b'A']), RDS_OFFSET_D);
        assert_eq!(rds_crc_remainder(b_a), RDS_OFFSET_A);
        assert_eq!(rds_crc_remainder(b_b), RDS_OFFSET_B);
        assert_eq!(rds_crc_remainder(b_c), RDS_OFFSET_C);
        assert_eq!(rds_crc_remainder(b_d), RDS_OFFSET_D);
        // Flip 1 bit and 2 adjacent bits in info word — FEC must recover exact original 16-bit data!
        assert_eq!(rds_check_and_correct(b_a ^ (1 << 17), 0), Some((0x3201, false)));
        assert_eq!(rds_check_and_correct(b_d ^ (0b11 << 14), 3), Some((u16::from_be_bytes([b'M', b'A']), false)));
        assert_eq!(rds_check_and_correct(b_a, 0), Some((0x3201, true)));

        // Build bitstream of 4 Group-0A groups spelling PS="MANDARIN" (PI=0x3201, PTY=10 Pop)
        let ps_pairs = [*b"MA", *b"ND", *b"AR", *b"IN"];
        let mut bits: Vec<u8> = Vec::new();
        for _repeat in 0..8 {
            for (seg, pair) in ps_pairs.iter().enumerate() {
                let g_a = encode_block(0x3201, RDS_OFFSET_A);
                // Group 0A: type=0, ver=0, TP=1 (0x0400), PTY=10 (10<<5=0x0140), addr=seg
                let g_b = encode_block(0x0400 | (10 << 5) | (seg as u16), RDS_OFFSET_B);
                let g_c = encode_block(0xE119, RDS_OFFSET_C); // AF code 25 => 90.0 MHz
                let g_d = encode_block(u16::from_be_bytes(*pair), RDS_OFFSET_D);
                for blk in [g_a, g_b, g_c, g_d] {
                    for shift in (0..26).rev() {
                        bits.push(((blk >> shift) & 1) as u8);
                    }
                }
            }
        }

        // Differential encode + Manchester biphase modulate onto 57 kHz BPSK at 240 kSPS WFM baseband!
        let sr = 240_000.0f32;
        let samples_per_bit = sr / 1187.5;
        let total_samples = (bits.len() as f32 * samples_per_bit) as usize;
        let mut mpx = Vec::with_capacity(total_samples);
        let mut diff_bits = Vec::with_capacity(bits.len());
        let mut prev = 0u8;
        for &b in &bits {
            prev ^= b;
            diff_bits.push(prev);
        }

        let phase_offset = 0.73f32; // arbitrary RF/IF phase offset to prove Costas locks cleanly!
        for n in 0..total_samples {
            let t = n as f32 / sr;
            let bit_f = n as f32 / samples_per_bit;
            let bit_idx = (bit_f as usize).min(diff_bits.len() - 1);
            let frac = bit_f - (bit_idx as f32);
            let b_val = if diff_bits[bit_idx] == 1 { 1.0f32 } else { -1.0f32 };
            let manchester = if frac < 0.5 { b_val } else { -b_val };

            // Realistic composite MPX: strong 1 kHz audio + 19 kHz pilot + 38 kHz stereo + weak 5% RDS!
            let audio = 0.65 * (TAU * 1000.0 * t).sin();
            let pilot = 0.10 * (TAU * 19_000.0 * t).sin();
            let stereo = 0.25 * (TAU * 2500.0 * t).sin() * (TAU * 38_000.0 * t).sin();
            let rds = 0.05 * manchester * (TAU * 57_000.0 * t + phase_offset).cos();
            mpx.push(audio + pilot + stereo + rds);
        }

        let mut dec = RdsDecoder::new(sr);
        let mut msgs = Vec::new();
        dec.process_coherent(&mpx, &[], true, &mut msgs);
        let snap = dec.snapshot(true);
        assert!(snap.synced, "RDS failed to lock on synthetic 57 kHz BPSK MPX!");
        assert_eq!(snap.pi.as_deref(), Some("3201"));
        assert_eq!(snap.ps, "MANDARIN");
        assert_eq!(snap.pty_code, 10);
        assert!(snap.tp);
    }

    #[test]
    fn test_aprs_bell202_flat_preemph_and_noisy_end_to_end() {
        // Build a real AX.25 UI APRS packet:
        // SP5XYZ-9 > APRS via WIDE1-1,WIDE2-1 :!5213.78N/02100.73E>MandarinSDR Test
        let encode_addr = |call: &str, ssid: u8, last: bool| -> [u8; 7] {
            let mut out = [b' ' << 1; 7];
            for (i, b) in call.bytes().take(6).enumerate() {
                out[i] = b << 1;
            }
            out[6] = 0x60 | ((ssid & 0x0F) << 1) | if last { 1 } else { 0 };
            out
        };
        let mut ax = Vec::new();
        ax.extend_from_slice(&encode_addr("APRS", 0, false));
        ax.extend_from_slice(&encode_addr("SP5XYZ", 9, false));
        ax.extend_from_slice(&encode_addr("WIDE1", 1, false));
        ax.extend_from_slice(&encode_addr("WIDE2", 1, true));
        ax.push(0x03); // UI Control
        ax.push(0xF0); // PID no Layer 3
        let payload = b"!5213.78N/02100.73E>MandarinSDR Test";
        ax.extend_from_slice(payload);
        let fcs = crc16_ccitt(&ax);
        ax.extend_from_slice(&fcs.to_le_bytes());

        // HDLC framing: 20 preamble flags 0x7E + bit-stuffed body + 6 closing flags 0x7E
        let mut hdlc_bits = Vec::new();
        for _ in 0..20 {
            for b in 0..8 {
                hdlc_bits.push((0x7E >> b) & 1);
            }
        }
        let mut ones = 0u8;
        for &byte in &ax {
            for b in 0..8 {
                let bit = (byte >> b) & 1;
                hdlc_bits.push(bit);
                if bit == 1 {
                    ones += 1;
                    if ones == 5 {
                        hdlc_bits.push(0); // bit stuffing
                        ones = 0;
                    }
                } else {
                    ones = 0;
                }
            }
        }
        for _ in 0..6 {
            for b in 0..8 {
                hdlc_bits.push((0x7E >> b) & 1);
            }
        }

        // Synthesize continuous-phase Bell 202 AFSK (1200 Hz Mark / 2200 Hz Space) @ 48 kSPS
        let synth_afsk = |space_twist: f32, dc_off: f32, ctcss_amp: f32, noise_amp: f32| -> Vec<f32> {
            let sr = 48_000.0f32;
            let spb = 40usize; // 48000 / 1200 = 40
            let mut audio = vec![dc_off; 4000];
            let mut nrzi_tone = true;
            let mut ph = 0.0f32;
            let mut seed = 0x1357_9BDFu32;
            let mut next_n = || -> f32 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (((seed >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0) * noise_amp
            };
            let mut sample_idx = 0usize;
            for &bit in &hdlc_bits {
                if bit == 0 {
                    nrzi_tone = !nrzi_tone;
                }
                let (freq, amp) = if nrzi_tone {
                    (1200.0f32, 0.25f32)
                } else {
                    (2200.0f32, 0.25f32 * space_twist)
                };
                let dph = TAU * freq / sr;
                for _ in 0..spb {
                    let t = sample_idx as f32 / sr;
                    let sub = ctcss_amp * (TAU * 100.0 * t).sin();
                    let hiss = next_n();
                    audio.push(dc_off + sub + amp * ph.sin() + hiss);
                    ph = (ph + dph) % TAU;
                    sample_idx += 1;
                }
            }
            audio.extend(std::iter::repeat(dc_off).take(4000));
            audio
        };

        // Case 1: Flat AFSK (0 dB twist) + DC offset
        let mut dec1 = AprsDecoder::new(48_000.0);
        let mut msgs1 = Vec::new();
        dec1.process(&synth_afsk(1.0, 0.35, 0.0, 0.01), &mut msgs1);
        assert_eq!(msgs1.len(), 1, "Flat AFSK should decode exactly 1 deduplicated APRS packet");
        assert_eq!(msgs1[0].source.as_deref(), Some("SP5XYZ-9"));
        assert_eq!(msgs1[0].target.as_deref(), Some("APRS via WIDE1-1,WIDE2-1"));
        assert_eq!(msgs1[0].text, "!5213.78N/02100.73E>MandarinSDR Test");

        // Case 2: Standard FM pre-emphasized APRS (+6 dB = 2.0x Space twist) + 100 Hz CTCSS + noise!
        let mut dec2 = AprsDecoder::new(48_000.0);
        let mut msgs2 = Vec::new();
        dec2.process(&synth_afsk(2.0, -0.20, 0.15, 0.04), &mut msgs2);
        assert_eq!(msgs2.len(), 1, "Pre-emphasized (+6 dB twist) FM APRS must decode cleanly!");
        assert_eq!(msgs2[0].source.as_deref(), Some("SP5XYZ-9"));
        assert_eq!(msgs2[0].text, "!5213.78N/02100.73E>MandarinSDR Test");

        // Case 3: Heavy over-emphasized handheld (+9 dB = 2.8x Space twist)!
        let mut dec3 = AprsDecoder::new(48_000.0);
        let mut msgs3 = Vec::new();
        dec3.process(&synth_afsk(2.8, 0.10, 0.10, 0.03), &mut msgs3);
        assert_eq!(msgs3.len(), 1, "Heavy (+9 dB twist) handheld APRS must decode cleanly!");
        assert_eq!(msgs3[0].source.as_deref(), Some("SP5XYZ-9"));
    }

    #[test]
    fn test_rtty_rejects_noise_and_decodes_clean_signal() {
        let sr = 48_000.0f32;
        let mut rng: u64 = 0x1234_5678_9ABC_DEF0;
        let mut next_noise = || -> f32 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u = ((rng >> 33) as f32) / ((1u64 << 31) as f32) - 1.0;
            u
        };

        // 1. 15 seconds of loud AGC-normalized white noise (RMS ~0.35) MUST emit ZERO garbage!
        let mut dec_noise = RttyDecoder::new(sr);
        let mut noise_msgs = Vec::new();
        let mut noise_buf = vec![0.0f32; 48_000 * 15];
        for s in &mut noise_buf {
            *s = next_noise() * 0.6;
        }
        dec_noise.process(&noise_buf, &mut noise_msgs);
        assert!(
            noise_msgs.is_empty(),
            "RTTY decoder emitted noise garbage: {:?}",
            noise_msgs
        );

        // 2. 6 seconds of steady unmodulated heterodyne carrier at 2125 Hz + noise MUST emit ZERO garbage!
        let mut dec_het = RttyDecoder::new(sr);
        let mut het_msgs = Vec::new();
        let mut het_buf = Vec::with_capacity(48_000 * 6);
        for n in 0..(48_000 * 6) {
            let t = n as f32 / sr;
            het_buf.push(0.35 * (TAU * 2125.0 * t).sin() + 0.12 * next_noise());
        }
        dec_het.process(&het_buf, &mut het_msgs);
        assert!(
            het_msgs.is_empty(),
            "RTTY decoder emitted garbage on steady carrier: {:?}",
            het_msgs
        );

        // 3. Synthetic 45.45 baud 170 Hz shift RTTY message in HF noise MUST decode cleanly!
        let spb = (sr / 45.45).round() as usize;
        let mut encode_rtty_text = |text: &str| -> Vec<f32> {
            let mut bits: Vec<bool> = Vec::new(); // true = Mark (2125), false = Space (2295)
            // Leading Mark idle (400 ms)
            for _ in 0..18 {
                bits.push(true);
            }
            let mut push_code = |code: u8| {
                bits.push(false); // Start bit (Space)
                for b in 0..5 {
                    bits.push(((code >> b) & 1) != 0);
                }
                bits.push(true); // Stop bit 1 (Mark)
                bits.push(true); // Stop bit 1.5/2 (Mark)
            };
            push_code(0x1f); // LTRS
            let mut in_figs = false;
            for ch in text.chars() {
                if let Some(pos) = BAUDOT_LTRS.iter().position(|&c| c == ch) {
                    if in_figs && ch != ' ' && ch != '\r' && ch != '\n' {
                        push_code(0x1f);
                        in_figs = false;
                    }
                    push_code(pos as u8);
                    if ch == ' ' {
                        in_figs = false;
                    }
                } else if let Some(pos) = BAUDOT_FIGS.iter().position(|&c| c == ch) {
                    if !in_figs {
                        push_code(0x1b);
                        in_figs = true;
                    }
                    push_code(pos as u8);
                }
            }
            // Trailing Mark idle
            for _ in 0..30 {
                bits.push(true);
            }
            let mut out = Vec::with_capacity(bits.len() * spb);
            let mut ph = 0.0f32;
            for b in bits {
                let freq = if b { 2125.0 } else { 2295.0 };
                let dph = TAU * freq / sr;
                for _ in 0..spb {
                    ph = (ph + dph) % TAU;
                    out.push(0.28 * ph.sin() + 0.14 * next_noise());
                }
            }
            out
        };

        let mut dec_sig = RttyDecoder::new(sr);
        let mut sig_msgs = Vec::new();
        let sig_audio = encode_rtty_text("CQ CQ DE SP9ABC JO90 K\r\n");
        dec_sig.process(&sig_audio, &mut sig_msgs);
        let joined: String = sig_msgs.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join(" ");
        assert!(
            joined.contains("CQ CQ DE SP9ABC JO90 K"),
            "RTTY decoder failed to decode valid noisy signal, got: {:?}",
            sig_msgs
        );
        assert_eq!(
            sig_msgs.last().and_then(|m| m.source.as_deref()),
            Some("SP9ABC"),
            "Expected extracted callsign SP9ABC"
        );
    }
}
