//! Native Pure-Rust D-STAR GMSK (4800 bps) + AMBE 3600x2400 Voice & Slow-Data Decoder.
//!
//! Decodes live JARL D-STAR digital voice directly inside MandarinSDR (Windows & Pi 4):
//! - 48 kSPS flat FM discriminator -> 4800 bps Gaussian LPF (BT=0.5, 10 samples/bit)
//! - Locks on the 24-bit D-STAR Voice Sync (`0x55 0x2D 0x16` LSB-first on air, both polarities!)
//!   enabling instant mid-QSO late-entry decoding even without catching the RF header
//! - Tracks 21-frame superframes (96 bits = 20 ms each: 72-bit AMBE 3600x2400 + 24-bit Slow Data)
//! - Exact D-STAR `dW/dX` deinterleave -> `blip25-vocoder` Golay(24,12)+PN+Golay(23,12) ->
//!   D-STAR AMBE-2400 parameter remap (`b0..b8`) -> `blip25-vocoder` MBE synthesis + Classical enhancement
//! - Slow-Data descrambler (`0x70, 0x4F, 0x93`) extracting 20-char D-STAR text messages and callsigns!

use blip25_vocoder::halfrate::frame::decode_code_vectors;
use blip25_vocoder::halfrate::priority::prioritize;
use blip25_vocoder::vocoder::{FrameStatus, Rate, Vocoder, FRAME_SAMPLES};

use super::voice_common::{warm_vocoder_enhancement, VoiceAudioOut, VoiceAudioParams};
use super::DigitalMessage;

const SAMPLES_PER_BIT: usize = 10; // 48,000 / 4,800 bps
const SYNC_BITS: usize = 24;
const FRAME_BITS: usize = 96; // 72 voice bits + 24 slow-data/sync bits = 20 ms

/// D-STAR 24-bit Voice Sync bytes (`0x55, 0x2D, 0x16`) transmitted LSB-first on air:
/// 0x55 -> 10101010, 0x2D -> 10110100, 0x16 -> 01101000
const DSTAR_SYNC_PATTERN: [f32; SYNC_BITS] = [
    1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0,
    1.0, -1.0, 1.0, 1.0, -1.0, 1.0, -1.0, -1.0,
    -1.0, 1.0, 1.0, -1.0, 1.0, -1.0, -1.0, -1.0,
];

/// Official D-STAR AMBE 3600x2400 72-bit deinterleave tables (`dW`, `dX` from DSD/mbelib).
const DW: [usize; 72] = [
    0, 0, 3, 2, 1, 1, 0, 0, 1, 1, 0, 0,
    3, 2, 1, 1, 3, 2, 1, 1, 0, 0, 3, 2,
    0, 0, 3, 2, 1, 1, 0, 0, 1, 1, 0, 0,
    3, 2, 1, 1, 3, 2, 1, 1, 0, 0, 3, 2,
    0, 0, 3, 2, 1, 1, 0, 0, 1, 1, 0, 0,
    3, 2, 1, 1, 3, 3, 2, 1, 0, 0, 3, 3,
];
const DX: [usize; 72] = [
    10, 22, 11, 9, 10, 22, 11, 23, 8, 20, 9, 21,
    10, 8, 9, 21, 8, 6, 7, 19, 8, 20, 9, 7,
    6, 18, 7, 5, 6, 18, 7, 19, 4, 16, 5, 17,
    6, 4, 5, 17, 4, 2, 3, 15, 4, 16, 5, 3,
    2, 14, 3, 1, 2, 14, 3, 15, 0, 12, 1, 13,
    2, 0, 1, 13, 0, 12, 10, 11, 0, 12, 1, 13,
];

const DSTAR_SCRAMBLER: [u8; 3] = [0x70, 0x4F, 0x93];

/// 21-tap Gaussian matched filter (BT=0.5 at 10 samples/bit).
struct GaussianFilter {
    taps: [f32; 21],
    buf: [f32; 21],
    pos: usize,
}

