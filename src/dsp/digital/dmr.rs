//! Native Pure-Rust DMR (ETSI TS 102 361-1) 4FSK + AMBE+2 Voice Decoder.
//!
//! Decodes live DMR Tier I/II/III digital voice directly inside MandarinSDR (Windows & Raspberry Pi 4)
//! with zero external tools:
//! - 48 kSPS flat FM discriminator input -> 4800 baud Root Raised Cosine (alpha=0.2) matched filter
//! - **Signed** correlation lock against all 8 official 48-bit DMR SYNC patterns (critical because
//!   BS Data is the exact -1x negation of BS Voice, MS Data = -1x MS Voice, etc.!)
//! - Parabolic sub-sample eye-center interpolation on SYNC + adaptive DC/RMS/eye tracking on
//!   embedded voice frames B..F (handles RTL-SDR frequency offset & crystal PPM drift)
//! - Golay(20,8) Slot Type (Color Code + Data Type) + BPTC(196,96) Full LC decoder (TalkGroup,
//!   Source Radio ID, Group/Private call, and Privacy/Encryption flag!)
//! - Soft-decision LLR extraction -> `blip25-vocoder` AMBE+2 3600x2450 (Annex-S/DMR interleave,
//!   Golay(24,12) + Golay(23,12) + PN scrambling + MBE synthesis + Classical enhancement)
//! - Jitter-buffered 8 kHz -> 48 kHz upsampling with 3.4 kHz LPF and smooth fade-in/out (zero 60 ms chops!)

use blip25_vocoder::vocoder::{Rate, Vocoder, FRAME_SAMPLES};
use std::f32::consts::PI;

use super::voice_common::{warm_vocoder_enhancement, VoiceAudioOut, VoiceAudioParams};
use super::{DigitalMessage, VoiceMetaSnapshot, VoiceSlotInfo};

const SAMPLES_PER_SYM: usize = 10; // Exact 48,000 / 4,800 = 10 samples/symbol
const BURST_SYMS: usize = 132; // 264 bits = 54 left + 24 sync/emb + 54 right
const SYNC_SYMS: usize = 24; // 48 bits
const SUPERFRAME_SPACING_SAMPLES: usize = 288 * SAMPLES_PER_SYM; // 60 ms = 2880 samples (same TDMA slot)
const HALF_SLOT_SPACING_SAMPLES: usize = 144 * SAMPLES_PER_SYM; // 30 ms = 1440 samples (other TDMA slot)

/// Official ETSI TS 102 361-1 Table 9.2 48-bit DMR SYNC patterns.
/// NOTE: Every Data SYNC is the exact -1x negation of its corresponding Voice SYNC!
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
/// 01 -> +3 (+1.944 kHz), 00 -> +1 (+0.648 kHz), 10 -> -1 (-0.648 kHz), 11 -> -3 (-1.944 kHz)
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

struct PendingBurst {
    /// Absolute sample index at which symbol 131 (end of burst) arrives in the RRC stream
    end_sample: u64,
    /// Sub-sample fractional offset (-0.5..+0.5) from parabolic SYNC peak refinement
    frac_offset: f32,
    slot_idx: usize,
    is_voice: bool,
    kind: SyncKind,
    frame_in_superframe: u8, // 0 = A (sync), 1..=5 = B..F (embedded)
    dc: f32,
    scale: f32, // positive scale mapping (raw - dc) into ideal [-3, -1, +1, +3] domain
}

#[derive(Debug, Clone)]
struct FullLcInfo {
    is_group: bool,
    encrypted: bool,
    dst_id: u32,
    src_id: u32,
}

struct SlotState {
    vocoder: Vocoder,
    active_until_sample: u64,
    last_valid_voice_sample: u64,
    last_voice_log_sample: u64,
    frames_decoded: u64,
    consec_bad_frames: u8,
    color_code: Option<u8>,
    encrypted: bool,
    last_kind_label: Option<&'static str>,
    last_lc: Option<FullLcInfo>,
}

impl SlotState {
    fn new() -> Self {
        let mut vocoder = Vocoder::new(Rate::HalfRate3600x2450);
        vocoder.set_enhancement(warm_vocoder_enhancement());
        Self {
            vocoder,
            active_until_sample: 0,
            last_valid_voice_sample: 0,
            last_voice_log_sample: 0,
            frames_decoded: 0,
            consec_bad_frames: 0,
            color_code: None,
            encrypted: false,
            last_kind_label: None,
            last_lc: None,
        }
    }
}

pub struct DmrDecoder {
    rrc: RrcFilter,
    templates: Vec<SyncTemplate>,
    /// Ring buffer of recent RRC-filtered 48 kSPS discriminator samples (holds >= 4096 samples)
    hist: Vec<f32>,
    hist_mask: usize,
    sample_idx: u64,

    // Signed SYNC peak tracker (strictly positive correlation to distinguish Voice vs Data!)
    best_corr: f32,
    best_corr_idx: u64,
    best_corr_tmpl: usize,
    best_corr_dc: f32,
    best_corr_scale: f32,
    cooldown_until: u64,

    pending: Vec<PendingBurst>,
    slots: [SlotState; 2],
    active_slot: usize,
    slot_phase_anchor: Option<u64>,

    // Cubic 8 kHz -> 48 kHz upsampler + 4th-order LPF + toggleable De-Robotizer EQ & Compressor
    audio_out: VoiceAudioOut,
    last_sync_sample: u64,
}

impl DmrDecoder {
    pub fn new() -> Self {
        Self {
            rrc: RrcFilter::new(),
            templates: build_sync_templates(),
            hist: vec![0.0; 4096],
            hist_mask: 4095,
            sample_idx: 0,
            best_corr: 0.0,
            best_corr_idx: 0,
            best_corr_tmpl: 0,
            best_corr_dc: 0.0,
            best_corr_scale: 1.0,
            cooldown_until: 0,
            pending: Vec::with_capacity(12),
            slots: [SlotState::new(), SlotState::new()],
            active_slot: 0,
            slot_phase_anchor: None,
            // 60 ms prime buffer (= 1 full DMR TDMA burst) eliminates 60 ms TDMA jitter crackles!
            audio_out: VoiceAudioOut::new(60),
            last_sync_sample: 0,
        }
    }

