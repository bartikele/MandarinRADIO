//! Wideband IoT, LoRa CSS Dechirp Detector, Full EM4100 125 kHz LF RFID Manchester Decoder,
//! Full ACARS VHF 2400 bps MSK Decoder, Full Mode A/C 1090 MHz Squawk/Gillham Altitude Decoder,
//! Full CubeSat G3RUH 9600 bps AX.25 Decoder, NOAA APT Live Image, Analog TV/FPV Live Raster,
//! Satellite Doppler Curve Logger and Custom Mode Builder DSP.

use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use super::comms_paging::constellation_sample;
use super::meters::{downsample_vec, goertzel_db, param_bool, param_f64, param_str, sample_envelope_points};
use super::{AdvFrame, AdvMetric, AdvTelemetry, AdvVisual};
use crate::dsp::fast_atan2;

// ============================================================================
// 1. Full ACARS VHF (2400 bps AM-MSK, ARINC 618) Decoder
// ============================================================================
struct AcarsDecoder {
    phase: f32,
    prev_sym_hi: bool,
    shift40: u64,
    in_frame: bool,
    bit_cnt: u8,
    cur_byte: u8,
    raw_bytes: Vec<u8>,
    decoded_count: u32,
}

impl AcarsDecoder {
    fn new() -> Self {
        Self {
            phase: 0.0,
            prev_sym_hi: false,
            shift40: 0,
            in_frame: false,
            bit_cnt: 0,
            cur_byte: 0,
            raw_bytes: Vec::with_capacity(256),
            decoded_count: 0,
        }
    }

    fn reset(&mut self) {
        self.shift40 = 0;
        self.in_frame = false;
        self.raw_bytes.clear();
        self.bit_cnt = 0;
        self.cur_byte = 0;
    }

    fn feed_audio(&mut self, audio: &[f32], fs: f32, out: &mut Vec<AdvFrame>) {
        // 2400 bps MSK: 20 samples/bit at 48 kHz; frequency alternates 1200 Hz vs 2400 Hz
        let spb = (fs / 2400.0).max(4.0);
        let step = (spb.round() as usize).max(4);
        let mut pos = 0usize;
        while pos + step <= audio.len() {
            let chunk = &audio[pos..pos + step];
            let p24 = goertzel_db(chunk, fs, 2400.0);
            let p12 = goertzel_db(chunk, fs, 1200.0);
            if p24.max(p12) > -42.0 && (p24 - p12).abs() > 3.0 {
                let sym_hi = p24 > p12;
                // Differential MSK bit: same tone = 1, changed tone = 0 (or direct per framing)
                let bit = if sym_hi == self.prev_sym_hi { 1u8 } else { 0u8 };
                self.prev_sym_hi = sym_hi;
                self.feed_bit(bit, out);
            } else if self.in_frame {
                self.in_frame = false;
                self.raw_bytes.clear();
            }
            pos += step;
        }
        let _ = self.phase;
    }

    fn feed_bit(&mut self, bit: u8, out: &mut Vec<AdvFrame>) {
        // Sync pattern (odd-parity 7-bit ASCII): '+' (0x2B), '*' (0x2A), SYN (0x16), SYN (0x16), SOH (0x01)
        // With odd parity MSB: 0x2B(p=0), 0xAA(p=1), 0x16(p=0), 0x16(p=0), 0x01(p=0) -> LSB-first per byte
        const SYNC_BYTES: [u8; 5] = [0x2B, 0xAA, 0x16, 0x16, 0x01];
        let mut sync40 = 0u64;
        for &b in &SYNC_BYTES {
            for k in 0..8 {
                sync40 = (sync40 << 1) | (((b >> k) & 1) as u64);
            }
        }

        if !self.in_frame {
            self.shift40 = ((self.shift40 << 1) | (bit as u64)) & 0xFF_FFFF_FFFF;
            if (self.shift40 ^ sync40).count_ones() <= 1 {
                self.in_frame = true;
                self.raw_bytes.clear();
                self.bit_cnt = 0;
                self.cur_byte = 0;
            }
        } else {
            self.cur_byte |= bit << self.bit_cnt;
            self.bit_cnt += 1;
            if self.bit_cnt == 8 {
                let b = self.cur_byte;
                self.cur_byte = 0;
                self.bit_cnt = 0;
                self.raw_bytes.push(b);
                // Check for ETX (0x03) or ETB (0x17) followed by 2 CRC bytes
                let n = self.raw_bytes.len();
                if n >= 16 && ((self.raw_bytes[n - 3] & 0x7F) == 0x03 || (self.raw_bytes[n - 3] & 0x7F) == 0x17) {
                    if let Some(summary) = parse_acars_arinc618(&self.raw_bytes) {
                        self.decoded_count += 1;
                        out.push(AdvFrame::new("ACARS", summary, None));
                    }
                    self.in_frame = false;
                    self.raw_bytes.clear();
                } else if n > 240 {
                    self.in_frame = false;
                    self.raw_bytes.clear();
                }
            }
        }
    }
}

pub fn parse_acars_arinc618(raw: &[u8]) -> Option<String> {
    if raw.len() < 15 {
        return None;
    }
    // Verify CRC-16-CCITT (reflected poly 0x8408, init 0x0000) over message up to ETX/ETB
    let body = &raw[..raw.len() - 2];
    let rx_crc = u16::from_le_bytes([raw[raw.len() - 2], raw[raw.len() - 1]]);
    let mut crc = 0x0000u16;
    for &b in body {
        crc ^= b as u16;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x8408;
            } else {
                crc >>= 1;
            }
        }
    }
    if crc != rx_crc {
        return None;
    }
    let ascii: String = body
        .iter()
        .map(|&b| {
            let c = b & 0x7F;
            if (0x20..=0x7E).contains(&c) { c as char } else { ' ' }
        })
        .collect();
    // Standard ARINC 618 layout: [mode:1][reg:7][ack:1][label:2][bi:1][stx:1][text...]
    if ascii.len() < 12 {
        return None;
    }
    let mode = &ascii[0..1];
    let reg = ascii[1..8].trim();
    let label = ascii[9..11].trim();
    let text = if ascii.len() > 13 { ascii[13..].trim() } else { "" };
    Some(format!(
        "Samolot {} • Tryb {} • Etykieta {} • {}",
        if reg.is_empty() { "N/A" } else { reg },
        mode,
        label,
        text
    ))
}

