//! Native Pure-Rust Yaesu System Fusion (YSF / C4FM) Digital Voice Decoder.
//!
//! Decodes ALL THREE YSF voice modes directly inside MandarinSDR (Windows & Pi 4):
//! - **V/D Mode 2 (DN)** (`DT=2`, default Yaesu/WIRES-X mode): 5 × 104-bit VCH -> `26×4` deinterleave ->
//!   PN95 de-whitening -> tribit majority vote -> 49-bit AMBE+2 -> `blip25-vocoder` `HalfRate2450x2450`
//!   + DCH Viterbi/CRC16 decoding for **SRC / DST 10-char Callsigns**!
//! - **Voice Wide (VW / FR)** (`DT=3`, Full-Rate Voice): 5 × 144-bit IMBE (`fr_interleave`) ->
//!   `blip25-vocoder` `FullRate7200x4400`!
//! - **V/D Mode 1** (`DT=0`): 5 × 72-bit AMBE+2 (`YnW/YnX/YnY/YnZ`) ->
//!   `blip25-vocoder` `HalfRate2450x2450`!
//! - Frame Sync: 20 symbols (`0xD471C9634D`) + FICH (200 bits: 20×5 deinterleave + Viterbi K=5 +
//!   4× Golay(24,12) + CRC16-CCITT).

use blip25_vocoder::fec::golay_24_12_decode;
use blip25_vocoder::fullrate::frame as fullrate_frame;
use blip25_vocoder::halfrate::frame as halfrate_frame;
use blip25_vocoder::vocoder::{FrameStatus, Rate, Vocoder, FRAME_SAMPLES};

use super::voice_common::{
    dibit_to_symbol, symbol_to_dibit, warm_vocoder_enhancement, RrcFilter, VoiceAudioOut,
    VoiceAudioParams,
};
use super::DigitalMessage;

const SAMPLES_PER_SYM: usize = 10; // 48,000 / 4,800
const SYNC_SYMS: usize = 20; // 40-bit YSF Frame Sync = 0xD471C9634D
const YSF_FRAME_SYNC: u64 = 0xD4_71C9_634D;
#[cfg(test)]
const FRAME_SYMS: usize = 480; // 20 FS + 100 FICH + 360 payload = 960 bits = 100 ms

/// YSF FICH / 5x20 dibit deinterleave table (100 dibit positions inside 200 bits).
const INTERLEAVE_FICH: [usize; 100] = {
    let mut t = [0usize; 100];
    let mut i = 0;
    while i < 100 {
        let row = i / 5;
        let col = i % 5;
        t[i] = col * 40 + row * 2;
        i += 1;
    }
    t
};

/// YSF VD2 104-bit VCH deinterleave permutation (26 rows x 4 cols).
const VD2_INTERLEAVE: [usize; 104] = {
    let mut t = [0usize; 104];
    let mut i = 0;
    while i < 104 {
        let row = i / 4;
        let col = i % 4;
        t[i] = col * 26 + row;
        i += 1;
    }
    t
};

/// YSF Voice Wide (VW) 144-bit IMBE deinterleave table.
const FR_INTERLEAVE: [usize; 144] = [
    0, 7, 12, 19, 24, 31, 36, 43, 48, 55, 60, 67,
    72, 79, 84, 91, 96, 103, 108, 115, 120, 127, 132,
    139, 1, 6, 13, 18, 25, 30, 37, 42, 49, 54, 61,
    66, 73, 78, 85, 90, 97, 102, 109, 114, 121, 126,
    133, 138, 2, 9, 14, 21, 26, 33, 38, 45, 50, 57,
    62, 69, 74, 81, 86, 93, 98, 105, 110, 117, 122,
    129, 134, 141, 3, 8, 15, 20, 27, 32, 39, 44, 51,
    56, 63, 68, 75, 80, 87, 92, 99, 104, 111, 116,
    123, 128, 135, 140, 4, 11, 16, 23, 28, 35, 40,
    47, 52, 59, 64,
    71, 76, 83, 88, 95, 100, 107, 112, 119, 124, 131,
    136, 143, 5, 10,
    17, 22, 29, 34, 41, 46, 53, 58, 65, 70, 77,
    82, 89, 94, 101,
    106, 113, 118, 125, 130, 137, 142,
];

