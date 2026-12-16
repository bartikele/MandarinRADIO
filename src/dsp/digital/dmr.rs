//! Native Pure-Rust DMR (ETSI TS 102 361-1) 4FSK + AMBE+2 Voice Decoder.
//!
//! Decodes live DMR Tier I/II/III digital voice directly inside MandarinSDR (Windows & Raspberry Pi 4)
//! with zero external tools:
//! - 48 kSPS flat FM discriminator input -> 4800 baud Root Raised Cosine (alpha=0.2) matched filter
//! - Automatic polarity & symbol-timing lock against all 8 official 48-bit DMR SYNC patterns
//!   (BS Voice/Data, MS Voice/Data, Direct DMO TS1/TS2 Voice/Data)
//! - Full 6-frame DMR Voice Superframe tracker (Frames A..F, 60 ms spacing) across both TDMA timeslots
//! - Soft-decision LLR extraction -> `blip25-vocoder` AMBE+2 3600x2450 (Golay(24,12) + Golay(23,12) + PN
//!   scrambling + MBE synthesis + Classical voice enhancement)
//! - Smooth 8 kHz -> 48 kHz upsampling with 3.5 kHz reconstruction LPF
//! - Clean silence when idle / data-only (never plays raw 4FSK beeping/buzzing!)

use blip25_vocoder::enhancement::EnhancementMode;
use blip25_vocoder::vocoder::{Rate, Vocoder, FRAME_SAMPLES};
use std::collections::VecDeque;
use std::f32::consts::PI;

use super::DigitalMessage;

const SAMPLE_RATE: f32 = 48_000.0;
const SAMPLES_PER_SYM: usize = 10; // Exact 48,000 / 4,800 = 10 samples/symbol
const BURST_SYMS: usize = 132; // 264 bits = 54 left + 24 sync/emb + 54 right
const SYNC_SYMS: usize = 24; // 48 bits
const SUPERFRAME_SPACING_SAMPLES: usize = 288 * SAMPLES_PER_SYM; // 60 ms = 2880 samples (same TDMA slot)
const HALF_SLOT_SPACING_SAMPLES: usize = 144 * SAMPLES_PER_SYM; // 30 ms = 1440 samples (other TDMA slot)

/// Official ETSI TS 102 361-1 Table 9.2 48-bit DMR SYNC patterns
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncKind {
    BsVoice,
    BsData,
    MsVoice,
    MsData,
    DirectVoiceTs1,
    DirectVoiceTs2,
    DirectDataTs1,
    DirectDataTs2,
}

impl SyncKind {
    fn is_voice(self) -> bool {
        matches!(
            self,
            SyncKind::BsVoice
                | SyncKind::MsVoice
                | SyncKind::DirectVoiceTs1
                | SyncKind::DirectVoiceTs2
        )
    }

    fn label(self) -> &'static str {
        match self {
            SyncKind::BsVoice => "BS Voice",
            SyncKind::BsData => "BS Data",
            SyncKind::MsVoice => "MS Voice",
            SyncKind::MsData => "MS Data",
            SyncKind::DirectVoiceTs1 => "DMO Voice TS1",
            SyncKind::DirectVoiceTs2 => "DMO Voice TS2",
            SyncKind::DirectDataTs1 => "DMO Data TS1",
            SyncKind::DirectDataTs2 => "DMO Data TS2",
        }
    }
}

const SYNC_TABLE: &[(SyncKind, u64)] = &[
    (SyncKind::BsVoice, 0x755FD7DF75F7),
    (SyncKind::BsData, 0xDFF57D75DF5D),
    (SyncKind::MsVoice, 0x7F7D5DD57DFD),
    (SyncKind::MsData, 0xD5D7F77FD757),
    (SyncKind::DirectVoiceTs1, 0x5D577F7757FF),
    (SyncKind::DirectVoiceTs2, 0x7DFFD5F55D5F),
    (SyncKind::DirectDataTs1, 0xF7FDD5DDFD55),
    (SyncKind::DirectDataTs2, 0xD7557F5FF7F5),
];

/// Maps a 2-bit DMR dibit to ideal 4FSK deviation symbol (ETSI TS 102 361-1 §10.2.2):
/// 01 -> +3, 00 -> +1, 10 -> -1, 11 -> -3
#[inline]
fn dibit_to_symbol(d: u8) -> f32 {
    match d & 3 {
        1 => 3.0,
        0 => 1.0,
        2 => -1.0,
        _ => -3.0,
    }
}

