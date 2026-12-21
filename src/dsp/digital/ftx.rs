//! Native Pure-Rust FT8 (15 s) and FT4 (7.5 s) Weak-Signal Decoders.
//!
//! Powered by `mfsk-core` (WSJT-X-exact Costas sync, LDPC(174,91) BP/OSD, CRC-14, 77-bit message
//! unpacker, multi-pass signal subtraction):
//! - Decimates 48 kSPS USB audio -> exact 12 kSPS (with 2-pole 3.4 kHz Butterworth anti-alias LPF)
//! - Synchronizes buffers automatically to UTC 15.0 s (FT8) and 7.5 s (FT4) transmission cycles
//! - Offloads slot decoding to a dedicated non-blocking worker thread so live audio & waterfall
//!   DSP never stall, even on Raspberry Pi 4B!
//! - Extracts sender/destination callsigns, SNR (dB), DT (s), audio tone offset (Hz), and
//!   Maidenhead grid locators for automatic live plotting on MandarinSDR's OpenStreetMap map!

use mfsk_core::prelude::*;
use mfsk_core::{Ft4, Ft8};
use std::f32::consts::PI;
use std::sync::mpsc::{self, Receiver, Sender};

use super::DigitalMessage;

const IN_RATE: f32 = 48_000.0;
const DECIM_FACTOR: usize = 4; // 48,000 / 4 = exact 12,000 Hz!
const FT8_SLOT_MS: u64 = 15_000;
const FT4_SLOT_MS: u64 = 7_500;
const FT8_SLOT_SAMPLES_12K: usize = 180_000; // 15.0 s * 12,000
const FT4_SLOT_SAMPLES_12K: usize = 90_000; // 7.5 s * 12,000

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FtxKind {
    Ft8,
    Ft4,
}

impl FtxKind {
    fn label(self) -> &'static str {
        match self {
            FtxKind::Ft8 => "FT8",
            FtxKind::Ft4 => "FT4",
        }
    }

    fn slot_ms(self) -> u64 {
        match self {
            FtxKind::Ft8 => FT8_SLOT_MS,
            FtxKind::Ft4 => FT4_SLOT_MS,
        }
    }

    fn max_samples_12k(self) -> usize {
        match self {
            FtxKind::Ft8 => FT8_SLOT_SAMPLES_12K,
            FtxKind::Ft4 => FT4_SLOT_SAMPLES_12K,
        }
    }
}