/// YSF V/D Mode 1 AMBE+2 36-dibit interleave tables (same as NXDN).
const YW: [usize; 36] = [
    0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1,
    0, 1, 0, 1, 0, 2, 0, 2, 0, 2, 0, 2, 0, 2, 0, 2, 0, 2,
];
const YX: [usize; 36] = [
    23, 10, 22, 9, 21, 8, 20, 7, 19, 6, 18, 5, 17, 4, 16, 3, 15, 2,
    14, 1, 13, 0, 12, 10, 11, 9, 10, 8, 9, 7, 8, 6, 7, 5, 6, 4,
];
const YY: [usize; 36] = [
    0, 2, 0, 2, 0, 2, 0, 2, 0, 3, 0, 3, 1, 3, 1, 3, 1, 3,
    1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3, 1, 3,
];
const YZ: [usize; 36] = [
    5, 3, 4, 2, 3, 1, 2, 0, 1, 13, 0, 12, 22, 11, 21, 10, 20, 9,
    19, 8, 18, 7, 17, 6, 16, 5, 15, 4, 14, 3, 13, 2, 12, 1, 11, 0,
];

/// YSF PN95 whitening sequence (x^9 + x^5 + 1, seed 0x1C9 -> 0x93, 0xD7, 0x51, ...).
const WHITENING_BYTES: [u8; 20] = [
    0x93, 0xD7, 0x51, 0x21, 0x9C, 0x2F, 0x6C, 0xD0, 0xEF, 0x0F,
    0xF8, 0x3D, 0xF1, 0x73, 0x20, 0x94, 0xED, 0x1E, 0x7C, 0xD8,
];

#[inline]
fn pn95_bit(idx: usize) -> u8 {
    (WHITENING_BYTES[idx / 8] >> (7 - (idx % 8))) & 1
}

fn build_ysf_sync_template() -> ([f32; SYNC_SYMS], f32, f32) {
    let mut raw = [0.0f32; SYNC_SYMS];
    for i in 0..SYNC_SYMS {
        let shift = (SYNC_SYMS - 1 - i) * 2;
        raw[i] = dibit_to_symbol(((YSF_FRAME_SYNC >> shift) & 3) as u8);
    }
    let mean = raw.iter().sum::<f32>() / SYNC_SYMS as f32;
    let var: f32 = raw.iter().map(|&v| (v - mean) * (v - mean)).sum();
    let inv_std = 1.0 / var.sqrt().max(1e-6);
    let mut norm = [0.0f32; SYNC_SYMS];
    for i in 0..SYNC_SYMS {
        norm[i] = (raw[i] - mean) * inv_std;
    }
    (norm, mean, var)
}

#[derive(Debug, Clone, Copy)]
struct YsfFich {
    fi: u8,    // 0=HC, 1=CC, 2=TC, 3=Test
    dt: u8,    // 0=VD1, 1=DataFR, 2=VD2(DN), 3=VoiceFR(VW)
    fn_idx: u8,
    ft: u8,
    dg_id: u8,
}

pub struct YsfDecoder {
    rrc: RrcFilter,
    tmpl: [f32; SYNC_SYMS],
    tmpl_mean: f32,
    tmpl_var: f32,

    hist: Vec<f32>,
    hist_mask: usize,
    sample_idx: u64,

    best_corr: f32,
    best_corr_idx: u64,
    best_dc: f32,
    best_scale: f32,

    pending_end: Option<(u64, f32, f32, f32)>,
    cooldown_until: u64,

    last_fich: Option<YsfFich>,
    last_src: String,
    last_dst: String,

    vocoder_hr: Vocoder, // HalfRate2450x2450 for VD2 (DN) & VD1
    vocoder_fr: Vocoder, // FullRate7200x4400 for VW (Voice Wide)
    audio_out: VoiceAudioOut,
    frames_decoded: u64,
    last_log_sample: u64,
    last_sync_sample: u64,
}

impl YsfDecoder {
    pub fn new() -> Self {
        let (tmpl, tmpl_mean, tmpl_var) = build_ysf_sync_template();
        let mut vocoder_hr = Vocoder::new(Rate::HalfRate2450x2450);
        vocoder_hr.set_enhancement(warm_vocoder_enhancement());
        let mut vocoder_fr = Vocoder::new(Rate::FullRate7200x4400);
        vocoder_fr.set_enhancement(warm_vocoder_enhancement());
        Self {
            rrc: RrcFilter::new(SAMPLES_PER_SYM, 0.2, 4),
            tmpl,
            tmpl_mean,
            tmpl_var,
            hist: vec![0.0; 16384],
            hist_mask: 16383,
            sample_idx: 0,
            best_corr: 0.0,
            best_corr_idx: 0,
            best_dc: 0.0,
            best_scale: 1.0,
            pending_end: None,
            cooldown_until: 0,
            last_fich: None,
            last_src: String::new(),
            last_dst: String::new(),
            vocoder_hr,
            vocoder_fr,
            audio_out: VoiceAudioOut::new(40),
            frames_decoded: 0,
            last_log_sample: 0,
            last_sync_sample: 0,
        }
    }