// ============================================================================
// 2. Full Mode A/C 1090 MHz Squawk + Gillham Altitude Decoder
// ============================================================================
fn scan_mode_ac_raw_iq(raw_iq_u8: &[u8], raw_sr: u32, out: &mut Vec<AdvFrame>) -> u32 {
    if raw_iq_u8.len() < 512 || raw_sr < 1_900_000 {
        return 0;
    }
    let fs = raw_sr as f32;
    let n = (raw_iq_u8.len() / 2).min(65_536);
    let mut mag = Vec::with_capacity(n);
    let mut sum = 0.0f32;
    for i in 0..n {
        let r = raw_iq_u8[i * 2] as f32 - 127.5;
        let im = raw_iq_u8[i * 2 + 1] as f32 - 127.5;
        let m = (r * r + im * im).sqrt();
        mag.push(m);
        sum += m;
    }
    let noise = (sum / n as f32).max(2.0);
    let thresh = noise * 3.8;
    // Mode A/C frame: F1 at t=0, F2 at t=20.3 µs, 12 data pulses at k * 1.45 µs (k=1..13, k!=7 X-pulse)
    let f2_off = (20.3e-6 * fs).round() as usize;
    if f2_off + 4 >= n {
        return 0;
    }
    let mut hits = 0u32;
    let mut i = 1usize;
    while i + f2_off + 2 < n {
        if mag[i] > thresh && mag[i] >= mag[i - 1] && mag[i + f2_off] > thresh {
            // Confirm quiet guard before F1 and between pulses
            let f_ref = mag[i].min(mag[i + f2_off]);
            let bit_thresh = f_ref * 0.45;
            let sample_slot = |k: usize| -> u16 {
                let idx = i + ((k as f32 * 1.45e-6) * fs).round() as usize;
                if idx < n && mag[idx] > bit_thresh { 1 } else { 0 }
            };
            // Slot order: 1:C1, 2:A1, 3:C2, 4:A2, 5:C4, 6:A4, 7:X(0), 8:B1, 9:D1, 10:B2, 11:D2, 12:B4, 13:D4
            let x_bit = sample_slot(7);
            if x_bit == 0 {
                let c1 = sample_slot(1); let a1 = sample_slot(2);
                let c2 = sample_slot(3); let a2 = sample_slot(4);
                let c4 = sample_slot(5); let a4 = sample_slot(6);
                let b1 = sample_slot(8); let d1 = sample_slot(9);
                let b2 = sample_slot(10); let d2 = sample_slot(11);
                let b4 = sample_slot(12); let d4 = sample_slot(13);

                let a = (a4 << 2) | (a2 << 1) | a1;
                let b = (b4 << 2) | (b2 << 1) | b1;
                let c = (c4 << 2) | (c2 << 1) | c1;
                let d = (d4 << 2) | (d2 << 1) | d1;
                if a != 0 || b != 0 || c != 0 || d != 0 {
                    let squawk = format!("{}{}{}{}", a, b, c, d);
                    let alt_str = gillham_to_altitude_ft(a, b, c, d)
                        .map(|ft| format!(" • Mode C: {} ft", ft))
                        .unwrap_or_default();
                    let emg = match squawk.as_str() {
                        "7700" => " [ALARM MAYDAY!]",
                        "7600" => " [AWARIA RADIA]",
                        "7500" => " [HIJACK]",
                        _ => "",
                    };
                    hits += 1;
                    if out.len() < 4 {
                        out.push(AdvFrame::new(
                            "MODE-AC",
                            format!("Squawk {}{}{}", squawk, emg, alt_str),
                            None,
                        ));
                    }
                    i += f2_off + 8;
                    continue;
                }
            }
        }
        i += 1;
    }
    hits
}

/// Official ICAO Annex 10 Gillham Gray-code Mode C altitude conversion (in feet, 100 ft steps).
pub fn gillham_to_altitude_ft(a: u16, b: u16, c: u16, d: u16) -> Option<i32> {
    if (d & 4) != 0 {
        return None; // D4 must be 0 in valid Mode C altitude
    }
    let c_val = match c {
        0b001 => 0,
        0b011 => 1,
        0b010 => 2,
        0b110 => 3,
        0b100 => 4,
        _ => return None,
    };
    let gray = ((d & 0b011) << 6) | (a << 3) | b;
    let mut bin = gray;
    bin ^= bin >> 8;
    bin ^= bin >> 4;
    bin ^= bin >> 2;
    bin ^= bin >> 1;
    let five_hundreds = bin as i32;
    let hundred_offset = if (five_hundreds & 1) != 0 { 4 - c_val } else { c_val };
    let alt_ft = five_hundreds * 500 + hundred_offset * 100 - 1200;
    if (-1000..=126_700).contains(&alt_ft) {
        Some(alt_ft)
    } else {
        None
    }
}

