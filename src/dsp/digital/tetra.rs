//! Native Pure-Rust TETRA (ETSI EN 300 392-2) π/4-DQPSK PHY, TDMA Slot Tracker & BSCH Decoder.
//!
//! Extracts real-time TETRA telemetry directly from 48 kSPS baseband IQ (zero external tools needed),
//! and also merges live metadata from external `tetra-rx` output when installed:
//! - 18,000 sym/s π/4-DQPSK differential demodulator with fractional symbol timing + decision-directed AFC
//! - ETSI EN 300 392-2 §9.4.4.3.4 38-bit Synchronization Burst (SB) training sequence correlator
//! - Full BSCH (Block 1, 120 bits) chain: zero-seed LFSR descrambler -> (120, 11) block de-interleaver ->
//!   soft-decision 16-state RCPC Rate-2/3 Viterbi -> CRC-16-CCITT -> MAC-SYNC PDU:
//!   **Colour Code (0..63)**, **Time Slot Number (TS1..TS4)**, **Frame Number (1..18)**, **Multiframe (1..60)**
//! - ETSI EN 300 392-2 §9.4.4.3.2 Normal Training Sequences 1 & 2 (22-bit) for live 4-slot TDMA tracking
//!   (`TS1`, `TS2`, `TS3`, `TS4`, 255 symbols = 14.167 ms per slot)
//! - Optional `tetra-rx` stdout/stderr parser enriching MCC/MNC, GSSI/SSI, encryption, and slot state.

use rustfft::num_complex::Complex32;
use std::collections::VecDeque;
use std::f32::consts::{FRAC_PI_4, PI};

use super::{DigitalMessage, VoiceMetaSnapshot, VoiceSlotInfo};

/// ETSI EN 300 392-2 §9.4.4.3.4 38-bit Synchronization Training Sequence (y1..y38).
const SB_SYNC_BITS: u64 = 0b1100_0001_1001_1100_1110_1001_1100_0001_1001_11;
const SB_SYNC_MASK: u64 = (1u64 << 38) - 1;

/// ETSI EN 300 392-2 §9.4.4.3.2 22-bit Normal Training Sequence 1 (n1..n22) — normal traffic/signaling.
const NTS1_BITS: u32 = 0b1101_0000_1110_1001_1101_00;
/// ETSI EN 300 392-2 §9.4.4.3.2 22-bit Normal Training Sequence 2 (p1..p22) — stolen/control.
const NTS2_BITS: u32 = 0b0111_1010_0100_0011_0111_10;
const NTS_MASK: u32 = (1u32 << 22) - 1;

/// Exact TETRA TDMA slot length: 255 symbols = 510 bits = 14.1667 ms at 18 ksym/s.
const SYMS_PER_SLOT: u64 = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TetraSyncPdu {
    pub system_code: u8,
    pub colour_code: u8,
    /// 0-based TN from wire (0..=3), displayed as TS1..TS4 (`tn + 1`)
    pub tn: u8,
    pub frame_num: u8,
    pub multiframe_num: u8,
    pub sharing_mode: u8,
}

#[derive(Debug, Clone, Default)]
struct TetraSlotState {
    last_active_sym: u64,
    last_state: Option<String>,
    gssi: Option<String>,
    ssi: Option<String>,
    encrypted: bool,
}

#[derive(Debug, Clone)]
struct TetraPhaseBranch {
    prev_sym_iq: Complex32,
    freq_offset_rad: f32,
    soft_bits: VecDeque<f32>,
    hard_reg: u64,
}

impl TetraPhaseBranch {
    fn new() -> Self {
        Self {
            prev_sym_iq: Complex32::new(1.0, 0.0),
            freq_offset_rad: 0.0,
            soft_bits: VecDeque::with_capacity(300),
            hard_reg: 0,
        }
    }

    fn reset(&mut self) {
        self.prev_sym_iq = Complex32::new(1.0, 0.0);
        self.freq_offset_rad = 0.0;
        self.soft_bits.clear();
        self.hard_reg = 0;
    }
}

pub struct TetraDecoder {
    samples_per_half_sym: f32,
    half_sym_phase: f32,
    half_sym_parity: usize,
    prev_iq: Complex32,
    branches: [TetraPhaseBranch; 2],
    sym_idx: u64,

    // Constellation quality monitor (fallback carrier lock indicator)
    dqpsk_hits: u32,
    dqpsk_total: u32,
    last_fit_ratio: f32,
    carrier_lock_sym: u64,
    last_carrier_log_sym: u64,