    pub fn reset(&mut self) {
        self.rrc.reset();
        self.hist.fill(0.0);
        self.best_corr = 0.0;
        self.pending_end = None;
        self.cooldown_until = 0;
        self.last_fich = None;
        self.last_src.clear();
        self.last_dst.clear();
        self.vocoder_hr.reset();
        self.vocoder_fr.reset();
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

    fn corr_at(&self, end_idx: u64) -> (f32, f32, f32) {
        let start = end_idx - ((SYNC_SYMS - 1) * SAMPLES_PER_SYM) as u64;
        let mut w = [0.0f32; SYNC_SYMS];
        let mut sum = 0.0f32;
        for k in 0..SYNC_SYMS {
            let v = self.hist_at(start + (k * SAMPLES_PER_SYM) as u64);
            w[k] = v;
            sum += v;
        }
        let mean = sum / SYNC_SYMS as f32;
        let mut var = 0.0f32;
        let mut dot = 0.0f32;
        for k in 0..SYNC_SYMS {
            let d = w[k] - mean;
            var += d * d;
            dot += d * self.tmpl[k];
        }
        if var < 1e-4 {
            return (0.0, 0.0, 1.0);
        }
        let corr = dot / var.sqrt();
        let scale = (self.tmpl_var / var).sqrt();
        let dc = mean - self.tmpl_mean / scale;
        (corr, dc, scale)
    }

    pub fn process(
        &mut self,
        disc_48k: &[f32],
        audio: VoiceAudioParams,
        out_msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<i16> {
        for &raw_s in disc_48k {
            let s = self.rrc.process(raw_s);
            let cur = self.sample_idx;
            self.hist[(cur as usize) & self.hist_mask] = s;

            if let Some((frame_end, frac, dc, scale)) = self.pending_end {
                if cur >= frame_end + 2 {
                    self.pending_end = None;
                    let first_post_fs = frame_end - (459 * SAMPLES_PER_SYM) as u64;
                    let mut dibits = [0u8; 460]; // 100 FICH + 360 Payload
                    for k in 0..460 {
                        let v = self.hist_at_frac(first_post_fs + (k * SAMPLES_PER_SYM) as u64, frac);
                        dibits[k] = symbol_to_dibit((v - dc) * scale);
                    }
                    self.decode_ysf_frame(&dibits, out_msgs);
                }
            }

            if self.pending_end.is_none()
                && cur >= (SYNC_SYMS * SAMPLES_PER_SYM + 4) as u64
                && cur >= self.cooldown_until
            {
                let (corr, dc, scale) = self.corr_at(cur);
                if corr >= 0.78 && corr > self.best_corr {
                    self.best_corr = corr;
                    self.best_corr_idx = cur;
                    self.best_dc = dc;
                    self.best_scale = scale;
                }
                if self.best_corr >= 0.78 && cur >= self.best_corr_idx + 5 {
                    let sync_end = self.best_corr_idx;
                    let (c_m, _, _) = self.corr_at(sync_end.saturating_sub(1));
                    let c_0 = self.best_corr;
                    let (c_p, _, _) = self.corr_at(sync_end + 1);
                    let denom = 2.0 * (c_m - 2.0 * c_0 + c_p);
                    let frac = if denom.abs() > 1e-5 {
                        ((c_m - c_p) / denom).clamp(-0.5, 0.5)
                    } else {
                        0.0
                    };
                    self.best_corr = 0.0;
                    self.last_sync_sample = sync_end;
                    let frame_end = sync_end + (460 * SAMPLES_PER_SYM) as u64;
                    self.pending_end = Some((frame_end, frac, self.best_dc, self.best_scale));
                    self.cooldown_until = frame_end.saturating_sub((16 * SAMPLES_PER_SYM) as u64);
                }
            }

            self.sample_idx += 1;
        }
        self.audio_out.drain_48k(disc_48k.len(), audio)
    }

    fn decode_ysf_frame(&mut self, dibits: &[u8; 460], out_msgs: &mut Vec<DigitalMessage>) {
        // 1. Decode 100-dibit (200-bit) FICH
        let fich = match decode_ysf_fich(&dibits[0..100]) {
            Some(f) => {
                self.last_fich = Some(f);
                f
            }
            None => match self.last_fich {
                Some(prev) if prev.fi == 1 => prev,
                _ => return,
            },
        };

        let payload = &dibits[100..460]; // 360 dibits = 720 bits (5 x 72 dibits)

        // Header / Terminator Callsign extraction (CSD1 = DST 10 chars + SRC 10 chars)
        if fich.fi == 0 || fich.fi == 2 {
            if let Some((dst, src)) = decode_ysf_header_csd1(payload) {
                self.last_dst = dst.clone();
                self.last_src = src.clone();
                let lbl = if fich.fi == 0 {
                    "Start rozmowy (HC)"
                } else {
                    "Koniec rozmowy (TC)"
                };
                out_msgs.push(DigitalMessage::with_meta(
                    "YSF",
                    Some(src),
                    Some(dst),
                    format!("{} • DG-ID:{}", lbl, fich.dg_id),
                    None,
                ));
            }
            return;
        }

        if fich.fi != 1 {
            return;
        }

        let mut valid_frames = 0u8;
        let mut pcm_8k = [0i16; FRAME_SAMPLES];

        match fich.dt {
            // ---- V/D Mode 2 (DN — Default Yaesu/WIRES-X Digital Narrow!) ----
            2 => {
                // 5 blocks of 72 dibits: first 20 dibits (40 bits) = DCH, next 52 dibits (104 bits) = VCH
                let mut dch_bits = [0u8; 200];
                let mut dch_pos = 0usize;

                for blk in 0..5 {
                    let b = &payload[blk * 72..(blk + 1) * 72];
                    for j in 0..20 {
                        dch_bits[dch_pos] = (b[j] >> 1) & 1;
                        dch_bits[dch_pos + 1] = b[j] & 1;
                        dch_pos += 2;
                    }

                    // Extract & deinterleave 104 VCH bits + XOR PN95
                    let mut vech = [0u8; 104];
                    for j in 0..52 {
                        let d = b[20 + j];
                        let p0 = VD2_INTERLEAVE[2 * j];
                        let p1 = VD2_INTERLEAVE[2 * j + 1];
                        vech[p0] = ((d >> 1) & 1) ^ pn95_bit(p0);
                        vech[p1] = (d & 1) ^ pn95_bit(p1);
                    }

                    // Tribit majority voting on first 81 bits -> 27 bits + remaining 22 bits = 49 AMBE+2 bits!
                    let mut ambe_d = [0u8; 49];
                    let mut vote_disagreements = 0u8;
                    for j in 0..27 {
                        let a = vech[3 * j];
                        let b_bit = vech[3 * j + 1];
                        let c = vech[3 * j + 2];
                        let sum = a + b_bit + c;
                        ambe_d[j] = if sum >= 2 { 1 } else { 0 };
                        if sum == 1 || sum == 2 {
                            vote_disagreements += 1;
                        }
                    }
                    for j in 0..22 {
                        ambe_d[27 + j] = vech[81 + j];
                    }

                    // Pack 49 natural-order AMBE_d bits into 7 bytes and decode via HalfRate2450x2450!
                    let mut bytes7 = [0u8; 7];
                    for (bi, &bit) in ambe_d.iter().enumerate() {
                        if bit != 0 {
                            bytes7[bi / 8] |= 1 << (7 - (bi % 8));
                        }
                    }
                    let info = halfrate_frame::unpack_natural(&bytes7);
                    let status = if vote_disagreements > 10 {
                        FrameStatus::LOST
                    } else {
                        FrameStatus::new(vote_disagreements.min(15) as u32, false)
                    };
                    if self
                        .vocoder_hr
                        .decode_info_into(&info, status, &mut pcm_8k)
                        .is_ok()
                    {
                        if vote_disagreements <= 10 {
                            valid_frames += 1;
                        }
                        self.audio_out.push_8k(&pcm_8k);
                    }
                }

                // Decode DCH (FN=0 -> DST/SRC callsigns in VD2!)
                if fich.fn_idx == 0 {
                    if let Some(dch10) = decode_ysf_vd2_dch(&dch_bits) {
                        let txt = String::from_utf8_lossy(&dch10).trim().to_string();
                        if !txt.is_empty() && txt.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
                            self.last_src = txt;
                        }
                    }
                }
            }

            // ---- Voice Wide (VW / FR — Full-Rate IMBE 7200x4400!) ----
            3 => {
                // Skip sub-header frame (FT=1, FN=0 carries CSD3 instead of voice)
                if !(fich.ft == 1 && fich.fn_idx == 0) {
                    for blk in 0..5 {
                        let b = &payload[blk * 72..(blk + 1) * 72];
                        let mut raw_bits = [0u8; 144];
                        for j in 0..72 {
                            raw_bits[2 * j] = (b[j] >> 1) & 1;
                            raw_bits[2 * j + 1] = b[j] & 1;
                        }
                        let mut vch = [0u8; 144];
                        for j in 0..144 {
                            vch[j] = raw_bits[FR_INTERLEAVE[j]];
                        }
                        // Unpack 8 IMBE code vectors (23,23,23,23,15,15,15,7) -> Golay/Hamming/PN -> PCM!
                        let mut c = [0u32; 8];
                        let mut k = 0usize;
                        for n in 0..4 {
                            for m in (0..23).rev() {
                                c[n] |= (vch[k] as u32) << m;
                                k += 1;
                            }
                        }
                        for n in 4..7 {
                            for m in (0..15).rev() {
                                c[n] |= (vch[k] as u32) << m;
                                k += 1;
                            }
                        }
                        for m in (0..7).rev() {
                            c[7] |= (vch[k] as u32) << m;
                            k += 1;
                        }
                        // Re-interleave into standard Annex-H dibits via fullrate::fec or decode directly!
                        let dec_fr = decode_imbe_code_vectors(&c);
                        let status = if dec_fr.errors[0] > 3 {
                            FrameStatus::LOST
                        } else {
                            FrameStatus::new(dec_fr.error_total().min(15) as u32, false)
                        };
                        if self
                            .vocoder_fr
                            .decode_info_into(&dec_fr.info, status, &mut pcm_8k)
                            .is_ok()
                        {
                            if dec_fr.errors[0] <= 3 {
                                valid_frames += 1;
                            }
                            self.audio_out.push_8k(&pcm_8k);
                        }
                    }
                }
            }

            // ---- V/D Mode 1 (AMBE+2 3600x2450) ----
            0 => {
                for blk in 0..5 {
                    let b = &payload[blk * 72 + 36..(blk + 1) * 72];
                    let mut cw = [0u32; 4];
                    for i in 0..36 {
                        let d = b[i];
                        cw[YW[i]] |= (((d >> 1) & 1) as u32) << YX[i];
                        cw[YY[i]] |= ((d & 1) as u32) << YZ[i];
                    }
                    let decoded = halfrate_frame::decode_code_vectors(cw);
                    let status = if decoded.errors[0] > 3 {
                        FrameStatus::LOST
                    } else {
                        FrameStatus::new(decoded.error_total().min(15) as u32, false)
                    };
                    if self
                        .vocoder_hr
                        .decode_info_into(&decoded.info, status, &mut pcm_8k)
                        .is_ok()
                    {
                        if decoded.errors[0] <= 3 {
                            valid_frames += 1;
                        }
                        self.audio_out.push_8k(&pcm_8k);
                    }
                }
            }

            _ => {}
        }

        if valid_frames > 0 {
            self.frames_decoded += valid_frames as u64;
            self.last_sync_sample = self.sample_idx;
            if self.sample_idx.saturating_sub(self.last_log_sample) > 48_000 * 3 {
                self.last_log_sample = self.sample_idx;
                let mode_str = match fich.dt {
                    0 => "V/D1 AMBE+2",
                    2 => "DN (V/D2) AMBE+2",
                    3 => "VW (FR) IMBE",
                    _ => "C4FM",
                };
                out_msgs.push(DigitalMessage::with_meta(
                    "YSF",
                    if self.last_src.is_empty() {
                        Some(format!("DG-ID:{}", fich.dg_id))
                    } else {
                        Some(self.last_src.clone())
                    },
                    if self.last_dst.is_empty() {
                        None
                    } else {
                        Some(self.last_dst.clone())
                    },
                    format!("Mowa {} • {}/5 ramek OK", mode_str, valid_frames),
                    None,
                ));
            }
        }
    }
}

/// Decode 8 IMBE code vectors (already deinterleaved from YSF VW) using `blip25-vocoder`'s exact FEC/PN.
fn decode_imbe_code_vectors(c: &[u32; 8]) -> fullrate_frame::Frame {
    use blip25_vocoder::fec::{golay_23_12_decode, hamming_15_11_decode};
    use blip25_vocoder::fullrate::fec::modulation_masks;

    let d0 = golay_23_12_decode(c[0]);
    let masks = modulation_masks(d0.info);
    let d1 = golay_23_12_decode(c[1] ^ masks[1]);
    let d2 = golay_23_12_decode(c[2] ^ masks[2]);
    let d3 = golay_23_12_decode(c[3] ^ masks[3]);
    let d4 = hamming_15_11_decode((c[4] ^ masks[4]) as u16);
    let d5 = hamming_15_11_decode((c[5] ^ masks[5]) as u16);
    let d6 = hamming_15_11_decode((c[6] ^ masks[6]) as u16);
    let u7 = (c[7] & 0x7F) as u16;

    fullrate_frame::Frame {
        info: [
            d0.info, d1.info, d2.info, d3.info, d4.info, d5.info, d6.info, u7,
        ],
        errors: [
            d0.errors, d1.errors, d2.errors, d3.errors, d4.errors, d5.errors, d6.errors, 0,
        ],
    }
}

/// YSF K=5 rate-1/2 Viterbi decoder (polynomials G1=10011, G2=11101, identical to MMDVMHost `YSFConvolution`).
fn ysf_viterbi_decode(pairs: &[(u8, u8)], out_bits: usize) -> Vec<u8> {
    const BRANCH1: [u8; 8] = [0, 0, 0, 0, 1, 1, 1, 1];
    const BRANCH2: [u8; 8] = [0, 1, 1, 0, 0, 1, 1, 0];

    let mut old_m = [0u16; 16];
    let mut new_m = [0u16; 16];
    let mut decisions = Vec::with_capacity(pairs.len());

    for &(s0, s1) in pairs {
        let mut dec = 0u64;
        for i in 0..8usize {
            let j = i * 2;
            let metric = ((BRANCH1[i] ^ s0) + (BRANCH2[i] ^ s1)) as u16;

            let m0 = old_m[i].saturating_add(metric);
            let m1 = old_m[i + 8].saturating_add(2 - metric);
            let d0 = if m0 >= m1 { 1u64 } else { 0u64 };
            new_m[j] = if d0 != 0 { m1 } else { m0 };

            let m0 = old_m[i].saturating_add(2 - metric);
            let m1 = old_m[i + 8].saturating_add(metric);
            let d1 = if m0 >= m1 { 1u64 } else { 0u64 };
            new_m[j + 1] = if d1 != 0 { m1 } else { m0 };

            dec |= (d1 << (j + 1)) | (d0 << j);
        }
        decisions.push(dec);
        old_m = new_m;
    }

    let mut out = vec![0u8; out_bits];
    let mut state = 0u32;
    let mut dp = pairs.len();
    for pos in (0..out_bits).rev() {
        if dp == 0 {
            break;
        }
        dp -= 1;
        let idx = (state >> 4) & 0x0F;
        let bit = ((decisions[dp] >> idx) & 1) as u8;
        state = ((bit as u32) << 7) | (state >> 1);
        out[pos] = bit;
    }
    out
}

/// YSF CRC-16-CCITT (poly 0x1021, init 0x0000, final XOR 0xFFFF).
fn ysf_crc16_valid(bytes: &[u8]) -> bool {
    if bytes.len() < 3 {
        return false;
    }
    let mut crc: u16 = 0x0000;
    for &b in &bytes[..bytes.len() - 2] {
        for bit in (0..8).rev() {
            let msb = (crc & 0x8000) != 0;
            crc <<= 1;
            if ((b >> bit) & 1) != 0 {
                crc |= 1;
            }
            if msb {
                crc ^= 0x1021;
            }
        }
    }
    for _ in 0..16 {
        let msb = (crc & 0x8000) != 0;
        crc <<= 1;
        if msb {
            crc ^= 0x1021;
        }
    }
    crc ^= 0xFFFF;
    let rx = u16::from_be_bytes([bytes[bytes.len() - 2], bytes[bytes.len() - 1]]);
    crc == rx
}

fn decode_ysf_fich(fich_dibits: &[u8]) -> Option<YsfFich> {
    let mut raw_bits = [0u8; 200];
    for i in 0..100 {
        raw_bits[2 * i] = (fich_dibits[i] >> 1) & 1;
        raw_bits[2 * i + 1] = fich_dibits[i] & 1;
    }
    let mut pairs = Vec::with_capacity(100);
    for i in 0..100 {
        let n = INTERLEAVE_FICH[i];
        pairs.push((raw_bits[n], raw_bits[n + 1]));
    }
    let dec_bits = ysf_viterbi_decode(&pairs, 96);

    // 4 x Golay(24,12) codewords -> 48 bits (6 bytes)
    let mut info12 = [0u16; 4];
    for g in 0..4 {
        let mut cw24 = 0u32;
        for b in 0..24 {
            cw24 = (cw24 << 1) | (dec_bits[g * 24 + b] as u32);
        }
        let d = golay_24_12_decode(cw24);
        if d.errors > 3 {
            return None;
        }
        info12[g] = d.info;
    }

    let fich = [
        ((info12[0] >> 4) & 0xFF) as u8,
        (((info12[0] << 4) & 0xF0) | ((info12[1] >> 8) & 0x0F)) as u8,
        (info12[1] & 0xFF) as u8,
        ((info12[2] >> 4) & 0xFF) as u8,
        (((info12[2] << 4) & 0xF0) | ((info12[3] >> 8) & 0x0F)) as u8,
        (info12[3] & 0xFF) as u8,
    ];

    if !ysf_crc16_valid(&fich) {
        return None;
    }

    Some(YsfFich {
        fi: (fich[0] >> 6) & 0x03,
        dt: fich[0] & 0x03,
        fn_idx: (fich[1] >> 3) & 0x07,
        ft: fich[1] & 0x07,
        dg_id: fich[3] & 0x7F,
    })
}

fn decode_ysf_vd2_dch(dch_bits: &[u8; 200]) -> Option<[u8; 10]> {
    let mut pairs = Vec::with_capacity(100);
    for i in 0..100 {
        let n = INTERLEAVE_FICH[i];
        pairs.push((dch_bits[n], dch_bits[n + 1]));
    }
    let bits = ysf_viterbi_decode(&pairs, 96);
    let mut bytes = [0u8; 12];
    for i in 0..96 {
        if bits[i] != 0 {
            bytes[i / 8] |= 1 << (7 - (i % 8));
        }
    }
    if !ysf_crc16_valid(&bytes) {
        return None;
    }
    let mut out = [0u8; 10];
    for i in 0..10 {
        out[i] = bytes[i] ^ WHITENING_BYTES[i];
    }
    Some(out)
}

fn decode_ysf_header_csd1(payload_dibits: &[u8]) -> Option<(String, String)> {
    // CSD1 sits in the first 180 dibits (360 bits) of HC/TC payload, interleaved 9x20
    if payload_dibits.len() < 180 {
        return None;
    }
    let mut raw = [0u8; 360];
    for i in 0..180 {
        raw[2 * i] = (payload_dibits[i] >> 1) & 1;
        raw[2 * i + 1] = payload_dibits[i] & 1;
    }
    let mut pairs = Vec::with_capacity(180);
    for i in 0..180 {
        let row = i / 9;
        let col = i % 9;
        let n = col * 40 + row * 2;
        pairs.push((raw[n], raw[n + 1]));
    }
    let bits = ysf_viterbi_decode(&pairs, 176);
    let mut bytes = [0u8; 22];
    for i in 0..176 {
        if bits[i] != 0 {
            bytes[i / 8] |= 1 << (7 - (i % 8));
        }
    }
    if !ysf_crc16_valid(&bytes) {
        return None;
    }
    for i in 0..20 {
        bytes[i] ^= WHITENING_BYTES[i];
    }
    let dst = String::from_utf8_lossy(&bytes[0..10]).trim().to_string();
    let src = String::from_utf8_lossy(&bytes[10..20]).trim().to_string();
    Some((dst, src))
}

#[cfg(test)]
mod tests {
    use super::*;
    use blip25_vocoder::fec::golay_24_12_encode;
    use std::f32::consts::PI;