    pub fn reset(&mut self) {
        self.hist.fill(0.0);
        self.best_corr = 0.0;
        self.cooldown_until = 0;
        self.pending.clear();
        for s in &mut self.slots {
            s.vocoder.reset();
            s.active_until_sample = 0;
            s.last_valid_voice_sample = 0;
            s.consec_bad_frames = 0;
            s.last_lc = None;
            s.color_code = None;
            s.encrypted = false;
            s.last_kind_label = None;
        }
        self.slot_phase_anchor = None;
        self.audio_out.reset();
        self.last_sync_sample = 0;
    }

    pub fn is_synced(&self) -> bool {
        self.last_sync_sample > 0 && self.sample_idx.saturating_sub(self.last_sync_sample) < 48_000
    }

    /// Live telemetry snapshot (Color Code, TS1/TS2 activity, TalkGroup, Source ID, Encryption).
    pub fn voice_meta(&self) -> VoiceMetaSnapshot {
        let synced = self.is_synced();
        let active_window: u64 = 48_000; // 1.0 s hold for visual slot indicator
        let mut slots_vec = Vec::with_capacity(2);
        let mut best_cc: Option<u8> = None;

        for idx in 0..2usize {
            let s = &self.slots[idx];
            let slot_active = synced
                && (s.active_until_sample > self.sample_idx
                    || (s.last_valid_voice_sample > 0
                        && self.sample_idx.saturating_sub(s.last_valid_voice_sample) < active_window));
            if let Some(cc) = s.color_code {
                if idx == self.active_slot || best_cc.is_none() {
                    best_cc = Some(cc);
                }
            }
            let (tg, src, lc_enc) = match &s.last_lc {
                Some(info) => {
                    let prefix = if info.is_group { "TG" } else { "PRIV" };
                    (
                        Some(format!("{} {}", prefix, info.dst_id)),
                        Some(info.src_id.to_string()),
                        info.encrypted,
                    )
                }
                None => (None, None, false),
            };
            slots_vec.push(VoiceSlotInfo {
                slot: (idx + 1) as u8,
                label: format!("TS{}", idx + 1),
                active: slot_active,
                audible: slot_active && idx == self.active_slot,
                tg: if synced { tg } else { None },
                src: if synced { src } else { None },
                state: if slot_active {
                    s.last_kind_label.map(|l| l.to_string())
                } else {
                    None
                },
                encrypted: slot_active && (s.encrypted || lc_enc),
            });
        }

        let active_slot = if synced {
            if slots_vec[self.active_slot].active {
                Some((self.active_slot + 1) as u8)
            } else if slots_vec[0].active {
                Some(1)
            } else if slots_vec[1].active {
                Some(2)
            } else {
                Some((self.active_slot + 1) as u8)
            }
        } else {
            None
        };

        let cur_idx = active_slot.map(|s| (s - 1) as usize).unwrap_or(self.active_slot);
        let cur_slot = &slots_vec[cur_idx];
        let slot_text = match (slots_vec[0].active, slots_vec[1].active) {
            (true, true) => Some(format!("TS{} (TS1+TS2)", cur_idx + 1)),
            (true, false) => Some("TS1".to_string()),
            (false, true) => Some("TS2".to_string()),
            (false, false) => active_slot.map(|s| format!("TS{}", s)),
        };

        VoiceMetaSnapshot {
            mode: "dmr".to_string(),
            protocol: "DMR".to_string(),
            synced,
            cc_label: "Color Code".to_string(),
            cc_value: if synced { best_cc.map(|c| format!("CC {}", c)) } else { None },
            cc_num: if synced { best_cc.map(|c| c as u16) } else { None },
            active_slot,
            total_slots: 2,
            slot_text,
            talkgroup: cur_slot.tg.clone(),
            source_id: cur_slot.src.clone(),
            call_mode: cur_slot.state.clone(),
            network: None,
            encrypted: cur_slot.encrypted,
            slots: slots_vec,
        }
    }

    #[inline]
    fn hist_at(&self, abs_idx: u64) -> f32 {
        self.hist[(abs_idx as usize) & self.hist_mask]
    }

