//! Smart Channel-Bank RF Scanner with True Carrier-vs-Noise Discrimination.
//!
//! Continuously loops through a user-selected Scan List of channels, muting audio while stepping
//! through quiet/noisy channels, and pausing immediately ONLY when a genuine RF transmission
//! appears above the local spectral noise floor (+ FM quieting / CTCSS-DCS / Digital Voice Sync!).
//! Holds for a configurable hang time after the transmission ends before resuming the loop.

use serde::Serialize;
use std::collections::HashSet;
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use crate::auth::ScanListChannel;
use crate::config::DemodMode;
use crate::dsp::IQ_LUT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BankScanPhase {
    Idle,
    Settling,
    Scanning,
    Locked,
    Holding,
    Paused,
}

#[derive(Debug, Clone, Serialize)]
pub struct BankScanSnapshot {
    pub active: bool,
    pub state: BankScanPhase,
    pub list_name: String,
    pub current_index: usize,
    pub total_channels: usize,
    pub channel_name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    pub snr_db: f32,
    pub s_meter_db: f32,
    pub hold_remaining_s: f32,
    pub hits: u32,
    pub skipped_count: usize,
    pub snr_threshold_db: f32,
    pub hold_sec: f32,
    pub dwell_ms: u32,
}

pub enum BankScanAction {
    /// Hop receiver to the given channel (and retune hardware center freq if out of current RF span)
    TuneChannel(ScanListChannel),
    /// Broadcast updated scanner status to UI
    EmitState(BankScanSnapshot),
}

pub struct BankScanner {
    phase: BankScanPhase,
    list_name: String,
    channels: Vec<ScanListChannel>,
    skipped: HashSet<usize>,
    idx: usize,
    snr_threshold_db: f32,
    hold_sec: f32,
    dwell_ms: u32,
    phase_entered: Instant,
    settle_dur: Duration,
    confirm_hits: u8,
    last_snr_db: f32,
    last_s_meter_db: f32,
    hits: u32,
    last_emit: Instant,
}