impl GaussianFilter {
    fn new() -> Self {
        let mut taps = [0.0f32; 21];
        let sigma = 3.2f32;
        let mut sum = 0.0f32;
        for i in 0..21 {
            let x = i as f32 - 10.0;
            let v = (-0.5 * (x / sigma) * (x / sigma)).exp();
            taps[i] = v;
            sum += v;
        }
        for v in &mut taps {
            *v /= sum;
        }
        Self {
            taps,
            buf: [0.0; 21],
            pos: 0,
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.pos = 0;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        self.buf[self.pos] = x;
        let mut acc = 0.0f32;
        let mut idx = self.pos;
        for &tap in &self.taps {
            acc += self.buf[idx] * tap;
            if idx == 0 {
                idx = 20;
            } else {
                idx -= 1;
            }
        }
        self.pos = (self.pos + 1) % 21;
        acc
    }
}

struct SyncTmpl {
    norm: [f32; SYNC_BITS],
}

fn build_dstar_sync() -> SyncTmpl {
    let mean = DSTAR_SYNC_PATTERN.iter().sum::<f32>() / SYNC_BITS as f32;
    let var: f32 = DSTAR_SYNC_PATTERN
        .iter()
        .map(|&v| (v - mean) * (v - mean))
        .sum();
    let inv_std = 1.0 / var.sqrt().max(1e-6);
    let mut norm = [0.0f32; SYNC_BITS];
    for i in 0..SYNC_BITS {
        norm[i] = (DSTAR_SYNC_PATTERN[i] - mean) * inv_std;
    }
    SyncTmpl { norm }
}

struct PendingDstarFrame {
    end_sample: u64,
    polarity: f32, // +1.0 or -1.0
    dc: f32,
    frame_in_sf: u8, // 1..=20
}

pub struct DStarDecoder {
    gauss: GaussianFilter,
    tmpl: SyncTmpl,
    hist: Vec<f32>,
    hist_mask: usize,
    sample_idx: u64,

    best_corr_abs: f32,
    best_corr_sign: f32,
    best_corr_idx: u64,
    best_corr_dc: f32,
    cooldown_until: u64,

    pending: Vec<PendingDstarFrame>,
    sd_pair_half: bool,
    sd_buf6: [u8; 6],
    sd_text: [u8; 20],
    sd_text_mask: u8,
    last_text_msg: String,

    vocoder: Vocoder,
    audio_out: VoiceAudioOut,
    frames_decoded: u64,
    last_log_sample: u64,
    last_sync_sample: u64,
}

impl DStarDecoder {
    pub fn new() -> Self {
        let mut vocoder = Vocoder::new(Rate::HalfRate2450x2450);
        vocoder.set_enhancement(warm_vocoder_enhancement());
        Self {
            gauss: GaussianFilter::new(),
            tmpl: build_dstar_sync(),
            hist: vec![0.0; 8192],
            hist_mask: 8191,
            sample_idx: 0,
            best_corr_abs: 0.0,
            best_corr_sign: 1.0,
            best_corr_idx: 0,
            best_corr_dc: 0.0,
            cooldown_until: 0,
            pending: Vec::with_capacity(24),
            sd_pair_half: false,
            sd_buf6: [0; 6],
            sd_text: [b' '; 20],
            sd_text_mask: 0,
            last_text_msg: String::new(),
            vocoder,
            audio_out: VoiceAudioOut::new(40),
            frames_decoded: 0,
            last_log_sample: 0,
            last_sync_sample: 0,
        }
    }

    pub fn reset(&mut self) {
        self.gauss.reset();
        self.hist.fill(0.0);
        self.best_corr_abs = 0.0;
        self.cooldown_until = 0;
        self.pending.clear();
        self.sd_pair_half = false;
        self.sd_text = [b' '; 20];
        self.sd_text_mask = 0;
        self.last_text_msg.clear();
        self.vocoder.reset();
        self.audio_out.reset();
        self.last_sync_sample = 0;
    }

    pub fn is_synced(&self) -> bool {
        self.last_sync_sample > 0 && self.sample_idx.saturating_sub(self.last_sync_sample) < 48_000
    }

    #[inline]
    fn hist_at(&self, idx: u64) -> f32 {
        self.hist[(idx as usize) & self.hist_mask]
    }

    fn corr_at(&self, end_idx: u64) -> (f32, f32) {
        let start = end_idx - ((SYNC_BITS - 1) * SAMPLES_PER_BIT) as u64;
        let mut w = [0.0f32; SYNC_BITS];
        let mut sum = 0.0f32;
        for k in 0..SYNC_BITS {
            let v = self.hist_at(start + (k * SAMPLES_PER_BIT) as u64);
            w[k] = v;
            sum += v;
        }
        let mean = sum / SYNC_BITS as f32;
        let mut var = 0.0f32;
        let mut dot = 0.0f32;
        for k in 0..SYNC_BITS {
            let d = w[k] - mean;
            var += d * d;
            dot += d * self.tmpl.norm[k];
        }
        if var < 1e-4 {
            return (0.0, 0.0);
        }
        (dot / var.sqrt(), mean)
    }