    /// Cubic Catmull-Rom fractional sample lookup at `abs_idx + frac` (`frac` in `-2.0..=2.0`)
    /// for razor-sharp 4FSK eye sampling with minimal interpolation distortion.
    #[inline]
    fn hist_at_frac(&self, abs_idx: u64, frac: f32) -> f32 {
        let shift = frac.floor() as i64;
        let t = frac - shift as f32;
        let base = (abs_idx as i64 + shift).max(1) as u64;
        let p0 = self.hist_at(base.saturating_sub(1));
        let p1 = self.hist_at(base);
        let p2 = self.hist_at(base.wrapping_add(1));
        let p3 = self.hist_at(base.wrapping_add(2));
        let t2 = t * t;
        let t3 = t2 * t;
        0.5 * ((2.0 * p1)
            + (-p0 + p2) * t
            + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
            + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
    }

    /// Computes normalized signed correlation against one template at `end_sync_idx`.
    fn corr_for_template_at(&self, end_sync_idx: u64, tmpl_idx: usize) -> f32 {
        let tmpl = &self.templates[tmpl_idx];
        let start_sync = end_sync_idx - ((SYNC_SYMS - 1) * SAMPLES_PER_SYM) as u64;
        let mut w = [0.0f32; SYNC_SYMS];
        let mut sum = 0.0f32;
        for k in 0..SYNC_SYMS {
            let v = self.hist_at(start_sync + (k * SAMPLES_PER_SYM) as u64);
            w[k] = v;
            sum += v;
        }
        let mean = sum / SYNC_SYMS as f32;
        let mut var = 0.0f32;
        let mut dot = 0.0f32;
        for k in 0..SYNC_SYMS {
            let d = w[k] - mean;
            var += d * d;
            dot += d * tmpl.norm[k];
        }
        if var < 1e-5 {
            return 0.0;
        }
        dot / var.sqrt()
    }

    /// Processes a block of 48 kSPS flat FM discriminator samples (`audio_f32` without de-emphasis)
    /// and returns exactly `disc_48k.len()` decoded voice PCM samples (`i16`) — crisp AMBE+2 voice
    /// when a DMR call is active, or clean silence when idle (NEVER raw 4FSK beeping!).
    pub fn process(
        &mut self,
        disc_48k: &[f32],
        audio: VoiceAudioParams,
        out_msgs: &mut Vec<DigitalMessage>,
    ) -> Vec<i16> {
        for &raw_s in disc_48k {
            let s = self.rrc.process(raw_s);
            let cur_idx = self.sample_idx;
            self.hist[(cur_idx as usize) & self.hist_mask] = s;

            // 1. Continuous 24-symbol SIGNED SYNC correlation once we have >= 80 symbols of history
            if cur_idx >= (80 * SAMPLES_PER_SYM) as u64 && cur_idx >= self.cooldown_until {
                self.scan_sync_at(cur_idx);
            }

            // Emit the local peak of a SYNC match once 5 samples have passed without a stronger match
            if self.best_corr >= 0.78 && cur_idx >= self.best_corr_idx + 5 {
                self.commit_sync_peak();
            }

            // 2. Decode any scheduled bursts whose final symbol (+2 sample eye margin) just arrived
            let mut i = 0;
            while i < self.pending.len() {
                if cur_idx >= self.pending[i].end_sample + 2 {
                    let burst = self.pending.swap_remove(i);
                    self.decode_burst(burst, out_msgs);
                } else {
                    i += 1;
                }
            }

            self.sample_idx += 1;
        }

        self.audio_out.drain_48k(disc_48k.len(), audio)
    }

    fn scan_sync_at(&mut self, end_sync_idx: u64) {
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

        // STRICTLY POSITIVE SIGNED CORRELATION!
        // In ETSI TS 102 361-1, BS Data == -1 * BS Voice (and MS Data == -1 * MS Voice).
        // Using signed corr >= 0.78 cleanly separates real Voice from idle/control Data bursts!
        for (ti, tmpl) in self.templates.iter().enumerate() {
            let mut dot = 0.0f32;
            for k in 0..SYNC_SYMS {
                dot += w[k] * tmpl.norm[k];
            }
            let corr = dot * inv_std;
            if corr >= 0.78 && corr > self.best_corr {
                // Least-squares positive gain: maps observed std -> ideal template std
                // (more noise-robust than raw_var / cov which over-amplifies noisy signals!)
                let scale = (tmpl.raw_var / var).sqrt();
                let dc = mean - tmpl.raw_mean / scale;
                self.best_corr = corr;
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

        // Parabolic sub-sample peak interpolation for < 0.1 sample eye centering!
        let c_m = self.corr_for_template_at(sync_end.saturating_sub(1), tmpl_idx);
        let c_0 = self.best_corr;
        let c_p = self.corr_for_template_at(sync_end + 1, tmpl_idx);
        let denom = 2.0 * (c_m - 2.0 * c_0 + c_p);
        let frac_offset = if denom.abs() > 1e-5 {
            ((c_m - c_p) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };

        self.best_corr = 0.0;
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
            frac_offset,
            slot_idx,
            is_voice: kind.is_voice(),
            kind,
            frame_in_superframe: 0,
            dc,
            scale,
        });

        // If this is a Voice SYNC (Frame A), schedule embedded frames B..F every 60 ms!
        if kind.is_voice() {
            self.pending.retain(|p| !(p.slot_idx == slot_idx && p.frame_in_superframe > 0));
            for f in 1..=5u8 {
                self.pending.push(PendingBurst {
                    end_sample: burst_end + (f as u64) * (SUPERFRAME_SPACING_SAMPLES as u64),
                    frac_offset,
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
        let base_start = burst
            .end_sample
            .saturating_sub(((BURST_SYMS - 1) * SAMPLES_PER_SYM) as u64);

        // Fine sub-sample eye-center search on embedded frames B..F (-1.5 .. +1.5 in 0.25-sample steps!)
        // Cancels crystal PPM timing drift across the entire 360 ms superframe for crystal-clear AMBE+2!
        let best_frac = if burst.frame_in_superframe > 0 {
            let mut best_f = burst.frac_offset;
            let mut best_mse = f32::INFINITY;
            for step_i in -6..=6i32 {
                let cand_f = burst.frac_offset + step_i as f32 * 0.25;
                let mut mse = 0.0f32;
                for k in (2..54).chain(78..130) {
                    let raw = self.hist_at_frac(base_start + (k * SAMPLES_PER_SYM) as u64, cand_f);
                    let x = (raw - burst.dc) * burst.scale;
                    let ideal = dibit_to_symbol(symbol_to_dibit(x));
                    let e = x - ideal;
                    mse += e * e;
                }
                if mse < best_mse {
                    best_mse = mse;
                    best_f = cand_f;
                }
            }
            best_f
        } else {
            burst.frac_offset
        };

        // Extract raw samples for all 132 symbols using Catmull-Rom cubic fractional lookup
        let mut raw_syms = [0.0f32; BURST_SYMS];
        for k in 0..BURST_SYMS {
            raw_syms[k] = self.hist_at_frac(
                base_start + (k * SAMPLES_PER_SYM) as u64,
                best_frac,
            );
        }

        // Decision-Directed MMSE 4-Level Gain & DC Equalizer (2 fast iterations over interior symbols)
        // Keeps the 4FSK symbols locked precisely onto {-3, -1, +1, +3} even under deviation mismatch,
        // RTL-SDR frequency offset, or mobile fading — drastically cuts AMBE+2 bit errors!
        let mut dc = burst.dc;
        let mut scale = burst.scale;
        for _iter in 0..2 {
            let mut sum_x = 0.0f32;
            let mut sum_y = 0.0f32;
            let mut sum_xx = 0.0f32;
            let mut sum_xy = 0.0f32;
            let mut n = 0.0f32;
            for k in (2..54).chain(78..130) {
                let r = raw_syms[k];
                let est = (r - dc) * scale;
                if est.abs() <= 4.5 {
                    let target = dibit_to_symbol(symbol_to_dibit(est));
                    sum_x += r;
                    sum_y += target;
                    sum_xx += r * r;
                    sum_xy += r * target;
                    n += 1.0;
                }
            }
            if n >= 64.0 {
                let mx = sum_x / n;
                let my = sum_y / n;
                let var_x = (sum_xx / n) - mx * mx;
                let cov_xy = (sum_xy / n) - mx * my;
                if var_x > 1e-6 && cov_xy > 1e-6 {
                    let fitted_scale = (cov_xy / var_x).clamp(burst.scale * 0.65, burst.scale * 1.45);
                    let fitted_dc = mx - my / fitted_scale;
                    // Blend smoothly with SYNC-derived anchor to prevent drift on bursty noise
                    let alpha = if burst.frame_in_superframe > 0 { 0.55 } else { 0.35 };
                    scale = scale * (1.0 - alpha) + fitted_scale * alpha;
                    dc = dc * (1.0 - alpha) + fitted_dc * alpha;
                }
            }
        }

        // Carry improved timing/DC/scale forward to remaining predicted frames in this superframe!
        if burst.frame_in_superframe > 0 {
            for p in &mut self.pending {
                if p.slot_idx == burst.slot_idx && p.frame_in_superframe > burst.frame_in_superframe {
                    p.frac_offset = best_frac;
                    p.dc = dc;
                    p.scale = scale;
                }
            }
        }

        let mut syms = [0.0f32; BURST_SYMS];
        let mut energy = 0.0f32;
        let mut eye_mse_sum = 0.0f32;
        for k in 0..BURST_SYMS {
            let norm = (raw_syms[k] - dc) * scale;
            syms[k] = norm;
            if (2..130).contains(&k) {
                energy += norm * norm;
                let ideal = dibit_to_symbol(symbol_to_dibit(norm));
                let err = norm - ideal;
                eye_mse_sum += err * err;
            }
        }
        let rms = (energy / 128.0).sqrt();
        if rms < 0.7 || rms > 6.5 {
            return;
        }
        // Estimated per-symbol noise variance for exact Gaussian max-log-MAP soft LLRs!
        let sym_noise_var = (eye_mse_sum / 128.0).clamp(0.06, 1.8);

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
                self.slots[burst.slot_idx].last_kind_label = Some(burst.kind.label());
                self.slots[burst.slot_idx].active_until_sample =
                    self.sample_idx.saturating_add(48_000);
                self.last_sync_sample = self.sample_idx;
                if dtype == 1 || dtype == 2 {
                    let lc = decode_bptc_full_lc(&syms);
                    if let Some(ref info) = lc {
                        self.slots[burst.slot_idx].encrypted = info.encrypted;
                        self.slots[burst.slot_idx].last_lc = Some(info.clone());
                    }
                    let lbl = if dtype == 1 {
                        "Start rozmowy"
                    } else {
                        "Koniec rozmowy"
                    };
                    let lc_txt = match lc {
                        Some(info) => {
                            let call_type = if info.is_group { "TG" } else { "PRIV" };
                            let enc_tag = if info.encrypted { " [SZYFROWANA]" } else { "" };
                            format!(" • {}:{} ← SRC:{}{}", call_type, info.dst_id, info.src_id, enc_tag)
                        }
                        None => String::new(),
                    };
                    out_msgs.push(DigitalMessage::with_meta(
                        "DMR",
                        Some(format!("TS{} CC:{}", burst.slot_idx + 1, cc)),
                        None,
                        format!("{} ({}){}", lbl, burst.kind.label(), lc_txt),
                        None,
                    ));
                }
            }
            return;
        }

        // ---- VOICE BURST: Extract EMB QR(16,7,6) Color Code & Privacy on frames B..F ----
        if burst.frame_in_superframe >= 1 {
            let mut emb_word = 0u16;
            for k in (54..58).chain(74..78) {
                let d = symbol_to_dibit(syms[k]);
                emb_word = (emb_word << 2) | (d as u16);
            }
            if let Some(emb7) = qr_16_7_6_decode(emb_word) {
                let cc = (emb7 >> 3) & 0x0F;
                let pi = (emb7 & 0x04) != 0;
                self.slots[burst.slot_idx].color_code = Some(cc);
                self.slots[burst.slot_idx].encrypted = pi;
            }
        }
        self.slots[burst.slot_idx].last_kind_label = Some(burst.kind.label());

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
        let other = 1 - slot_idx;
        // Switch active audio slot only if the other slot has been silent >= 300 ms (5 bursts),
        // preventing dual-slot repeater stuttering!
        let other_has_recent_voice = self.slots[other].last_valid_voice_sample > 0
            && self
                .sample_idx
                .saturating_sub(self.slots[other].last_valid_voice_sample)
                < 14_400;
        if !other_has_recent_voice {
            self.active_slot = slot_idx;
        }
        let emit_audio = slot_idx == self.active_slot;

        let mut valid_in_burst = 0u8;
        let mut total_fec_errs = 0u16;
        let mut pcm_8k = [0i16; FRAME_SAMPLES];

        for f_syms in &frame_syms {
            let llrs = symbols_to_soft_llrs(f_syms, sym_noise_var);
            let slot = &mut self.slots[slot_idx];
            if slot.vocoder.decode_soft_into(&llrs, &mut pcm_8k).is_ok() {
                let stats = slot.vocoder.last_stats();
                let (eps0, epst, is_muted) = stats
                    .decode
                    .as_ref()
                    .map(|d| (d.epsilon_0, d.epsilon_t, d.muted))
                    .unwrap_or((u8::MAX, u8::MAX, true));
                // Genuine AMBE+2 voice frame: extended Golay(24,12) succeeded (<= 3 errs) and not muted
                if eps0 <= 3 && !is_muted {
                    valid_in_burst += 1;
                    total_fec_errs += epst as u16;
                    slot.consec_bad_frames = 0;
                    if emit_audio {
                        self.audio_out.push_8k(&pcm_8k);
                    }
                } else {
                    // Bad / corrupted frame concealment: smoothly attenuate instead of emitting metallic R2-D2 screeches!
                    slot.consec_bad_frames = slot.consec_bad_frames.saturating_add(1);
                    if emit_audio {
                        if slot.consec_bad_frames <= 2 {
                            let atten = if slot.consec_bad_frames == 1 { 0.45 } else { 0.18 };
                            for s in &mut pcm_8k {
                                *s = (*s as f32 * atten) as i16;
                            }
                            self.audio_out.push_8k(&pcm_8k);
                        } else {
                            pcm_8k.fill(0);
                            self.audio_out.push_8k(&pcm_8k);
                        }
                    }
                }
            }
        }

        if valid_in_burst > 0 {
            let slot = &mut self.slots[slot_idx];
            slot.frames_decoded += valid_in_burst as u64;
            slot.last_valid_voice_sample = self.sample_idx;
            self.last_sync_sample = self.sample_idx;
            if burst.frame_in_superframe == 0
                && self.sample_idx.saturating_sub(slot.last_voice_log_sample) > 48_000 * 3
            {
                slot.last_voice_log_sample = self.sample_idx;
                let cc_txt = slot
                    .color_code
                    .map(|c| format!(" CC:{}", c))
                    .unwrap_or_default();
                let lc_txt = match &slot.last_lc {
                    Some(info) => {
                        let ct = if info.is_group { "TG" } else { "PRIV" };
                        let enc = if info.encrypted { " [SZYFROWANA]" } else { "" };
                        format!(" • {}:{} ← SRC:{}{}", ct, info.dst_id, info.src_id, enc)
                    }
                    None => String::new(),
                };
                out_msgs.push(DigitalMessage::with_meta(
                    "DMR",
                    Some(format!("TS{}{}", slot_idx + 1, cc_txt)),
                    None,
                    format!(
                        "Mowa AMBE+2 ({}) • FEC err: {}{}",
                        burst.kind.label(),
                        total_fec_errs,
                        lc_txt
                    ),
                    None,
                ));
            }
        }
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

/// Converts 36 normalized 4FSK symbols (ideal levels -3, -1, +1, +3) into 72 noise-variance-calibrated
/// max-log-MAP soft LLRs (`i8`, `blip25-vocoder` convention: `s > 0` => bit 1, `s <= 0` => bit 0).
fn symbols_to_soft_llrs(syms: &[f32; 36], noise_var: f32) -> [i8; 72] {
    let inv_2var = (1.0 / (2.0 * noise_var.max(0.06))).clamp(0.4, 8.0);
    let scale = 14.0 * inv_2var;
    let mut llrs = [0i8; 72];
    for (i, &x) in syms.iter().enumerate() {
        let d_p3 = (x - 3.0) * (x - 3.0);
        let d_p1 = (x - 1.0) * (x - 1.0);
        let d_m1 = (x + 1.0) * (x + 1.0);
        let d_m3 = (x + 3.0) * (x + 3.0);
        // Bit 1 (MSB): 1 for {-1, -3}, 0 for {+1, +3} -> LLR = min(d_0) - min(d_1)
        let llr_msb = (d_p1.min(d_p3) - d_m1.min(d_m3)) * scale;
        // Bit 0 (LSB): 1 for {+3, -3}, 0 for {+1, -1} -> LLR = min(d_0) - min(d_1)
        let llr_lsb = (d_p1.min(d_m1) - d_p3.min(d_m3)) * scale;
        let b1 = llr_msb.round().clamp(-127.0, 127.0) as i8;
        let b0 = llr_lsb.round().clamp(-127.0, 127.0) as i8;
        llrs[2 * i] = if b1 == 0 { -1 } else { b1 };
        llrs[2 * i + 1] = if b0 == 0 { -1 } else { b0 };
    }
    llrs
}

/// Decodes ETSI TS 102 361-1 §B.1.1 BPTC(196,96) Full Link Control (Voice LC Header / Terminator)
/// to extract Group/Private call type, TalkGroup/Destination ID, Source Radio ID, and Encryption flag.
fn decode_bptc_full_lc(syms: &[f32; BURST_SYMS]) -> Option<FullLcInfo> {
    // 1. Collect 196 interleaved payload bits: syms[0..49] (98 bits) + syms[83..132] (98 bits)
    let mut tx_bits = [0u8; 196];
    let mut p = 0usize;
    for k in (0..49).chain(83..132) {
        let d = symbol_to_dibit(syms[k]);
        tx_bits[p] = (d >> 1) & 1;
        tx_bits[p + 1] = d & 1;
        p += 2;
    }

    // 2. Deinterleave: BPTC bit i sits at tx_bits[(i * 181) % 196]; i=0 is guard R(3), i=1..196 -> 13x15 matrix
    let mut mat = [[0u8; 15]; 13];
    for i in 1..196usize {
        let idx = i - 1;
        mat[idx / 15][idx % 15] = tx_bits[(i * 181) % 196];
    }

    // 3. Row Hamming(15,11) error correction on the 9 data rows (ETSI TS 102 361-1 Table B.2)
    let mut good_rows = 0u8;
    for r in 0..9 {
        let row = &mut mat[r];
        let h0 = row[0] ^ row[1] ^ row[2] ^ row[3] ^ row[5] ^ row[7] ^ row[8] ^ row[11];
        let h1 = row[1] ^ row[2] ^ row[3] ^ row[4] ^ row[6] ^ row[8] ^ row[9] ^ row[12];
        let h2 = row[2] ^ row[3] ^ row[4] ^ row[5] ^ row[7] ^ row[9] ^ row[10] ^ row[13];
        let h3 = row[0] ^ row[1] ^ row[2] ^ row[4] ^ row[6] ^ row[7] ^ row[10] ^ row[14];
        let syn = (h0 << 3) | (h1 << 2) | (h2 << 1) | h3;
        if syn == 0 {
            good_rows += 1;
        } else {
            // Single-bit syndrome lookup for Hamming(15,11)
            let err_col = match syn {
                0b1001 => Some(0),
                0b1101 => Some(1),
                0b1111 => Some(2),
                0b1110 => Some(3),
                0b0111 => Some(4),
                0b1010 => Some(5),
                0b0101 => Some(6),
                0b1011 => Some(7),
                0b1100 => Some(8),
                0b0110 => Some(9),
                0b0011 => Some(10),
                0b1000 => Some(11),
                0b0100 => Some(12),
                0b0010 => Some(13),
                0b0001 => Some(14),
                _ => None,
            };
            if let Some(c) = err_col {
                row[c] ^= 1;
                good_rows += 1;
            }
        }
    }
    if good_rows < 8 {
        return None;
    }

    // 4. Pack 96 payload bits (row 0 cols 3..11 + rows 1..9 cols 0..11) into 12 bytes
    let mut lc_bytes = [0u8; 12];
    let mut bit_idx = 0usize;
    for r in 0..9 {
        let start_c = if r == 0 { 3 } else { 0 };
        for c in start_c..11 {
            if mat[r][c] != 0 {
                lc_bytes[bit_idx / 8] |= 1 << (7 - (bit_idx % 8));
            }
            bit_idx += 1;
        }
    }

    let flco = lc_bytes[0] & 0x3f;
    if flco != 0x00 && flco != 0x03 {
        return None;
    }
    let encrypted = (lc_bytes[2] & 0x40) != 0;
    let dst_id = ((lc_bytes[3] as u32) << 16) | ((lc_bytes[4] as u32) << 8) | (lc_bytes[5] as u32);
    let src_id = ((lc_bytes[6] as u32) << 16) | ((lc_bytes[7] as u32) << 8) | (lc_bytes[8] as u32);
    if dst_id == 0 && src_id == 0 {
        return None;
    }

    Some(FullLcInfo {
        is_group: flco == 0x00,
        encrypted,
        dst_id,
        src_id,
    })
}

/// Quadratic Residue QR(16, 7, 6) encoder for DMR EMB (ETSI TS 102 361-1 §B.1.1).
/// Derived from primitive QR(17,9,5) generator `G(x) = x^8 + x^5 + x^4 + x^3 + 1` (`0x139`)
/// shortened by 2 information bits and extended with an overall even-parity bit (`d_min = 6`).
fn qr_16_7_6_encode(info7: u8) -> u16 {
    let data = (info7 & 0x7F) as u16;
    let mut rem = data << 8;
    for bit in (8..15).rev() {
        if (rem & (1 << bit)) != 0 {
            rem ^= 0x139u16 << (bit - 8);
        }
    }
    let cw15 = (data << 8) | (rem & 0xFF);
    let parity = (cw15.count_ones() & 1) as u16;
    (cw15 << 1) | parity
}

/// Quadratic Residue QR(16, 7, 6) maximum-likelihood decoder for DMR EMB (ETSI TS 102 361-1 §B.1.1).
/// Corrects up to 2 bit errors (`d_min = 6`) and returns 7 info bits: `[CC3..CC0 | PI | LCSS1..0]`.
fn qr_16_7_6_decode(rx: u16) -> Option<u8> {
    let mut best_info = 0u8;
    let mut best_dist = 16u32;
    for info in 0..128u8 {
        let cw = qr_16_7_6_encode(info);
        let d = (cw ^ rx).count_ones();
        if d < best_dist {
            best_dist = d;
            best_info = info;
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
        // 1. Encode 6 frames (2 bursts = 120 ms @ 8 kHz) of synthetic speech tone (440 Hz + 880 Hz)
        let mut enc = Vocoder::new(Rate::HalfRate3600x2450);
        let mut ambe_dibits = [[0u8; 36]; 6];
        for f in 0..6 {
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

        // 2. Build BS Voice burst (TS1) AND BS Data idle burst (TS2 — exact -1x negation of BS Voice!)
        // to prove BS Data is NEVER misclassified as BS Voice!
        let bs_voice_sync = hex48_to_symbols(0x755FD7DF75F7);
        let bs_data_sync = hex48_to_symbols(0xDFF57D75DF5D);

        let make_voice_burst = |idx_base: usize| -> [f32; BURST_SYMS] {
            let mut b = [0.0f32; BURST_SYMS];
            for i in 0..36 {
                b[i] = dibit_to_symbol(ambe_dibits[idx_base][i]);
            }
            for i in 0..18 {
                b[36 + i] = dibit_to_symbol(ambe_dibits[idx_base + 1][i]);
                b[78 + i] = dibit_to_symbol(ambe_dibits[idx_base + 1][18 + i]);
            }
            b[54..78].copy_from_slice(&bs_voice_sync);
            for i in 0..36 {
                b[96 + i] = dibit_to_symbol(ambe_dibits[idx_base + 2][i]);
            }
            b
        };
        let mut idle_data_burst = [0.0f32; BURST_SYMS];
        idle_data_burst[54..78].copy_from_slice(&bs_data_sync);

        // 3. Modulate 2 superframe cycles (TS1 = BS Voice, TS2 = BS Data interleaved every 30 ms = 144 syms)
        let mut tx_rrc = RrcFilter::new();
        let mut stream = Vec::new();
        for _ in 0..(100 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0) + 0.08);
        }
        for cyc in 0..2 {
            let vb = make_voice_burst(cyc * 3);
            // TS1: BS Voice (132 syms) + 12 guard syms = 144 syms (30 ms)
            for &sym in &vb {
                stream.push(0.18 * tx_rrc.process(sym * 10.0) + 0.08);
                for _ in 1..SAMPLES_PER_SYM {
                    stream.push(0.18 * tx_rrc.process(0.0) + 0.08);
                }
            }
            for _ in 0..(12 * SAMPLES_PER_SYM) {
                stream.push(0.18 * tx_rrc.process(0.0) + 0.08);
            }
            // TS2: BS Data idle (132 syms) + 12 guard syms = 144 syms (30 ms)
            for &sym in &idle_data_burst {
                stream.push(0.18 * tx_rrc.process(sym * 10.0) + 0.08);
                for _ in 1..SAMPLES_PER_SYM {
                    stream.push(0.18 * tx_rrc.process(0.0) + 0.08);
                }
            }
            for _ in 0..(12 * SAMPLES_PER_SYM) {
                stream.push(0.18 * tx_rrc.process(0.0) + 0.08);
            }
        }
        for _ in 0..(160 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0) + 0.08);
        }

        // 4. Feed in realistic 32 ms (1536-sample) chunks and verify crisp AMBE+2 voice + zero TS2 false voice!
        let mut dec = DmrDecoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            let pcm = dec.process(chunk, VoiceAudioParams::default(), &mut msgs);
            all_pcm.extend_from_slice(&pcm);
        }

        assert!(dec.is_synced(), "DmrDecoder failed to lock on BS Voice SYNC!");
        assert!(
            dec.slots[0].frames_decoded >= 6,
            "Expected >= 6 decoded AMBE+2 voice frames on TS1, got TS1={} TS2={}",
            dec.slots[0].frames_decoded,
            dec.slots[1].frames_decoded
        );
        assert_eq!(
            dec.slots[1].frames_decoded, 0,
            "BS Data on TS2 must NEVER be misclassified as BS Voice!"
        );

        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(
            peak > 1500,
            "Decoded DMR AMBE+2 voice audio was silent/too quiet (peak={})",
            peak
        );
    }

    #[test]
    fn test_dmr_dmo_voice_ts2_simplex_decode() {
        // Simulate real Direct Mode (simplex) DMO Voice TS2 (0x7DFFD5F55D5F):
        // 30 ms voice burst followed by 30 ms RF-OFF noise gap (Frame A + Frame B embedded)!
        let mut enc = Vocoder::new(Rate::HalfRate3600x2450);
        let mut ambe_dibits = [[0u8; 36]; 6];
        for f in 0..6 {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (f * FRAME_SAMPLES + n) as f32 / 8000.0;
                pcm[n] = (11_000.0 * (2.0 * PI * 520.0 * t).sin()) as i16;
            }
            let wire9 = enc.encode_pcm(&pcm).expect("AMBE+2 encode");
            for i in 0..36 {
                ambe_dibits[f][i] = (wire9[i / 4] >> (6 - 2 * (i % 4))) & 3;
            }
        }

        let dmo_ts2_sync = hex48_to_symbols(0x7DFFD5F55D5F);
        let make_dmo_burst = |idx_base: usize, with_sync: bool| -> [f32; BURST_SYMS] {
            let mut b = [0.0f32; BURST_SYMS];
            for i in 0..36 {
                b[i] = dibit_to_symbol(ambe_dibits[idx_base][i]);
            }
            for i in 0..18 {
                b[36 + i] = dibit_to_symbol(ambe_dibits[idx_base + 1][i]);
                b[78 + i] = dibit_to_symbol(ambe_dibits[idx_base + 1][18 + i]);
            }
            if with_sync {
                b[54..78].copy_from_slice(&dmo_ts2_sync);
            }
            for i in 0..36 {
                b[96 + i] = dibit_to_symbol(ambe_dibits[idx_base + 2][i]);
            }
            b
        };

        let mut tx_rrc = RrcFilter::new();
        let mut stream = Vec::new();
        for _ in 0..(100 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0));
        }
        // Frame A (with DMO Voice TS2 SYNC) + 30 ms OFF gap + Frame B (embedded without SYNC!)
        for (cyc, with_sync) in [(0, true), (1, false)] {
            let vb = make_dmo_burst(cyc * 3, with_sync);
            for &sym in &vb {
                stream.push(0.18 * tx_rrc.process(sym * 10.0) - 0.04);
                for _ in 1..SAMPLES_PER_SYM {
                    stream.push(0.18 * tx_rrc.process(0.0) - 0.04);
                }
            }
            // 156 guard/OFF symbols (12 guard + 144 opposite DMO OFF slot = 32.5 ms)
            for k in 0..(156 * SAMPLES_PER_SYM) {
                let noise = if k % 3 == 0 { 0.45 } else { -0.45 };
                stream.push(tx_rrc.process(noise * 0.1));
            }
        }
        for _ in 0..(160 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0));
        }

        let mut dec = DmrDecoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }

        assert!(dec.is_synced(), "DmrDecoder failed to lock on DMO Voice TS2!");
        assert!(
            dec.slots[1].frames_decoded >= 6,
            "Expected >= 6 decoded AMBE+2 frames on DMO Voice TS2 (slot 1), got TS1={} TS2={}",
            dec.slots[0].frames_decoded,
            dec.slots[1].frames_decoded
        );
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(peak > 1500, "Decoded DMO Voice TS2 audio too quiet (peak={})", peak);
    }

    #[test]
    fn test_dmr_noisy_channel_mmse_equalizer_and_maxlogmap_llrs() {
        // Simulate a degraded RF DMR superframe (Frame A + Frame B + Frame C):
        // - Gain mismatch + slow fading across bursts (0.78 -> 1.12)
        // - Frequency/DC offset drift (+0.14)
        // - Additive channel noise on the FM discriminator baseband
        let mut enc = Vocoder::new(Rate::HalfRate3600x2450);
        let mut ambe_dibits = [[0u8; 36]; 9];
        for f in 0..9 {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (f * FRAME_SAMPLES + n) as f32 / 8000.0;
                let s = 9_500.0 * (2.0 * PI * 380.0 * t).sin()
                    + 4_500.0 * (2.0 * PI * 760.0 * t).sin();
                pcm[n] = s as i16;
            }
            let wire9 = enc.encode_pcm(&pcm).expect("AMBE+2 encode");
            for i in 0..36 {
                ambe_dibits[f][i] = (wire9[i / 4] >> (6 - 2 * (i % 4))) & 3;
            }
        }

        let bs_voice_sync = hex48_to_symbols(0x755FD7DF75F7);
        let make_burst = |idx_base: usize, with_sync: bool| -> [f32; BURST_SYMS] {
            let mut b = [0.0f32; BURST_SYMS];
            for i in 0..36 {
                b[i] = dibit_to_symbol(ambe_dibits[idx_base][i]);
            }
            for i in 0..18 {
                b[36 + i] = dibit_to_symbol(ambe_dibits[idx_base + 1][i]);
                b[78 + i] = dibit_to_symbol(ambe_dibits[idx_base + 1][18 + i]);
            }
            if with_sync {
                b[54..78].copy_from_slice(&bs_voice_sync);
            }
            for i in 0..36 {
                b[96 + i] = dibit_to_symbol(ambe_dibits[idx_base + 2][i]);
            }
            b
        };

        let mut seed = 0xCAFE_BABEu32;
        let mut next_noise = || -> f32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let u1 = ((seed >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0;
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let u2 = ((seed >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0;
            (u1 + u2) * 0.045 // realistic discriminator noise
        };

        let mut tx_rrc = RrcFilter::new();
        let mut stream = Vec::new();
        for _ in 0..(100 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0) + 0.14 + next_noise());
        }
        // Frame A (sync) + Frame B (embedded, faded 0.78x) + Frame C (embedded, boosted 1.12x)
        let burst_gains = [0.18f32, 0.18 * 0.78, 0.18 * 1.12];
        for (cyc, &gain) in burst_gains.iter().enumerate() {
            let vb = make_burst(cyc * 3, cyc == 0);
            for &sym in &vb {
                stream.push(gain * tx_rrc.process(sym * 10.0) + 0.14 + next_noise());
                for _ in 1..SAMPLES_PER_SYM {
                    stream.push(gain * tx_rrc.process(0.0) + 0.14 + next_noise());
                }
            }
            // Opposite TS2 idle + guards (156 syms)
            for _ in 0..(156 * SAMPLES_PER_SYM) {
                stream.push(gain * tx_rrc.process(0.0) + 0.14 + next_noise());
            }
        }
        for _ in 0..(180 * SAMPLES_PER_SYM) {
            stream.push(tx_rrc.process(0.0) + 0.14 + next_noise());
        }

        let mut dec = DmrDecoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }

        assert!(dec.is_synced(), "DmrDecoder failed to sync on noisy/offset DMR stream!");
        assert!(
            dec.slots[0].frames_decoded >= 9,
            "Expected all 9 AMBE+2 frames (A+B+C) decoded under fading/noise/DC drift, got {}",
            dec.slots[0].frames_decoded
        );
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(
            peak > 1500,
            "Decoded noisy DMR voice audio too quiet (peak={})",
            peak
        );
    }

    #[test]
    fn test_dmr_qr_16_7_6_emb_color_code_and_voice_meta() {
        // Verify QR(16,7,6) minimum Hamming distance is strictly 6 across all 128 codewords
        let mut min_d = 16u32;
        for a in 0..128u8 {
            let ca = qr_16_7_6_encode(a);
            assert_eq!(ca.count_ones() % 2, 0, "QR(16,7,6) codeword must have even weight");
            for b in (a + 1)..128u8 {
                let d = (ca ^ qr_16_7_6_encode(b)).count_ones();
                if d < min_d {
                    min_d = d;
                }
            }
        }
        assert_eq!(min_d, 6, "ETSI QR(16,7,6) must have exact d_min = 6");

        // Verify 2-bit error correction for CC=7, PI=1, LCSS=01 (0b0111_1_01 = 0x3D)
        let info = (7u8 << 3) | 0x04 | 0x01;
        let cw = qr_16_7_6_encode(info);
        let corrupted = cw ^ (1 << 2) ^ (1 << 11);
        let decoded = qr_16_7_6_decode(corrupted).expect("2-bit error must decode");
        assert_eq!((decoded >> 3) & 0x0F, 7);
        assert_ne!(decoded & 0x04, 0);
        assert_eq!(decoded & 0x03, 1);

        // Verify voice_meta reports Color Code & active TS2 cleanly
        let mut dec = DmrDecoder::new();
        dec.sample_idx = 10_000;
        dec.last_sync_sample = 10_000;
        dec.active_slot = 1;
        dec.slots[1].color_code = Some(12);
        dec.slots[1].active_until_sample = 50_000;
        dec.slots[1].last_kind_label = Some("BS Voice");
        dec.slots[1].last_lc = Some(FullLcInfo {
            is_group: true,
            encrypted: false,
            dst_id: 260,
            src_id: 2601234,
        });
        let meta = dec.voice_meta();
        assert!(meta.synced);
        assert_eq!(meta.cc_value.as_deref(), Some("CC 12"));
        assert_eq!(meta.active_slot, Some(2));
        assert_eq!(meta.slot_text.as_deref(), Some("TS2"));
        assert_eq!(meta.talkgroup.as_deref(), Some("TG 260"));
        assert_eq!(meta.source_id.as_deref(), Some("2601234"));
    }
}