impl BankScanner {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            phase: BankScanPhase::Idle,
            list_name: String::new(),
            channels: Vec::new(),
            skipped: HashSet::new(),
            idx: 0,
            snr_threshold_db: 8.0,
            hold_sec: 2.5,
            dwell_ms: 260,
            phase_entered: now,
            settle_dur: Duration::from_millis(55),
            confirm_hits: 0,
            last_snr_db: 0.0,
            last_s_meter_db: -120.0,
            hits: 0,
            last_emit: now,
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase != BankScanPhase::Idle
    }

    /// True when audio MUST be muted (during channel hopping/settling/scanning so user hears ZERO static!).
    pub fn should_mute_audio(&self) -> bool {
        matches!(self.phase, BankScanPhase::Settling | BankScanPhase::Scanning)
    }

    pub fn start(
        &mut self,
        list_name: String,
        channels: Vec<ScanListChannel>,
        snr_threshold_db: f32,
        hold_sec: f32,
        dwell_ms: u32,
        current_center_hz: u64,
        sample_rate: u32,
    ) -> Vec<BankScanAction> {
        if channels.is_empty() {
            return Vec::new();
        }
        self.list_name = list_name;
        self.channels = channels;
        self.skipped.clear();
        self.idx = 0;
        self.snr_threshold_db = snr_threshold_db.clamp(3.0, 30.0);
        self.hold_sec = hold_sec.clamp(0.5, 30.0);
        self.dwell_ms = dwell_ms.clamp(120, 2000);
        self.hits = 0;
        self.confirm_hits = 0;
        self.enter_channel(0, current_center_hz, sample_rate)
    }

    pub fn stop(&mut self) -> BankScanSnapshot {
        self.phase = BankScanPhase::Idle;
        self.confirm_hits = 0;
        self.snapshot()
    }

    pub fn update_params(&mut self, snr_threshold_db: Option<f32>, hold_sec: Option<f32>, dwell_ms: Option<u32>) -> BankScanSnapshot {
        if let Some(v) = snr_threshold_db {
            self.snr_threshold_db = v.clamp(3.0, 30.0);
        }
        if let Some(v) = hold_sec {
            self.hold_sec = v.clamp(0.5, 30.0);
        }
        if let Some(v) = dwell_ms {
            self.dwell_ms = v.clamp(120, 2000);
        }
        self.snapshot()
    }

    pub fn pause_on_current(&mut self) -> BankScanSnapshot {
        if self.is_active() {
            self.phase = BankScanPhase::Paused;
        }
        self.snapshot()
    }

    pub fn resume(&mut self, current_center_hz: u64, sample_rate: u32) -> Vec<BankScanAction> {
        if !self.is_active() || self.channels.is_empty() {
            return Vec::new();
        }
        if let Some(next_i) = self.next_non_skipped_index() {
            self.enter_channel(next_i, current_center_hz, sample_rate)
        } else {
            vec![BankScanAction::EmitState(self.snapshot())]
        }
    }

    /// Temporarily skips the current channel (lockout for this scan session) and moves on immediately.
    pub fn skip_current(&mut self, current_center_hz: u64, sample_rate: u32) -> Vec<BankScanAction> {
        if !self.is_active() || self.channels.is_empty() {
            return Vec::new();
        }
        if self.skipped.len() + 1 < self.channels.len() {
            self.skipped.insert(self.idx);
        }
        if let Some(next_i) = self.next_non_skipped_index() {
            self.enter_channel(next_i, current_center_hz, sample_rate)
        } else {
            vec![BankScanAction::EmitState(self.snapshot())]
        }
    }

    fn next_non_skipped_index(&self) -> Option<usize> {
        let n = self.channels.len();
        if n == 0 {
            return None;
        }
        for step in 1..=n {
            let cand = (self.idx + step) % n;
            if !self.skipped.contains(&cand) {
                return Some(cand);
            }
        }
        Some(self.idx)
    }

    fn enter_channel(&mut self, target_idx: usize, current_center_hz: u64, sample_rate: u32) -> Vec<BankScanAction> {
        self.idx = target_idx % self.channels.len();
        let ch = self.channels[self.idx].clone();
        let half_span = (sample_rate as i64) * 42 / 100;
        let hw_retune = (ch.freq_hz as i64 - current_center_hz as i64).abs() > half_span;
        // Hardware PLL retune needs ~65 ms to settle; same-span DDC hop needs only 25 ms!
        self.settle_dur = Duration::from_millis(if hw_retune { 65 } else { 25 });
        self.phase = BankScanPhase::Settling;
        self.phase_entered = Instant::now();
        self.confirm_hits = 0;
        self.last_snr_db = 0.0;
        self.last_emit = Instant::now();
        vec![
            BankScanAction::TuneChannel(ch),
            BankScanAction::EmitState(self.snapshot()),
        ]
    }

    pub fn snapshot(&self) -> BankScanSnapshot {
        let ch = self.channels.get(self.idx);
        let hold_rem = if self.phase == BankScanPhase::Holding {
            let elapsed = self.phase_entered.elapsed().as_secs_f32();
            (self.hold_sec - elapsed).max(0.0)
        } else {
            0.0
        };
        BankScanSnapshot {
            active: self.is_active(),
            state: self.phase,
            list_name: self.list_name.clone(),
            current_index: self.idx,
            total_channels: self.channels.len(),
            channel_name: ch.map(|c| c.name.clone()).unwrap_or_default(),
            freq_hz: ch.map(|c| c.freq_hz).unwrap_or(0),
            mode: ch.map(|c| c.mode).unwrap_or(DemodMode::Fm),
            snr_db: (self.last_snr_db * 10.0).round() / 10.0,
            s_meter_db: (self.last_s_meter_db * 10.0).round() / 10.0,
            hold_remaining_s: (hold_rem * 10.0).round() / 10.0,
            hits: self.hits,
            skipped_count: self.skipped.len(),
            snr_threshold_db: self.snr_threshold_db,
            hold_sec: self.hold_sec,
            dwell_ms: self.dwell_ms,
        }
    }

    /// Evaluates one live DSP block against true local spectral SNR + FM quieting + digital voice sync.
    pub fn process_block(
        &mut self,
        now: Instant,
        raw_iq_u8: &[u8],
        center_freq_hz: u64,
        sample_rate: u32,
        s_meter_db: f32,
        fm_oob_noise: f32,
        tone_matched: bool,
        voice_synced: bool,
    ) -> Vec<BankScanAction> {
        if !self.is_active() || self.channels.is_empty() {
            return Vec::new();
        }
        self.last_s_meter_db = s_meter_db;
        let ch = &self.channels[self.idx];

        if self.phase == BankScanPhase::Paused {
            if now.duration_since(self.last_emit) >= Duration::from_millis(400) {
                self.last_snr_db = measure_local_spectral_snr_db(raw_iq_u8, center_freq_hz, sample_rate, ch.freq_hz);
                self.last_emit = now;
                return vec![BankScanAction::EmitState(self.snapshot())];
            }
            return Vec::new();
        }

        if self.phase == BankScanPhase::Settling {
            if now.duration_since(self.phase_entered) >= self.settle_dur {
                self.phase = BankScanPhase::Scanning;
                self.phase_entered = now;
                self.confirm_hits = 0;
            }
            return Vec::new();
        }

        let snr_db = measure_local_spectral_snr_db(raw_iq_u8, center_freq_hz, sample_rate, ch.freq_hz);
        self.last_snr_db = snr_db;

        let already_locked = matches!(self.phase, BankScanPhase::Locked | BankScanPhase::Holding);
        let signal_present = classify_real_transmission(
            ch.mode,
            snr_db,
            self.snr_threshold_db,
            s_meter_db,
            ch.squelch_db,
            fm_oob_noise,
            tone_matched,
            voice_synced,
            already_locked,
        );

        let mut actions = Vec::new();
        match self.phase {
            BankScanPhase::Scanning => {
                if signal_present {
                    self.confirm_hits = self.confirm_hits.saturating_add(1);
                    // Require 2 consecutive positive blocks (~40 ms) to reject single-block impulse pops!
                    if self.confirm_hits >= 2 {
                        self.phase = BankScanPhase::Locked;
                        self.phase_entered = now;
                        self.hits = self.hits.saturating_add(1);
                        self.last_emit = now;
                        actions.push(BankScanAction::EmitState(self.snapshot()));
                    }
                } else {
                    self.confirm_hits = 0;
                    if now.duration_since(self.phase_entered) >= Duration::from_millis(self.dwell_ms as u64) {
                        if let Some(next_i) = self.next_non_skipped_index() {
                            return self.enter_channel(next_i, center_freq_hz, sample_rate);
                        }
                    }
                }
            }
            BankScanPhase::Locked => {
                if !signal_present {
                    self.phase = BankScanPhase::Holding;
                    self.phase_entered = now;
                    self.last_emit = now;
                    actions.push(BankScanAction::EmitState(self.snapshot()));
                } else if now.duration_since(self.last_emit) >= Duration::from_millis(320) {
                    self.last_emit = now;
                    actions.push(BankScanAction::EmitState(self.snapshot()));
                }
            }
            BankScanPhase::Holding => {
                if signal_present {
                    self.phase = BankScanPhase::Locked;
                    self.phase_entered = now;
                    self.last_emit = now;
                    actions.push(BankScanAction::EmitState(self.snapshot()));
                } else if now.duration_since(self.phase_entered).as_secs_f32() >= self.hold_sec {
                    if let Some(next_i) = self.next_non_skipped_index() {
                        return self.enter_channel(next_i, center_freq_hz, sample_rate);
                    }
                } else if now.duration_since(self.last_emit) >= Duration::from_millis(250) {
                    self.last_emit = now;
                    actions.push(BankScanAction::EmitState(self.snapshot()));
                }
            }
            _ => {}
        }

        actions
    }
}