    fn ysf_conv_encode(bits: &[u8]) -> Vec<(u8, u8)> {
        let (mut d1, mut d2, mut d3, mut d4) = (0u8, 0u8, 0u8, 0u8);
        let mut out = Vec::with_capacity(bits.len());
        for &d in bits {
            let g1 = (d + d3 + d4) & 1;
            let g2 = (d + d1 + d2 + d4) & 1;
            d4 = d3;
            d3 = d2;
            d2 = d1;
            d1 = d;
            out.push((g1, g2));
        }
        out
    }

    fn ysf_crc16_add(bytes: &mut [u8]) {
        let n = bytes.len();
        let mut crc: u16 = 0;
        for &b in &bytes[..n - 2] {
            for bit in (0..8).rev() {
                let msb = (crc & 0x8000) != 0;
                crc <<= 1;
                if ((b >> bit) & 1) != 0 {
                    crc |= 1;
                }
                if msb {
                    crc ^= 0x1021;
                }
            }
        }
        for _ in 0..16 {
            let msb = (crc & 0x8000) != 0;
            crc <<= 1;
            if msb {
                crc ^= 0x1021;
            }
        }
        crc ^= 0xFFFF;
        bytes[n - 2] = (crc >> 8) as u8;
        bytes[n - 1] = (crc & 0xFF) as u8;
    }