    pub fn process(
        &mut self,
        disc_48k: &[f32],
        audio: VoiceAudioParams,
        out_msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<i16> {
        for &raw_s in disc_48k {
            let s = self.gauss.process(raw_s);
            let cur = self.sample_idx;
            self.hist[(cur as usize) & self.hist_mask] = s;

            // 1. Hunt for 24-bit D-STAR Voice Sync (0x55 0x2D 0x16)
            if cur >= (FRAME_BITS * SAMPLES_PER_BIT + 4) as u64 && cur >= self.cooldown_until {
                let (corr, dc) = self.corr_at(cur);
                let ca = corr.abs();
                if ca >= 0.86 && ca > self.best_corr_abs {
                    self.best_corr_abs = ca;
                    self.best_corr_sign = if corr >= 0.0 { 1.0 } else { -1.0 };
                    self.best_corr_idx = cur;
                    self.best_corr_dc = dc;
                }
                if self.best_corr_abs >= 0.86 && cur >= self.best_corr_idx + 5 {
                    self.commit_sync(out_msgs);
                }
            }

            // 2. Decode scheduled 96-bit voice frames as they complete
            let mut i = 0;
            while i < self.pending.len() {
                if cur >= self.pending[i].end_sample + 2 {
                    let f = self.pending.swap_remove(i);
                    self.decode_voice_frame(f, out_msgs);
                } else {
                    i += 1;
                }
            }

            self.sample_idx += 1;
        }
        self.audio_out.drain_48k(disc_48k.len(), audio)
    }

    fn commit_sync(&mut self, out_msgs: &mut Vec<DigitalMessage>) {
        let sync_end = self.best_corr_idx;
        let polarity = self.best_corr_sign;
        let dc = self.best_corr_dc;

        self.best_corr_abs = 0.0;
        // Next sync arrives 21 frames later (2016 bits); cooldown 18 frames so we catch it cleanly
        self.cooldown_until = sync_end + (18 * FRAME_BITS * SAMPLES_PER_BIT) as u64;
        self.last_sync_sample = sync_end;
        self.sd_pair_half = false;

        // Decode the 72-bit AMBE voice payload immediately PRECEDING this 24-bit Voice Sync (Frame 0!)
        let frame0_start = sync_end.saturating_sub(((FRAME_BITS - 1) * SAMPLES_PER_BIT) as u64);
        self.decode_ambe2400_at(frame0_start, polarity, dc, out_msgs);

        // Schedule the next 20 frames (Frames 1..=20, each 96 bits = 960 samples)
        self.pending.clear();
        for f in 1..=20u8 {
            self.pending.push(PendingDstarFrame {
                end_sample: sync_end + (f as u64) * (FRAME_BITS * SAMPLES_PER_BIT) as u64,
                polarity,
                dc,
                frame_in_sf: f,
            });
        }
    }

    fn decode_voice_frame(&mut self, f: PendingDstarFrame, out_msgs: &mut Vec<DigitalMessage>) {
        let base_start = f
            .end_sample
            .saturating_sub(((FRAME_BITS - 1) * SAMPLES_PER_BIT) as u64);

        // Micro eye-center tracking {-1, 0, +1} sample to cancel RTL-SDR PPM drift across 420 ms superframe
        let mut best_shift = 0i64;
        let mut best_eye = f32::NEG_INFINITY;
        for cand in [-1i64, 0, 1] {
            let st = (base_start as i64 + cand).max(0) as u64;
            let mut score = 0.0f32;
            for k in 0..FRAME_BITS {
                score += (self.hist_at(st + (k * SAMPLES_PER_BIT) as u64) - f.dc).abs();
            }
            if score > best_eye {
                best_eye = score;
                best_shift = cand;
            }
        }
        let start = (base_start as i64 + best_shift).max(0) as u64;

        // Adaptive DC from this 96-bit frame
        let mut sum = 0.0f32;
        for k in 0..FRAME_BITS {
            sum += self.hist_at(start + (k * SAMPLES_PER_BIT) as u64);
        }
        let dc = f.dc * 0.7 + (sum / FRAME_BITS as f32) * 0.3;

        // 1. Decode 72-bit AMBE 3600x2400 voice frame
        self.decode_ambe2400_at(start, f.polarity, dc, out_msgs);

        // 2. Decode 24-bit Slow Data (bits 72..96, LSB-first bytes, XOR [0x70, 0x4F, 0x93])
        if f.frame_in_sf <= 20 {
            let mut sd3 = [0u8; 3];
            for byte_i in 0..3 {
                let mut val = 0u8;
                for bit_i in 0..8 {
                    let pos = start + ((72 + byte_i * 8 + bit_i) * SAMPLES_PER_BIT) as u64;
                    let bit = if (self.hist_at(pos) - dc) * f.polarity >= 0.0 { 1 } else { 0 };
                    val |= bit << bit_i;
                }
                sd3[byte_i] = val ^ DSTAR_SCRAMBLER[byte_i];
            }
            self.process_slow_data_3bytes(sd3, out_msgs);
        }
    }

    fn decode_ambe2400_at(
        &mut self,
        start_sample: u64,
        polarity: f32,
        dc: f32,
        out_msgs: &mut Vec<DigitalMessage>,
    ) {
        let mut cw = [0u32; 4];
        for i in 0..72 {
            let v = (self.hist_at(start_sample + (i * SAMPLES_PER_BIT) as u64) - dc) * polarity;
            let bit = if v >= 0.0 { 1u32 } else { 0u32 };
            cw[DW[i]] |= bit << DX[i];
        }

        // Exact Golay(24,12) + PN(16*u0) + Golay(23,12) FEC core!
        let decoded = decode_code_vectors(cw);
        let eps0 = decoded.errors[0];
        let epst = decoded.error_total();

        // Unpack 49 natural-order bits `ambe_d[0..49]` and remap D-STAR AMBE-2400 -> AMBE+2 MBE params
        let ambe2_info = remap_dstar_ambe2400_to_ambe2(&decoded.info);
        let status = if eps0 > 3 {
            FrameStatus::LOST
        } else {
            FrameStatus::new(epst.min(15) as u32, false)
        };

        let mut pcm_8k = [0i16; FRAME_SAMPLES];
        if self
            .vocoder
            .decode_info_into(&ambe2_info, status, &mut pcm_8k)
            .is_ok()
        {
            if eps0 <= 3 {
                self.frames_decoded += 1;
                self.last_sync_sample = self.sample_idx;
                self.audio_out.push_8k(&pcm_8k);

                if self.sample_idx.saturating_sub(self.last_log_sample) > 48_000 * 3 {
                    self.last_log_sample = self.sample_idx;
                    let txt_suffix = if self.last_text_msg.is_empty() {
                        String::new()
                    } else {
                        format!(" • MSG: {}", self.last_text_msg)
                    };
                    out_msgs.push(DigitalMessage::with_meta(
                        "D-Star",
                        Some("GMSK AMBE".to_string()),
                        None,
                        format!(
                            "Mowa AMBE 3600x2400 • FEC err: {}{}",
                            epst, txt_suffix
                        ),
                        None,
                    ));
                }
            }
        }
    }

    fn process_slow_data_3bytes(&mut self, sd3: [u8; 3], out_msgs: &mut Vec<DigitalMessage>) {
        if !self.sd_pair_half {
            self.sd_buf6[0..3].copy_from_slice(&sd3);
            self.sd_pair_half = true;
            return;
        }
        self.sd_buf6[3..6].copy_from_slice(&sd3);
        self.sd_pair_half = false;

        let hdr = self.sd_buf6[0];
        // D-STAR 20-char Slow Data Text Message (4 blocks: 0x40, 0x41, 0x42, 0x43)
        if (hdr & 0xFC) == 0x40 {
            let seg = (hdr & 0x03) as usize;
            let chunk = &self.sd_buf6[1..6];
            if chunk.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
                self.sd_text[seg * 5..(seg + 1) * 5].copy_from_slice(chunk);
                self.sd_text_mask |= 1 << seg;
                if self.sd_text_mask == 0x0F {
                    let msg = String::from_utf8_lossy(&self.sd_text).trim().to_string();
                    if !msg.is_empty() && msg != self.last_text_msg {
                        self.last_text_msg = msg.clone();
                        out_msgs.push(DigitalMessage::with_meta(
                            "D-Star",
                            Some("SlowData".to_string()),
                            None,
                            format!("D-STAR TXT: {}", msg),
                            None,
                        ));
                    }
                    self.sd_text_mask = 0;
                }
            }
        }
    }
}

/// Remaps a 49-bit D-STAR AMBE-2400 (`ambe_d[0..49]`) info vector `[u0(12), u1(12), u2(11), u3(14)]`
/// into an AMBE+2 49-bit info vector for `blip25-vocoder`'s MBE synthesis engine.
fn remap_dstar_ambe2400_to_ambe2(u: &[u16; 4]) -> [u16; 4] {
    // Expand [u0(12), u1(12), u2(11), u3(14)] MSB-first into ambe_d[0..49]
    let mut d = [0u16; 49];
    let widths = [12usize, 12, 11, 14];
    let mut p = 0usize;
    for (vi, &w) in widths.iter().enumerate() {
        for bit in (0..w).rev() {
            d[p] = (u[vi] >> bit) & 1;
            p += 1;
        }
    }

    // Extract D-STAR AMBE-2400 b0..b8 parameters (per mbelib `ambe3600x2400.c`)
    let b0 = (d[0] << 6) | (d[1] << 5) | (d[2] << 4) | (d[3] << 3) | (d[4] << 2) | (d[5] << 1) | d[48];
    let b1_4 = (d[38] << 3) | (d[39] << 2) | (d[40] << 1) | d[41];
    let b2_6 = (d[6] << 5) | (d[7] << 4) | (d[8] << 3) | (d[9] << 2) | (d[42] << 1) | d[43];
    let b3 = (d[10] << 8)
        | (d[11] << 7)
        | (d[12] << 6)
        | (d[13] << 5)
        | (d[14] << 4)
        | (d[15] << 3)
        | (d[16] << 2)
        | (d[44] << 1)
        | d[45];
    let b4 = (d[17] << 6)
        | (d[18] << 5)
        | (d[19] << 4)
        | (d[20] << 3)
        | (d[21] << 2)
        | (d[46] << 1)
        | d[47];
    let b5_4 = (d[22] << 3) | (d[23] << 2) | (d[25] << 1) | d[26];
    let b6 = (d[27] << 3) | (d[28] << 2) | (d[29] << 1) | d[30];
    let b7 = (d[31] << 3) | (d[32] << 2) | (d[33] << 1) | d[34];
    let b8 = (d[35] << 2) | (d[36] << 1) | d[37];

    // Map 4-bit D-STAR V/UV (0..15) -> 5-bit AMBE+2 V/UV (0..31), 6-bit gain -> 5-bit, 4-bit HOC1 -> 5-bit
    let b1_5 = (b1_4 << 1) | (b1_4 & 1);
    let b2_5 = b2_6 >> 1;
    let b5_5 = b5_4 << 1;

    prioritize(&[b0, b1_5, b2_5, b3, b4, b5_5, b6, b7, b8])
}

#[cfg(test)]
mod tests {
    use super::*;
    use blip25_vocoder::halfrate::frame::encode_code_vectors;
    use blip25_vocoder::halfrate::priority::deprioritize;
    use std::f32::consts::PI;