fn hex48_to_symbols(hex: u64) -> [f32; SYNC_SYMS] {
    let mut out = [0.0f32; SYNC_SYMS];
    for i in 0..SYNC_SYMS {
        let shift = (SYNC_SYMS - 1 - i) * 2;
        out[i] = dibit_to_symbol(((hex >> shift) & 3) as u8);
    }
    out
}

/// Precomputed normalized zero-mean unit-energy SYNC correlation templates.
struct SyncTemplate {
    kind: SyncKind,
    norm: [f32; SYNC_SYMS],
    raw_mean: f32,
    raw_var: f32,
}

fn build_sync_templates() -> Vec<SyncTemplate> {
    SYNC_TABLE
        .iter()
        .map(|&(kind, hex)| {
            let raw = hex48_to_symbols(hex);
            let mean = raw.iter().sum::<f32>() / SYNC_SYMS as f32;
            let var: f32 = raw.iter().map(|&v| (v - mean) * (v - mean)).sum();
            let inv_std = 1.0 / var.sqrt().max(1e-6);
            let mut norm = [0.0f32; SYNC_SYMS];
            for i in 0..SYNC_SYMS {
                norm[i] = (raw[i] - mean) * inv_std;
            }
            SyncTemplate {
                kind,
                norm,
                raw_mean: mean,
                raw_var: var,
            }
        })
        .collect()
}

/// Root Raised Cosine matched filter (beta = 0.2, 4800 sym/s @ 48 kSPS = 10 sps, 41 taps).
struct RrcFilter {
    taps: [f32; 41],
    buf: [f32; 41],
    pos: usize,
}

impl RrcFilter {
    fn new() -> Self {
        let n = 41usize;
        let half = (n / 2) as isize;
        let beta = 0.2f32;
        let sps = SAMPLES_PER_SYM as f32;
        let mut taps = [0.0f32; 41];
        let mut sum = 0.0f32;
        for i in 0..n {
            let t = (i as isize - half) as f32 / sps;
            let val = if t.abs() < 1e-6 {
                1.0 - beta + 4.0 * beta / PI
            } else if ((4.0 * beta * t).abs() - 1.0).abs() < 1e-5 {
                (beta / 2.0f32.sqrt())
                    * ((1.0 + 2.0 / PI) * (PI / (4.0 * beta)).sin()
                        + (1.0 - 2.0 / PI) * (PI / (4.0 * beta)).cos())
            } else {
                let num = (PI * t * (1.0 - beta)).sin()
                    + 4.0 * beta * t * (PI * t * (1.0 + beta)).cos();
                let den = PI * t * (1.0 - (4.0 * beta * t).powi(2));
                num / den
            };
            taps[i] = val;
            sum += val;
        }
        // Normalize DC gain to 1.0
        for v in &mut taps {
            *v /= sum;
        }
        Self {
            taps,
            buf: [0.0; 41],
            pos: 0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        self.buf[self.pos] = x;
        let mut acc = 0.0f32;
        let mut idx = self.pos;
        for &tap in &self.taps {
            acc += self.buf[idx] * tap;
            if idx == 0 {
                idx = self.taps.len() - 1;
            } else {
                idx -= 1;
            }
        }
        self.pos = (self.pos + 1) % self.taps.len();
        acc
    }
}

/// Simple 2-pole Butterworth 3.4 kHz audio low-pass at 48 kHz for crisp 8->48 kHz upsampling.
struct AudioLpf48k {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl AudioLpf48k {
    fn new(cutoff_hz: f32) -> Self {
        let w0 = 2.0 * PI * cutoff_hz / SAMPLE_RATE;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * 0.70710678);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - c) * 0.5) / a0,
            b1: (1.0 - c) / a0,
            b2: ((1.0 - c) * 0.5) / a0,
            a1: (-2.0 * c) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

struct PendingBurst {
    /// Absolute sample index at which symbol 131 (end of burst) arrives in the RRC stream
    end_sample: u64,
    slot_idx: usize,
    is_voice: bool,
    kind: SyncKind,
    frame_in_superframe: u8, // 0 = A (sync), 1..=5 = B..F (embedded)
    dc: f32,
    scale: f32, // multiplies (raw - dc) into ideal [-3, -1, +1, +3] domain (includes polarity sign!)
}

struct SlotState {
    vocoder: Vocoder,
    active_until_sample: u64,
    last_voice_log_sample: u64,
    frames_decoded: u64,
    color_code: Option<u8>,
}

impl SlotState {
    fn new() -> Self {
        let mut vocoder = Vocoder::new(Rate::HalfRate3600x2450);
        vocoder.set_enhancement(EnhancementMode::Classical(Default::default()));
        Self {
            vocoder,
            active_until_sample: 0,
            last_voice_log_sample: 0,
            frames_decoded: 0,
            color_code: None,
        }
    }
}

pub struct DmrDecoder {
    rrc: RrcFilter,
    templates: Vec<SyncTemplate>,
    /// Ring buffer of recent RRC-filtered 48 kSPS discriminator samples (holds >= 2048 samples)
    hist: Vec<f32>,
    hist_mask: usize,
    sample_idx: u64,