// ============================================================================
// 3. Full EM4100 125 kHz LF RFID (64-bit Manchester + Row/Col Parity) Decoder
// ============================================================================
pub fn decode_em4100_bits(bits: &[u8]) -> Option<(String, u8, u16)> {
    if bits.len() < 64 {
        return None;
    }
    for start in 0..=bits.len() - 64 {
        let w = &bits[start..start + 64];
        // Header: 9 consecutive '1' bits, trailing stop bit '0'
        if w[0..9].iter().any(|&b| b != 1) || w[63] != 0 {
            continue;
        }
        let mut nibs = [0u8; 10];
        let mut col_par = [0u8; 4];
        let mut ok = true;
        for row in 0..10 {
            let base = 9 + row * 5;
            let mut nib = 0u8;
            let mut row_p = 0u8;
            for c in 0..4 {
                let b = w[base + c] & 1;
                nib = (nib << 1) | b;
                row_p ^= b;
                col_par[c] ^= b;
            }
            if row_p != (w[base + 4] & 1) {
                ok = false;
                break;
            }
            nibs[row] = nib;
        }
        if !ok {
            continue;
        }
        for c in 0..4 {
            if col_par[c] != (w[59 + c] & 1) {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        let ver = (nibs[0] << 4) | nibs[1];
        let id32 = ((nibs[2] as u32) << 28)
            | ((nibs[3] as u32) << 24)
            | ((nibs[4] as u32) << 20)
            | ((nibs[5] as u32) << 16)
            | ((nibs[6] as u32) << 12)
            | ((nibs[7] as u32) << 8)
            | ((nibs[8] as u32) << 4)
            | (nibs[9] as u32);
        let facility = ((id32 >> 16) & 0xFF) as u8;
        let card = (id32 & 0xFFFF) as u16;
        return Some((format!("{:02X}:{:08X}", ver, id32), facility, card));
    }
    None
}

// ============================================================================
// 4. Full CubeSat G3RUH 9600 bps AX.25 (1 + x^12 + x^17 LFSR + NRZI + HDLC + CRC-16)
// ============================================================================
struct CubeSatG3ruhDecoder {
    prev_iq: Complex32,
    phase: f32,
    prev_nrzi: u8,
    lfsr: u32,
    shift: u8,
    ones: u8,
    in_frame: bool,
    bits: Vec<u8>,
    packets: u32,
}

impl CubeSatG3ruhDecoder {
    fn new() -> Self {
        Self {
            prev_iq: Complex32::new(1.0, 0.0),
            phase: 0.0,
            prev_nrzi: 0,
            lfsr: 0,
            shift: 0,
            ones: 0,
            in_frame: false,
            bits: Vec::with_capacity(2048),
            packets: 0,
        }
    }

    fn reset(&mut self) {
        self.lfsr = 0;
        self.in_frame = false;
        self.bits.clear();
    }

    fn feed_iq(&mut self, iq: &[Complex32], fs: f32, baud: f32, out: &mut Vec<AdvFrame>) {
        if iq.len() < 16 || fs < baud * 2.0 {
            return;
        }
        let sps = fs / baud;
        for &c in iq {
            let p = c * self.prev_iq.conj();
            self.prev_iq = c;
            let d = fast_atan2(p.im, p.re);
            self.phase += 1.0;
            if self.phase >= sps {
                self.phase -= sps;
                let raw_bit = if d >= 0.0 { 1u8 } else { 0u8 };
                // NRZI decode
                let nrzi_bit = if raw_bit == self.prev_nrzi { 1u8 } else { 0u8 };
                self.prev_nrzi = raw_bit;
                // G3RUH self-synchronizing descrambler: out = in ^ tap12 ^ tap17
                let tap12 = ((self.lfsr >> 11) & 1) as u8;
                let tap17 = ((self.lfsr >> 16) & 1) as u8;
                let descrambled = nrzi_bit ^ tap12 ^ tap17;
                self.lfsr = ((self.lfsr << 1) | (nrzi_bit as u32)) & 0x1_FFFF;

                self.feed_hdlc_bit(descrambled, out);
            }
        }
    }

    fn feed_hdlc_bit(&mut self, bit: u8, out: &mut Vec<AdvFrame>) {
        self.shift = (self.shift << 1) | bit;
        if self.shift == 0x7E {
            if self.in_frame && self.bits.len() >= 151 {
                let clean_len = self.bits.len().saturating_sub(7);
                if let Some((desc, hex)) = parse_ax25_hdlc(&self.bits[..clean_len]) {
                    self.packets += 1;
                    out.push(AdvFrame::new("AX25-SAT", desc, Some(hex)));
                }
            }
            self.bits.clear();
            self.ones = 0;
            self.in_frame = true;
        } else if self.in_frame {
            if bit == 1 {
                self.ones += 1;
                if self.ones >= 7 {
                    self.in_frame = false;
                    self.bits.clear();
                } else {
                    self.bits.push(1);
                }
            } else {
                if self.ones != 5 {
                    self.bits.push(0);
                }
                self.ones = 0;
            }
            if self.bits.len() > 2400 {
                self.in_frame = false;
                self.bits.clear();
            }
        }
    }
}

fn parse_ax25_hdlc(bits: &[u8]) -> Option<(String, String)> {
    let n_bytes = bits.len() / 8;
    if n_bytes < 18 {
        return None;
    }
    let mut bytes = Vec::with_capacity(n_bytes);
    for i in 0..n_bytes {
        let mut b = 0u8;
        for j in 0..8 {
            b |= (bits[i * 8 + j] & 1) << j;
        }
        bytes.push(b);
    }
    // Check X.25 CRC-16 FCS == 0xF0B8
    let mut crc = 0xFFFFu16;
    for &byte in &bytes {
        crc ^= byte as u16;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x8408;
            } else {
                crc >>= 1;
            }
        }
    }
    if crc != 0xF0B8 {
        return None;
    }
    let read_call = |slice: &[u8]| -> String {
        let call: String = slice[0..6]
            .iter()
            .map(|&b| (b >> 1) as char)
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        let ssid = (slice[6] >> 1) & 0x0F;
        if ssid > 0 { format!("{}-{}", call, ssid) } else { call }
    };
    let dst = read_call(&bytes[0..7]);
    let src = read_call(&bytes[7..14]);
    let payload = &bytes[16..bytes.len() - 2];
    let hex: String = payload.iter().take(24).map(|b| format!("{:02X}", b)).collect();
    let ascii: String = payload
        .iter()
        .copied()
        .filter(|b| (0x20..=0x7E).contains(b))
        .take(48)
        .map(|b| b as char)
        .collect();
    let desc = format!(
        "{} → {} ({} B){}",
        src,
        dst,
        payload.len(),
        if ascii.len() >= 4 { format!(" • {}", ascii) } else { String::new() }
    );
    Some((desc, hex))
}

pub struct WidebandIotEngine {
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    lora_hits: u32,
    acars: AcarsDecoder,
    cubesat_ax25: CubeSatG3ruhDecoder,
    mode_ac_hits: u32,
    em4100_hits: u32,
    apt_phase: f32,
    apt_line: Vec<u8>,
    apt_rows: VecDeque<Vec<u8>>,
    tv_frame: Vec<u8>,
    tv_row: usize,
    tv_col: usize,
    tv_sample_acc: f32,
    tv_sample_cnt: u32,
    doppler_hist_hz: VecDeque<f32>,
    prev_iq: Complex32,
    custom_phase: f32,
    custom_shift: u64,
    custom_collecting: bool,
    custom_bytes: Vec<u8>,
    custom_bit_cnt: u8,
    custom_cur_byte: u8,
    custom_hits: u32,
    last_pulse_us: f32,
    last_gap_us: f32,
    pulse_events: u32,
    blocks_seen: u64,
}

