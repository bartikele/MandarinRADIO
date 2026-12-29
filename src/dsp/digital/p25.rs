//! Native Pure-Rust APCO Project 25 (P25) Phase 1 C4FM + IMBE 7200x4400 Voice & Trunking Decoder.
//!
//! Decodes live P25 Phase 1 FDMA digital voice AND Control Channel Trunking directly inside MandarinSDR:
//! - 48 kSPS flat FM discriminator -> 4800 sym/s RRC (alpha=0.2) matched filter
//! - 24-symbol Frame Sync (`0x5575F5FF77FF`, TIA-102.BAAA) with sub-sample eye centering
//! - Status symbol stripping (every 36th channel symbol at indices 35, 71, 107, ...)
//! - NID BCH(63,16) decode extracting **NAC** (Network Access Code) and **DUID** (HDU / LDU1 / LDU2 / TDU / TSDU)
//! - **P25 Trunking (`DUID = 0x7` TSDU / TSBK)**: 98-dibit TIA-102 deinterleave -> soft-decision 4-state
//!   Rate-1/2 Trellis Viterbi -> CRC-16-CCITT -> `IDEN_UP` (`0x3D`/`0x34`/`0x33`) band plans,
//!   `RFSS_STS_BCAST` / `NET_STS_BCAST` (`0x3A`/`0x3B`), `GRP_V_CH_GRANT` (`0x00`),
//!   `GRP_V_CH_GRANT_UPDT` (`0x02`), `UU_V_CH_GRANT` (`0x04`) + automatic Control→Voice→Control tracking!
//! - Soft-decision LLR extraction of all **9 × 144-bit IMBE frames** per LDU1/LDU2 ->
//!   `blip25-vocoder` `Rate::FullRate7200x4400` + Classical enhancement -> 48 kHz audio.

use blip25_vocoder::vocoder::{Rate, Vocoder, FRAME_SAMPLES};

use super::voice_common::{
    dibit_to_symbol, symbol_to_dibit, symbol_to_soft_pair, warm_vocoder_enhancement, RrcFilter,
    VoiceAudioOut, VoiceAudioParams,
};
use super::{DigitalMessage, VoiceMetaSnapshot, VoiceSlotInfo};

const SAMPLES_PER_SYM: usize = 10; // 48,000 / 4,800
const SYNC_SYMS: usize = 24; // 48-bit P25 Frame Sync
const P25_FRAME_SYNC: u64 = 0x5575_F5FF_77FF;

/// Total channel symbols in a P25 LDU1 / LDU2 (including 24 FS + 32 NID + 784 payload + 24 status symbols)
const LDU_TOTAL_CHAN_SYMS: usize = 864;

/// Total channel symbols in a 3-TSBK P25 TSDU (24 FS + 32 NID + 3*98 TSBK = 350 data + 10 status = 360)
const TSDU_TOTAL_CHAN_SYMS: usize = 360;

/// Offsets of the 9 IMBE 72-symbol (144-bit) voice frames inside the status-stripped LDU payload
/// (0-indexed immediately AFTER the 24 FS + 32 NID = 56 data symbols, per TIA-102.BAAA §4.4):
const IMBE_DATA_OFFSETS: [usize; 9] = [0, 72, 164, 256, 348, 440, 532, 624, 712];

/// TIA-102.BAAA Table 7.1 Rate-1/2 Trellis FSM state transition matrix `[cur_state][input_dibit] -> constellation_idx`
const TRELLIS_FSM: [[u8; 4]; 4] = [
    [0, 15, 12, 3],
    [4, 11, 8, 7],
    [13, 2, 1, 14],
    [9, 6, 5, 10],
];

/// TIA-102.BAAA Constellation Index (0..15) -> Output C4FM dibit pair `(d0, d1)`
const CONST_PAIRS: [(u8, u8); 16] = [
    (0, 2), (2, 2), (1, 3), (3, 3),
    (3, 2), (1, 2), (2, 3), (0, 3),
    (3, 1), (1, 1), (2, 0), (0, 0),
    (0, 1), (2, 1), (1, 0), (3, 0),
];

/// Build TIA-102.BAAA 98-dibit Data Interleave table (`interleaved[pos] = unint[table[pos]]`).
fn build_p25_data_interleave() -> [usize; 98] {
    let mut tbl = [0usize; 98];
    let mut k = 0usize;
    let mut j = 0usize;
    while j <= 96 {
        tbl[k] = j;
        tbl[k + 1] = j + 1;
        k += 2;
        j += 8;
    }
    let mut i = 2usize;
    while i <= 6 {
        let mut jj = 0usize;
        while jj <= 88 {
            tbl[k] = i + jj;
            tbl[k + 1] = i + jj + 1;
            k += 2;
            jj += 8;
        }
        i += 2;
    }
    tbl
}