    fn encode_fich_dibits(fi: u8, dt: u8, dg_id: u8) -> [u8; 100] {
        let mut fich = [0u8; 6];
        fich[0] = ((fi & 3) << 6) | (dt & 3);
        fich[3] = dg_id & 0x7F;
        ysf_crc16_add(&mut fich);

        let b0 = ((fich[0] as u16) << 4) | ((fich[1] as u16) >> 4);
        let b1 = (((fich[1] as u16) & 0x0F) << 8) | (fich[2] as u16);
        let b2 = ((fich[3] as u16) << 4) | ((fich[4] as u16) >> 4);
        let b3 = (((fich[4] as u16) & 0x0F) << 8) | (fich[5] as u16);

        let mut in_bits = Vec::with_capacity(100);
        for info in [b0, b1, b2, b3] {
            let cw = golay_24_12_encode(info);
            for bit in (0..24).rev() {
                in_bits.push(((cw >> bit) & 1) as u8);
            }
        }
        in_bits.extend_from_slice(&[0, 0, 0, 0]); // 4 tail zero bits for K=5
        let pairs = ysf_conv_encode(&in_bits);
        let mut raw_bits = [0u8; 200];
        for i in 0..100 {
            let n = INTERLEAVE_FICH[i];
            raw_bits[n] = pairs[i].0;
            raw_bits[n + 1] = pairs[i].1;
        }
        let mut dibits = [0u8; 100];
        for i in 0..100 {
            dibits[i] = (raw_bits[2 * i] << 1) | raw_bits[2 * i + 1];
        }
        dibits
    }