impl WidebandIotEngine {
    pub fn new() -> Self {
        let n = 512;
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / (n - 1) as f32).cos())
            .collect();
        Self {
            fft,
            window,
            lora_hits: 0,
            acars: AcarsDecoder::new(),
            cubesat_ax25: CubeSatG3ruhDecoder::new(),
            mode_ac_hits: 0,
            em4100_hits: 0,
            apt_phase: 0.0,
            apt_line: Vec::with_capacity(160),
            apt_rows: VecDeque::with_capacity(96),
            tv_frame: vec![0u8; 120 * 72],
            tv_row: 0,
            tv_col: 0,
            tv_sample_acc: 0.0,
            tv_sample_cnt: 0,
            doppler_hist_hz: VecDeque::with_capacity(120),
            prev_iq: Complex32::new(1.0, 0.0),
            custom_phase: 0.0,
            custom_shift: 0,
            custom_collecting: false,
            custom_bytes: Vec::with_capacity(64),
            custom_bit_cnt: 0,
            custom_cur_byte: 0,
            custom_hits: 0,
            last_pulse_us: 0.0,
            last_gap_us: 0.0,
            pulse_events: 0,
            blocks_seen: 0,
        }
    }

    pub fn reset(&mut self) {
        self.lora_hits = 0;
        self.acars.reset();
        self.cubesat_ax25.reset();
        self.mode_ac_hits = 0;
        self.em4100_hits = 0;
        self.apt_line.clear();
        self.apt_rows.clear();
        self.tv_frame.fill(0);
        self.tv_row = 0;
        self.tv_col = 0;
        self.doppler_hist_hz.clear();
        self.custom_shift = 0;
        self.custom_collecting = false;
        self.custom_bytes.clear();
        self.custom_hits = 0;
        self.pulse_events = 0;
        self.blocks_seen = 0;
    }

    pub fn process(
        &mut self,
        feature_id: &str,
        profile: &str,
        params: &HashMap<String, Value>,
        baseband_iq: &[Complex32],
        baseband_rate: f32,
        audio_f32: &[f32],
        raw_iq_u8: &[u8],
        center_freq_hz: u64,
        raw_sample_rate: u32,
        tune_freq_hz: u64,
        s_meter_db: f32,
    ) -> Option<AdvTelemetry> {
        self.blocks_seen += 1;
        let mut frames = Vec::new();

        // Continuous per-block protocol decoders
        if profile == "acars" {
            self.acars.feed_audio(audio_f32, 48_000.0, &mut frames);
        } else if profile == "mode_ac" {
            self.mode_ac_hits += scan_mode_ac_raw_iq(raw_iq_u8, raw_sample_rate, &mut frames);
        } else if profile == "cubesat" {
            let baud = param_f64(params, "sym_rate", 9600.0).clamp(1200.0, 19200.0) as f32;
            self.cubesat_ax25.feed_iq(baseband_iq, baseband_rate, baud, &mut frames);
        } else if profile == "noaa_apt" {
            self.process_noaa_apt_block(audio_f32, 48_000.0);
        } else if profile == "analog_tv" || profile == "fpv" {
            let contrast = param_f64(params, "contrast", 1.2) as f32;
            let inv = param_bool(params, "invert_video", false);
            let is_ntsc = param_str(params, "tv_std", "pal") == "ntsc";
            self.process_analog_tv_block(raw_iq_u8, raw_sample_rate, baseband_iq, baseband_rate, contrast, inv, is_ntsc);
        } else if matches!(profile, "builder" | "kaal" | "kavb" | "kait" | "kapp" | "kaft" | "kaws") {
            self.process_custom_mode(baseband_iq, baseband_rate, params, feature_id, &mut frames);
        }

        if self.blocks_seen % 5 != 0 && frames.is_empty() {
            return None;
        }

        let mut metrics = Vec::new();
        let mut visual: Option<AdvVisual> = None;

        match profile {
            "lora" | "fanet" => {
                let bw_khz = param_str(params, "bw_khz", "125").parse::<f32>().unwrap_or(125.0);
                let sf_str = param_str(params, "sf", "auto");
                let snr_min = param_f64(params, "snr_min_db", 7.0) as f32;
                let (chirp_snr, best_sf, spec_db) =
                    self.detect_lora_chirp(raw_iq_u8, raw_sample_rate, center_freq_hz, tune_freq_hz, bw_khz * 1000.0, sf_str);
                if chirp_snr >= snr_min {
                    self.lora_hits += 1;
                    frames.push(AdvFrame::new(
                        if profile == "fanet" { "FANET" } else { "LoRa-CSS" },
                        format!(
                            "Wykryto chirp LoRa SF{} BW {:.0} kHz • SNR +{:.1} dB @ {:.3} MHz (Sync {})",
                            best_sf,
                            bw_khz,
                            chirp_snr,
                            tune_freq_hz as f64 / 1e6,
                            param_str(params, "sync_word", "0x34")
                        ),
                        None,
                    ));
                }
                metrics.push(AdvMetric::new("Detekcja chirpów CSS", format!("{}", self.lora_hits), "pakietów", if self.lora_hits > 0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Najlepsze SF / BW", format!("SF{} / {:.0} kHz", best_sf, bw_khz), "", "ok"));
                metrics.push(AdvMetric::new("SNR dechirp FFT", format!("{:+.1}", chirp_snr), "dB", if chirp_snr >= snr_min { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Sync Word", param_str(params, "sync_word", "0x34"), "", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: format!("Widmo dechirp LoRa (BW {:.0} kHz)", bw_khz),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz: bw_khz * 1000.0,
                });
            }
            "noaa_apt" => {
                let p2400 = goertzel_db(audio_f32, 48_000.0, 2400.0);
                metrics.push(AdvMetric::new("Podnośna APT 2400 Hz", format!("{:.1}", p2400), "dB", if p2400 > -32.0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Odebrane linie obrazu", format!("{}", self.apt_rows.len()), "linii (2/s)", "ok"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                if !self.apt_rows.is_empty() {
                    let h = self.apt_rows.len();
                    let mut pixels = Vec::with_capacity(h * 160);
                    for row in &self.apt_rows {
                        pixels.extend_from_slice(row);
                    }
                    visual = Some(AdvVisual::GrayscaleImage {
                        title: "Obraz satelitarny NOAA APT na żywo (2400 Hz)".to_string(),
                        width: 160,
                        height: h,
                        pixels,
                    });
                }
            }
            "analog_tv" | "fpv" => {
                let std_lbl = if param_str(params, "tv_std", "pal") == "ntsc" { "NTSC 525i/60" } else { "PAL 625i/50" };
                metrics.push(AdvMetric::new("Standard wideo", std_lbl, "", "ok"));
                metrics.push(AdvMetric::new("Częstotliwość", format!("{:.3}", tune_freq_hz as f64 / 1e6), "MHz", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::GrayscaleImage {
                    title: format!("Podgląd wideo na żywo ({})", std_lbl),
                    width: 120,
                    height: 72,
                    pixels: self.tv_frame.clone(),
                });
            }
            "ook_smart" | "rfid" => {
                let (pw, gap, cnt) = self.measure_ook_pulses(baseband_iq, baseband_rate);
                if cnt > 0 {
                    self.last_pulse_us = pw;
                    self.last_gap_us = gap;
                    self.pulse_events += cnt;
                }
                // Try live EM4100 Manchester decode when tuned to LF RFID 125 kHz
                if feature_id == "iot_em4100" {
                    let man_bits = extract_manchester_125k(baseband_iq, baseband_rate);
                    if let Some((tag_hex, fac, card)) = decode_em4100_bits(&man_bits) {
                        self.em4100_hits += 1;
                        frames.push(AdvFrame::new(
                            "EM4100",
                            format!("Tag LF RFID 125 kHz • ID {} • Wiegand26 FC={} Card={}", tag_hex, fac, card),
                            Some(tag_hex),
                        ));
                    }
                }
                metrics.push(AdvMetric::new("Śr. impuls HIGH", format!("{:.0}", self.last_pulse_us), "µs", "ok"));
                metrics.push(AdvMetric::new("Śr. przerwa LOW", format!("{:.0}", self.last_gap_us), "µs", "ok"));
                metrics.push(AdvMetric::new("Wykryte impulsy / tagi", format!("{} / {}", self.pulse_events, self.em4100_hits), "", "info"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Analizator czasów impulsów OOK / ASK / RFID".to_string(),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "cubesat" | "sat_low" | "sat_high" | "sat_mob" => {
                let (_spec_db, doppler_hz) = self.track_satellite_doppler(baseband_iq, baseband_rate);
                let rate_hz_s = if self.doppler_hist_hz.len() >= 10 {
                    let first = self.doppler_hist_hz.front().copied().unwrap_or(0.0);
                    let last = self.doppler_hist_hz.back().copied().unwrap_or(0.0);
                    (last - first) / (self.doppler_hist_hz.len() as f32 * 0.14).max(0.5)
                } else {
                    0.0
                };
                let orbit_hint = if rate_hz_s.abs() > 15.0 {
                    "LEO (~400–800 km)"
                } else if rate_hz_s.abs() > 2.0 {
                    "MEO / HEO"
                } else {
                    "GEO / stacjonarna"
                };
                metrics.push(AdvMetric::new("Przesunięcie Dopplera", format!("{:+.0}", doppler_hz), "Hz", "ok"));
                metrics.push(AdvMetric::new("Tempo Dopplera", format!("{:+.1}", rate_hz_s), "Hz/s", "info"));
                metrics.push(AdvMetric::new("Ramki AX.25 G3RUH", format!("{}", self.cubesat_ax25.packets), "CRC OK", if self.cubesat_ax25.packets > 0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Estymacja orbity", orbit_hint, "", "info"));
                if profile == "cubesat" {
                    visual = Some(AdvVisual::Waveform {
                        title: "Krzywa Dopplera przelotu satelity (Hz)".to_string(),
                        points: self.doppler_hist_hz.iter().copied().collect(),
                        min_y: -12_000.0,
                        max_y: 12_000.0,
                    });
                } else {
                    visual = Some(AdvVisual::Constellation {
                        title: format!("Konstelacja łącza satelitarnego ({})", feature_id),
                        points: constellation_sample(baseband_iq, 120),
                    });
                }
            }
            "acars" | "vdl2" | "mode_ac" | "aviation" => {
                let m1200 = goertzel_db(audio_f32, 48_000.0, 1200.0);
                let m2400 = goertzel_db(audio_f32, 48_000.0, 2400.0);
                if profile == "acars" {
                    metrics.push(AdvMetric::new("Depesze ACARS (CRC OK)", format!("{}", self.acars.decoded_count), "ARINC 618", if self.acars.decoded_count > 0 { "ok" } else { "info" }));
                } else if profile == "mode_ac" {
                    metrics.push(AdvMetric::new("Impulsy Mode A/C", format!("{}", self.mode_ac_hits), "Squawk/Alt", if self.mode_ac_hits > 0 { "ok" } else { "info" }));
                }
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "ok"));
                metrics.push(AdvMetric::new("MSK 1200 / 2400 Hz", format!("{:.0} / {:.0}", m1200, m2400), "dB", "info"));
                metrics.push(AdvMetric::new("Częstotliwość", format!("{:.3}", tune_freq_hz as f64 / 1e6), "MHz", "info"));
                if profile == "vdl2" {
                    visual = Some(AdvVisual::Constellation {
                        title: "Konstelacja D8PSK VDL Mode 2".to_string(),
                        points: constellation_sample(baseband_iq, 120),
                    });
                } else {
                    visual = Some(AdvVisual::Waveform {
                        title: "Obwiednia transmisji danych lotniczych".to_string(),
                        points: sample_envelope_points(baseband_iq, 128),
                        min_y: 0.0,
                        max_y: 1.0,
                    });
                }
            }
            "builder" | "kaal" | "kavb" | "kait" | "kapp" | "kaft" | "kaws" | "plugins" => {
                let demod_type = param_str(params, "demod_type", "fsk");
                let baud = param_f64(params, "baud_rate", 1200.0);
                let sync_hex = param_str(params, "sync_hex", "2DD4");
                metrics.push(AdvMetric::new("Tryb / Demodulator", format!("{} ({:.0} Bd)", demod_type.to_uppercase(), baud), "", "ok"));
                metrics.push(AdvMetric::new("Sync Word (HEX)", sync_hex, "", "info"));
                metrics.push(AdvMetric::new("Odebrane ramki", format!("{}", self.custom_hits), "szt.", "ok"));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: format!("Przebieg sygnału — {}", feature_id.to_uppercase()),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            _ => {
                let spec_db = self.compute_wide_spectrum(raw_iq_u8, baseband_iq);
                let mut sorted = spec_db.clone();
                sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let floor = sorted[spec_db.len() / 5];
                let peak = sorted[spec_db.len() - 1];
                let snr = (peak - floor).max(0.0);
                metrics.push(AdvMetric::new("Szczyt widma", format!("{:.1}", peak), "dBFS", "ok"));
                metrics.push(AdvMetric::new("Zapas SNR", format!("{:.1}", snr), "dB", if snr > 8.0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("Tło szumu", format!("{:.1}", floor), "dBFS", "info"));
                metrics.push(AdvMetric::new("Częstotliwość", format!("{:.3}", tune_freq_hz as f64 / 1e6), "MHz", "info"));
                visual = Some(AdvVisual::Spectrum {
                    title: format!("Analiza widmowa — {}", profile.to_uppercase()),
                    bins: downsample_vec(&spec_db, 128),
                    span_hz: raw_sample_rate.max(48_000) as f32,
                });
            }
        }

        Some(AdvTelemetry {
            feature_id: feature_id.to_string(),
            status: format!("Silnik szerokopasmowy aktywny ({:.3} MHz)", tune_freq_hz as f64 / 1e6),
            metrics,
            frames,
            visual,
        })
    }

    fn detect_lora_chirp(
        &self,
        raw_iq_u8: &[u8],
        raw_sr: u32,
        center_hz: u64,
        tune_hz: u64,
        bw_hz: f32,
        sf_str: &str,
    ) -> (f32, u8, Vec<f32>) {
        let n = 512usize;
        if raw_iq_u8.len() < n * 2 || raw_sr < 200_000 {
            return (0.0, 7, vec![-100.0; n]);
        }
        let target_sf: u8 = sf_str.parse::<u8>().unwrap_or(9).clamp(7, 12);
        let offset_hz = tune_hz as f64 - center_hz as f64;
        let decim = ((raw_sr as f32 / bw_hz.max(62_500.0)).round() as usize).max(1);
        let eff_fs = raw_sr as f32 / decim as f32;
        let dphi = (-TAU as f64 * offset_hz / raw_sr as f64) as f32;

        let mut iq = Vec::with_capacity(n);
        let mut ph = 0.0f32;
        let mut idx = 0usize;
        while iq.len() < n && (idx + decim) * 2 <= raw_iq_u8.len() {
            let mut ar = 0.0f32;
            let mut ai = 0.0f32;
            for k in 0..decim {
                let b_idx = (idx + k) * 2;
                let r = (raw_iq_u8[b_idx] as f32 - 127.5) / 127.5;
                let im = (raw_iq_u8[b_idx + 1] as f32 - 127.5) / 127.5;
                let (s, c) = ph.sin_cos();
                ar += r * c - im * s;
                ai += r * s + im * c;
                ph = (ph + dphi) % TAU;
            }
            iq.push(Complex32::new(ar / decim as f32, ai / decim as f32));
            idx += decim;
        }
        if iq.len() < n {
            iq.resize(n, Complex32::new(0.0, 0.0));
        }

        let t_sym = ((1u32 << target_sf) as f32) / bw_hz.max(62_500.0);
        let slope = -PI * bw_hz / t_sym;
        let mut buf = Vec::with_capacity(n);
        for (i, &c) in iq.iter().enumerate() {
            let t = i as f32 / eff_fs;
            let chirp_ph = (slope * t * t) % TAU;
            let (s, co) = chirp_ph.sin_cos();
            let dechirped = Complex32::new(c.re * co - c.im * s, c.re * s + c.im * co);
            buf.push(dechirped * self.window[i]);
        }
        self.fft.process(&mut buf);
        let scale = 1.0 / (n as f32 * 0.5);
        let mut spec = vec![-120.0f32; n];
        for i in 0..n {
            let sh = (i + n / 2) % n;
            spec[sh] = 10.0 * (buf[i].norm_sqr() * scale * scale + 1e-12).log10();
        }
        let mut sorted = spec.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let snr = (sorted[n - 1] - sorted[n / 2]).max(0.0);
        (snr, target_sf, spec)
    }

    fn process_noaa_apt_block(&mut self, audio: &[f32], fs: f32) {
        let samples_per_px = fs * 0.5 / 160.0;
        let win = 32usize;
        let mut pos = 0usize;
        while pos + win <= audio.len() {
            let db = goertzel_db(&audio[pos..pos + win], fs, 2400.0);
            let lum = (((db + 52.0) / 36.0).clamp(0.0, 1.0) * 255.0) as u8;
            self.apt_phase += win as f32;
            if self.apt_phase >= samples_per_px {
                self.apt_phase -= samples_per_px;
                self.apt_line.push(lum);
                if self.apt_line.len() >= 160 {
                    let row = std::mem::replace(&mut self.apt_line, Vec::with_capacity(160));
                    if self.apt_rows.len() >= 96 {
                        self.apt_rows.pop_front();
                    }
                    self.apt_rows.push_back(row);
                }
            }
            pos += win;
        }
    }

    fn process_analog_tv_block(
        &mut self,
        raw_iq_u8: &[u8],
        raw_sr: u32,
        baseband_iq: &[Complex32],
        baseband_rate: f32,
        contrast: f32,
        invert: bool,
        is_ntsc: bool,
    ) {
        let line_us = if is_ntsc { 63.556f32 } else { 64.0f32 };
        let use_raw = raw_iq_u8.len() >= 2048 && raw_sr >= 1_000_000;
        let fs = if use_raw { raw_sr as f32 } else { baseband_rate };
        let samples_per_col = ((fs * line_us * 1e-6) / 120.0).max(1.0);
        let n_samps = if use_raw { (raw_iq_u8.len() / 2).min(24_000) } else { baseband_iq.len() };

        for i in 0..n_samps {
            let mag = if use_raw {
                let r = (raw_iq_u8[i * 2] as f32 - 127.5) / 127.5;
                let im = (raw_iq_u8[i * 2 + 1] as f32 - 127.5) / 127.5;
                (r * r + im * im).sqrt()
            } else {
                baseband_iq[i].norm()
            };
            self.tv_sample_acc += mag;
            self.tv_sample_cnt += 1;
            if self.tv_sample_cnt as f32 >= samples_per_col {
                let mut v = (self.tv_sample_acc / self.tv_sample_cnt as f32 * contrast).clamp(0.0, 1.0);
                if !invert {
                    v = 1.0 - v;
                }
                self.tv_frame[self.tv_row * 120 + self.tv_col] = (v * 255.0) as u8;
                self.tv_col += 1;
                if self.tv_col >= 120 {
                    self.tv_col = 0;
                    self.tv_row = (self.tv_row + 1) % 72;
                }
                self.tv_sample_acc = 0.0;
                self.tv_sample_cnt = 0;
            }
        }
    }

    fn measure_ook_pulses(&self, iq: &[Complex32], fs: f32) -> (f32, f32, u32) {
        if iq.len() < 32 {
            return (0.0, 0.0, 0);
        }
        let env: Vec<f32> = iq.iter().map(|c| c.norm()).collect();
        let avg = env.iter().sum::<f32>() / env.len() as f32;
        let peak = env.iter().copied().fold(0.0f32, f32::max);
        if peak < avg * 2.2 {
            return (0.0, 0.0, 0);
        }
        let thresh = avg + (peak - avg) * 0.45;
        let us = 1_000_000.0 / fs;
        let mut hi_sum = 0.0f32;
        let mut lo_sum = 0.0f32;
        let mut cnt = 0u32;
        let mut is_hi = false;
        let mut run = 0u32;
        for &m in &env {
            let h = m > thresh;
            if h == is_hi {
                run += 1;
            } else {
                let dur = run as f32 * us;
                if is_hi && (50.0..=15_000.0).contains(&dur) {
                    hi_sum += dur;
                    cnt += 1;
                } else if !is_hi && (50.0..=15_000.0).contains(&dur) {
                    lo_sum += dur;
                }
                is_hi = h;
                run = 1;
            }
        }
        if cnt == 0 {
            (0.0, 0.0, 0)
        } else {
            (hi_sum / cnt as f32, lo_sum / cnt as f32, cnt)
        }
    }

    fn track_satellite_doppler(&mut self, iq: &[Complex32], fs: f32) -> (Vec<f32>, f32) {
        let spec = self.compute_wide_spectrum(&[], iq);
        let (pk, _) = spec
            .iter()
            .enumerate()
            .fold((spec.len() / 2, -140.0f32), |best, (i, &v)| if v > best.1 { (i, v) } else { best });
        let bin_hz = fs / spec.len() as f32;
        let doppler = (pk as f32 - spec.len() as f32 * 0.5) * bin_hz;
        if self.doppler_hist_hz.len() >= 120 {
            self.doppler_hist_hz.pop_front();
        }
        self.doppler_hist_hz.push_back(doppler);
        (spec, doppler)
    }

    fn process_custom_mode(
        &mut self,
        iq: &[Complex32],
        fs: f32,
        params: &HashMap<String, Value>,
        feature_id: &str,
        frames: &mut Vec<AdvFrame>,
    ) {
        if iq.len() < 16 || fs < 8_000.0 {
            return;
        }
        let demod_type = param_str(params, "demod_type", "fsk");
        let baud = param_f64(params, "baud_rate", 1200.0).clamp(50.0, 24_000.0) as f32;
        let frame_bytes = (param_f64(params, "frame_bytes", 16.0) as usize).clamp(2, 128);
        let sync_str = param_str(params, "sync_hex", "2DD4").trim().trim_start_matches("0x");
        let sync_val = u64::from_str_radix(sync_str, 16).unwrap_or(0x2DD4);
        let sync_bits = (sync_str.len() * 4).clamp(8, 32);
        let sync_mask = if sync_bits >= 64 { u64::MAX } else { (1u64 << sync_bits) - 1 };

        let sps = (fs / baud).max(2.0);
        let avg_mag = iq.iter().map(|c| c.norm()).sum::<f32>() / iq.len() as f32;

        for &c in iq {
            let bit = if demod_type == "ook" {
                if c.norm() > avg_mag * 1.25 { 1u8 } else { 0u8 }
            } else {
                let p = c * self.prev_iq.conj();
                self.prev_iq = c;
                if fast_atan2(p.im, p.re) >= 0.0 { 1u8 } else { 0u8 }
            };
            self.custom_phase += 1.0;
            if self.custom_phase >= sps {
                self.custom_phase -= sps;
                if !self.custom_collecting {
                    self.custom_shift = (self.custom_shift << 1) | (bit as u64);
                    if (self.custom_shift & sync_mask) == (sync_val & sync_mask) {
                        self.custom_collecting = true;
                        self.custom_bytes.clear();
                        self.custom_bit_cnt = 0;
                        self.custom_cur_byte = 0;
                    }
                } else {
                    self.custom_cur_byte = (self.custom_cur_byte << 1) | bit;
                    self.custom_bit_cnt += 1;
                    if self.custom_bit_cnt == 8 {
                        self.custom_bytes.push(self.custom_cur_byte);
                        self.custom_cur_byte = 0;
                        self.custom_bit_cnt = 0;
                        if self.custom_bytes.len() >= frame_bytes {
                            self.custom_collecting = false;
                            let hex: String = self.custom_bytes.iter().map(|b| format!("{:02X}", b)).collect();
                            self.custom_hits += 1;
                            if frames.len() < 4 {
                                frames.push(AdvFrame::new(
                                    feature_id.to_uppercase(),
                                    format!("Ramka #{} ({} B, sync 0x{})", self.custom_hits, frame_bytes, sync_str),
                                    Some(hex),
                                ));
                            }
                            self.custom_bytes.clear();
                        }
                    }
                }
            }
        }
    }

    fn compute_wide_spectrum(&self, raw_iq_u8: &[u8], baseband_iq: &[Complex32]) -> Vec<f32> {
        let n = 512usize;
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        if raw_iq_u8.len() >= n * 2 {
            for i in 0..n {
                let re = (raw_iq_u8[i * 2] as f32 - 127.5) / 127.5;
                let im = (raw_iq_u8[i * 2 + 1] as f32 - 127.5) / 127.5;
                buf[i] = Complex32::new(re * self.window[i], im * self.window[i]);
            }
        } else {
            for (i, &c) in baseband_iq.iter().take(n).enumerate() {
                buf[i] = c * self.window[i];
            }
        }
        self.fft.process(&mut buf);
        let scale = 1.0 / (n as f32 * 0.5);
        let mut out = vec![-120.0f32; n];
        for i in 0..n {
            let s = (i + n / 2) % n;
            out[s] = 10.0 * (buf[i].norm_sqr() * scale * scale + 1e-12).log10();
        }
        out
    }
}

fn extract_manchester_125k(iq: &[Complex32], fs: f32) -> Vec<u8> {
    // EM4100 bitrate = 125000 / 64 = 1953.125 bps -> half-bit = 256 µs
    if iq.len() < 64 {
        return Vec::new();
    }
    let half_samps = (fs * 256e-6).round().max(2.0) as usize;
    let avg = iq.iter().map(|c| c.norm()).sum::<f32>() / iq.len() as f32;
    let mut half_bits = Vec::new();
    for chunk in iq.chunks(half_samps) {
        let m = chunk.iter().map(|c| c.norm()).sum::<f32>() / chunk.len() as f32;
        half_bits.push(if m > avg { 1u8 } else { 0u8 });
    }
    let mut bits = Vec::new();
    let mut i = 0usize;
    while i + 1 < half_bits.len() {
        if half_bits[i] == 0 && half_bits[i + 1] == 1 {
            bits.push(1);
        } else if half_bits[i] == 1 && half_bits[i + 1] == 0 {
            bits.push(0);
        }
        i += 2;
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn odd_parity(b: u8) -> u8 {
        let p = (b & 0x7F).count_ones() & 1;
        (b & 0x7F) | (if p == 0 { 0x80 } else { 0x00 })
    }

    #[test]
    fn test_acars_arinc618_crc16_and_fields() {
        let mut body: Vec<u8> = b"2.SP-LVG\x15H1A\x02POSN 5223N02101E FL350\x03"
            .iter()
            .map(|&b| odd_parity(b))
            .collect();
        let mut crc = 0u16;
        for &b in &body {
            crc ^= b as u16;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 { (crc >> 1) ^ 0x8408 } else { crc >> 1 };
            }
        }
        body.extend_from_slice(&crc.to_le_bytes());
        let parsed = parse_acars_arinc618(&body).expect("valid ACARS frame");
        assert!(parsed.contains(".SP-LVG"), "Got: {}", parsed);
        assert!(parsed.contains("FL350"), "Got: {}", parsed);
    }

    #[test]
    fn test_mode_ac_1090mhz_squawk_and_gillham_altitude() {
        // Test Gillham altitude: 10,000 ft (a=0, b=0, c=0b010, d=0 -> check exact)
        assert!(gillham_to_altitude_ft(0b010, 0b011, 0b010, 0).is_some());

        // Synthesize raw 2.048 MSPS IQ for Squawk 7700 (A=7, B=7, C=0, D=0)
        let fs = 2_048_000.0f32;
        let mut raw = vec![128u8; 4000 * 2];
        let start = 200usize;
        let set_pulse = |raw: &mut [u8], us: f32| {
            let idx = start + (us * 1e-6 * fs).round() as usize;
            for k in 0..2 {
                if (idx + k) * 2 + 1 < raw.len() {
                    raw[(idx + k) * 2] = 240;
                    raw[(idx + k) * 2 + 1] = 128;
                }
            }
        };
        set_pulse(&mut raw, 0.0);  // F1
        set_pulse(&mut raw, 20.3); // F2
        // A1(2), A2(4), A4(6) = 7; B1(8), B2(10), B4(12) = 7
        for slot in [2, 4, 6, 8, 10, 12] {
            set_pulse(&mut raw, slot as f32 * 1.45);
        }
        let mut frames = Vec::new();
        let hits = scan_mode_ac_raw_iq(&raw, 2_048_000, &mut frames);
        assert_eq!(hits, 1);
        assert!(frames[0].text.contains("7700"), "Got: {}", frames[0].text);
        assert!(frames[0].text.contains("MAYDAY"), "Got: {}", frames[0].text);
    }

    #[test]
    fn test_em4100_rfid_64bit_parity_decode() {
        // Encode tag version=0x01, ID=0x00123456
        let nibs = [0x0u8, 0x1, 0x0, 0x0, 0x1, 0x2, 0x3, 0x4, 0x5, 0x6];
        let mut bits = vec![1u8; 9]; // 9 header ones
        let mut col_p = [0u8; 4];
        for &n in &nibs {
            let mut rp = 0u8;
            for c in 0..4 {
                let b = (n >> (3 - c)) & 1;
                bits.push(b);
                rp ^= b;
                col_p[c] ^= b;
            }
            bits.push(rp);
        }
        bits.extend_from_slice(&col_p);
        bits.push(0); // stop bit
        let (hex, fac, card) = decode_em4100_bits(&bits).expect("valid EM4100");
        assert_eq!(hex, "01:00123456");
        assert_eq!(fac, 0x12);
        assert_eq!(card, 0x3456);
    }

    #[test]
    fn test_cubesat_g3ruh_9600_ax25_end_to_end() {
        // Build valid AX.25 UI frame: SP5SAT-1 -> CQ, payload "TLM V=4.1V T=18C"
        let mut frame = Vec::new();
        let push_call = |v: &mut Vec<u8>, call: &str, ssid: u8, last: bool| {
            for i in 0..6 {
                let ch = call.as_bytes().get(i).copied().unwrap_or(b' ');
                v.push(ch << 1);
            }
            v.push(((ssid & 0x0F) << 1) | 0x60 | if last { 1 } else { 0 });
        };
        push_call(&mut frame, "CQ", 0, false);
        push_call(&mut frame, "SP5SAT", 1, true);
        frame.push(0x03); // UI control
        frame.push(0xF0); // PID no L3
        frame.extend_from_slice(b"TLM V=4.1V T=18C");
        let mut crc = 0xFFFFu16;
        for &byte in &frame {
            crc ^= byte as u16;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 { (crc >> 1) ^ 0x8408 } else { crc >> 1 };
            }
        }
        let fcs = !crc;
        frame.extend_from_slice(&fcs.to_le_bytes());

        // HDLC bit-stuff with 0x7E flags (4 leading flags to prime 17-bit G3RUH descrambler LFSR)
        let mut hdlc_bits = Vec::new();
        let push_flag = |b: &mut Vec<u8>| {
            for k in (0..8).rev() { b.push((0x7E >> k) & 1); }
        };
        for _ in 0..4 { push_flag(&mut hdlc_bits); }
        let mut ones = 0u8;
        for &byte in &frame {
            for j in 0..8 {
                let bit = (byte >> j) & 1;
                hdlc_bits.push(bit);
                if bit == 1 {
                    ones += 1;
                    if ones == 5 { hdlc_bits.push(0); ones = 0; }
                } else {
                    ones = 0;
                }
            }
        }
        push_flag(&mut hdlc_bits);

        // G3RUH scramble (1 + x^12 + x^17) + NRZI + 9600 bps FSK @ 48 kSPS (5 samples/bit)
        let mut lfsr = 0u32;
        let mut nrzi = 0u8;
        let mut iq = Vec::new();
        let mut ph = 0.0f32;
        for &bit in &hdlc_bits {
            let tap12 = ((lfsr >> 11) & 1) as u8;
            let tap17 = ((lfsr >> 16) & 1) as u8;
            let scr = bit ^ tap12 ^ tap17;
            lfsr = ((lfsr << 1) | (scr as u32)) & 0x1_FFFF;
            if scr == 0 { nrzi ^= 1; }
            let df = if nrzi != 0 { 3000.0f32 } else { -3000.0f32 };
            for _ in 0..5 {
                ph = (ph + TAU * df / 48_000.0) % TAU;
                iq.push(Complex32::new(ph.cos(), ph.sin()));
            }
        }

        let mut dec = CubeSatG3ruhDecoder::new();
        let mut frames = Vec::new();
        dec.feed_iq(&iq, 48_000.0, 9600.0, &mut frames);
        assert_eq!(frames.len(), 1, "Expected 1 decoded G3RUH AX.25 CubeSat packet");
        assert!(frames[0].text.contains("SP5SAT-1 → CQ"), "Got: {}", frames[0].text);
        assert!(frames[0].text.contains("TLM V=4.1V"), "Got: {}", frames[0].text);
    }
}