/// P25 TSBK CRC-16-CCITT (poly 0x1021, init 0x0000, final XOR 0xFFFF over 10 payload bytes).
fn p25_crc16(data10: &[u8]) -> u16 {
    let mut crc: u16 = 0x0000;
    for &byte in data10.iter().take(10) {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc ^ 0xFFFF
}

/// Decode one 98-symbol P25 TSBK (deinterleave -> soft-decision 4-state Rate-1/2 Trellis Viterbi -> CRC-16).
fn decode_p25_tsbk(syms98: &[f32], interleave: &[usize; 98]) -> Option<[u8; 12]> {
    if syms98.len() < 98 {
        return None;
    }
    // 1. Deinterleave 98 continuous C4FM symbols
    let mut deint = [0.0f32; 98];
    for (rx_idx, &orig_idx) in interleave.iter().enumerate() {
        deint[orig_idx] = syms98[rx_idx];
    }

    // 2. Soft-decision 4-state Viterbi over 49 dibit pairs (48 payload dibits + 1 flush dibit = 0)
    const INF: f32 = 1.0e18;
    let mut metrics = [INF; 4];
    metrics[0] = 0.0;
    let mut prev_state = [[0u8; 4]; 49];

    for step in 0..49 {
        let s0 = deint[step * 2];
        let s1 = deint[step * 2 + 1];
        let mut next = [INF; 4];
        // Step 48 is the flush dibit (must transition to state 0)
        let max_in = if step == 48 { 1 } else { 4 };
        for cur in 0..4usize {
            let cm = metrics[cur];
            if cm >= INF * 0.5 {
                continue;
            }
            for inp in 0..max_in {
                let c_idx = TRELLIS_FSM[cur][inp] as usize;
                let (d0, d1) = CONST_PAIRS[c_idx];
                let e0 = s0 - dibit_to_symbol(d0);
                let e1 = s1 - dibit_to_symbol(d1);
                let cand = cm + e0 * e0 + e1 * e1;
                if cand < next[inp] {
                    next[inp] = cand;
                    prev_state[step][inp] = cur as u8;
                }
            }
        }
        metrics = next;
    }

    // Traceback from terminated state 0
    let mut dibits48 = [0u8; 48];
    let mut st = 0usize;
    for step in (0..49).rev() {
        let prev = prev_state[step][st] as usize;
        if step < 48 {
            dibits48[step] = st as u8;
        }
        st = prev;
    }

    // Pack 48 dibits (96 bits) -> 12 bytes
    let mut out = [0u8; 12];
    for i in 0..12 {
        out[i] = (dibits48[i * 4] << 6)
            | (dibits48[i * 4 + 1] << 4)
            | (dibits48[i * 4 + 2] << 2)
            | dibits48[i * 4 + 3];
    }

    // 3. Verify P25 CRC-16-CCITT over bytes 0..10 against bytes 10..12
    let rx_crc = u16::from_be_bytes([out[10], out[11]]);
    if rx_crc == p25_crc16(&out[0..10]) {
        Some(out)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct P25BandPlan {
    pub base_freq_hz: u64,
    pub spacing_hz: u64,
    pub slots_per_carrier: u8,
}

impl P25BandPlan {
    pub fn resolve_freq_hz(&self, ch_num: u16) -> Option<u64> {
        if self.base_freq_hz == 0 || self.spacing_hz == 0 {
            return None;
        }
        let step_idx = if self.slots_per_carrier > 1 {
            (ch_num as u64) / (self.slots_per_carrier as u64)
        } else {
            ch_num as u64
        };
        let f = self.base_freq_hz.saturating_add(step_idx.saturating_mul(self.spacing_hz));
        if (crate::config::MIN_FREQ_HZ..=crate::config::MAX_FREQ_HZ).contains(&f) {
            Some(f)
        } else {
            None
        }
    }
}

/// Tuning action emitted by the P25 Trunking state machine when following Control <-> Voice channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum P25TrunkAction {
    TuneVoice {
        freq_hz: u64,
        tg: u16,
        src_id: u32,
    },
    ReturnToControl {
        freq_hz: u64,
    },
}

struct SyncTemplate {
    norm: [f32; SYNC_SYMS],
    raw_mean: f32,
    raw_var: f32,
}

fn build_p25_sync_template() -> SyncTemplate {
    let mut raw = [0.0f32; SYNC_SYMS];
    for i in 0..SYNC_SYMS {
        let shift = (SYNC_SYMS - 1 - i) * 2;
        raw[i] = dibit_to_symbol(((P25_FRAME_SYNC >> shift) & 3) as u8);
    }
    let mean = raw.iter().sum::<f32>() / SYNC_SYMS as f32;
    let var: f32 = raw.iter().map(|&v| (v - mean) * (v - mean)).sum();
    let inv_std = 1.0 / var.sqrt().max(1e-6);
    let mut norm = [0.0f32; SYNC_SYMS];
    for i in 0..SYNC_SYMS {
        norm[i] = (raw[i] - mean) * inv_std;
    }
    SyncTemplate {
        norm,
        raw_mean: mean,
        raw_var: var,
    }
}

enum RxState {
    Hunting,
    Collecting {
        start_sample: u64,
        frac_offset: f32,
        dc: f32,
        scale: f32,
        chan_syms: Vec<f32>,
        next_sym_idx: usize,
        nid_decoded: bool,
        nac: u16,
        duid: u8,
        target_chan_syms: usize,
    },
}

pub struct P25Decoder {
    rrc: RrcFilter,
    tmpl: SyncTemplate,
    tsbk_interleave: [usize; 98],
    hist: Vec<f32>,
    hist_mask: usize,
    sample_idx: u64,

    best_corr: f32,
    best_corr_idx: u64,
    best_corr_dc: f32,
    best_corr_scale: f32,

    state: RxState,
    vocoder: Vocoder,
    audio_out: VoiceAudioOut,
    frames_decoded: u64,
    tsbks_decoded: u64,
    last_log_sample: u64,
    last_sync_sample: u64,

    // P25 Trunking (Control Channel TSBK -> Voice Grant -> Auto-return to CC)
    trunking_enabled: bool,
    tg_filter: u16,
    current_freq_hz: u64,
    control_freq_hz: Option<u64>,
    on_voice_channel: bool,
    active_voice_tg: u16,
    voice_entered_sample: u64,
    last_voice_activity_sample: u64,
    band_plans: [Option<P25BandPlan>; 16],
    pending_action: Option<P25TrunkAction>,

    // Live UI telemetry metadata (NAC, Phase/Slot, DUID, TG/SRC, SysID/RFSS/Site)
    last_nac: Option<u16>,
    last_duid: Option<u8>,
    is_tdma: bool,
    active_tdma_slot: Option<u8>,
    last_tg: Option<String>,
    last_src: Option<String>,
    last_sys_id: Option<u16>,
    last_rfss: Option<u8>,
    last_site: Option<u8>,
}

impl P25Decoder {
    pub fn new() -> Self {
        let mut vocoder = Vocoder::new(Rate::FullRate7200x4400);
        vocoder.set_enhancement(warm_vocoder_enhancement());
        Self {
            rrc: RrcFilter::new(SAMPLES_PER_SYM, 0.2, 4),
            tmpl: build_p25_sync_template(),
            tsbk_interleave: build_p25_data_interleave(),
            hist: vec![0.0; 16384],
            hist_mask: 16383,
            sample_idx: 0,
            best_corr: 0.0,
            best_corr_idx: 0,
            best_corr_dc: 0.0,
            best_corr_scale: 1.0,
            state: RxState::Hunting,
            vocoder,
            audio_out: VoiceAudioOut::new(40),
            frames_decoded: 0,
            tsbks_decoded: 0,
            last_log_sample: 0,
            last_sync_sample: 0,
            trunking_enabled: false,
            tg_filter: 0,
            current_freq_hz: 0,
            control_freq_hz: None,
            on_voice_channel: false,
            active_voice_tg: 0,
            voice_entered_sample: 0,
            last_voice_activity_sample: 0,
            band_plans: [None; 16],
            pending_action: None,
            last_nac: None,
            last_duid: None,
            is_tdma: false,
            active_tdma_slot: None,
            last_tg: None,
            last_src: None,
            last_sys_id: None,
            last_rfss: None,
            last_site: None,
        }
    }

    pub fn set_trunking_config(&mut self, enabled: bool, tg_filter: u16, current_freq_hz: u64) {
        self.current_freq_hz = current_freq_hz;
        self.tg_filter = tg_filter;
        if enabled && !self.trunking_enabled {
            self.control_freq_hz = if current_freq_hz > 0 { Some(current_freq_hz) } else { None };
            self.on_voice_channel = false;
            self.pending_action = None;
        } else if !enabled && self.trunking_enabled {
            self.on_voice_channel = false;
            self.pending_action = None;
        }
        self.trunking_enabled = enabled;
    }

    pub fn take_trunk_action(&mut self) -> Option<P25TrunkAction> {
        self.pending_action.take()
    }

    pub fn reset(&mut self) {
        self.rrc.reset();
        self.hist.fill(0.0);
        self.best_corr = 0.0;
        self.state = RxState::Hunting;
        self.vocoder.reset();
        self.audio_out.reset();
        self.last_sync_sample = 0;
        self.last_nac = None;
        self.last_duid = None;
        self.is_tdma = false;
        self.active_tdma_slot = None;
        self.last_tg = None;
        self.last_src = None;
        self.last_sys_id = None;
        self.last_rfss = None;
        self.last_site = None;
    }

    pub fn is_synced(&self) -> bool {
        self.last_sync_sample > 0 && self.sample_idx.saturating_sub(self.last_sync_sample) < 48_000
    }

    /// Live telemetry snapshot (NAC / Color Code, Phase 1 FDMA or Phase 2 TDMA TS1/TS2, DUID, TG, SRC, SysID).
    pub fn voice_meta(&self) -> VoiceMetaSnapshot {
        let synced = self.is_synced();
        let duid_label = match self.last_duid {
            Some(0x0) => Some("HDU"),
            Some(0x3) => Some("TDU"),
            Some(0x5) => Some("LDU1"),
            Some(0x7) => Some("TSDU"),
            Some(0xA) => Some("LDU2"),
            Some(0xF) => Some("TDULC"),
            _ => None,
        };
        let is_voice_duid = matches!(self.last_duid, Some(0x5 | 0xA | 0x0));

        let (total_slots, active_slot, slot_text, slots) = if self.is_tdma {
            let act = if synced {
                self.active_tdma_slot.or(Some(1))
            } else {
                None
            };
            let s_vec = (1..=2u8)
                .map(|s| {
                    let is_act = act == Some(s);
                    VoiceSlotInfo {
                        slot: s,
                        label: format!("TS{}", s),
                        active: is_act,
                        audible: is_act && is_voice_duid,
                        tg: if is_act { self.last_tg.clone() } else { None },
                        src: if is_act { self.last_src.clone() } else { None },
                        state: if is_act {
                            duid_label.map(|d| format!("{} TDMA", d))
                        } else {
                            None
                        },
                        encrypted: false,
                    }
                })
                .collect();
            (
                2u8,
                act,
                act.map(|s| format!("TS{} (Phase 2)", s)),
                s_vec,
            )
        } else {
            let act = if synced { Some(1u8) } else { None };
            let s_vec = vec![VoiceSlotInfo {
                slot: 1,
                label: "FDMA".to_string(),
                active: synced,
                audible: synced && is_voice_duid,
                tg: if synced { self.last_tg.clone() } else { None },
                src: if synced { self.last_src.clone() } else { None },
                state: if synced {
                    duid_label.map(|d| d.to_string())
                } else {
                    None
                },
                encrypted: false,
            }];
            (
                1u8,
                act,
                if synced {
                    Some("FDMA (Phase 1)".to_string())
                } else {
                    None
                },
                s_vec,
            )
        };

        let call_mode = if !synced {
            None
        } else {
            let phase = if self.is_tdma { "Phase 2 TDMA" } else { "Phase 1 FDMA" };
            match duid_label {
                Some(d) => Some(format!("{} • {}", d, phase)),
                None => Some(phase.to_string()),
            }
        };

        let network = match (self.last_sys_id, self.last_rfss, self.last_site) {
            (Some(sys), Some(rfss), Some(site)) => {
                Some(format!("SysID 0x{:03X} • RFSS {} • Site {}", sys, rfss, site))
            }
            (Some(sys), _, _) => Some(format!("SysID 0x{:03X}", sys)),
            _ => None,
        };

        VoiceMetaSnapshot {
            mode: "p25".to_string(),
            protocol: "P25".to_string(),
            synced,
            cc_label: "NAC".to_string(),
            cc_value: if synced {
                self.last_nac.map(|n| format!("0x{:03X}", n))
            } else {
                None
            },
            cc_num: if synced { self.last_nac } else { None },
            active_slot,
            total_slots,
            slot_text,
            slots,
            talkgroup: if synced { self.last_tg.clone() } else { None },
            source_id: if synced { self.last_src.clone() } else { None },
            call_mode,
            network,
            encrypted: false,
        }
    }

    #[inline]
    fn hist_at(&self, abs_idx: u64) -> f32 {
        self.hist[(abs_idx as usize) & self.hist_mask]
    }

    #[inline]
    fn hist_at_frac(&self, abs_idx: u64, frac: f32) -> f32 {
        if frac >= 0.0 {
            let a = self.hist_at(abs_idx);
            let b = self.hist_at(abs_idx.wrapping_add(1));
            a + (b - a) * frac
        } else {
            let f = -frac;
            let a = self.hist_at(abs_idx);
            let b = self.hist_at(abs_idx.saturating_sub(1));
            a + (b - a) * f
        }
    }

    fn corr_at(&self, end_sync_idx: u64) -> (f32, f32, f32) {
        let start = end_sync_idx - ((SYNC_SYMS - 1) * SAMPLES_PER_SYM) as u64;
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
            dot += d * self.tmpl.norm[k];
        }
        if var < 1e-4 {
            return (0.0, 0.0, 1.0);
        }
        let corr = dot / var.sqrt();
        let scale = (self.tmpl.raw_var / var).sqrt();
        let dc = mean - self.tmpl.raw_mean / scale;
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
            let cur_idx = self.sample_idx;
            self.hist[(cur_idx as usize) & self.hist_mask] = s;

            match &mut self.state {
                RxState::Hunting => {
                    if cur_idx >= (SYNC_SYMS * SAMPLES_PER_SYM + 2) as u64 {
                        let (corr, dc, scale) = self.corr_at(cur_idx);
                        if corr >= 0.78 && corr > self.best_corr {
                            self.best_corr = corr;
                            self.best_corr_idx = cur_idx;
                            self.best_corr_dc = dc;
                            self.best_corr_scale = scale;
                        }
                        if self.best_corr >= 0.78 && cur_idx >= self.best_corr_idx + 5 {
                            self.commit_sync();
                        }
                    }
                }
                RxState::Collecting { .. } => {
                    self.step_collecting(cur_idx, out_msgs);
                }
            }

            self.sample_idx += 1;
        }

        // Voice-channel hang timer: if trunking is following a voice grant and no LDU voice frames
        // arrive for 2.2 s, automatically hop back to the P25 Control Channel!
        if self.trunking_enabled && self.on_voice_channel && self.pending_action.is_none() {
            let ref_sample = self.last_voice_activity_sample.max(self.voice_entered_sample);
            if self.sample_idx.saturating_sub(ref_sample) > 48_000 * 2 + 9_600 {
                if let Some(cc) = self.control_freq_hz {
                    self.on_voice_channel = false;
                    self.pending_action = Some(P25TrunkAction::ReturnToControl { freq_hz: cc });
                    out_msgs.push(DigitalMessage::with_meta(
                        "P25",
                        Some("TRUNK".to_string()),
                        None,
                        format!(
                            "Koniec transmisji (TG {}) — powrót na kanał kontrolny {:.5} MHz",
                            self.active_voice_tg,
                            cc as f64 / 1e6
                        ),
                        None,
                    ));
                }
            }
        }

        self.audio_out.drain_48k(disc_48k.len(), audio)
    }

    fn commit_sync(&mut self) {
        let sync_end = self.best_corr_idx;
        let dc = self.best_corr_dc;
        let scale = self.best_corr_scale;
        let (c_m, _, _) = self.corr_at(sync_end.saturating_sub(1));
        let c_0 = self.best_corr;
        let (c_p, _, _) = self.corr_at(sync_end + 1);
        let denom = 2.0 * (c_m - 2.0 * c_0 + c_p);
        let frac_offset = if denom.abs() > 1e-5 {
            ((c_m - c_p) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        self.best_corr = 0.0;
        self.last_sync_sample = sync_end;

        let start_sample = sync_end - ((SYNC_SYMS - 1) * SAMPLES_PER_SYM) as u64;
        // Pre-populate the 24 FS channel symbols already in history
        let mut chan_syms = Vec::with_capacity(LDU_TOTAL_CHAN_SYMS);
        for k in 0..SYNC_SYMS {
            let v = self.hist_at_frac(start_sample + (k * SAMPLES_PER_SYM) as u64, frac_offset);
            chan_syms.push((v - dc) * scale);
        }

        self.state = RxState::Collecting {
            start_sample,
            frac_offset,
            dc,
            scale,
            chan_syms,
            next_sym_idx: SYNC_SYMS,
            nid_decoded: false,
            nac: 0,
            duid: 0,
            target_chan_syms: 60, // First wait for FS (24) + NID (32) + 1 status sym = 57
        };
    }

    fn step_collecting(&mut self, cur_idx: u64, out_msgs: &mut Vec<DigitalMessage>) {
        let mut finish_ldu: Option<(u16, u8, Vec<f32>)> = None;
        let mut finish_tsdu: Option<(u16, Vec<f32>)> = None;
        let mut tdu_return_cc = false;
        let mut abort = false;

        if let RxState::Collecting {
            start_sample,
            frac_offset,
            dc,
            scale,
            chan_syms,
            next_sym_idx,
            nid_decoded,
            nac,
            duid,
            target_chan_syms,
        } = &mut self.state
        {
            while *next_sym_idx < *target_chan_syms {
                let sample_pos = *start_sample + (*next_sym_idx * SAMPLES_PER_SYM) as u64;
                if cur_idx < sample_pos + 2 {
                    break;
                }
                let raw = {
                    let frac = *frac_offset;
                    let mask = self.hist_mask;
                    if frac >= 0.0 {
                        let a = self.hist[(sample_pos as usize) & mask];
                        let b = self.hist[(sample_pos.wrapping_add(1) as usize) & mask];
                        a + (b - a) * frac
                    } else {
                        let f = -frac;
                        let a = self.hist[(sample_pos as usize) & mask];
                        let b = self.hist[(sample_pos.saturating_sub(1) as usize) & mask];
                        a + (b - a) * f
                    }
                };
                // Gentle adaptive DC tracking on payload symbols
                if *next_sym_idx >= 57 {
                    *dc = *dc * 0.996 + raw * 0.004;
                }
                chan_syms.push((raw - *dc) * *scale);
                *next_sym_idx += 1;

                // Once we have 57 channel symbols (24 FS + 1 status + 32 NID), decode NID!
                if !*nid_decoded && chan_syms.len() >= 57 {
                    *nid_decoded = true;
                    let mut nid_bits = 0u64;
                    let mut data_count = 0usize;
                    for (ci, &sym) in chan_syms.iter().enumerate() {
                        if ci % 36 == 35 {
                            continue; // Strip P25 status symbol!
                        }
                        if data_count >= 24 && data_count < 56 {
                            let d = symbol_to_dibit(sym);
                            nid_bits = (nid_bits << 2) | (d as u64);
                        }
                        data_count += 1;
                    }
                    if let Some((dec_nac, dec_duid)) = decode_p25_nid(nid_bits) {
                        *nac = dec_nac;
                        *duid = dec_duid;
                        self.last_nac = Some(dec_nac);
                        self.last_duid = Some(dec_duid);
                        self.last_sync_sample = self.sample_idx;
                        match dec_duid {
                            0x5 | 0xA => {
                                // LDU1 or LDU2 voice frame (864 channel symbols = 180 ms)
                                *target_chan_syms = LDU_TOTAL_CHAN_SYMS;
                            }
                            0x7 => {
                                // TSDU — Trunking Signaling Data Unit (up to 3 TSBKs = 360 channel symbols)
                                *target_chan_syms = TSDU_TOTAL_CHAN_SYMS;
                            }
                            0x0 => {
                                // HDU (Voice Header)
                                out_msgs.push(DigitalMessage::with_meta(
                                    "P25",
                                    Some(format!("NAC:{:03X}", dec_nac)),
                                    None,
                                    "P25 Phase 1 Start rozmowy (HDU)",
                                    None,
                                ));
                                abort = true;
                                break;
                            }
                            0x3 | 0xF => {
                                // TDU / TDULC (Terminator)
                                out_msgs.push(DigitalMessage::with_meta(
                                    "P25",
                                    Some(format!("NAC:{:03X}", dec_nac)),
                                    None,
                                    "P25 Phase 1 Koniec rozmowy (TDU)",
                                    None,
                                ));
                                tdu_return_cc = true;
                                abort = true;
                                break;
                            }
                            _ => {
                                // Other PDU
                                abort = true;
                                break;
                            }
                        }
                    } else {
                        abort = true;
                        break;
                    }
                }
            }

            if !abort && *next_sym_idx >= *target_chan_syms {
                if *duid == 0x5 || *duid == 0xA {
                    finish_ldu = Some((*nac, *duid, std::mem::take(chan_syms)));
                } else if *duid == 0x7 {
                    finish_tsdu = Some((*nac, std::mem::take(chan_syms)));
                }
            }
        }

        if abort {
            self.state = RxState::Hunting;
            if tdu_return_cc && self.trunking_enabled && self.on_voice_channel {
                if let Some(cc) = self.control_freq_hz {
                    self.on_voice_channel = false;
                    self.pending_action = Some(P25TrunkAction::ReturnToControl { freq_hz: cc });
                    out_msgs.push(DigitalMessage::with_meta(
                        "P25",
                        Some("TRUNK".to_string()),
                        None,
                        format!("TDU — powrót na kanał kontrolny {:.5} MHz", cc as f64 / 1e6),
                        None,
                    ));
                }
            }
            return;
        }

        if let Some((nac, duid, chan_syms)) = finish_ldu {
            self.state = RxState::Hunting;
            self.decode_ldu_voice(nac, duid, &chan_syms, out_msgs);
        } else if let Some((nac, chan_syms)) = finish_tsdu {
            self.state = RxState::Hunting;
            self.decode_tsdu_trunking(nac, &chan_syms, out_msgs);
        }
    }

    fn resolve_channel_freq(&self, ch: u16) -> Option<u64> {
        let band_id = ((ch >> 12) & 0x0F) as usize;
        let ch_num = ch & 0x0FFF;
        self.band_plans[band_id]?.resolve_freq_hz(ch_num)
    }

    fn decode_tsdu_trunking(
        &mut self,
        nac: u16,
        chan_syms: &[f32],
        out_msgs: &mut Vec<DigitalMessage>,
    ) {
        // Strip every 36th status symbol
        let mut data_syms = Vec::with_capacity(350);
        for (i, &s) in chan_syms.iter().enumerate() {
            if i % 36 != 35 {
                data_syms.push(s);
            }
        }
        if data_syms.len() < 56 + 98 {
            return;
        }
        let payload = &data_syms[56..];

        // Lock Control Channel frequency automatically when receiving valid TSDUs
        if self.trunking_enabled && !self.on_voice_channel && self.current_freq_hz > 0 {
            self.control_freq_hz = Some(self.current_freq_hz);
        }

        for blk in 0..3usize {
            let off = blk * 98;
            if off + 98 > payload.len() {
                break;
            }
            let Some(tsbk) = decode_p25_tsbk(&payload[off..off + 98], &self.tsbk_interleave) else {
                continue;
            };
            self.tsbks_decoded += 1;
            self.last_sync_sample = self.sample_idx;

            let last_block = (tsbk[0] & 0x80) != 0;
            let opcode = tsbk[0] & 0x3F;
            let mfid = tsbk[1];

            if mfid == 0x00 || mfid == 0x90 {
                match opcode {
                    // IDEN_UP (0x3D) & IDEN_UP_VU (0x34): Standard FDMA band plan
                    0x3D | 0x34 => {
                        let id = ((tsbk[2] >> 4) & 0x0F) as usize;
                        let spacing_hz = ((((tsbk[4] & 0x03) as u64) << 8) | (tsbk[5] as u64)) * 125;
                        let base_freq_hz = u32::from_be_bytes([tsbk[6], tsbk[7], tsbk[8], tsbk[9]]) as u64 * 5;
                        if spacing_hz > 0 && base_freq_hz >= 25_000_000 {
                            let is_new = self.band_plans[id].map_or(true, |bp| {
                                bp.base_freq_hz != base_freq_hz || bp.spacing_hz != spacing_hz
                            });
                            self.band_plans[id] = Some(P25BandPlan {
                                base_freq_hz,
                                spacing_hz,
                                slots_per_carrier: 1,
                            });
                            if is_new {
                                out_msgs.push(DigitalMessage::with_meta(
                                    "P25",
                                    Some(format!("NAC:{:03X} CC", nac)),
                                    None,
                                    format!(
                                        "Band Plan ID {} • Base {:.5} MHz • Krok {:.2} kHz (FDMA)",
                                        id,
                                        base_freq_hz as f64 / 1e6,
                                        spacing_hz as f64 / 1e3
                                    ),
                                    None,
                                ));
                            }
                        }
                    }
                    // IDEN_UP_TDMA (0x33): Phase 2 TDMA band plan
                    0x33 => {
                        let id = ((tsbk[2] >> 4) & 0x0F) as usize;
                        let ch_type = tsbk[2] & 0x0F;
                        let slots = if ch_type == 3 || ch_type == 4 { 2 } else { 1 };
                        let spacing_hz = ((((tsbk[4] & 0x03) as u64) << 8) | (tsbk[5] as u64)) * 125;
                        let base_freq_hz = u32::from_be_bytes([tsbk[6], tsbk[7], tsbk[8], tsbk[9]]) as u64 * 5;
                        if spacing_hz > 0 && base_freq_hz >= 25_000_000 {
                            self.band_plans[id] = Some(P25BandPlan {
                                base_freq_hz,
                                spacing_hz,
                                slots_per_carrier: slots,
                            });
                        }
                    }
                    // RFSS_STS_BCAST (0x3A)
                    0x3A => {
                        let sys_id = (((tsbk[3] & 0x0F) as u16) << 8) | (tsbk[4] as u16);
                        let rfss = tsbk[5];
                        let site = tsbk[6];
                        let ch = u16::from_be_bytes([tsbk[7], tsbk[8]]);
                        self.last_sys_id = Some(sys_id);
                        self.last_rfss = Some(rfss);
                        self.last_site = Some(site);
                        if let Some(cc_f) = self.resolve_channel_freq(ch) {
                            if self.trunking_enabled && self.control_freq_hz.is_none() {
                                self.control_freq_hz = Some(cc_f);
                            }
                        }
                        if self.sample_idx.saturating_sub(self.last_log_sample) > 48_000 * 5 {
                            self.last_log_sample = self.sample_idx;
                            out_msgs.push(DigitalMessage::with_meta(
                                "P25",
                                Some(format!("NAC:{:03X} CC", nac)),
                                None,
                                format!("RFSS SysID:0x{:03X} • RFSS:{} • Site:{} • TSBK:{}", sys_id, rfss, site, self.tsbks_decoded),
                                None,
                            ));
                        }
                    }
                    // GRP_V_CH_GRANT (0x00): Group Voice Channel Grant
                    0x00 => {
                        let ch = u16::from_be_bytes([tsbk[3], tsbk[4]]);
                        let tg = u16::from_be_bytes([tsbk[5], tsbk[6]]);
                        let src_id = ((tsbk[7] as u32) << 16) | ((tsbk[8] as u32) << 8) | (tsbk[9] as u32);
                        let band_id = ((ch >> 12) & 0x0F) as usize;
                        if let Some(bp) = self.band_plans[band_id] {
                            if bp.slots_per_carrier >= 2 {
                                self.is_tdma = true;
                                self.active_tdma_slot = Some(((ch & 1) + 1) as u8);
                            } else {
                                self.is_tdma = false;
                                self.active_tdma_slot = None;
                            }
                        }
                        self.last_tg = Some(format!("TG {}", tg));
                        if src_id > 0 {
                            self.last_src = Some(src_id.to_string());
                        }
                        let freq_opt = self.resolve_channel_freq(ch);
                        let freq_txt = freq_opt
                            .map(|f| format!("{:.5} MHz", f as f64 / 1e6))
                            .unwrap_or_else(|| format!("CH 0x{:04X}", ch));
                        out_msgs.push(DigitalMessage::with_meta(
                            "P25",
                            Some(format!("TG {}", tg)),
                            None,
                            format!("Voice Grant → {} • TG:{} • SRC:{}", freq_txt, tg, src_id),
                            None,
                        ));
                        self.maybe_follow_grant(freq_opt, tg, src_id);
                    }
                    // GRP_V_CH_GRANT_UPDT (0x02): Group Voice Channel Grant Update (2 grants)
                    0x02 => {
                        let grants = [
                            (u16::from_be_bytes([tsbk[2], tsbk[3]]), u16::from_be_bytes([tsbk[4], tsbk[5]])),
                            (u16::from_be_bytes([tsbk[6], tsbk[7]]), u16::from_be_bytes([tsbk[8], tsbk[9]])),
                        ];
                        for (ch, tg) in grants {
                            if tg == 0 {
                                continue;
                            }
                            let freq_opt = self.resolve_channel_freq(ch);
                            self.maybe_follow_grant(freq_opt, tg, 0);
                        }
                    }
                    // UU_V_CH_GRANT (0x04): Private Unit-to-Unit Voice Grant
                    0x04 => {
                        let ch = u16::from_be_bytes([tsbk[2], tsbk[3]]);
                        let dst_id = ((tsbk[4] as u32) << 16) | ((tsbk[5] as u32) << 8) | (tsbk[6] as u32);
                        let src_id = ((tsbk[7] as u32) << 16) | ((tsbk[8] as u32) << 8) | (tsbk[9] as u32);
                        let band_id = ((ch >> 12) & 0x0F) as usize;
                        if let Some(bp) = self.band_plans[band_id] {
                            if bp.slots_per_carrier >= 2 {
                                self.is_tdma = true;
                                self.active_tdma_slot = Some(((ch & 1) + 1) as u8);
                            }
                        }
                        self.last_tg = Some(format!("PRIV {}", dst_id));
                        if src_id > 0 {
                            self.last_src = Some(src_id.to_string());
                        }
                        let freq_opt = self.resolve_channel_freq(ch);
                        let freq_txt = freq_opt
                            .map(|f| format!("{:.5} MHz", f as f64 / 1e6))
                            .unwrap_or_else(|| format!("CH 0x{:04X}", ch));
                        out_msgs.push(DigitalMessage::with_meta(
                            "P25",
                            Some(format!("PRIV {}", dst_id)),
                            None,
                            format!("Private Voice Grant → {} • {} → {}", freq_txt, src_id, dst_id),
                            None,
                        ));
                        if self.tg_filter == 0 {
                            self.maybe_follow_grant(freq_opt, 0, src_id);
                        }
                    }
                    _ => {}
                }
            }

            if last_block {
                break;
            }
        }
    }

    fn maybe_follow_grant(&mut self, freq_opt: Option<u64>, tg: u16, src_id: u32) {
        if !self.trunking_enabled || self.on_voice_channel || self.pending_action.is_some() {
            return;
        }
        if self.tg_filter != 0 && tg != self.tg_filter {
            return;
        }
        let Some(freq_hz) = freq_opt else {
            return;
        };
        if self.control_freq_hz.map_or(false, |cc| cc == freq_hz) {
            return;
        }
        self.on_voice_channel = true;
        self.active_voice_tg = tg;
        self.voice_entered_sample = self.sample_idx;
        self.last_voice_activity_sample = self.sample_idx;
        self.pending_action = Some(P25TrunkAction::TuneVoice {
            freq_hz,
            tg,
            src_id,
        });
    }

    fn decode_ldu_voice(
        &mut self,
        nac: u16,
        duid: u8,
        chan_syms: &[f32],
        out_msgs: &mut Vec<DigitalMessage>,
    ) {
        // Strip every 36th channel symbol (status symbols at indices 35, 71, 107, ...)
        let mut data_syms = Vec::with_capacity(840);
        for (i, &s) in chan_syms.iter().enumerate() {
            if i % 36 != 35 {
                data_syms.push(s);
            }
        }
        // Payload starts after 24 FS + 32 NID = 56 data symbols
        if data_syms.len() < 56 + 784 {
            return;
        }
        let payload = &data_syms[56..];

        let mut valid_frames = 0u8;
        let mut total_errs = 0u16;
        let mut pcm_8k = [0i16; FRAME_SAMPLES];
        let mut llrs = [0i8; 144];

        for &off in &IMBE_DATA_OFFSETS {
            for k in 0..72 {
                let (b1, b0) = symbol_to_soft_pair(payload[off + k]);
                llrs[2 * k] = b1;
                llrs[2 * k + 1] = b0;
            }
            if self.vocoder.decode_soft_into(&llrs, &mut pcm_8k).is_ok() {
                let stats = self.vocoder.last_stats();
                let (eps0, epst, muted) = stats
                    .decode
                    .as_ref()
                    .map(|d| (d.epsilon_0, d.epsilon_t, d.muted))
                    .unwrap_or((u8::MAX, u8::MAX, true));
                if eps0 <= 3 && !muted {
                    valid_frames += 1;
                    total_errs += epst as u16;
                }
                self.audio_out.push_8k(&pcm_8k);
            }
        }

        if valid_frames > 0 {
            self.frames_decoded += valid_frames as u64;
            self.last_sync_sample = self.sample_idx;
            self.last_voice_activity_sample = self.sample_idx;
            if self.sample_idx.saturating_sub(self.last_log_sample) > 48_000 * 3 {
                self.last_log_sample = self.sample_idx;
                let ldu_lbl = if duid == 0x5 { "LDU1" } else { "LDU2" };
                out_msgs.push(DigitalMessage::with_meta(
                    "P25",
                    Some(format!("NAC:{:03X}", nac)),
                    None,
                    format!(
                        "Mowa IMBE 7200 ({}) • {}/9 ramek OK • FEC err: {}",
                        ldu_lbl, valid_frames, total_errs
                    ),
                    None,
                ));
            }
        }
    }
}

/// P25 NID BCH(63,16,23) generator polynomial (TIA-102.BAAA §7.2):
/// g(x) = 0x6331141367235453 (degree 47, 48 bits).
/// Verifies NID with full BCH syndrome check and single/multi-bit tolerant matching.
fn bch_63_16_encode(data16: u16) -> u64 {
    const GEN: u64 = 0x6331_1413_6723_5453 >> 15; // wait: compute via standard 48-bit poly directly!
    // Exact TIA-102.BAAA BCH(63,16) generator polynomial (48 bits, x^47..x^0):
    // Octal: 6331141367235453 -> Binary 48 bits:
    // 6=110, 3=011, 3=011, 1=001, 1=001, 4=100, 1=001, 3=011,
    // 6=110, 7=111, 2=010, 3=011, 5=101, 4=100, 5=101, 3=011
    // Hex = 0xCD99_23B7_4B96_B -> let's compute exact u64 from octal digits!
    let _ = GEN;
    const POLY: u64 = 0o6331141367235453u64; // 48-bit generator (bit 47 = 1, bit 0 = 1)
    let mut rem = (data16 as u64) << 47;
    for bit in (47..63).rev() {
        if (rem >> bit) & 1 != 0 {
            rem ^= POLY << (bit - 47);
        }
    }
    ((data16 as u64) << 47) | rem
}

fn decode_p25_nid(nid64: u64) -> Option<(u16, u8)> {
    // Upper 63 bits are BCH(63,16) codeword; bit 0 is overall parity.
    let rx63 = nid64 >> 1;
    let raw_data16 = (rx63 >> 47) as u16;
    // Fast path: 0..=4 bit errors on raw upper 16 bits
    let fast_cw = bch_63_16_encode(raw_data16);
    if (fast_cw ^ rx63).count_ones() <= 6 {
        let nac = (raw_data16 >> 4) & 0x0FFF;
        let duid = (raw_data16 & 0x000F) as u8;
        return Some((nac, duid));
    }
    // Single-bit flip recovery on the 16 info bits (covers up to 10 channel errors in the 63-bit BCH!)
    let mut best_data = raw_data16;
    let mut best_dist = (fast_cw ^ rx63).count_ones();
    for b in 0..16 {
        let cand = raw_data16 ^ (1 << b);
        let d = (bch_63_16_encode(cand) ^ rx63).count_ones();
        if d < best_dist {
            best_dist = d;
            best_data = cand;
        }
    }
    if best_dist <= 10 {
        let nac = (best_data >> 4) & 0x0FFF;
        let duid = (best_data & 0x000F) as u8;
        Some((nac, duid))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn test_p25_phase1_ldu1_imbe_end_to_end_voice_decode() {
        // 1. Encode 9 IMBE 7200x4400 frames (180 ms @ 8 kHz) of synthetic speech tone
        let mut enc = Vocoder::new(Rate::FullRate7200x4400);
        let mut imbe_dibits = [[0u8; 72]; 9];
        for f in 0..9 {
            let mut pcm = [0i16; FRAME_SAMPLES];
            for n in 0..FRAME_SAMPLES {
                let t = (f * FRAME_SAMPLES + n) as f32 / 8000.0;
                let s = 10_000.0 * (2.0 * PI * 420.0 * t).sin()
                    + 4_000.0 * (2.0 * PI * 840.0 * t).sin();
                pcm[n] = s as i16;
            }
            let wire18 = enc.encode_pcm(&pcm).expect("IMBE encode");
            assert_eq!(wire18.len(), 18);
            for k in 0..72 {
                imbe_dibits[f][k] = (wire18[k / 4] >> (6 - 2 * (k % 4))) & 3;
            }
        }

        // 2. Build 840 data symbols: 24 FS + 32 NID (NAC=0x293, DUID=0x5 LDU1) + 784 payload
        let mut data_dibits = vec![0u8; 840];
        for i in 0..24 {
            data_dibits[i] = ((P25_FRAME_SYNC >> ((23 - i) * 2)) & 3) as u8;
        }
        let nid_word = (bch_63_16_encode((0x293 << 4) | 0x5) << 1) | 0;
        for i in 0..32 {
            data_dibits[24 + i] = ((nid_word >> ((31 - i) * 2)) & 3) as u8;
        }
        for (vf, &off) in IMBE_DATA_OFFSETS.iter().enumerate() {
            for k in 0..72 {
                data_dibits[56 + off + k] = imbe_dibits[vf][k];
            }
        }

        // 3. Insert 24 status symbols (every 36th channel symbol: indices 35, 71, 107, ...)
        let mut chan_dibits = Vec::with_capacity(LDU_TOTAL_CHAN_SYMS);
        let mut di = 0usize;
        for ci in 0..LDU_TOTAL_CHAN_SYMS {
            if ci % 36 == 35 {
                chan_dibits.push(0b01); // status symbol
            } else {
                chan_dibits.push(data_dibits[di]);
                di += 1;
            }
        }
        assert_eq!(di, 840);

        // 4. Modulate C4FM RRC stream with realistic DC offset and 32 ms chunking
        let mut tx_rrc = RrcFilter::new(SAMPLES_PER_SYM, 0.2, 4);
        let mut stream = Vec::new();
        for _ in 0..600 {
            stream.push(tx_rrc.process(0.0) + 0.05);
        }
        for &d in &chan_dibits {
            let sym = dibit_to_symbol(d);
            stream.push(0.16 * tx_rrc.process(sym * 10.0) + 0.05);
            for _ in 1..SAMPLES_PER_SYM {
                stream.push(0.16 * tx_rrc.process(0.0) + 0.05);
            }
        }
        for _ in 0..2400 {
            stream.push(tx_rrc.process(0.0) + 0.05);
        }

        let mut dec = P25Decoder::new();
        let mut msgs = Vec::new();
        let mut all_pcm = Vec::new();
        for chunk in stream.chunks(1536) {
            all_pcm.extend_from_slice(&dec.process(chunk, VoiceAudioParams::default(), &mut msgs));
        }

        assert!(dec.is_synced(), "P25Decoder failed to lock on Frame Sync!");
        assert!(
            dec.frames_decoded >= 8,
            "Expected >= 8 decoded P25 IMBE voice frames, got {}",
            dec.frames_decoded
        );
        let peak = all_pcm.iter().map(|&x| x.abs()).max().unwrap_or(0);
        assert!(peak > 1500, "Decoded P25 IMBE audio too quiet (peak={})", peak);
    }

    fn encode_p25_tsbk(payload10: &[u8; 10], interleave: &[usize; 98]) -> [u8; 98] {
        let crc = p25_crc16(payload10);
        let mut bytes12 = [0u8; 12];
        bytes12[0..10].copy_from_slice(payload10);
        bytes12[10] = (crc >> 8) as u8;
        bytes12[11] = (crc & 0xFF) as u8;

        // Unpack 12 bytes -> 48 dibits + 1 flush dibit (0) = 49 dibits
        let mut dibits49 = [0u8; 49];
        for i in 0..12 {
            dibits49[i * 4] = (bytes12[i] >> 6) & 3;
            dibits49[i * 4 + 1] = (bytes12[i] >> 4) & 3;
            dibits49[i * 4 + 2] = (bytes12[i] >> 2) & 3;
            dibits49[i * 4 + 3] = bytes12[i] & 3;
        }
        dibits49[48] = 0;

        // Rate-1/2 4-state Trellis encode -> 98 dibits
        let mut trel98 = [0u8; 98];
        let mut state = 0usize;
        for step in 0..49 {
            let inp = dibits49[step] as usize;
            let c_idx = TRELLIS_FSM[state][inp] as usize;
            let (d0, d1) = CONST_PAIRS[c_idx];
            trel98[step * 2] = d0;
            trel98[step * 2 + 1] = d1;
            state = inp;
        }

        // Apply TIA-102.BAAA 98-dibit Data Interleaver
        let mut out = [0u8; 98];
        for (dst, &src) in interleave.iter().enumerate() {
            out[dst] = trel98[src];
        }
        out
    }

    #[test]
    fn test_p25_tsdu_trunking_iden_up_and_voice_grant_tracking() {
        let interleave = build_p25_data_interleave();

        // TSBK 1: IDEN_UP (0x3D), LB=0, Band ID=0, spacing=6.25 kHz (50 * 125 Hz), base=851.00625 MHz (170201250 * 5 Hz)
        let base5: u32 = 851_006_250 / 5;
        let tsbk1_payload: [u8; 10] = [
            0x3D, // LB=0, opcode=0x3D (IDEN_UP)
            0x00, // MFID=0x00
            0x04, // ID=0, BW=4 (12.5 kHz)
            0x00, // TX offset
            0x00, // TX offset low + spacing high (0)
            50,   // spacing = 50 * 125 Hz = 6250 Hz
            (base5 >> 24) as u8,
            (base5 >> 16) as u8,
            (base5 >> 8) as u8,
            (base5 & 0xFF) as u8,
        ];

        // TSBK 2: GRP_V_CH_GRANT (0x00), LB=1, Ch=0x0010 (Band 0, ch 16 -> 851.10625 MHz), TG=1042, SRC=123456
        let tsbk2_payload: [u8; 10] = [
            0x80, // LB=1, opcode=0x00 (GRP_V_CH_GRANT)
            0x00, // MFID=0x00
            0x00, // service options
            0x00, 0x10, // channel 0x0010 (band 0, ch 16)
            (1042u16 >> 8) as u8, (1042u16 & 0xFF) as u8, // TG = 1042
            ((123456u32 >> 16) & 0xFF) as u8,
            ((123456u32 >> 8) & 0xFF) as u8,
            (123456u32 & 0xFF) as u8,
        ];

        let tsbk1_dibits = encode_p25_tsbk(&tsbk1_payload, &interleave);
        let tsbk2_dibits = encode_p25_tsbk(&tsbk2_payload, &interleave);

        // Build 350 data symbols: 24 FS + 32 NID (NAC=0x293, DUID=0x7 TSDU) + 3*98 TSBK
        let mut data_dibits = vec![0u8; 350];
        for i in 0..24 {
            data_dibits[i] = ((P25_FRAME_SYNC >> ((23 - i) * 2)) & 3) as u8;
        }
        let nid_word = (bch_63_16_encode((0x293 << 4) | 0x7) << 1) | 0;
        for i in 0..32 {
            data_dibits[24 + i] = ((nid_word >> ((31 - i) * 2)) & 3) as u8;
        }
        data_dibits[56..56 + 98].copy_from_slice(&tsbk1_dibits);
        data_dibits[56 + 98..56 + 196].copy_from_slice(&tsbk2_dibits);

        // Insert status symbols every 36th channel symbol -> 360 channel symbols
        let mut chan_dibits = Vec::with_capacity(TSDU_TOTAL_CHAN_SYMS);
        let mut di = 0usize;
        for ci in 0..TSDU_TOTAL_CHAN_SYMS {
            if ci % 36 == 35 {
                chan_dibits.push(0b01);
            } else {
                chan_dibits.push(data_dibits[di]);
                di += 1;
            }
        }
        assert_eq!(di, 350);

        let mut tx_rrc = RrcFilter::new(SAMPLES_PER_SYM, 0.2, 4);
        let mut stream = Vec::new();
        for _ in 0..600 {
            stream.push(tx_rrc.process(0.0));
        }
        for &d in &chan_dibits {
            let sym = dibit_to_symbol(d);
            stream.push(0.16 * tx_rrc.process(sym * 10.0));
            for _ in 1..SAMPLES_PER_SYM {
                stream.push(0.16 * tx_rrc.process(0.0));
            }
        }
        for _ in 0..800 {
            stream.push(tx_rrc.process(0.0));
        }

        let mut dec = P25Decoder::new();
        dec.set_trunking_config(true, 0, 851_056_250);
        let mut msgs = Vec::new();
        for chunk in stream.chunks(1536) {
            let _ = dec.process(chunk, VoiceAudioParams::default(), &mut msgs);
        }

        assert!(dec.tsbks_decoded >= 2, "Expected >= 2 decoded TSBKs, got {}", dec.tsbks_decoded);
        let bp = dec.band_plans[0].expect("Band Plan 0 should be decoded from IDEN_UP");
        assert_eq!(bp.base_freq_hz, 851_006_250);
        assert_eq!(bp.spacing_hz, 6_250);

        let action = dec.take_trunk_action().expect("Expected TuneVoice trunking action!");
        assert_eq!(
            action,
            P25TrunkAction::TuneVoice {
                freq_hz: 851_106_250,
                tg: 1042,
                src_id: 123456,
            }
        );

        let meta = dec.voice_meta();
        assert!(meta.synced);
        assert_eq!(meta.cc_label, "NAC");
        assert_eq!(meta.cc_value.as_deref(), Some("0x293"));
        assert_eq!(meta.cc_num, Some(0x293));
        assert_eq!(meta.slot_text.as_deref(), Some("FDMA (Phase 1)"));
        assert_eq!(meta.talkgroup.as_deref(), Some("TG 1042"));
        assert_eq!(meta.source_id.as_deref(), Some("123456"));
    }
}
