//! Native Pure-Rust NXDN (NXDN48 6.25 kHz & NXDN96 12.5 kHz) 4FSK + AMBE+2 Voice Decoder.
//!
//! Decodes live NXDN digital voice (Kenwood NEXEDGE / Icom IDAS / Ham NXDN reflectors) directly
//! inside MandarinSDR with zero external tools:
//! - Dual-rate simultaneous hunting: **NXDN48** (2400 sym/s, 20 sps) AND **NXDN96** (4800 sym/s, 10 sps)
//! - Root Raised Cosine (alpha = 0.2) matched filtering + 10-symbol FSW (`0xCDF59`) lock
//! - Official 9-bit PN95 physical scrambler (`x^9 + x^5 + 1`, seed `0x0E4`)
//! - LICH parity & steal-option decode (`STEAL_NONE`, `STEAL_FACCH1_1`, `STEAL_FACCH1_2`)
//! - Full SACCH decoder (`PERM_12_5` deinterleave -> depuncture -> K=5 Viterbi -> CRC-6) for
//!   superframe boundary sync (`SR = 3..0`), RAN, and Layer 3 `VCALL` Cipher/KeyID/Src/Dst metadata
//! - Standard NXDN 15-bit LFSR Basic Scrambler (`key 1..=32767`, `x^15 + x^14 + 1` on 49-bit AMBE+2)
//! - Exact NXDN `nW/nX/nY/nZ` AMBE+2 deinterleave -> `blip25-vocoder::halfrate::frame::decode_code_vectors`
//!   -> `Vocoder(Rate::HalfRate2450x2450)` + Classical enhancement -> 48 kHz audio!

use blip25_vocoder::halfrate::frame::{decode_code_vectors, pack_natural, unpack_natural};
use blip25_vocoder::vocoder::{FrameStatus, Rate, Vocoder, FRAME_SAMPLES};

use super::voice_common::{
    dibit_to_symbol, symbol_to_dibit, warm_vocoder_enhancement, RrcFilter, VoiceAudioOut,
    VoiceAudioParams,
};
use super::DigitalMessage;

const FSW_SYMS: usize = 10; // 20-bit NXDN Frame Sync Word = 0xCDF59
const NXDN_FSW: u32 = 0xCDF59;
#[cfg(test)]
const FRAME_SYMS: usize = 192; // 10 FSW + 8 LICH + 30 SACCH + 144 VCH (4 x 36 dibits)

/// Official NXDN AMBE+2 36-dibit -> (c0[24], c1[23], c2[11], c3[14]) deinterleave tables
/// (from DSD / DSD-FME `nxdn_voice.c` / NXDN Common Air Interface Part 1-A).
const NW: [usize; 36] = [
    0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1,
    0, 1, 0, 1, 0, 2, 0, 2, 0, 2, 0, 2, 0, 2, 0, 2, 0, 2,
];
const NX: [usize; 36] = [
    23, 10, 22, 9, 21, 8, 20, 7, 19, 6, 18, 5, 17, 4, 16, 3, 15, 2,
    14, 1, 13, 0, 12, 10, 11, 9, 10, 8, 9, 7, 8, 6, 7, 5, 6, 4,
];
const NY: [usize; 36] = [
    0, 2, 0, 2, 0, 2, 0, 2, 0, 3, 0, 3, 1, 3, 1, 3, 1, 3,
    1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3,
];
const NZ: [usize; 36] = [
    5, 3, 4, 2, 3, 1, 2, 0, 1, 13, 0, 12, 22, 11, 21, 10, 20, 9,
    19, 8, 18, 7, 17, 6, 16, 5, 15, 4, 14, 3, 13, 2, 12, 1, 11, 0,
];

fn build_fsw_template() -> ([f32; FSW_SYMS], f32, f32) {
    let mut raw = [0.0f32; FSW_SYMS];
    for i in 0..FSW_SYMS {
        let shift = (FSW_SYMS - 1 - i) * 2;
        raw[i] = dibit_to_symbol(((NXDN_FSW >> shift) & 3) as u8);
    }
    let mean = raw.iter().sum::<f32>() / FSW_SYMS as f32;
    let var: f32 = raw.iter().map(|&v| (v - mean) * (v - mean)).sum();
    let inv_std = 1.0 / var.sqrt().max(1e-6);
    let mut norm = [0.0f32; FSW_SYMS];
    for i in 0..FSW_SYMS {
        norm[i] = (raw[i] - mean) * inv_std;
    }
    (norm, mean, var)
}