/// 2-pole Butterworth 3.4 kHz anti-alias LPF before 48 kHz -> 12 kHz decimation.
struct AntiAliasLpf {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl AntiAliasLpf {
    fn new(cutoff_hz: f32) -> Self {
        let w0 = 2.0 * PI * cutoff_hz / IN_RATE;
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

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

enum WorkerCmd {
    Decode {
        kind: FtxKind,
        period: i64,
        samples_12k: Vec<f32>,
    },
    Reset,
}

/// Streaming UTC-slotted FT8 & FT4 decoder backed by a non-blocking worker thread.
pub struct FtxDecoder {
    kind: FtxKind,
    lpf: AntiAliasLpf,
    decim_cnt: usize,
    cur_slot: Option<u64>,
    last_ntp_seq: u64,
    last_ntp_offset_us: i64,
    slot_buf: Vec<f32>,
    tx: Sender<WorkerCmd>,
    rx: Receiver<DigitalMessage>,
}

impl FtxDecoder {
    pub fn new(kind: FtxKind) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (msg_tx, msg_rx) = mpsc::channel::<DigitalMessage>();

        std::thread::Builder::new()
            .name(format!("mandarin-{}-rx", kind.label().to_lowercase()))
            .spawn(move || {
                let mut ft8_dec = Decoder::<Ft8>::with_defaults();
                let mut ft4_dec = Decoder::<Ft4>::with_defaults();

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        WorkerCmd::Reset => {
                            ft8_dec = Decoder::<Ft8>::with_defaults();
                            ft4_dec = Decoder::<Ft4>::with_defaults();
                        }
                        WorkerCmd::Decode {
                            kind,
                            period,
                            samples_12k,
                        } => {
                            let msgs = match kind {
                                FtxKind::Ft8 => decode_ft8_slot(&mut ft8_dec, &samples_12k, Some(period)),
                                FtxKind::Ft4 => decode_ft4_slot(&mut ft4_dec, &samples_12k, Some(period)),
                            };
                            for m in msgs {
                                if msg_tx.send(m).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        Self {
            kind,
            lpf: AntiAliasLpf::new(3_400.0),
            decim_cnt: 0,
            cur_slot: None,
            last_ntp_seq: crate::ntp::sync_sequence(),
            last_ntp_offset_us: crate::ntp::current_offset_us(),
            slot_buf: Vec::with_capacity(kind.max_samples_12k() + 2048),
            tx: cmd_tx,
            rx: msg_rx,
        }
    }

    pub fn reset(&mut self) {
        self.lpf.reset();
        self.decim_cnt = 0;
        self.cur_slot = None;
        self.slot_buf.clear();
        let _ = self.tx.send(WorkerCmd::Reset);
        while self.rx.try_recv().is_ok() {}
    }

    /// Feeds a block of 48 kSPS USB audio into the UTC-aligned slot buffer and drains any
    /// asynchronously decoded FT8/FT4 messages.
    pub fn process(&mut self, audio_48k: &[f32], out_msgs: &mut Vec<DigitalMessage>) {
        // 1. Drain completed decodes from background worker thread
        while let Ok(m) = self.rx.try_recv() {
            out_msgs.push(m);
        }

        // Re-align slot immediately if a fresh pool.ntp.org sync shifted the clock by > 200 ms
        let ntp_seq = crate::ntp::sync_sequence();
        if ntp_seq != self.last_ntp_seq {
            let new_off = crate::ntp::current_offset_us();
            let delta_us = (new_off - self.last_ntp_offset_us).abs();
            self.last_ntp_seq = ntp_seq;
            self.last_ntp_offset_us = new_off;
            if delta_us > 200_000 {
                self.cur_slot = None;
                self.slot_buf.clear();
            }
        }

        let now_ms = crate::ntp::synced_unix_ms();
        let slot_ms = self.kind.slot_ms();
        let slot_idx = now_ms / slot_ms;
        let max_len = self.kind.max_samples_12k();

        match self.cur_slot {
            None => {
                self.cur_slot = Some(slot_idx);
                // Pre-pad with silence corresponding to how far into the current UTC slot we joined
                // so Costas DT alignment stays exact even on the very first partial slot!
                let elapsed_ms = now_ms % slot_ms;
                let pad_samples = ((elapsed_ms as usize) * 12).min(max_len);
                self.slot_buf.clear();
                self.slot_buf.resize(pad_samples, 0.0);
            }
            Some(prev_slot) if prev_slot != slot_idx => {
                // Slot boundary crossed -> dispatch completed slot to worker if enough signal present!
                let mut completed = std::mem::replace(
                    &mut self.slot_buf,
                    Vec::with_capacity(max_len + 2048),
                );
                // Require at least ~65% of a slot (enough to cover the 12.64 s FT8 / 4.48 s FT4 payload)
                let min_useful = (max_len * 65) / 100;
                if completed.len() >= min_useful {
                    completed.resize(max_len, 0.0);
                    let _ = self.tx.send(WorkerCmd::Decode {
                        kind: self.kind,
                        period: prev_slot as i64,
                        samples_12k: completed,
                    });
                }
                self.cur_slot = Some(slot_idx);
                let elapsed_ms = now_ms % slot_ms;
                if elapsed_ms > 50 {
                    let pad_samples = ((elapsed_ms as usize) * 12).min(max_len);
                    self.slot_buf.resize(pad_samples, 0.0);
                }
            }
            _ => {}
        }

        // 2. Decimate 48 kHz -> 12 kHz (4:1 with 3.4 kHz Butterworth anti-alias filter)
        for &s in audio_48k {
            let y = self.lpf.process(s);
            self.decim_cnt += 1;
            if self.decim_cnt >= DECIM_FACTOR {
                self.decim_cnt = 0;
                if self.slot_buf.len() < max_len {
                    self.slot_buf.push(y);
                }
            }
        }
    }
}

pub fn decode_ft8_slot(
    decoder: &mut Decoder<Ft8>,
    samples_12k: &[f32],
    period: Option<i64>,
) -> Vec<DigitalMessage> {
    let mut input = SlotInput::f32(samples_12k);
    if let Some(p) = period {
        input = input.period(p);
    }
    let res = decoder.decode(&input);
    res.rows
        .into_iter()
        .map(|row| format_ftx_row("FT8", &row.decoded))
        .collect()
}

pub fn decode_ft4_slot(
    decoder: &mut Decoder<Ft4>,
    samples_12k: &[f32],
    period: Option<i64>,
) -> Vec<DigitalMessage> {
    let mut input = SlotInput::f32(samples_12k);
    if let Some(p) = period {
        input = input.period(p);
    }
    let res = decoder.decode(&input);
    res.rows
        .into_iter()
        .map(|row| format_ftx_row("FT4", &row.decoded))
        .collect()
}

/// Formats an `mfsk-core` `Decoded` row into a `DigitalMessage` with properly identified
/// transmitting station (`source`), target (`target`), SNR, DT, and frequency offset so
/// `map.rs` plots the transmitting station's Maidenhead grid accurately!
fn format_ftx_row(proto: &str, d: &Decoded) -> DigitalMessage {
    let raw_text = d.text.trim();
    let (src, dst) = parse_wsjt_callsigns(raw_text);
    let formatted = format!(
        "{}   [SNR {:+.0} dB • DT {:+.1}s • {:.0} Hz]",
        raw_text, d.snr_db, d.dt_sec, d.freq_hz
    );
    DigitalMessage::with_meta(proto, src, dst, formatted, Some(d.snr_db))
}

/// Extracts `(sender_callsign, target_callsign)` from standard WSJT-X 77-bit message formats:
/// - `"CQ SP9MDR JO90"` -> `(Some("SP9MDR"), Some("CQ"))`
/// - `"CQ DX W1AW FN31"` -> `(Some("W1AW"), Some("CQ DX"))`
/// - `"DL1XYZ SP9MDR JO90"` -> `(Some("SP9MDR"), Some("DL1XYZ"))`
/// - `"DL1XYZ SP9MDR -08"` -> `(Some("SP9MDR"), Some("DL1XYZ"))`
pub fn parse_wsjt_callsigns(text: &str) -> (Option<String>, Option<String>) {
    let toks: Vec<&str> = text.split_whitespace().collect();
    if toks.len() < 2 {
        return (None, None);
    }
    let clean = |t: &str| t.trim_matches(|c| c == '<' || c == '>').to_ascii_uppercase();
    if toks[0].eq_ignore_ascii_case("CQ") {
        // "CQ <CALL> <GRID>" or "CQ <DIRECTED> <CALL> <GRID>" (e.g. CQ DX / CQ POTA / CQ EU)
        if toks.len() >= 3 && !looks_like_callsign(toks[1]) && looks_like_callsign(toks[2]) {
            return (
                Some(clean(toks[2])),
                Some(format!("CQ {}", toks[1].to_ascii_uppercase())),
            );
        }
        if looks_like_callsign(toks[1]) {
            return (Some(clean(toks[1])), Some("CQ".to_string()));
        }
    } else if looks_like_callsign(toks[1]) {
        // Standard QSO exchange: "<TO_CALL> <FROM_CALL> <GRID/REPORT>"
        return (Some(clean(toks[1])), Some(clean(toks[0])));
    }
    (None, None)
}

fn looks_like_callsign(tok: &str) -> bool {
    let s = tok.trim_matches(|c| c == '<' || c == '>');
    (3..=11).contains(&s.len())
        && s.chars().any(|c| c.is_ascii_digit())
        && s.chars().any(|c| c.is_ascii_alphabetic())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ft8_and_ft4_end_to_end_decode_and_callsign_grid() {
        // 1. Synthesize real FT8 signal "CQ SP9MDR JO90" at 12 kHz and decode!
        let tx_ft8 = encode(Mode::Ft8, "CQ SP9MDR JO90").expect("FT8 encode");
        let frame_ft8 = tx_ft8.synthesize(&TxAudio::new(12_000, 1_500.0));
        let mut slot_ft8 = vec![0.0f32; FT8_SLOT_SAMPLES_12K];
        slot_ft8[6_000..6_000 + frame_ft8.len()].copy_from_slice(&frame_ft8);

        let mut ft8_dec = Decoder::<Ft8>::with_defaults();
        let msgs_ft8 = decode_ft8_slot(&mut ft8_dec, &slot_ft8, Some(100));
        assert!(
            !msgs_ft8.is_empty(),
            "Expected FT8 decoder to decode synthesized CQ SP9MDR JO90!"
        );
        assert_eq!(msgs_ft8[0].protocol, "FT8");
        assert_eq!(msgs_ft8[0].source.as_deref(), Some("SP9MDR"));
        assert!(msgs_ft8[0].text.contains("CQ SP9MDR JO90"));

        // 2. Synthesize real FT4 signal "CQ DL1ABC JO52" at 12 kHz and decode!
        let tx_ft4 = encode(Mode::Ft4, "CQ DL1ABC JO52").expect("FT4 encode");
        let frame_ft4 = tx_ft4.synthesize(&TxAudio::new(12_000, 1_400.0));
        let mut slot_ft4 = vec![0.0f32; FT4_SLOT_SAMPLES_12K];
        slot_ft4[6_000..6_000 + frame_ft4.len()].copy_from_slice(&frame_ft4);

        let mut ft4_dec = Decoder::<Ft4>::with_defaults();
        let msgs_ft4 = decode_ft4_slot(&mut ft4_dec, &slot_ft4, Some(200));
        assert!(
            !msgs_ft4.is_empty(),
            "Expected FT4 decoder to decode synthesized CQ DL1ABC JO52!"
        );
        assert_eq!(msgs_ft4[0].protocol, "FT4");
        assert_eq!(msgs_ft4[0].source.as_deref(), Some("DL1ABC"));
        assert!(msgs_ft4[0].text.contains("CQ DL1ABC JO52"));
    }
}