    // BSCH / TDMA state
    last_sync_sym: u64,
    last_bsch_log_sym: u64,
    last_sb_sym: u64,
    last_ndb_sym: u64,
    slot_anchor_sym: Option<u64>,
    slot_anchor_tn: u8,
    colour_code: Option<u8>,
    system_code: Option<u8>,
    frame_num: Option<u8>,
    multiframe_num: Option<u8>,
    mcc: Option<u16>,
    mnc: Option<u16>,
    active_tn: Option<u8>, // 0..=3
    slots: [TetraSlotState; 4],
    dmo_mode: bool,
}

impl TetraDecoder {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            samples_per_half_sym: sample_rate / 36_000.0,
            half_sym_phase: 0.0,
            half_sym_parity: 0,
            prev_iq: Complex32::new(1.0, 0.0),
            branches: [TetraPhaseBranch::new(), TetraPhaseBranch::new()],
            sym_idx: 0,
            dqpsk_hits: 0,
            dqpsk_total: 0,
            last_fit_ratio: 0.0,
            carrier_lock_sym: 0,
            last_carrier_log_sym: 0,
            last_sync_sym: 0,
            last_bsch_log_sym: 0,
            last_sb_sym: 0,
            last_ndb_sym: 0,
            slot_anchor_sym: None,
            slot_anchor_tn: 0,
            colour_code: None,
            system_code: None,
            frame_num: None,
            multiframe_num: None,
            mcc: None,
            mnc: None,
            active_tn: None,
            slots: std::array::from_fn(|_| TetraSlotState::default()),
            dmo_mode: false,
        }
    }

    pub fn reset(&mut self) {
        self.half_sym_phase = 0.0;
        self.half_sym_parity = 0;
        self.prev_iq = Complex32::new(1.0, 0.0);
        for b in &mut self.branches {
            b.reset();
        }
        self.dqpsk_hits = 0;
        self.dqpsk_total = 0;
        self.last_fit_ratio = 0.0;
        self.carrier_lock_sym = 0;
        self.last_sync_sym = 0;
        self.last_sb_sym = 0;
        self.last_ndb_sym = 0;
        self.slot_anchor_sym = None;
        self.slot_anchor_tn = 0;
        self.colour_code = None;
        self.system_code = None;
        self.frame_num = None;
        self.multiframe_num = None;
        self.mcc = None;
        self.mnc = None;
        self.active_tn = None;
        for s in &mut self.slots {
            *s = TetraSlotState::default();
        }
        self.dmo_mode = false;
    }

    pub fn is_synced(&self) -> bool {
        (self.last_sync_sym > 0 && self.sym_idx.saturating_sub(self.last_sync_sym) < 36_000)
            || (self.carrier_lock_sym > 0 && self.sym_idx.saturating_sub(self.carrier_lock_sym) < 36_000)
    }

    /// Live telemetry snapshot (Colour Code 0..63, TS1..TS4 activity, MCC/MNC, GSSI/SSI, FN/MN).
    pub fn voice_meta(&self) -> VoiceMetaSnapshot {
        let frame_synced =
            self.last_sync_sym > 0 && self.sym_idx.saturating_sub(self.last_sync_sym) < 36_000;
        let carrier_synced =
            self.carrier_lock_sym > 0 && self.sym_idx.saturating_sub(self.carrier_lock_sym) < 36_000;
        let synced = frame_synced || carrier_synced;

        // 1.5 s activity hold at 18,000 sym/s = 27,000 symbols
        let active_window: u64 = 27_000;
        let mut slots_vec = Vec::with_capacity(4);
        let mut active_list = Vec::new();
        for idx in 0..4usize {
            let s = &self.slots[idx];
            let active = synced
                && s.last_active_sym > 0
                && self.sym_idx.saturating_sub(s.last_active_sym) < active_window;
            if active {
                active_list.push((idx + 1) as u8);
            }
            let audible = active && self.active_tn.map_or(false, |tn| tn as usize == idx);
            slots_vec.push(VoiceSlotInfo {
                slot: (idx + 1) as u8,
                label: format!("TS{}", idx + 1),
                active,
                audible,
                tg: if synced { s.gssi.clone() } else { None },
                src: if synced { s.ssi.clone() } else { None },
                state: if active { s.last_state.clone() } else { None },
                encrypted: active && s.encrypted,
            });
        }

        let active_slot = if synced {
            self.active_tn
                .map(|tn| tn + 1)
                .or_else(|| active_list.first().copied())
        } else {
            None
        };

        let slot_text = if !synced {
            None
        } else if active_list.len() > 1 {
            Some(
                active_list
                    .iter()
                    .map(|n| format!("TS{}", n))
                    .collect::<Vec<_>>()
                    .join("+"),
            )
        } else {
            active_slot.map(|s| format!("TS{}", s))
        };

        let cur_idx = active_slot.map(|s| (s - 1) as usize).unwrap_or(0);
        let cur_slot = &slots_vec[cur_idx];

        let network = match (self.mcc, self.mnc) {
            (Some(mcc), Some(mnc)) => Some(format!("MCC {} • MNC {}", mcc, mnc)),
            (Some(mcc), None) => Some(format!("MCC {}", mcc)),
            _ => None,
        };

        let call_mode = if !synced {
            None
        } else if let (Some(fn_num), Some(mn_num)) = (self.frame_num, self.multiframe_num) {
            let mode_tag = if self.dmo_mode { "DMO" } else { "TMO" };
            Some(format!("{} • FN:{} MN:{}", mode_tag, fn_num, mn_num))
        } else if self.dmo_mode {
            Some("DMO π/4-DQPSK".to_string())
        } else if frame_synced {
            Some("TMO TDMA".to_string())
        } else {
            Some(format!("π/4-DQPSK ({:.0}%)", self.last_fit_ratio * 100.0))
        };

        VoiceMetaSnapshot {
            mode: "tetra".to_string(),
            protocol: "TETRA".to_string(),
            synced,
            cc_label: "Color Code".to_string(),
            cc_value: if synced {
                self.colour_code.map(|c| format!("CC {}", c))
            } else {
                None
            },
            cc_num: if synced {
                self.colour_code.map(|c| c as u16)
            } else {
                None
            },
            active_slot,
            total_slots: 4,
            slot_text,
            talkgroup: cur_slot.tg.clone(),
            source_id: cur_slot.src.clone(),
            call_mode,
            network,
            encrypted: slots_vec.iter().any(|s| s.encrypted),
            slots: slots_vec,
        }
    }

    /// Feed complex 48 kSPS baseband IQ samples and emit decoded TETRA BSCH / carrier status messages.
    /// Runs two half-symbol-staggered π/4-DQPSK branches (0.0 and 0.5 sym phase) so blind TDMA bursts
    /// lock on symbol #1 regardless of arbitrary fractional symbol arrival timing!
    pub fn process(&mut self, iq: &[Complex32], s_meter_db: f32, out: &mut Vec<DigitalMessage>) {
        if iq.is_empty() {
            return;
        }
        let sphs = self.samples_per_half_sym;
        for &c in iq {
            let prev = self.prev_iq;
            self.prev_iq = c;
            self.half_sym_phase += 1.0;

            while self.half_sym_phase >= sphs {
                self.half_sym_phase -= sphs;
                let frac = (1.0 - self.half_sym_phase).clamp(0.0, 1.0);
                let cur_sym = prev * (1.0 - frac) + c * frac;

                let b_idx = self.half_sym_parity;
                self.half_sym_parity ^= 1;
                if b_idx == 0 {
                    self.sym_idx = self.sym_idx.wrapping_add(1);
                }

                let (llr_b1, llr_b0, nearest_err) = {
                    let br = &mut self.branches[b_idx];
                    let raw_diff = cur_sym * br.prev_sym_iq.conj();
                    br.prev_sym_iq = cur_sym;

                    let (sin_c, cos_c) = (-br.freq_offset_rad).sin_cos();
                    let diff = Complex32::new(
                        raw_diff.re * cos_c - raw_diff.im * sin_c,
                        raw_diff.re * sin_c + raw_diff.im * cos_c,
                    );

                    let mag = diff.norm().max(1e-6);
                    let angle = diff.im.atan2(diff.re);
                    let abs_ang = angle.abs();

                    let d1 = (abs_ang - FRAC_PI_4).abs();
                    let d2 = (abs_ang - 3.0 * FRAC_PI_4).abs();
                    let nearest = d1.min(d2);

                    let target_angle = if angle >= 0.0 {
                        if angle < PI * 0.5 {
                            FRAC_PI_4
                        } else {
                            3.0 * FRAC_PI_4
                        }
                    } else if angle > -PI * 0.5 {
                        -FRAC_PI_4
                    } else {
                        -3.0 * FRAC_PI_4
                    };
                    let phase_err = angle - target_angle;
                    br.freq_offset_rad =
                        (br.freq_offset_rad + 0.025 * phase_err).clamp(-0.65, 0.65);

                    let b1 = (-diff.im / mag).clamp(-1.0, 1.0);
                    let b0 = (-diff.re / mag).clamp(-1.0, 1.0);
                    (b1, b0, nearest)
                };

                self.push_bit(b_idx, llr_b1, out);
                self.push_bit(b_idx, llr_b0, out);

                if b_idx == 0 {
                    if nearest_err < 0.28 {
                        self.dqpsk_hits += 1;
                    }
                    self.dqpsk_total += 1;

                    if self.dqpsk_total >= 4500 {
                        let ratio = self.dqpsk_hits as f32 / self.dqpsk_total as f32;
                        self.last_fit_ratio = ratio;
                        self.dqpsk_hits = 0;
                        self.dqpsk_total = 0;
                        if ratio > 0.62 && s_meter_db > -65.0 {
                            self.carrier_lock_sym = self.sym_idx;
                            if (self.last_carrier_log_sym == 0
                                || self.sym_idx.saturating_sub(self.last_carrier_log_sym) > 36_000 * 2)
                                && (self.last_bsch_log_sym == 0
                                    || self.sym_idx.saturating_sub(self.last_bsch_log_sym) > 36_000 * 2)
                            {
                                self.last_carrier_log_sym = self.sym_idx;
                                let cc_txt = self
                                    .colour_code
                                    .map(|c| format!(" • CC:{}", c))
                                    .unwrap_or_default();
                                out.push(DigitalMessage::with_meta(
                                    "TETRA",
                                    Some(
                                        self.active_tn
                                            .map(|t| format!("TS{}{}", t + 1, cc_txt))
                                            .unwrap_or_else(|| "π/4-DQPSK".to_string()),
                                    ),
                                    None,
                                    format!(
                                        "TETRA 18 ksym/s nośna zsynchronizowana (konstelacja {:.0}%, {:.1} dBFS)",
                                        ratio * 100.0,
                                        s_meter_db
                                    ),
                                    Some(s_meter_db),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    fn push_bit(&mut self, b_idx: usize, llr: f32, out: &mut Vec<DigitalMessage>) {
        let hard = if llr >= 0.0 { 1u64 } else { 0u64 };
        let (hard_reg, sb_len) = {
            let br = &mut self.branches[b_idx];
            br.hard_reg = (br.hard_reg << 1) | hard;
            br.soft_bits.push_back(llr);
            if br.soft_bits.len() > 260 {
                br.soft_bits.pop_front();
            }
            (br.hard_reg, br.soft_bits.len())
        };

        // 1. Check 38-bit Synchronization Burst (SB) training sequence (y1..y38)
        if sb_len >= 158
            && (self.last_sb_sym == 0 || self.sym_idx.saturating_sub(self.last_sb_sym) >= 200)
        {
            let dist = ((hard_reg ^ SB_SYNC_BITS) & SB_SYNC_MASK).count_ones();
            if dist <= 3 {
                // Immediately preceding 120 bits are BSCH Block 1 (BN 95..214 before BN 215..252)
                let start = sb_len - 158;
                let mut bsch_soft = [0.0f32; 120];
                let br = &self.branches[b_idx];
                for i in 0..120 {
                    bsch_soft[i] = br.soft_bits[start + i];
                }
                if let Some(pdu) = decode_bsch_block1(&bsch_soft) {
                    self.last_sb_sym = self.sym_idx.max(1);
                    self.last_sync_sym = self.sym_idx.max(1);
                    let tn = (pdu.tn & 0x03) as usize;
                    self.slot_anchor_sym = Some(self.sym_idx.max(1));
                    self.slot_anchor_tn = pdu.tn & 0x03;
                    self.colour_code = Some(pdu.colour_code);
                    self.system_code = Some(pdu.system_code);
                    self.frame_num = Some(pdu.frame_num);
                    self.multiframe_num = Some(pdu.multiframe_num);
                    self.active_tn = Some(pdu.tn & 0x03);
                    self.slots[tn].last_active_sym = self.sym_idx.max(1);
                    self.slots[tn].last_state = Some("BSCH Sync".to_string());

                    if self.last_bsch_log_sym == 0
                        || self.sym_idx.saturating_sub(self.last_bsch_log_sym) > 36_000
                    {
                        self.last_bsch_log_sym = self.sym_idx.max(1);
                        out.push(DigitalMessage::with_meta(
                            "TETRA",
                            Some(format!("TS{} CC:{}", tn + 1, pdu.colour_code)),
                            None,
                            format!(
                                "BSCH SYNC • Color Code: {} • Slot: TS{} • FN:{} • MN:{} • SysCode:{}",
                                pdu.colour_code,
                                tn + 1,
                                pdu.frame_num,
                                pdu.multiframe_num,
                                pdu.system_code
                            ),
                            None,
                        ));
                    }
                    return;
                }
            }
        }

        // 2. Check 22-bit Normal Training Sequences (NTS1 / NTS2) for live 4-slot TDMA tracking
        if (self.last_ndb_sym == 0 || self.sym_idx.saturating_sub(self.last_ndb_sym) >= 220)
            && (self.last_sb_sym == 0 || self.sym_idx.saturating_sub(self.last_sb_sym) >= 180)
        {
            let tail22 = (hard_reg as u32) & NTS_MASK;
            let d1 = (tail22 ^ NTS1_BITS).count_ones();
            let d2 = (tail22 ^ NTS2_BITS).count_ones();
            if d1 <= 1 || d2 <= 1 {
                let have_carrier = self.slot_anchor_sym.is_some()
                    || (self.carrier_lock_sym > 0
                        && self.sym_idx.saturating_sub(self.carrier_lock_sym) < 36_000);
                if have_carrier {
                    let cur_s = self.sym_idx.max(1);
                    self.last_ndb_sym = cur_s;
                    self.last_sync_sym = cur_s;
                    let tn = if let Some(anchor) = self.slot_anchor_sym {
                        let delta_syms = cur_s.saturating_sub(anchor);
                        let slot_steps = (delta_syms + SYMS_PER_SLOT / 2) / SYMS_PER_SLOT;
                        ((self.slot_anchor_tn as u64 + slot_steps) & 3) as usize
                    } else {
                        self.slot_anchor_sym = Some(cur_s);
                        self.slot_anchor_tn = 0;
                        0
                    };
                    self.slots[tn].last_active_sym = cur_s;
                    self.slots[tn].last_state = Some(if d1 <= d2 {
                        "Traffic (NTS1)".to_string()
                    } else {
                        "Control (NTS2)".to_string()
                    });
                    if self.active_tn.is_none() || self.slots[tn].last_active_sym == cur_s {
                        self.active_tn = Some(tn as u8);
                    }
                }
            }
        }
    }

    /// Parse metadata lines emitted by external `tetra-rx` (osmo-tetra / tetra-kit) into live state.
    pub fn ingest_external_line(&mut self, line: &str) {
        let lower = line.to_ascii_lowercase();
        let mut updated = false;

        if lower.contains("dmo") {
            self.dmo_mode = true;
        }
        if let Some(cc) = extract_u32_after_any(&lower, &["colour_code=", "colour code:", "cc=", "cc:"]) {
            if cc <= 63 {
                self.colour_code = Some(cc as u8);
                updated = true;
            }
        }
        if let Some(tn_raw) = extract_u32_after_any(&lower, &["tn=", "tn:", "timeslot=", "timeslot:", "ts=", "ts:"]) {
            let tn0 = if tn_raw >= 1 && tn_raw <= 4 {
                (tn_raw - 1) as u8
            } else if tn_raw == 0 {
                0
            } else {
                255
            };
            if tn0 < 4 {
                self.active_tn = Some(tn0);
                self.slots[tn0 as usize].last_active_sym = self.sym_idx.max(1);
                if self.slots[tn0 as usize].last_state.is_none() {
                    self.slots[tn0 as usize].last_state = Some("tetra-rx".to_string());
                }
                updated = true;
            }
        }
        if let Some(fn_v) = extract_u32_after_any(&lower, &["fn=", "fn:"]) {
            if fn_v <= 18 {
                self.frame_num = Some(fn_v as u8);
                updated = true;
            }
        }
        if let Some(mn_v) = extract_u32_after_any(&lower, &["mn=", "mn:"]) {
            if mn_v <= 60 {
                self.multiframe_num = Some(mn_v as u8);
                updated = true;
            }
        }
        if let Some(mcc) = extract_u32_after_any(&lower, &["mcc=", "mcc:"]) {
            if mcc <= 1023 {
                self.mcc = Some(mcc as u16);
                updated = true;
            }
        }
        if let Some(mnc) = extract_u32_after_any(&lower, &["mnc=", "mnc:"]) {
            if mnc <= 16383 {
                self.mnc = Some(mnc as u16);
                updated = true;
            }
        }
        let tn_idx = self.active_tn.unwrap_or(0) as usize;
        if let Some(gssi) = extract_u32_after_any(&lower, &["gssi=", "gssi:", "tg="]) {
            self.slots[tn_idx].gssi = Some(format!("GSSI {}", gssi));
            updated = true;
        }
        if let Some(ssi) = extract_u32_after_any(&lower, &["ssi=", "ssi:"]) {
            self.slots[tn_idx].ssi = Some(ssi.to_string());
            updated = true;
        }
        if lower.contains("encrypted") || lower.contains("tea1") || lower.contains("tea2") || lower.contains("tea3") {
            self.slots[tn_idx].encrypted = true;
            updated = true;
        }
        if updated {
            self.sym_idx = self.sym_idx.max(1);
            self.last_sync_sym = self.sym_idx;
            self.slots[tn_idx].last_active_sym = self.sym_idx;
        }
    }
}

fn extract_u32_after_any(s: &str, keys: &[&str]) -> Option<u32> {
    let bytes = s.as_bytes();
    for &key in keys {
        let mut search_from = 0usize;
        while let Some(rel) = s[search_from..].find(key) {
            let pos = search_from + rel;
            search_from = pos + key.len();
            // Enforce token boundary before key so "cc=" does NOT match inside "mcc=" and "ssi=" does NOT match inside "gssi="!
            if pos > 0 && bytes[pos - 1].is_ascii_alphanumeric() {
                continue;
            }
            let rest = s[pos + key.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                if let Ok(v) = digits.parse::<u32>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Generate ETSI EN 300 392-2 §8.2.5.1 TETRA scrambling sequence for `e = 0` (BSCH Block 1).
/// 32-bit LFSR with polynomial `1 + x + x^2 + x^4 + x^5 + x^7 + x^8 + x^10 + x^11 + x^12 + x^16 + x^22 + x^23 + x^26 + x^32`
/// initialized with `c(1..30) = 0, c(31) = 1, c(32) = 1`.
pub fn tetra_bsch_scrambling_seq(len: usize) -> Vec<u8> {
    // State `reg` holds c(1) at bit 31 down to c(32) at bit 0.
    // Initial: c(31)=1 (bit 1), c(32)=1 (bit 0) -> 0x0000_0003.
    const TAPS_MASK: u32 = (1 << (32 - 1))
        | (1 << (32 - 2))
        | (1 << (32 - 4))
        | (1 << (32 - 5))
        | (1 << (32 - 7))
        | (1 << (32 - 8))
        | (1 << (32 - 10))
        | (1 << (32 - 11))
        | (1 << (32 - 12))
        | (1 << (32 - 16))
        | (1 << (32 - 22))
        | (1 << (32 - 23))
        | (1 << (32 - 26))
        | (1 << (32 - 32));
    let mut reg: u32 = 0x0000_0003;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        let bit = (reg & TAPS_MASK).count_ones() & 1;
        out.push(bit as u8);
        reg = (reg >> 1) | ((bit as u32) << 31);
    }
    out
}

/// ETSI EN 300 392-2 §8.2.3.2 CRC-16-CCITT over bit slice (`poly=0x1021, init=0xFFFF, final xor=0xFFFF`).
fn tetra_crc16(bits: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in bits {
        let msb = ((crc >> 15) & 1) as u8;
        crc <<= 1;
        if (msb ^ (b & 1)) != 0 {
            crc ^= 0x1021;
        }
    }
    crc ^ 0xFFFF
}

/// Decode TETRA BSCH Block 1 (120 soft channel bits; positive = bit 1, negative = bit 0).
/// Chain: zero-seed descramble -> (120, 11) de-interleave -> 16-state RCPC Rate 2/3 soft Viterbi -> CRC-16.
pub fn decode_bsch_block1(rx_soft: &[f32; 120]) -> Option<TetraSyncPdu> {
    // 1. Descramble (flip LLR sign where scrambling bit == 1)
    let scr = tetra_bsch_scrambling_seq(120);
    let mut descr = [0.0f32; 120];
    for i in 0..120 {
        descr[i] = if scr[i] != 0 { -rx_soft[i] } else { rx_soft[i] };
    }

    // 2. De-interleave (ETSI EN 300 392-2 §8.2.4.1: K=120, a=11; B(i) = A(1 + (11*i mod 120)) for i=1..120)
    let mut deint = [0.0f32; 120];
    for i in 1..=120usize {
        let k0 = (11 * i) % 120;
        deint[k0] = descr[i - 1];
    }

    // 3. Soft-decision 16-state Viterbi for TETRA RCPC Rate 2/3 over 80 input bits (60 info + 16 CRC + 4 tail zeros)
    // Mother polynomials (K=5): G1 = 1 + D + D^4 (0x13), G2 = 1 + D^2 + D^3 + D^4 (0x1D).
    // Puncture P_2_3 = {1, 2, 5} out of 8 mother bits per 2 input bits:
    //   even input bit (t = 2n): emits (G1, G2) -> 2 coded bits
    //   odd  input bit (t = 2n+1): emits (G1)   -> 1 coded bit
    const NEG_INF: f32 = -1.0e18;
    let mut metrics = [NEG_INF; 16];
    metrics[0] = 0.0;
    let mut prev_state = [[0u8; 16]; 80];
    let mut prev_bit = [[0u8; 16]; 80];

    let mut pos = 0usize;
    for t in 0..80usize {
        let mut next = [NEG_INF; 16];
        let is_even = (t & 1) == 0;
        let y0 = deint[pos];
        let y1 = if is_even { deint[pos + 1] } else { 0.0 };
        pos += if is_even { 2 } else { 1 };

        // Last 4 bits (t = 76..80) are known tail zeros forcing encoder back to state 0
        let max_in = if t >= 76 { 1u8 } else { 2u8 };

        for st in 0..16usize {
            let m = metrics[st];
            if m <= NEG_INF * 0.5 {
                continue;
            }
            for inp in 0..max_in {
                let sr = ((st << 1) | (inp as usize)) as u32;
                let g1 = (sr & 0b10011).count_ones() & 1; // 1 + D + D^4 (D^0=bit0, D^1=bit1, D^4=bit4)
                let g2 = (sr & 0b11101).count_ones() & 1; // 1 + D^2 + D^3 + D^4
                let mut bm = if g1 != 0 { y0 } else { -y0 };
                if is_even {
                    bm += if g2 != 0 { y1 } else { -y1 };
                }
                let cand = m + bm;
                let nst = (sr as usize) & 0x0F;
                if cand > next[nst] {
                    next[nst] = cand;
                    prev_state[t][nst] = st as u8;
                    prev_bit[t][nst] = inp;
                }
            }
        }
        metrics = next;
    }

    // Traceback from zero tail state
    let mut bits = [0u8; 80];
    let mut st = 0usize;
    for t in (0..80).rev() {
        bits[t] = prev_bit[t][st];
        st = prev_state[t][st] as usize;
    }

    // 4. Verify 16-bit CRC-16-CCITT over first 60 bits
    let calc_crc = tetra_crc16(&bits[0..60]);
    let mut rx_crc = 0u16;
    for i in 0..16 {
        rx_crc = (rx_crc << 1) | (bits[60 + i] as u16);
    }
    if calc_crc != rx_crc {
        return None;
    }

    // 5. Unpack ETSI EN 300 392-2 Table 21.48 MAC-SYNC PDU (60 bits)
    let read_u8 = |start: usize, len: usize| -> u8 {
        let mut v = 0u8;
        for i in 0..len {
            v = (v << 1) | (bits[start + i] & 1);
        }
        v
    };

    let system_code = read_u8(0, 4);
    let colour_code = read_u8(4, 6);
    let tn = read_u8(10, 2);
    let frame_num = read_u8(12, 5);
    let multiframe_num = read_u8(17, 6);
    let sharing_mode = read_u8(23, 2);

    // Sanity bounds per ETSI EN 300 392-2 (FN: 1..=18, MN: 1..=60)
    if frame_num == 0 || frame_num > 18 || multiframe_num == 0 || multiframe_num > 60 {
        return None;
    }

    Some(TetraSyncPdu {
        system_code,
        colour_code,
        tn,
        frame_num,
        multiframe_num,
        sharing_mode,
    })
}

/// Encode a TETRA MAC-SYNC PDU into 120 scrambled channel bits (for self-tests & verification).
#[cfg(test)]
fn encode_bsch_block1(pdu: &TetraSyncPdu) -> [u8; 120] {
    let mut bits = [0u8; 80];
    let mut write_bits = |start: usize, len: usize, val: u8| {
        for i in 0..len {
            bits[start + i] = (val >> (len - 1 - i)) & 1;
        }
    };
    write_bits(0, 4, pdu.system_code);
    write_bits(4, 6, pdu.colour_code);
    write_bits(10, 2, pdu.tn);
    write_bits(12, 5, pdu.frame_num);
    write_bits(17, 6, pdu.multiframe_num);
    write_bits(23, 2, pdu.sharing_mode);

    let crc = tetra_crc16(&bits[0..60]);
    for i in 0..16 {
        bits[60 + i] = ((crc >> (15 - i)) & 1) as u8;
    }
    // Tail bits 76..80 remain 0

    // RCPC Rate 2/3 encode
    let mut coded = [0u8; 120];
    let mut st = 0u32;
    let mut pos = 0usize;
    for t in 0..80 {
        let sr = (st << 1) | (bits[t] as u32);
        let g1 = ((sr & 0b10011).count_ones() & 1) as u8;
        let g2 = ((sr & 0b11101).count_ones() & 1) as u8;
        coded[pos] = g1;
        pos += 1;
        if (t & 1) == 0 {
            coded[pos] = g2;
            pos += 1;
        }
        st = sr & 0x0F;
    }

    // Interleave (K=120, a=11)
    let mut inter = [0u8; 120];
    for i in 1..=120usize {
        let k0 = (11 * i) % 120;
        inter[i - 1] = coded[k0];
    }

    // Scramble with zero-seed BSCH sequence
    let scr = tetra_bsch_scrambling_seq(120);
    let mut out = [0u8; 120];
    for i in 0..120 {
        out[i] = inter[i] ^ scr[i];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dibit_to_phase_delta(b1: u8, b0: u8) -> f32 {
        match (b1 & 1, b0 & 1) {
            (0, 0) => FRAC_PI_4,
            (0, 1) => 3.0 * FRAC_PI_4,
            (1, 0) => -FRAC_PI_4,
            _ => -3.0 * FRAC_PI_4,
        }
    }

    #[test]
    fn test_tetra_bsch_sync_pdu_end_to_end_color_code_and_timeslots() {
        let expected = TetraSyncPdu {
            system_code: 2,
            colour_code: 37,
            tn: 0, // TS1
            frame_num: 18,
            multiframe_num: 42,
            sharing_mode: 0,
        };
        let bsch_bits = encode_bsch_block1(&expected);

        // Build synthetic 18 ksym/s π/4-DQPSK baseband stream containing:
        //   - Preamble (40 symbols)
        //   - SB burst: 120 BSCH bits + 38 SB sync bits + trailing padding to 510 bits (255 syms)
        //   - Next slot (TS2): NDB with 22-bit NTS1 centered at 255 symbols after SB sync!
        let mut tx_bits = Vec::new();
        for _ in 0..80 {
            tx_bits.push(0u8);
        }
        tx_bits.extend_from_slice(&bsch_bits);
        for i in (0..38).rev() {
            tx_bits.push(((SB_SYNC_BITS >> i) & 1) as u8);
        }
        // Space exact 510 bits (255 symbols) from end of SB_SYNC to end of NTS1 in TS2
        for _ in 0..(510 - 22) {
            tx_bits.push(0u8);
        }
        for i in (0..22).rev() {
            tx_bits.push(((NTS1_BITS >> i) & 1) as u8);
        }
        for _ in 0..120 {
            tx_bits.push(0u8);
        }

        // Modulate to 48 kSPS π/4-DQPSK complex IQ with slight frequency offset (+120 Hz)
        let sr = 48_000.0f32;
        let sps = sr / 18_000.0;
        let n_syms = tx_bits.len() / 2;
        let mut sym_phases = Vec::with_capacity(n_syms + 1);
        let mut ph = 0.0f32;
        sym_phases.push(ph);
        for s in 0..n_syms {
            ph += dibit_to_phase_delta(tx_bits[s * 2], tx_bits[s * 2 + 1]);
            sym_phases.push(ph);
        }

        let total_samples = ((n_syms as f32) * sps).ceil() as usize;
        let mut iq = Vec::with_capacity(total_samples);
        let df_rad_per_samp = 2.0 * PI * 120.0 / sr;
        for n in 0..total_samples {
            let sym_f = (n as f32) / sps;
            let idx = (sym_f.floor() as usize).min(n_syms - 1);
            let frac = sym_f - idx as f32;
            // Smooth phase ramp between symbols + 120 Hz carrier offset
            let dph = sym_phases[idx + 1] - sym_phases[idx];
            let p = sym_phases[idx] + dph * frac + df_rad_per_samp * (n as f32);
            iq.push(Complex32::new(p.cos(), p.sin()));
        }

        let mut dec = TetraDecoder::new(sr);
        let mut msgs = Vec::new();
        for chunk in iq.chunks(1024) {
            dec.process(chunk, -30.0, &mut msgs);
        }

        let meta = dec.voice_meta();
        assert!(meta.synced, "TETRA decoder failed to sync on SB burst!");
        assert_eq!(meta.cc_value.as_deref(), Some("CC 37"));
        assert_eq!(meta.cc_num, Some(37));
        assert!(meta.slots[0].active, "TS1 (BSCH) must be active");
        assert!(meta.slots[1].active, "TS2 (NTS1) must be active");
        assert!(
            meta.call_mode.as_deref().unwrap_or("").contains("FN:18 MN:42"),
            "Expected FN:18 MN:42 in call_mode, got {:?}",
            meta.call_mode
        );
    }

    #[test]
    fn test_tetra_external_line_parser() {
        let mut dec = TetraDecoder::new(48_000.0);
        dec.ingest_external_line("TETRA MAC-SYNC MCC=260 MNC=1024 CC=19 TN=3 FN=12 MN=45 GSSI=5010 SSI=123456");
        let meta = dec.voice_meta();
        assert!(meta.synced);
        assert_eq!(meta.cc_value.as_deref(), Some("CC 19"));
        assert_eq!(meta.active_slot, Some(3));
        assert_eq!(meta.network.as_deref(), Some("MCC 260 • MNC 1024"));
        assert_eq!(meta.talkgroup.as_deref(), Some("GSSI 5010"));
        assert_eq!(meta.source_id.as_deref(), Some("123456"));
    }
}