/// Official NXDN PN95 scrambler mask (182 symbols after FSW, polynomial x^9 + x^5 + 1, seed 0x0E4).
fn build_nxdn_pn95() -> [u8; 182] {
    let mut out = [0u8; 182];
    let mut lfsr: u16 = 0x0E4;
    for slot in &mut out {
        *slot = (lfsr & 1) as u8;
        let fb = ((lfsr >> 4) ^ lfsr) & 1;
        lfsr = (lfsr >> 1) | (fb << 8);
    }
    out
}

/// Advance the NXDN 15-bit Basic Scrambler LFSR by `steps` bits without XORing audio
/// (used to keep LFSR phase-locked across stolen FACCH1 voice sub-frames).
#[inline]
fn advance_nxdn_scrambler(lfsr: &mut u16, steps: usize) {
    let mut reg = *lfsr & 0x7FFF;
    if reg == 0 {
        return;
    }
    for _ in 0..steps {
        let fb = ((reg >> 1) ^ reg) & 1;
        reg = (reg >> 1) | (fb << 14);
    }
    *lfsr = reg & 0x7FFF;
}

/// Apply standard NXDN 15-bit LFSR Basic Scrambler (symmetric XOR on 49-bit AMBE+2 natural payload).
/// Exact match to NXDN CAI / Kenwood NEXEDGE / Icom IDAS / DSD-FME `LFSRN`.
fn apply_nxdn_scrambler_49(info: &mut [u16; 4], lfsr: &mut u16) {
    let mut reg = *lfsr & 0x7FFF;
    if reg == 0 {
        return;
    }
    let mut nat = pack_natural(info);
    for i in 0..49usize {
        let pn = (reg & 1) as u8;
        let fb = ((reg >> 1) ^ reg) & 1;
        reg = (reg >> 1) | (fb << 14);
        if pn != 0 {
            nat[i / 8] ^= 1u8 << (7 - (i % 8));
        }
    }
    *lfsr = reg & 0x7FFF;
    *info = unpack_natural(&nat);
}

/// NXDN CRC-6 over 26 SACCH info bits (polynomial x^6 + x^5 + x^2 + x + 1 -> 0x27, init 0x3F).
fn nxdn_crc6(bits26: &[u8; 26]) -> u8 {
    let mut crc: u8 = 0x3F;
    for &b in bits26 {
        let msb = (crc >> 5) & 1;
        crc = (crc << 1) & 0x3F;
        if (msb ^ (b & 1)) != 0 {
            crc ^= 0x27;
        }
    }
    crc
}

/// Decode 30 SACCH dibits (60 channel bits) -> (SR 0..=3, RAN 0..=63, 18-bit L3 fragment) if CRC-6 passes.
/// Pipeline: PERM_12_5 deinterleave -> depuncture (12 erasures at idx % 6 == 5) -> 16-state K=5 Viterbi -> CRC-6.
fn decode_nxdn_sacch(sacch_dibits: &[u8]) -> Option<(u8, u8, [u8; 18])> {
    if sacch_dibits.len() < 30 {
        return None;
    }
    // Unpack 30 dibits -> 60 bits MSB-first
    let mut rx60 = [0u8; 60];
    for i in 0..30 {
        rx60[i * 2] = (sacch_dibits[i] >> 1) & 1;
        rx60[i * 2 + 1] = sacch_dibits[i] & 1;
    }

    // Deinterleave 12x5 block matrix (PERM_12_5)
    let mut deint = [0u8; 60];
    for row in 0..5 {
        for col in 0..12 {
            deint[row * 12 + col] = rx60[col * 5 + row];
        }
    }

    // Depuncture 60 bits -> 72 ternary symbols (0, 1, or 2 = punctured erasure)
    // Punctured positions: 5, 11, 17, 23, 29, 35, 41, 47, 53, 59, 65, 71 (idx % 6 == 5)
    let mut depunc = [2u8; 72];
    let mut src = 0usize;
    for dst in 0..72 {
        if dst % 6 != 5 {
            depunc[dst] = deint[src];
            src += 1;
        }
    }

    // 16-state K=5 Viterbi decoder (G1 = 0x19 = 1+D^3+D^4, G2 = 0x17 = 1+D+D^2+D^4), 36 steps
    const INF: u16 = 0x3FFF;
    let mut metrics = [INF; 16];
    metrics[0] = 0;
    let mut prev_state = [[0u8; 16]; 36];
    let mut prev_bit = [[0u8; 16]; 36];

    for step in 0..36 {
        let r0 = depunc[step * 2];
        let r1 = depunc[step * 2 + 1];
        let mut next = [INF; 16];
        for s in 0..16usize {
            let cur_m = metrics[s];
            if cur_m >= INF {
                continue;
            }
            // Last 4 steps are forced zero tail bits
            let max_b = if step >= 32 { 1 } else { 2 };
            for b in 0..max_b {
                // 5-bit register: bit 4 = input b, bits 3..0 = state s (s3=D, s2=D^2, s1=D^3, s0=D^4)
                let reg = ((b as u8) << 4) | (s as u8);
                let g1 = ((reg >> 4) ^ (reg >> 1) ^ reg) & 1; // 1 + D^3 + D^4 (0x19)
                let g2 = ((reg >> 4) ^ (reg >> 3) ^ (reg >> 2) ^ reg) & 1; // 1 + D + D^2 + D^4 (0x17)
                let mut dist = 0u16;
                if r0 != 2 && r0 != g1 {
                    dist += 1;
                }
                if r1 != 2 && r1 != g2 {
                    dist += 1;
                }
                let ns = (reg >> 1) as usize;
                let cand = cur_m + dist;
                if cand < next[ns] {
                    next[ns] = cand;
                    prev_state[step][ns] = s as u8;
                    prev_bit[step][ns] = b as u8;
                }
            }
        }
        metrics = next;
    }

    // Traceback from terminated state 0
    let mut decoded36 = [0u8; 36];
    let mut st = 0usize;
    for step in (0..36).rev() {
        decoded36[step] = prev_bit[step][st];
        st = prev_state[step][st] as usize;
    }

    // Verify CRC-6 (bits 26..32) over first 26 info bits
    let mut info26 = [0u8; 26];
    info26.copy_from_slice(&decoded36[0..26]);
    let mut rx_crc = 0u8;
    for i in 0..6 {
        rx_crc = (rx_crc << 1) | decoded36[26 + i];
    }
    if rx_crc != nxdn_crc6(&info26) {
        return None;
    }

    let sr = (info26[0] << 1) | info26[1];
    let mut ran = 0u8;
    for i in 0..6 {
        ran = (ran << 1) | info26[2 + i];
    }
    let mut frag = [0u8; 18];
    frag.copy_from_slice(&info26[8..26]);
    Some((sr, ran, frag))
}