    #[test]
    fn test_ysf_vd2_dn_end_to_end_ambe2_voice_decode() {
        // 1. Verify FICH round-trip
        let fich_d = encode_fich_dibits(1, 2, 42);
        let f = decode_ysf_fich(&fich_d).expect("YSF FICH decode failed");
        assert_eq!(f.fi, 1);
        assert_eq!(f.dt, 2);
        assert_eq!(f.dg_id, 42);

        // 2. Encode 5 AMBE+2 frames (100 ms @ 8 kHz) into YSF V/D Mode 2 (DN) 104-bit VCH blocks
        let mut enc = Vocoder::new(Rate::HalfRate2450x2450);
        let mut payload = [0u8; 360];
        for blk in 0..5 {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (blk * FRAME_SAMPLES + n) as f32 / 8000.0;
                pcm[n] = (11_000.0 * (2.0 * PI * 460.0 * t).sin()) as i16;
            }
            let wire7 = enc.encode_pcm(&pcm).expect("AMBE+2 encode");
            let mut vech = [0u8; 104];
            for j in 0..27 {
                let bit = (wire7[j / 8] >> (7 - (j % 8))) & 1;
                vech[3 * j] = bit;
                vech[3 * j + 1] = bit;
                vech[3 * j + 2] = bit;
            }
            for j in 0..22 {
                let idx = 27 + j;
                vech[81 + j] = (wire7[idx / 8] >> (7 - (idx % 8))) & 1;
            }
            // Whiten & interleave into 52 dibits
            for j in 0..52 {
                let p0 = VD2_INTERLEAVE[2 * j];
                let p1 = VD2_INTERLEAVE[2 * j + 1];
                let b1 = vech[p0] ^ pn95_bit(p0);
                let b0 = vech[p1] ^ pn95_bit(p1);
                payload[blk * 72 + 20 + j] = (b1 << 1) | b0;
            }
        }