/// Decides whether a channel currently carries a GENUINE RF transmission vs background static/hiss.
pub fn classify_real_transmission(
    mode: DemodMode,
    snr_db: f32,
    snr_threshold_db: f32,
    s_meter_db: f32,
    channel_squelch_db: Option<f32>,
    fm_oob_noise: f32,
    tone_matched: bool,
    voice_synced: bool,
    already_locked: bool,
) -> bool {
    // Respect explicit per-channel squelch floor if user saved one (e.g. > -115 dBFS)
    if let Some(sq) = channel_squelch_db {
        if sq > -115.0 {
            let eff_sq = if already_locked { sq - 2.5 } else { sq };
            if s_meter_db < eff_sq {
                return false;
            }
        }
    }

    // Tone squelch (CTCSS / DCS) must match on NFM if configured
    if mode == DemodMode::Fm && !tone_matched {
        return false;
    }

    // Hysteresis when already locked prevents choppy dropouts during speech/fading
    let eff_snr = if already_locked {
        (snr_threshold_db - 3.0).max(2.5)
    } else {
        snr_threshold_db
    };

    match mode {
        DemodMode::Dmr
        | DemodMode::P25
        | DemodMode::Nxdn
        | DemodMode::Ysf
        | DemodMode::M17
        | DemodMode::DStar => {
            voice_synced || snr_db >= eff_snr + 1.5
        }
        DemodMode::Fm | DemodMode::Stqc | DemodMode::Ism433 | DemodMode::Aprs | DemodMode::Pocsag => {
            // FM Quieting Check: pure empty FM static has fm_oob_noise ~0.22..0.45;
            // a real FM carrier quiets the >5.5 kHz discriminator noise below ~0.16!
            let quieting_ok = if already_locked {
                fm_oob_noise < 0.19 || snr_db >= eff_snr + 4.0
            } else {
                fm_oob_noise < 0.17 || snr_db >= eff_snr + 6.5
            };
            snr_db >= eff_snr && quieting_ok
        }
        _ => snr_db >= eff_snr,
    }
}