struct RateLane {
    label: &'static str,
    sps: usize,
    rrc: RrcFilter,
    hist: Vec<f32>,
    hist_mask: usize,
    sample_idx: u64,

    best_corr: f32,
    best_corr_idx: u64,
    best_dc: f32,
    best_scale: f32,

    pending_end: Option<(u64, f32, f32, f32)>, // (last_sym_sample, frac, dc, scale)
    cooldown_until: u64,
}

impl RateLane {
    fn new(label: &'static str, sps: usize) -> Self {
        Self {
            label,
            sps,
            rrc: RrcFilter::new(sps, 0.2, 4),
            hist: vec![0.0; 8192],
            hist_mask: 8191,
            sample_idx: 0,
            best_corr: 0.0,
            best_corr_idx: 0,
            best_dc: 0.0,
            best_scale: 1.0,
            pending_end: None,
            cooldown_until: 0,
        }
    }

    fn reset(&mut self) {
        self.rrc.reset();
        self.hist.fill(0.0);
        self.best_corr = 0.0;
        self.pending_end = None;
        self.cooldown_until = 0;
    }

    #[inline]
    fn hist_at(&self, idx: u64) -> f32 {
        self.hist[(idx as usize) & self.hist_mask]
    }

    #[inline]
    fn hist_at_frac(&self, idx: u64, frac: f32) -> f32 {
        if frac >= 0.0 {
            let a = self.hist_at(idx);
            let b = self.hist_at(idx.wrapping_add(1));
            a + (b - a) * frac
        } else {
            let f = -frac;
            let a = self.hist_at(idx);
            let b = self.hist_at(idx.saturating_sub(1));
            a + (b - a) * f
        }
    }

    fn corr_at(&self, end_idx: u64, tmpl: &[f32; FSW_SYMS], raw_mean: f32, raw_var: f32) -> (f32, f32, f32) {
        let start = end_idx - ((FSW_SYMS - 1) * self.sps) as u64;
        let mut w = [0.0f32; FSW_SYMS];
        let mut sum = 0.0f32;
        for k in 0..FSW_SYMS {
            let v = self.hist_at(start + (k * self.sps) as u64);
            w[k] = v;
            sum += v;
        }
        let mean = sum / FSW_SYMS as f32;
        let mut var = 0.0f32;
        let mut dot = 0.0f32;
        for k in 0..FSW_SYMS {
            let d = w[k] - mean;
            var += d * d;
            dot += d * tmpl[k];
        }
        if var < 1e-4 {
            return (0.0, 0.0, 1.0);
        }
        let corr = dot / var.sqrt();
        let scale = (raw_var / var).sqrt();
        let dc = mean - raw_mean / scale;
        (corr, dc, scale)
    }