        // 3. Assemble 480-symbol YSF frame and modulate C4FM RRC
        let mut syms = Vec::with_capacity(FRAME_SYMS);
        for i in 0..SYNC_SYMS {
            let d = ((YSF_FRAME_SYNC >> ((SYNC_SYMS - 1 - i) * 2)) & 3) as u8;
            syms.push(dibit_to_symbol(d));
        }
        for &d in &fich_d {
            syms.push(dibit_to_symbol(d));
        }
        for &d in &payload {
            syms.push(dibit_to_symbol(d));
        }

        let mut tx_rrc = RrcFilter::new(SAMPLES_PER_SYM, 0.2, 4);
        let mut stream = Vec::new();
        for _ in 0..600 {
            stream.push(tx_rrc.process(0.0) - 0.04);
        }
        for &sym in &syms {
            stream.push(0.18 * tx_rrc.process(sym * 10.0) - 0.04);
            for _ in 1..SAMPLES_PER_SYM {
                stream.push(0.18 * tx_rrc.process(0.0) - 0.04);
            }
        }
        for _ in 0..2400 {
            stream.push(tx_rrc.process(0.0) - 0.04);
        }

        let mut dec = YsfDecoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }

        assert!(dec.is_synced(), "YsfDecoder failed to lock on YSF FS!");
        assert!(
            dec.frames_decoded >= 5,
            "Expected >= 5 decoded YSF VD2 AMBE+2 frames, got {}",
            dec.frames_decoded
        );
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(peak > 1500, "Decoded YSF VD2 audio too quiet (peak={})", peak);
    }
}