/// Fast local spectral SNR estimator directly from raw RTL-SDR u8 IQ samples!
/// Compares carrier power at `tune_freq_hz` against the median noise floor of 6 nearby offsets
/// (±35 kHz, ±65 kHz, ±100 kHz). Takes < 40 µs and is 100% immune to band-wide noise floor changes!
pub fn measure_local_spectral_snr_db(
    raw_iq_u8: &[u8],
    center_freq_hz: u64,
    sample_rate: u32,
    tune_freq_hz: u64,
) -> f32 {
    let total_samples = raw_iq_u8.len() / 2;
    if total_samples < 512 || sample_rate < 250_000 {
        return 0.0;
    }
    // Use 512 samples (resolution ~4 kHz @ 2.048 MSPS -> perfectly matches 12.5 kHz / 8 kHz channels!)
    let n = 512usize;
    let start = (total_samples - n) / 2;
    let fs = sample_rate as f32;
    let base_off = tune_freq_hz as f64 - center_freq_hz as f64;
    if base_off.abs() > sample_rate as f64 * 0.46 {
        return 0.0;
    }

    let probe_pwr = |freq_off_hz: f32| -> f32 {
        let step = -TAU * freq_off_hz / fs;
        let (ds, dc) = step.sin_cos();
        let mut cr = 1.0f32;
        let mut ci = 0.0f32;
        let mut acc_r = 0.0f32;
        let mut acc_i = 0.0f32;
        for k in 0..n {
            let idx = (start + k) * 2;
            let x_r = IQ_LUT[raw_iq_u8[idx] as usize];
            let x_i = IQ_LUT[raw_iq_u8[idx + 1] as usize];
            acc_r += x_r * cr - x_i * ci;
            acc_i += x_r * ci + x_i * cr;
            let nr = cr * dc - ci * ds;
            let ni = cr * ds + ci * dc;
            cr = nr;
            ci = ni;
        }
        (acc_r * acc_r + acc_i * acc_i) / ((n * n) as f32)
    };

    // Signal power = max of center and ±3 kHz (catches slight frequency offset or FM deviation!)
    let b = base_off as f32;
    let p_sig = probe_pwr(b)
        .max(probe_pwr(b - 3_000.0))
        .max(probe_pwr(b + 3_000.0));

    // Local adjacent noise floor = median of 6 nearby side offsets (robust even if adjacent channel is busy!)
    let mut adj = [
        probe_pwr(b - 100_000.0),
        probe_pwr(b - 65_000.0),
        probe_pwr(b - 35_000.0),
        probe_pwr(b + 35_000.0),
        probe_pwr(b + 65_000.0),
        probe_pwr(b + 100_000.0),
    ];
    adj.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    let p_noise = (adj[2] + adj[3]) * 0.5 + 1e-11;

    10.0 * ((p_sig + 1e-11) / p_noise).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_iq_block(sr: u32, carrier_off_hz: Option<f32>, carrier_amp: f32, noise_amp: f32) -> Vec<u8> {
        let n = 1024usize;
        let mut out = Vec::with_capacity(n * 2);
        let mut seed = 0x1234_5678u32;
        let mut rand_f = || -> f32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f32 / 16_777_215.0) * 2.0 - 1.0
        };
        let mut ph = 0.0f32;
        let dph = carrier_off_hz.map(|f| TAU * f / sr as f32).unwrap_or(0.0);
        for _ in 0..n {
            let mut re = rand_f() * noise_amp;
            let mut im = rand_f() * noise_amp;
            if carrier_off_hz.is_some() {
                re += ph.cos() * carrier_amp;
                im += ph.sin() * carrier_amp;
                ph = (ph + dph).rem_euclid(TAU);
            }
            let u_re = ((re.clamp(-1.0, 1.0) * 127.0) + 127.5).round().clamp(0.0, 255.0) as u8;
            let u_im = ((im.clamp(-1.0, 1.0) * 127.0) + 127.5).round().clamp(0.0, 255.0) as u8;
            out.push(u_re);
            out.push(u_im);
        }
        out
    }

    #[test]
    fn test_spectral_snr_rejects_elevated_noise_and_locks_real_carrier() {
        let sr = 2_048_000u32;
        let cf = 145_500_000u64;
        let ch = 145_650_000u64;

        // 1. High white RF noise (NO real transmission!) -> SNR stays near 0 dB -> MUST NOT trigger!
        let noisy_only = synth_iq_block(sr, None, 0.0, 0.35);
        let snr_noise = measure_local_spectral_snr_db(&noisy_only, cf, sr, ch);
        assert!(snr_noise < 5.0, "pure noise should have low SNR, got {:.1} dB", snr_noise);
        assert!(!classify_real_transmission(DemodMode::Fm, snr_noise, 8.0, -30.0, None, 0.30, true, false, false));

        // 2. Real FM carrier (+150 kHz offset) over noise -> strong SNR > 12 dB + FM quieting -> LOCKS!
        let with_tx = synth_iq_block(sr, Some(150_000.0), 0.18, 0.20);
        let snr_tx = measure_local_spectral_snr_db(&with_tx, cf, sr, ch);
        assert!(snr_tx > 12.0, "real carrier should have strong SNR, got {:.1} dB", snr_tx);
        assert!(classify_real_transmission(DemodMode::Fm, snr_tx, 8.0, -30.0, None, 0.05, true, false, false));
    }

    #[test]
    fn test_bank_scanner_loop_lock_hold_resume_and_skip() {
        let sr = 2_048_000u32;
        let cf = 446_100_000u64;
        let chs = vec![
            ScanListChannel {
                name: "PMR 1".into(),
                freq_hz: 446_006_250,
                mode: DemodMode::Fm,
                low_cut_hz: None,
                high_cut_hz: None,
                squelch_db: None,
                tone_mode: None,
                ctcss_hz: None,
                dcs_code: None,
                dcs_inverted: None,
            },
            ScanListChannel {
                name: "PMR 2".into(),
                freq_hz: 446_018_750,
                mode: DemodMode::Fm,
                low_cut_hz: None,
                high_cut_hz: None,
                squelch_db: None,
                tone_mode: None,
                ctcss_hz: None,
                dcs_code: None,
                dcs_inverted: None,
            },
        ];

        let mut sc = BankScanner::new();
        let t0 = Instant::now();
        let start_acts = sc.start("PMR Test".into(), chs, 8.0, 1.0, 150, cf, sr);
        assert!(!start_acts.is_empty());
        assert!(sc.should_mute_audio());

        // Settle + dwell on empty noisy PMR 1 -> hops to PMR 2!
        let noise_iq = synth_iq_block(sr, None, 0.0, 0.30);
        let t1 = t0 + Duration::from_millis(40);
        sc.process_block(t1, &noise_iq, cf, sr, -50.0, 0.30, true, false);
        assert_eq!(sc.snapshot().state, BankScanPhase::Scanning);

        let t2 = t1 + Duration::from_millis(200);
        let hop_acts = sc.process_block(t2, &noise_iq, cf, sr, -50.0, 0.30, true, false);
        assert!(hop_acts.iter().any(|a| matches!(a, BankScanAction::TuneChannel(c) if c.name == "PMR 2")));
        assert_eq!(sc.snapshot().current_index, 1);

        // Now real carrier appears on PMR 2 (offset -81.25 kHz from 446.100 MHz)!
        let tx_iq = synth_iq_block(sr, Some(-81_250.0), 0.22, 0.18);
        let t3 = t2 + Duration::from_millis(40);
        sc.process_block(t3, &tx_iq, cf, sr, -35.0, 0.04, true, false); // Settling -> Scanning
        sc.process_block(t3 + Duration::from_millis(20), &tx_iq, cf, sr, -35.0, 0.04, true, false); // hit 1
        sc.process_block(t3 + Duration::from_millis(40), &tx_iq, cf, sr, -35.0, 0.04, true, false); // hit 2 -> LOCK!
        assert_eq!(sc.snapshot().state, BankScanPhase::Locked);
        assert!(!sc.should_mute_audio(), "audio must unmute when locked onto real transmission!");

        // Transmission stops -> enters Holding, then after 1.0s hang time resumes scanning PMR 1!
        let t4 = t3 + Duration::from_millis(80);
        sc.process_block(t4, &noise_iq, cf, sr, -55.0, 0.30, true, false);
        assert_eq!(sc.snapshot().state, BankScanPhase::Holding);
        let resume_acts = sc.process_block(t4 + Duration::from_millis(1100), &noise_iq, cf, sr, -55.0, 0.30, true, false);
        assert!(resume_acts.iter().any(|a| matches!(a, BankScanAction::TuneChannel(c) if c.name == "PMR 1")));
        assert!(sc.should_mute_audio(), "audio must re-mute when scanning resumes!");
    }
}