    /// Push one 48 kSPS sample; returns a completed 182-dibit frame (after FSW) when ready.
    fn push_sample(
        &mut self,
        raw_s: f32,
        tmpl: &[f32; FSW_SYMS],
        raw_mean: f32,
        raw_var: f32,
        pn95: &[u8; 182],
    ) -> Option<[u8; 182]> {
        let s = self.rrc.process(raw_s);
        let cur = self.sample_idx;
        self.hist[(cur as usize) & self.hist_mask] = s;
        self.sample_idx += 1;

        // 1. Check if a pending 192-symbol frame just finished arriving
        if let Some((end_sym, frac, dc, scale)) = self.pending_end {
            if cur >= end_sym + 2 {
                self.pending_end = None;
                let first_post_fsw = end_sym - (181 * self.sps) as u64;
                let mut dibits = [0u8; 182];
                for k in 0..182 {
                    let v = self.hist_at_frac(first_post_fsw + (k * self.sps) as u64, frac);
                    let mut d = symbol_to_dibit((v - dc) * scale);
                    if pn95[k] != 0 {
                        d ^= 0x2; // NXDN PN95 symbol sign inversion
                    }
                    dibits[k] = d;
                }
                return Some(dibits);
            }
        }

        // 2. Hunt for 10-symbol FSW when not currently collecting a frame
        if self.pending_end.is_none()
            && cur >= (FSW_SYMS * self.sps + 4) as u64
            && cur >= self.cooldown_until
        {
            let (corr, dc, scale) = self.corr_at(cur, tmpl, raw_mean, raw_var);
            if corr >= 0.84 && corr > self.best_corr {
                self.best_corr = corr;
                self.best_corr_idx = cur;
                self.best_dc = dc;
                self.best_scale = scale;
            }
            if self.best_corr >= 0.84 && cur >= self.best_corr_idx + (self.sps / 2) as u64 {
                let sync_end = self.best_corr_idx;
                let (c_m, _, _) = self.corr_at(sync_end.saturating_sub(1), tmpl, raw_mean, raw_var);
                let c_0 = self.best_corr;
                let (c_p, _, _) = self.corr_at(sync_end + 1, tmpl, raw_mean, raw_var);
                let denom = 2.0 * (c_m - 2.0 * c_0 + c_p);
                let frac = if denom.abs() > 1e-5 {
                    ((c_m - c_p) / denom).clamp(-0.5, 0.5)
                } else {
                    0.0
                };
                self.best_corr = 0.0;
                // Wait 182 post-FSW symbols (indices 1..=182 after sync_end)
                let frame_end = sync_end + (182 * self.sps) as u64;
                self.pending_end = Some((frame_end, frac, self.best_dc, self.best_scale));
                self.cooldown_until = frame_end.saturating_sub((12 * self.sps) as u64);
            }
        }
        None
    }
}

pub struct NxdnDecoder {
    fsw_tmpl: [f32; FSW_SYMS],
    fsw_mean: f32,
    fsw_var: f32,
    pn95: [u8; 182],

    lane48: RateLane,
    lane96: RateLane,

    vocoder: Vocoder,
    audio_out: VoiceAudioOut,
    scrambler_key: u16,
    scrambler_lfsr: u16,
    sf_frame_idx: u8,
    sacch_l3_bits: [u8; 72],
    sacch_frags_mask: u8,
    last_ran: Option<u8>,
    last_cipher_type: u8,
    last_key_id: u8,
    frames_decoded: u64,
    sample_idx: u64,
    last_log_sample: u64,
    last_sync_sample: u64,
}

impl NxdnDecoder {
    pub fn new() -> Self {
        let (fsw_tmpl, fsw_mean, fsw_var) = build_fsw_template();
        let mut vocoder = Vocoder::new(Rate::HalfRate2450x2450);
        vocoder.set_enhancement(warm_vocoder_enhancement());
        Self {
            fsw_tmpl,
            fsw_mean,
            fsw_var,
            pn95: build_nxdn_pn95(),
            lane48: RateLane::new("NXDN48", 20),
            lane96: RateLane::new("NXDN96", 10),
            vocoder,
            audio_out: VoiceAudioOut::new(40),
            scrambler_key: 0,
            scrambler_lfsr: 0,
            sf_frame_idx: 0,
            sacch_l3_bits: [0u8; 72],
            sacch_frags_mask: 0,
            last_ran: None,
            last_cipher_type: 0,
            last_key_id: 0,
            frames_decoded: 0,
            sample_idx: 0,
            last_log_sample: 0,
            last_sync_sample: 0,
        }
    }