    /// Pack AMBE+2 params into a D-STAR AMBE-2400 72-bit interleaved frame for end-to-end test!
    fn encode_dstar_ambe2400_bits(ambe2_info: &[u16; 4]) -> [u8; 72] {
        let b = deprioritize(ambe2_info);
        let (b0, b1, b2, b3, b4, b5, b6, b7, b8) = (
            b[0],
            b[1] >> 1,
            (b[2] << 1).min(63),
            b[3],
            b[4],
            b[5] >> 1,
            b[6],
            b[7],
            b[8],
        );
        let mut d = [0u16; 49];
        d[0] = (b0 >> 6) & 1; d[1] = (b0 >> 5) & 1; d[2] = (b0 >> 4) & 1;
        d[3] = (b0 >> 3) & 1; d[4] = (b0 >> 2) & 1; d[5] = (b0 >> 1) & 1; d[48] = b0 & 1;
        d[38] = (b1 >> 3) & 1; d[39] = (b1 >> 2) & 1; d[40] = (b1 >> 1) & 1; d[41] = b1 & 1;
        d[6] = (b2 >> 5) & 1; d[7] = (b2 >> 4) & 1; d[8] = (b2 >> 3) & 1;
        d[9] = (b2 >> 2) & 1; d[42] = (b2 >> 1) & 1; d[43] = b2 & 1;
        d[10] = (b3 >> 8) & 1; d[11] = (b3 >> 7) & 1; d[12] = (b3 >> 6) & 1;
        d[13] = (b3 >> 5) & 1; d[14] = (b3 >> 4) & 1; d[15] = (b3 >> 3) & 1;
        d[16] = (b3 >> 2) & 1; d[44] = (b3 >> 1) & 1; d[45] = b3 & 1;
        d[17] = (b4 >> 6) & 1; d[18] = (b4 >> 5) & 1; d[19] = (b4 >> 4) & 1;
        d[20] = (b4 >> 3) & 1; d[21] = (b4 >> 2) & 1; d[46] = (b4 >> 1) & 1; d[47] = b4 & 1;
        d[22] = (b5 >> 3) & 1; d[23] = (b5 >> 2) & 1; d[25] = (b5 >> 1) & 1; d[26] = b5 & 1;
        d[27] = (b6 >> 3) & 1; d[28] = (b6 >> 2) & 1; d[29] = (b6 >> 1) & 1; d[30] = b6 & 1;
        d[31] = (b7 >> 3) & 1; d[32] = (b7 >> 2) & 1; d[33] = (b7 >> 1) & 1; d[34] = b7 & 1;
        d[35] = (b8 >> 2) & 1; d[36] = (b8 >> 1) & 1; d[37] = b8 & 1;

        let mut u = [0u16; 4];
        let widths = [12usize, 12, 11, 14];
        let mut p = 0;
        for (vi, &w) in widths.iter().enumerate() {
            for _ in 0..w {
                u[vi] = (u[vi] << 1) | d[p];
                p += 1;
            }
        }
        let cw = encode_code_vectors(&u);
        let mut out = [0u8; 72];
        for i in 0..72 {
            out[i] = ((cw[DW[i]] >> DX[i]) & 1) as u8;
        }
        out
    }