    // Sync peak tracker
    best_corr_abs: f32,
    best_corr_signed: f32,
    best_corr_idx: u64,
    best_corr_tmpl: usize,
    best_corr_dc: f32,
    best_corr_scale: f32,
    cooldown_until: u64,

    pending: Vec<PendingBurst>,
    slots: [SlotState; 2],
    active_slot: usize,
    slot_phase_anchor: Option<u64>,

    // Upsampler 8 kHz -> 48 kHz + output queue
    prev_8k: f32,
    lpf_48k: AudioLpf48k,
    audio_out_q: VecDeque<f32>,
    last_sync_sample: u64,
}

impl DmrDecoder {
    pub fn new() -> Self {
        Self {
            rrc: RrcFilter::new(),
            templates: build_sync_templates(),
            hist: vec![0.0; 2048],
            hist_mask: 2047,
            sample_idx: 0,
            best_corr_abs: 0.0,
            best_corr_signed: 0.0,
            best_corr_idx: 0,
            best_corr_tmpl: 0,
            best_corr_dc: 0.0,
            best_corr_scale: 1.0,
            cooldown_until: 0,
            pending: Vec::with_capacity(8),
            slots: [SlotState::new(), SlotState::new()],
            active_slot: 0,
            slot_phase_anchor: None,
            prev_8k: 0.0,
            lpf_48k: AudioLpf48k::new(3400.0),
            audio_out_q: VecDeque::with_capacity(16384),
            last_sync_sample: 0,
        }
    }

    pub fn reset(&mut self) {
        self.hist.fill(0.0);
        self.best_corr_abs = 0.0;
        self.cooldown_until = 0;
        self.pending.clear();
        self.slots[0].vocoder.reset();
        self.slots[1].vocoder.reset();
        self.slots[0].active_until_sample = 0;
        self.slots[1].active_until_sample = 0;
        self.slot_phase_anchor = None;
        self.audio_out_q.clear();
        self.last_sync_sample = 0;
    }

    pub fn is_synced(&self) -> bool {
        self.last_sync_sample > 0 && self.sample_idx.saturating_sub(self.last_sync_sample) < 48_000
    }

    #[inline]
    fn hist_at(&self, abs_idx: u64) -> f32 {
        self.hist[(abs_idx as usize) & self.hist_mask]
    }