    /// Sets the user-configured 15-bit NXDN Basic Scrambler key (`0` = off, `1..=32767` = active).
    pub fn set_scrambler_key(&mut self, key: u16) {
        let masked = key & 0x7FFF;
        if self.scrambler_key != masked {
            self.scrambler_key = masked;
            self.scrambler_lfsr = masked;
            self.sf_frame_idx = 0;
        }
    }

    pub fn reset(&mut self) {
        self.lane48.reset();
        self.lane96.reset();
        self.vocoder.reset();
        self.audio_out.reset();
        self.scrambler_lfsr = self.scrambler_key & 0x7FFF;
        self.sf_frame_idx = 0;
        self.sacch_frags_mask = 0;
        self.last_ran = None;
        self.last_cipher_type = 0;
        self.last_key_id = 0;
        self.last_sync_sample = 0;
    }

    pub fn is_synced(&self) -> bool {
        self.last_sync_sample > 0 && self.sample_idx.saturating_sub(self.last_sync_sample) < 48_000
    }

    pub fn process(
        &mut self,
        disc_48k: &[f32],
        audio: VoiceAudioParams,
        out_msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<i16> {
        for &raw_s in disc_48k {
            if let Some(dibits) = self.lane48.push_sample(
                raw_s,
                &self.fsw_tmpl,
                self.fsw_mean,
                self.fsw_var,
                &self.pn95,
            ) {
                self.decode_nxdn_frame(self.lane48.label, &dibits, out_msgs);
            }
            if let Some(dibits) = self.lane96.push_sample(
                raw_s,
                &self.fsw_tmpl,
                self.fsw_mean,
                self.fsw_var,
                &self.pn95,
            ) {
                self.decode_nxdn_frame(self.lane96.label, &dibits, out_msgs);
            }
            self.sample_idx += 1;
        }
        self.audio_out.drain_48k(disc_48k.len(), audio)
    }

    fn decode_nxdn_frame(
        &mut self,
        rate_label: &'static str,
        dibits: &[u8; 182],
        out_msgs: &mut Vec<DigitalMessage>,
    ) {
        // 1. Decode 8-symbol LICH (MSB of each dibit) + verify parity over top 4 bits
        let mut lich_full = 0u8;
        for i in 0..8 {
            lich_full = (lich_full << 1) | ((dibits[i] >> 1) & 1);
        }
        let parity_rx = lich_full & 1;
        let parity_calc = (((lich_full >> 4) & 0x0F).count_ones() & 1) as u8;
        if parity_rx != parity_calc {
            return;
        }

        let rfct = (lich_full >> 6) & 3;
        let fct = (lich_full >> 4) & 3;
        let opt = (lich_full >> 2) & 3;

        // Traffic channels carrying voice (RTCH=1, RDCH=2, RTCH_C=3; FCT != UDCH=1)
        if rfct == 0 || fct == 1 {
            return;
        }

        // 2. Decode SACCH (dibits 8..38) to lock onto superframe SF1 (SR == 3), RAN, and VCALL Cipher metadata
        let mut is_superframe_start = false;
        if let Some((sr, ran, frag)) = decode_nxdn_sacch(&dibits[8..38]) {
            self.last_ran = Some(ran);
            let frag_idx = (3 - sr) as usize; // SR=3 -> 0 (SF1), 2 -> 1, 1 -> 2, 0 -> 3
            self.sf_frame_idx = frag_idx as u8;
            if sr == 3 {
                is_superframe_start = true;
                self.sacch_frags_mask = 0;
            }
            let dst_off = frag_idx * 18;
            self.sacch_l3_bits[dst_off..dst_off + 18].copy_from_slice(&frag);
            self.sacch_frags_mask |= 1u8 << frag_idx;

            // Complete 72-bit Layer 3 SACCH message (all 4 fragments received)
            if self.sacch_frags_mask == 0x0F {
                self.sacch_frags_mask = 0;
                let mut l3 = [0u8; 9];
                for i in 0..72 {
                    l3[i / 8] = (l3[i / 8] << 1) | self.sacch_l3_bits[i];
                }
                let msg_type = l3[0] & 0x3F;
                if msg_type == 0x01 {
                    // VCALL: byte 2 = [CipherType:2 | KeyID:6], bytes 3..5 = SrcID, bytes 5..7 = DstID
                    let cipher_type = (l3[2] >> 6) & 0x03;
                    let key_id = l3[2] & 0x3F;
                    let src_id = u16::from_be_bytes([l3[3], l3[4]]);
                    let dst_id = u16::from_be_bytes([l3[5], l3[6]]);
                    let cipher_changed = cipher_type != self.last_cipher_type || key_id != self.last_key_id;
                    self.last_cipher_type = cipher_type;
                    self.last_key_id = key_id;
                    if cipher_type == 1 && cipher_changed {
                        let note = if self.scrambler_key != 0 {
                            format!(
                                "VCALL Scrambler (KeyID {}, aktywny klucz #{}) • RAN {} • SRC {} → DST {}",
                                key_id, self.scrambler_key, ran, src_id, dst_id
                            )
                        } else {
                            format!(
                                "Wykryto NXDN Scrambler (KeyID {}) • RAN {} • SRC {} → DST {} — wpisz klucz Scrambler (1–32767) w panelu modulacji",
                                key_id, ran, src_id, dst_id
                            )
                        };
                        out_msgs.push(DigitalMessage::with_meta(
                            "NXDN",
                            Some(format!("{} RAN {}", rate_label, ran)),
                            None,
                            note,
                            None,
                        ));
                    }
                }
            }
        } else {
            if self.sf_frame_idx == 0 {
                is_superframe_start = true;
            }
        }

        // Reset 15-bit NXDN Basic Scrambler LFSR at SF1 (Frame 1 of 4-frame superframe)
        if self.scrambler_key != 0 && (is_superframe_start || self.scrambler_lfsr == 0) {
            self.scrambler_lfsr = self.scrambler_key & 0x7FFF;
        }
        self.sf_frame_idx = (self.sf_frame_idx + 1) & 3;

        // Determine which of the 4 AMBE+2 sub-frames (0..4) carry voice (vs stolen FACCH1)
        let (start_vf, stop_vf) = match opt {
            3 => (0usize, 4usize), // STEAL_NONE -> all 4 voice frames
            2 => (0usize, 2usize), // STEAL_FACCH1_2 -> frames 0..2 voice
            1 => (2usize, 4usize), // STEAL_FACCH1_1 -> frames 2..4 voice
            _ => {
                // Pure FACCH signaling frame: still advance LFSR for 4 voice sub-frames
                if self.scrambler_key != 0 {
                    advance_nxdn_scrambler(&mut self.scrambler_lfsr, 4 * 49);
                }
                return;
            }
        };

        if self.scrambler_key != 0 && start_vf > 0 {
            advance_nxdn_scrambler(&mut self.scrambler_lfsr, start_vf * 49);
        }

        let mut valid_in_frame = 0u8;
        let mut total_errs = 0u16;
        let mut pcm_8k = [0i16; FRAME_SAMPLES];

        for vf in start_vf..stop_vf {
            let base = 38 + vf * 36; // 8 LICH + 30 SACCH = 38
            let mut cw = [0u32; 4];
            for i in 0..36 {
                let d = dibits[base + i];
                let b1 = ((d >> 1) & 1) as u32;
                let b0 = (d & 1) as u32;
                cw[NW[i]] |= b1 << NX[i];
                cw[NY[i]] |= b0 << NZ[i];
            }

            let mut decoded = decode_code_vectors(cw);
            if self.scrambler_key != 0 {
                apply_nxdn_scrambler_49(&mut decoded.info, &mut self.scrambler_lfsr);
            }

            let eps0 = decoded.errors[0];
            let epst = decoded.error_total();
            let status = if eps0 > 3 {
                FrameStatus::LOST
            } else {
                FrameStatus::new(epst.min(15) as u32, false)
            };

            if self
                .vocoder
                .decode_info_into(&decoded.info, status, &mut pcm_8k)
                .is_ok()
            {
                if eps0 <= 3 {
                    valid_in_frame += 1;
                    total_errs += epst;
                    self.audio_out.push_8k(&pcm_8k);
                }
            }
        }

        if self.scrambler_key != 0 && stop_vf < 4 {
            advance_nxdn_scrambler(&mut self.scrambler_lfsr, (4 - stop_vf) * 49);
        }

        if valid_in_frame > 0 {
            self.frames_decoded += valid_in_frame as u64;
            self.last_sync_sample = self.sample_idx;
            if self.sample_idx.saturating_sub(self.last_log_sample) > 48_000 * 3 {
                self.last_log_sample = self.sample_idx;
                let ch_type = match rfct {
                    1 => "RTCH",
                    2 => "RDCH",
                    3 => "RTCH-C",
                    _ => "CH",
                };
                let ran_txt = self.last_ran.map(|r| format!(" • RAN {}", r)).unwrap_or_default();
                let scr_txt = if self.scrambler_key != 0 {
                    format!(" • Scrambler #{}", self.scrambler_key)
                } else if self.last_cipher_type == 1 {
                    format!(" • Scrambler (KeyID {}, brak klucza)", self.last_key_id)
                } else {
                    String::new()
                };
                out_msgs.push(DigitalMessage::with_meta(
                    "NXDN",
                    Some(format!("{} {}", rate_label, ch_type)),
                    None,
                    format!(
                        "Mowa AMBE+2 (LICH 0x{:02X}{}{} ) • {} ramek OK • FEC err: {}",
                        lich_full, ran_txt, scr_txt, valid_in_frame, total_errs
                    ),
                    None,
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blip25_vocoder::halfrate::frame::encode_code_vectors;
    use std::f32::consts::PI;

    #[test]
    fn test_nxdn48_end_to_end_ambe2_voice_decode() {
        // 1. Encode 4 AMBE+2 voice frames (80 ms @ 8 kHz) into NXDN nW/nX/nY/nZ interleaved dibits
        let mut enc = Vocoder::new(Rate::HalfRate2450x2450);
        let mut vch_dibits = [[0u8; 36]; 4];
        for f in 0..4 {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (f * FRAME_SAMPLES + n) as f32 / 8000.0;
                pcm[n] = (10_500.0 * (2.0 * PI * 480.0 * t).sin()) as i16;
            }
            let info_vec = enc.encode_info(&pcm).expect("AMBE+2 encode_info");
            let info: [u16; 4] = info_vec.try_into().unwrap();
            let cw = encode_code_vectors(&info);
            for i in 0..36 {
                let b1 = ((cw[NW[i]] >> NX[i]) & 1) as u8;
                let b0 = ((cw[NY[i]] >> NZ[i]) & 1) as u8;
                vch_dibits[f][i] = (b1 << 1) | b0;
            }
        }

        // 2. Build 182 post-FSW dibits: LICH=0xAC (rfct=2 RDCH, fct=2 SACCH_SS, opt=3 STEAL_NONE, dir=0, parity=0)
        // Top 4 bits of 0xAC = 0b1010 (even count of 1s => parity 0) -> 0xAC!
        let lich_byte: u8 = 0xAC;
        let mut post = [0u8; 182];
        for i in 0..8 {
            let b = (lich_byte >> (7 - i)) & 1;
            post[i] = (b << 1) | 1;
        }
        for f in 0..4 {
            for i in 0..36 {
                post[38 + f * 36 + i] = vch_dibits[f][i];
            }
        }

        // Apply NXDN PN95 scrambler
        let pn95 = build_nxdn_pn95();
        for i in 0..182 {
            if pn95[i] != 0 {
                post[i] ^= 0x2;
            }
        }

        // 3. Prepend 10-symbol FSW and modulate NXDN48 (2400 sym/s = 20 samples/sym)
        let mut syms = Vec::with_capacity(FRAME_SYMS);
        for i in 0..FSW_SYMS {
            let d = ((NXDN_FSW >> ((FSW_SYMS - 1 - i) * 2)) & 3) as u8;
            syms.push(dibit_to_symbol(d));
        }
        for &d in &post {
            syms.push(dibit_to_symbol(d));
        }

        let mut tx_rrc = RrcFilter::new(20, 0.2, 4);
        let mut stream = Vec::new();
        for _ in 0..800 {
            stream.push(tx_rrc.process(0.0) + 0.03);
        }
        // Send 2 frames so jitter buffer primes cleanly (> 40 ms)
        for _rep in 0..2 {
            for &sym in &syms {
                stream.push(0.15 * tx_rrc.process(sym * 20.0) + 0.03);
                for _ in 1..20 {
                    stream.push(0.15 * tx_rrc.process(0.0) + 0.03);
                }
            }
        }
        for _ in 0..2400 {
            stream.push(tx_rrc.process(0.0) + 0.03);
        }

        let mut dec = NxdnDecoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }

        assert!(dec.is_synced(), "NxdnDecoder failed to lock on NXDN48 FSW!");
        assert!(
            dec.frames_decoded >= 6,
            "Expected >= 6 decoded NXDN48 AMBE+2 frames, got {}",
            dec.frames_decoded
        );
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(peak > 1500, "Decoded NXDN48 audio too quiet (peak={})", peak);
    }

    fn encode_nxdn_sacch_dibits(sr: u8, ran: u8, frag: &[u8; 18]) -> [u8; 30] {
        let mut bits36 = [0u8; 36];
        bits36[0] = (sr >> 1) & 1;
        bits36[1] = sr & 1;
        for i in 0..6 {
            bits36[2 + i] = (ran >> (5 - i)) & 1;
        }
        bits36[8..26].copy_from_slice(frag);
        let mut info26 = [0u8; 26];
        info26.copy_from_slice(&bits36[0..26]);
        let crc = nxdn_crc6(&info26);
        for i in 0..6 {
            bits36[26 + i] = (crc >> (5 - i)) & 1;
        }
        // Rate 1/2 K=5 convolutional encoder
        let mut conv72 = [0u8; 72];
        let mut state: u8 = 0;
        for step in 0..36 {
            let reg = (bits36[step] << 4) | state;
            conv72[step * 2] = ((reg >> 4) ^ (reg >> 1) ^ reg) & 1;
            conv72[step * 2 + 1] = ((reg >> 4) ^ (reg >> 3) ^ (reg >> 2) ^ reg) & 1;
            state = reg >> 1;
        }
        // Puncture idx % 6 == 5 -> 60 bits
        let mut punc60 = [0u8; 60];
        let mut dst = 0usize;
        for i in 0..72 {
            if i % 6 != 5 {
                punc60[dst] = conv72[i];
                dst += 1;
            }
        }
        // Interleave 12x5 (PERM_12_5)
        let mut int60 = [0u8; 60];
        for row in 0..5 {
            for col in 0..12 {
                int60[col * 5 + row] = punc60[row * 12 + col];
            }
        }
        let mut dibits = [0u8; 30];
        for i in 0..30 {
            dibits[i] = (int60[i * 2] << 1) | int60[i * 2 + 1];
        }
        dibits
    }

    #[test]
    fn test_nxdn48_scrambler_15bit_sacch_end_to_end_voice_decode() {
        let key: u16 = 12345;
        let mut enc = Vocoder::new(Rate::HalfRate2450x2450);
        let mut tx_lfsr = key & 0x7FFF;
        let mut vch_dibits = [[0u8; 36]; 4];
        for f in 0..4 {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (f * FRAME_SAMPLES + n) as f32 / 8000.0;
                pcm[n] = (10_500.0 * (2.0 * PI * 480.0 * t).sin()) as i16;
            }
            let info_vec = enc.encode_info(&pcm).expect("AMBE+2 encode_info");
            let mut info: [u16; 4] = info_vec.try_into().unwrap();
            let orig_info = info;
            apply_nxdn_scrambler_49(&mut info, &mut tx_lfsr);
            assert_ne!(info, orig_info, "Scrambler must alter AMBE+2 payload!");
            let cw = encode_code_vectors(&info);
            for i in 0..36 {
                let b1 = ((cw[NW[i]] >> NX[i]) & 1) as u8;
                let b0 = ((cw[NY[i]] >> NZ[i]) & 1) as u8;
                vch_dibits[f][i] = (b1 << 1) | b0;
            }
        }

        // Encode SACCH with SR=3 (SF1 start!), RAN=17
        let sacch_dibits = encode_nxdn_sacch_dibits(3, 17, &[0u8; 18]);
        let (sr, ran, _) = decode_nxdn_sacch(&sacch_dibits).expect("SACCH CRC-6 decode");
        assert_eq!(sr, 3);
        assert_eq!(ran, 17);

        let lich_byte: u8 = 0xAC;
        let mut post = [0u8; 182];
        for i in 0..8 {
            let b = (lich_byte >> (7 - i)) & 1;
            post[i] = (b << 1) | 1;
        }
        post[8..38].copy_from_slice(&sacch_dibits);
        for f in 0..4 {
            for i in 0..36 {
                post[38 + f * 36 + i] = vch_dibits[f][i];
            }
        }
        let pn95 = build_nxdn_pn95();
        for i in 0..182 {
            if pn95[i] != 0 {
                post[i] ^= 0x2;
            }
        }

        let mut syms = Vec::with_capacity(FRAME_SYMS);
        for i in 0..FSW_SYMS {
            let d = ((NXDN_FSW >> ((FSW_SYMS - 1 - i) * 2)) & 3) as u8;
            syms.push(dibit_to_symbol(d));
        }
        for &d in &post {
            syms.push(dibit_to_symbol(d));
        }

        let mut tx_rrc = RrcFilter::new(20, 0.2, 4);
        let mut stream = Vec::new();
        for _ in 0..800 {
            stream.push(tx_rrc.process(0.0));
        }
        for _rep in 0..2 {
            for &sym in &syms {
                stream.push(0.15 * tx_rrc.process(sym * 20.0));
                for _ in 1..20 {
                    stream.push(0.15 * tx_rrc.process(0.0));
                }
            }
        }
        for _ in 0..2400 {
            stream.push(tx_rrc.process(0.0));
        }

        let mut dec = NxdnDecoder::new();
        dec.set_scrambler_key(key);
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }
        assert!(dec.is_synced());
        assert_eq!(dec.last_ran, Some(17));
        assert!(dec.frames_decoded >= 6);
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(peak > 1500, "Descrambled NXDN48 audio too quiet (peak={})", peak);
    }
}