    #[test]
    fn test_dstar_gmsk_ambe2400_end_to_end_voice_and_slowdata_decode() {
        let mut enc = Vocoder::new(Rate::HalfRate2450x2450);
        let mut bits: Vec<u8> = Vec::new();

        // Build 9 frames (180 ms): Frame 0 ends with Voice Sync 0x55 0x2D 0x16,
        // Frames 1..=8 carry 20-char Slow Data Text "MANDARINSDR D-STAR! "!
        let sd_text_blocks: [[u8; 6]; 4] = [
            [0x40, b'M', b'A', b'N', b'D', b'A'],
            [0x41, b'R', b'I', b'N', b'S', b'D'],
            [0x42, b'R', b' ', b'D', b'-', b'S'],
            [0x43, b'T', b'A', b'R', b'!', b' '],
        ];

        for f in 0..9usize {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (f * FRAME_SAMPLES + n) as f32 / 8000.0;
                pcm[n] = (10_500.0 * (2.0 * PI * 450.0 * t).sin()) as i16;
            }
            let info: [u16; 4] = enc.encode_info(&pcm).unwrap().try_into().unwrap();
            let vbits = encode_dstar_ambe2400_bits(&info);
            bits.extend_from_slice(&vbits);

            if f == 0 {
                for &v in &DSTAR_SYNC_PATTERN {
                    bits.push(if v > 0.0 { 1 } else { 0 });
                }
            } else {
                let blk_idx = (f - 1) / 2;
                let half = (f - 1) % 2;
                let sd3 = &sd_text_blocks[blk_idx][half * 3..half * 3 + 3];
                for bi in 0..3 {
                    let b = sd3[bi] ^ DSTAR_SCRAMBLER[bi];
                    for bit in 0..8 {
                        bits.push((b >> bit) & 1);
                    }
                }
            }
        }

        // Modulate GMSK bitstream at 48 kSPS (10 samples/bit) with DC offset
        let mut tx_g = GaussianFilter::new();
        let mut stream = Vec::new();
        for _ in 0..400 {
            stream.push(tx_g.process(0.0) + 0.05);
        }
        for &b in &bits {
            let level = if b == 1 { 0.25 } else { -0.25 };
            for _ in 0..SAMPLES_PER_BIT {
                stream.push(tx_g.process(level) + 0.05);
            }
        }
        for _ in 0..1600 {
            stream.push(tx_g.process(0.0) + 0.05);
        }

        let mut dec = DStarDecoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }

        assert!(dec.is_synced(), "DStarDecoder failed to lock on D-STAR Voice Sync!");
        assert!(
            dec.frames_decoded >= 8,
            "Expected >= 8 decoded D-STAR AMBE-2400 frames, got {}",
            dec.frames_decoded
        );
        assert!(
            msgs.iter().any(|m| m.text.contains("MANDARINSDR D-STAR!")),
            "Expected D-STAR Slow Data text message to decode, msgs={:?}",
            msgs
        );
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(peak > 1000, "Decoded D-STAR voice audio too quiet (peak={})", peak);
    }
}