    /// Processes a block of 48 kSPS flat FM discriminator samples (`audio_f32` without de-emphasis)
    /// and returns exactly `disc_48k.len()` decoded voice PCM samples (`i16`) — crisp AMBE+2 voice
    /// when a DMR call is active, or clean silence when idle (NEVER raw 4FSK beeping!).
    pub fn process(
        &mut self,
        disc_48k: &[f32],
        volume: f32,
        out_msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<i16> {
        for &raw_s in disc_48k {
            let s = self.rrc.process(raw_s);
            let cur_idx = self.sample_idx;
            self.hist[(cur_idx as usize) & self.hist_mask] = s;

            // 1. Continuous 24-symbol SYNC correlation once we have >= 80 symbols of history
            if cur_idx >= (80 * SAMPLES_PER_SYM) as u64 && cur_idx >= self.cooldown_until {
                self.scan_sync_at(cur_idx);
            }

            // Emit the local peak of a SYNC match once 5 samples have passed without a stronger match
            if self.best_corr_abs >= 0.78 && cur_idx >= self.best_corr_idx + 5 {
                self.commit_sync_peak();
            }

            // 2. Decode any scheduled bursts whose final symbol just arrived
            let mut i = 0;
            while i < self.pending.len() {
                if cur_idx >= self.pending[i].end_sample {
                    let burst = self.pending.swap_remove(i);
                    self.decode_burst(burst, out_msgs);
                } else {
                    i += 1;
                }
            }

            self.sample_idx += 1;
        }

        // Pull exact output block length from decoded voice queue (clean silence when idle!)
        let gain = (volume * 1.45).clamp(0.0, 3.0);
        let mut pcm_out = Vec::with_capacity(disc_48k.len());
        for _ in 0..disc_48k.len() {
            if let Some(v) = self.audio_out_q.pop_front() {
                let scaled = (v * gain).clamp(-32768.0, 32767.0) as i16;
                pcm_out.push(scaled);
            } else {
                pcm_out.push(0);
            }
        }
        // Prevent unbounded latency if two slots temporarily burst together
        if self.audio_out_q.len() > 14_400 {
            let drop_n = self.audio_out_q.len() - 4_800;
            self.audio_out_q.drain(0..drop_n);
        }
        pcm_out
    }

    fn scan_sync_at(&mut self, end_sync_idx: u64) {
        // Gather 24 symbol samples ending at end_sync_idx (spacing = 10 samples)
        let mut w = [0.0f32; SYNC_SYMS];
        let start_sync = end_sync_idx - ((SYNC_SYMS - 1) * SAMPLES_PER_SYM) as u64;
        let mut sum = 0.0f32;
        for k in 0..SYNC_SYMS {
            let v = self.hist_at(start_sync + (k * SAMPLES_PER_SYM) as u64);
            w[k] = v;
            sum += v;
        }
        let mean = sum / SYNC_SYMS as f32;
        let mut var = 0.0f32;
        for k in 0..SYNC_SYMS {
            let d = w[k] - mean;
            w[k] = d;
            var += d * d;
        }
        if var < 1e-4 {
            return;
        }
        let inv_std = 1.0 / var.sqrt();

        for (ti, tmpl) in self.templates.iter().enumerate() {
            let mut dot = 0.0f32;
            for k in 0..SYNC_SYMS {
                dot += w[k] * tmpl.norm[k];
            }
            let corr = dot * inv_std;
            let abs_c = corr.abs();
            if abs_c >= 0.78 && abs_c > self.best_corr_abs {
                // Least-squares fit: ideal = scale * (obs - dc)
                // cov(obs, raw) / var(obs) gives signed scale directly!
                let cov = dot * tmpl.raw_var.sqrt();
                let scale = if cov.abs() > 1e-6 {
                    // Best linear map from centered obs to centered raw
                    tmpl.raw_var / cov
                } else {
                    1.0
                };
                // Refine DC offset so scale * (mean - dc) == tmpl.raw_mean
                let dc = mean - tmpl.raw_mean / scale;
                self.best_corr_abs = abs_c;
                self.best_corr_signed = corr;
                self.best_corr_idx = end_sync_idx;
                self.best_corr_tmpl = ti;
                self.best_corr_dc = dc;
                self.best_corr_scale = scale;
            }
        }
    }

    fn commit_sync_peak(&mut self) {
        let tmpl_idx = self.best_corr_tmpl;
        let kind = self.templates[tmpl_idx].kind;
        let sync_end = self.best_corr_idx;
        let dc = self.best_corr_dc;
        let scale = self.best_corr_scale;

        self.best_corr_abs = 0.0;
        self.cooldown_until = sync_end + (80 * SAMPLES_PER_SYM) as u64;
        self.last_sync_sample = sync_end;

        // Assign TDMA slot (0 or 1) using 30 ms / 60 ms phase alignment
        let slot_idx = match kind {
            SyncKind::DirectVoiceTs1 | SyncKind::DirectDataTs1 => 0,
            SyncKind::DirectVoiceTs2 | SyncKind::DirectDataTs2 => 1,
            _ => {
                if let Some(anchor) = self.slot_phase_anchor {
                    let delta = sync_end.saturating_sub(anchor) % (SUPERFRAME_SPACING_SAMPLES as u64);
                    let d0 = delta.min(SUPERFRAME_SPACING_SAMPLES as u64 - delta);
                    let d1 = (delta as i64 - HALF_SLOT_SPACING_SAMPLES as i64).unsigned_abs();
                    if d0 <= d1 { 0 } else { 1 }
                } else {
                    self.slot_phase_anchor = Some(sync_end);
                    0
                }
            }
        };

        // Right payload is 54 symbols after the last SYNC symbol (index 77 -> index 131)
        let burst_end = sync_end + (54 * SAMPLES_PER_SYM) as u64;

        // Cancel any stale predicted frames on this slot near this burst (fresh SYNC overrides!)
        self.pending.retain(|p| {
            p.slot_idx != slot_idx
                || p.end_sample.abs_diff(burst_end) > (30 * SAMPLES_PER_SYM) as u64
        });

        self.pending.push(PendingBurst {
            end_sample: burst_end,
            slot_idx,
            is_voice: kind.is_voice(),
            kind,
            frame_in_superframe: 0,
            dc,
            scale,
        });

        // If this is a Voice SYNC (Frame A), schedule embedded frames B..F every 60 ms!
        if kind.is_voice() {
            // Remove older B..F predictions on this slot and replace with freshly timed ones
            self.pending.retain(|p| !(p.slot_idx == slot_idx && p.frame_in_superframe > 0));
            for f in 1..=5u8 {
                self.pending.push(PendingBurst {
                    end_sample: burst_end + (f as u64) * (SUPERFRAME_SPACING_SAMPLES as u64),
                    slot_idx,
                    is_voice: true,
                    kind,
                    frame_in_superframe: f,
                    dc,
                    scale,
                });
            }
            self.slots[slot_idx].active_until_sample =
                burst_end + 6 * (SUPERFRAME_SPACING_SAMPLES as u64);
        } else {
            // Data Sync on this slot (e.g. Voice Terminator / Idle) cancels predicted voice frames B..F
            self.pending.retain(|p| !(p.slot_idx == slot_idx && p.frame_in_superframe > 0));
        }
    }

    fn decode_burst(&mut self, burst: PendingBurst, out_msgs: &mut Vec<DigitalMessage>) {
        // Extract all 132 normalized 4FSK symbols of this burst from the ring buffer
        let burst_start = burst
            .end_sample
            .saturating_sub(((BURST_SYMS - 1) * SAMPLES_PER_SYM) as u64);
        let mut syms = [0.0f32; BURST_SYMS];
        let mut energy = 0.0f32;
        for k in 0..BURST_SYMS {
            let raw = self.hist_at(burst_start + (k * SAMPLES_PER_SYM) as u64);
            let norm = (raw - burst.dc) * burst.scale;
            syms[k] = norm;
            energy += norm * norm;
        }
        let rms = (energy / BURST_SYMS as f32).sqrt();
        // Guard against dead carrier / squelched noise on predicted B..F frames
        if rms < 0.6 || rms > 8.0 {
            return;
        }

        if !burst.is_voice {
            // Extract DMR Slot Type (20 bits split around SYNC: syms 49..54 = 10 bits, syms 78..83 = 10 bits)
            let mut st_word = 0u32;
            for k in (49..54).chain(78..83) {
                let d = symbol_to_dibit(syms[k]);
                st_word = (st_word << 2) | (d as u32);
            }
            if let Some(st_byte) = golay_20_8_decode(st_word) {
                let cc = (st_byte >> 4) & 0x0f;
                let dtype = st_byte & 0x0f;
                self.slots[burst.slot_idx].color_code = Some(cc);
                if dtype == 1 || dtype == 2 {
                    let lbl = if dtype == 1 {
                        "Voice LC Header"
                    } else {
                        "Voice Terminator"
                    };
                    out_msgs.push(DigitalMessage::with_meta(
                        "DMR",
                        Some(format!("TS{} CC:{}", burst.slot_idx + 1, cc)),
                        None,
                        format!("{} ({})", lbl, burst.kind.label()),
                        None,
                    ));
                }
            }
            return;
        }

        // ---- VOICE BURST: Extract 3 × 36-dibit (72-bit) AMBE+2 frames ----
        // Frame 0: syms[0..36]
        // Frame 1: syms[36..54] + syms[78..96] (split across 24-sym SYNC/EMB!)
        // Frame 2: syms[96..132]
        let mut frame_syms = [[0.0f32; 36]; 3];
        frame_syms[0].copy_from_slice(&syms[0..36]);
        frame_syms[1][0..18].copy_from_slice(&syms[36..54]);
        frame_syms[1][18..36].copy_from_slice(&syms[78..96]);
        frame_syms[2].copy_from_slice(&syms[96..132]);

        let slot_idx = burst.slot_idx;
        // Prefer whichever slot is currently speaking; switch active_slot if other slot is idle
        let other = 1 - slot_idx;
        if self.sample_idx > self.slots[other].active_until_sample {
            self.active_slot = slot_idx;
        }
        let emit_audio = slot_idx == self.active_slot;

        let mut valid_in_burst = 0u8;
        let mut pcm_8k = [0i16; FRAME_SAMPLES];

        for f_syms in &frame_syms {
            let llrs = symbols_to_soft_llrs(f_syms);
            let slot = &mut self.slots[slot_idx];
            if slot.vocoder.decode_soft_into(&llrs, &mut pcm_8k).is_ok() {
                let stats = slot.vocoder.last_stats();
                let is_muted = stats.decode.as_ref().map(|d| d.muted).unwrap_or(false);
                if !is_muted {
                    valid_in_burst += 1;
                }
                if emit_audio {
                    self.push_8k_upsampled_48k(&pcm_8k);
                }
            }
        }

        if valid_in_burst > 0 {
            let slot = &mut self.slots[slot_idx];
            slot.frames_decoded += valid_in_burst as u64;
            self.last_sync_sample = self.sample_idx;
            if burst.frame_in_superframe == 0
                && self.sample_idx.saturating_sub(slot.last_voice_log_sample) > 48_000 * 3
            {
                slot.last_voice_log_sample = self.sample_idx;
                let cc_txt = slot
                    .color_code
                    .map(|c| format!(" CC:{}", c))
                    .unwrap_or_default();
                out_msgs.push(DigitalMessage::with_meta(
                    "DMR",
                    Some(format!("TS{}{}", slot_idx + 1, cc_txt)),
                    None,
                    format!("Aktywna rozmowa głosowa AMBE+2 ({})", burst.kind.label()),
                    None,
                ));
            }
        }
    }

    /// Upsamples 160 samples @ 8 kHz -> 960 samples @ 48 kHz (6x linear interpolation + 3.4 kHz Butterworth LPF).
    fn push_8k_upsampled_48k(&mut self, pcm_8k: &[i16; FRAME_SAMPLES]) {
        let mut prev = self.prev_8k;
        for &s16 in pcm_8k {
            let cur = s16 as f32;
            let step = (cur - prev) / 6.0;
            for k in 1..=6 {
                let interp = prev + step * (k as f32);
                let filtered = self.lpf_48k.process(interp);
                self.audio_out_q.push_back(filtered);
            }
            prev = cur;
        }
        self.prev_8k = prev;
    }
}

#[inline]
fn symbol_to_dibit(x: f32) -> u8 {
    if x >= 2.0 {
        1 // 01 (+3)
    } else if x >= 0.0 {
        0 // 00 (+1)
    } else if x >= -2.0 {
        2 // 10 (-1)
    } else {
        3 // 11 (-3)
    }
}

/// Converts 36 normalized 4FSK symbols (ideal levels -3, -1, +1, +3) into 72 soft LLR values (`i8`)
/// matching `blip25-vocoder` convention (`s > 0` => bit 1, `s <= 0` => bit 0).
fn symbols_to_soft_llrs(syms: &[f32; 36]) -> [i8; 72] {
    let mut llrs = [0i8; 72];
    for (i, &x) in syms.iter().enumerate() {
        // Bit 1 (MSB): 0 for {+3, +1}, 1 for {-1, -3} -> LLR = -x
        let b1 = (-x * 40.0).round().clamp(-127.0, 127.0) as i8;
        // Bit 0 (LSB): 1 for {+3, -3}, 0 for {+1, -1} -> LLR = |x| - 2.0
        let b0 = ((x.abs() - 2.0) * 60.0).round().clamp(-127.0, 127.0) as i8;
        llrs[2 * i] = if b1 == 0 { -1 } else { b1 };
        llrs[2 * i + 1] = if b0 == 0 { -1 } else { b0 };
    }
    llrs
}

/// Golay(20, 8) decoder for DMR Slot Type (ETSI TS 102 361-1 §B.1.2, generator 0xDC5).
fn golay_20_8_decode(rx: u32) -> Option<u8> {
    const GEN: [u32; 8] = [
        0x80_DC5, 0x40_6E2, 0x20_F74, 0x10_7BA, 0x08_3DD, 0x04_C2B, 0x02_615, 0x01_EC7,
    ];
    let rx20 = rx & 0xF_FFFF;
    let mut best_info = 0u8;
    let mut best_dist = 20u32;
    for info in 0..=255u16 {
        let mut cw = 0u32;
        for b in 0..8 {
            if (info >> (7 - b)) & 1 != 0 {
                cw ^= GEN[b];
            }
        }
        let d = (cw ^ rx20).count_ones();
        if d < best_dist {
            best_dist = d;
            best_info = info as u8;
            if d == 0 {
                break;
            }
        }
    }
    if best_dist <= 2 {
        Some(best_info)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dmr_4fsk_end_to_end_ambe2_voice_decode() {
        // 1. Encode 3 frames (60 ms @ 8 kHz = 480 samples) of realistic synthetic voice tone (440 Hz + 880 Hz)
        let mut enc = Vocoder::new(Rate::HalfRate3600x2450);
        let mut ambe_dibits = [[0u8; 36]; 3];
        for f in 0..3 {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (f * FRAME_SAMPLES + n) as f32 / 8000.0;
                let s = 10_000.0 * (2.0 * PI * 440.0 * t).sin()
                    + 5_000.0 * (2.0 * PI * 880.0 * t).sin();
                pcm[n] = s as i16;
            }
            let wire9 = enc.encode_pcm(&pcm).expect("AMBE+2 encode");
            assert_eq!(wire9.len(), 9);
            for i in 0..36 {
                ambe_dibits[f][i] = (wire9[i / 4] >> (6 - 2 * (i % 4))) & 3;
            }
        }

        // 2. Build a complete ETSI TS 102 361-1 BS Voice burst (132 dibits: 54 left + 24 SYNC + 54 right)
        let sync_syms = hex48_to_symbols(0x755FD7DF75F7);
        let mut burst_syms = [0.0f32; BURST_SYMS];
        for i in 0..36 {
            burst_syms[i] = dibit_to_symbol(ambe_dibits[0][i]);
        }
        for i in 0..18 {
            burst_syms[36 + i] = dibit_to_symbol(ambe_dibits[1][i]);
            burst_syms[78 + i] = dibit_to_symbol(ambe_dibits[1][18 + i]);
        }
        burst_syms[54..78].copy_from_slice(&sync_syms);
        for i in 0..36 {
            burst_syms[96 + i] = dibit_to_symbol(ambe_dibits[2][i]);
        }

        // 3. Modulate 2 bursts (with arbitrary DC offset & inverted polarity!) into 48 kSPS RRC-shaped 4FSK!
        let mut tx_rrc = RrcFilter::new();
        let mut stream = Vec::new();
        // Lead-in silence/guard (100 symbols)
        for _ in 0..(100 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0) + 0.15);
        }
        // Transmit 2 consecutive voice bursts separated by 156 guard/other-slot symbols (= 288 sym = 60 ms)
        for _b in 0..2 {
            for &sym in &burst_syms {
                // Impulse-train into TX RRC filter (scaled by 10 for unity peak) + polarity flip & DC offset!
                stream.push(-0.22 * tx_rrc.process(sym * 10.0) + 0.15);
                for _ in 1..SAMPLES_PER_SYM {
                    stream.push(-0.22 * tx_rrc.process(0.0) + 0.15);
                }
            }
            for _ in 0..((288 - BURST_SYMS) * SAMPLES_PER_SYM) {
                stream.push(tx_rrc.process(0.0) + 0.15);
            }
        }
        // Trailing flush
        for _ in 0..(120 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0) + 0.15);
        }

        // 4. Feed into our DmrDecoder and verify it locks on inverted BS Voice SYNC & synthesizes voice audio!
        let mut dec = DmrDecoder::new();
        let mut msgs = Vec::new();
        let pcm_48k = dec.process(&stream, 1.0, &mut msgs);

        assert!(dec.is_synced(), "DmrDecoder failed to lock on BS Voice SYNC!");
        assert!(
            dec.slots[0].frames_decoded >= 6 || dec.slots[1].frames_decoded >= 6,
            "Expected >= 6 decoded AMBE+2 voice frames, got TS1={} TS2={}",
            dec.slots[0].frames_decoded,
            dec.slots[1].frames_decoded
        );

        let peak = pcm_48k.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(
            peak > 1500,
            "Decoded DMR AMBE+2 voice audio was silent/too quiet (peak={})",
            peak
        );
    }
}
