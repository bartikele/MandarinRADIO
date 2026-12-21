//! Science, Radio Astronomy, VLF/LF Time Signals (DCF77, e-Czas 225 kHz), Weather Probes
//! (Full Vaisala RS41 4800 GFSK Radiosonde with CRC-16 & ECEF->WGS-84 GPS, Full NOAA SAME 520.83 bps AFSK,
//! Horus 4FSK, SSDV), Schumann Resonance, SuperSID, Riometer, Sferics, Pulsar Folding,
//! Meteor Scatter, Radio Jove / e-CALLISTO, UVB-76 Buzzer & EFR Teleswitch.

use rustfft::num_complex::Complex32;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

use super::meters::{goertzel_db, param_f64, sample_envelope_points};
use super::{AdvFrame, AdvMetric, AdvTelemetry, AdvVisual};
use crate::dsp::fast_atan2;

/// Official Vaisala RS41 64-byte LFSR whitening mask.
const RS41_MASK: [u8; 64] = [
    0x96, 0x83, 0x3E, 0x51, 0xB1, 0x49, 0x08, 0x98,
    0x32, 0x05, 0x59, 0x0E, 0xF9, 0x44, 0xC6, 0x26,
    0x21, 0x60, 0xC2, 0xEA, 0x79, 0x5D, 0x6D, 0xA1,
    0x54, 0x69, 0x47, 0x0C, 0xDC, 0xE8, 0x5C, 0xF1,
    0xF7, 0x76, 0x82, 0x7F, 0x07, 0x99, 0xA2, 0x2C,
    0x93, 0x7C, 0x30, 0x63, 0xF5, 0x10, 0x2E, 0x61,
    0xD0, 0xBC, 0xB4, 0xB6, 0x06, 0xAA, 0xF4, 0x23,
    0x78, 0x6E, 0x3B, 0xAE, 0xBF, 0x7B, 0x4C, 0xC1,
];

/// RS41 scrambled 64-bit sync header bytes (transmitted LSB-first per byte).
const RS41_SYNC_BYTES: [u8; 8] = [0x10, 0xB6, 0xCA, 0x11, 0x22, 0x96, 0x12, 0xF8];

#[derive(Debug, Clone)]
pub struct Rs41Telemetry {
    pub serial: String,
    pub frame_num: u16,
    pub batt_v: f32,
    pub lat_deg: Option<f64>,
    pub lon_deg: Option<f64>,
    pub alt_m: Option<f64>,
    pub speed_kmh: Option<f32>,
    pub ascent_ms: Option<f32>,
    pub sats: Option<u8>,
}

/// Real-time 4800 bps GFSK Vaisala RS41 frame synchronizer and subframe decoder.
struct Rs41Decoder {
    prev_iq: Complex32,
    phase: f32,
    bit_reg: u64,
    sync_target_lsb: u64,
    collecting: bool,
    cur_byte: u8,
    bit_idx: u8,
    frame_buf: Vec<u8>,
    decoded_count: u32,
    last_sonde: Option<Rs41Telemetry>,
}

impl Rs41Decoder {
    fn new() -> Self {
        // Pack RS41_SYNC_BYTES LSB-first as shifted into bit_reg (oldest bit at MSB, newest at LSB)
        let mut sync_bits = 0u64;
        for &b in &RS41_SYNC_BYTES {
            for k in 0..8 {
                sync_bits = (sync_bits << 1) | (((b >> k) & 1) as u64);
            }
        }
        Self {
            prev_iq: Complex32::new(1.0, 0.0),
            phase: 0.0,
            bit_reg: 0,
            sync_target_lsb: sync_bits,
            collecting: false,
            cur_byte: 0,
            bit_idx: 0,
            frame_buf: Vec::with_capacity(320),
            decoded_count: 0,
            last_sonde: None,
        }
    }

    fn reset(&mut self) {
        self.bit_reg = 0;
        self.collecting = false;
        self.frame_buf.clear();
        self.bit_idx = 0;
        self.cur_byte = 0;
    }

    fn feed_iq(&mut self, iq: &[Complex32], fs: f32, out: &mut Vec<AdvFrame>) {
        if iq.len() < 16 || fs < 24_000.0 {
            return;
        }
        let sps = fs / 4_800.0;
        for &c in iq {
            let prod = c * self.prev_iq.conj();
            self.prev_iq = c;
            let disc = fast_atan2(prod.im, prod.re);
            self.phase += 1.0;
            if self.phase >= sps {
                self.phase -= sps;
                let bit = if disc >= 0.0 { 1u8 } else { 0u8 };
                self.feed_bit(bit, out);
            }
        }
    }

    fn feed_bit(&mut self, bit: u8, out: &mut Vec<AdvFrame>) {
        if !self.collecting {
            self.bit_reg = (self.bit_reg << 1) | (bit as u64);
            // Allow normal or inverted FM polarity (up to 4 bit errors across 64-bit sync)
            let err_norm = (self.bit_reg ^ self.sync_target_lsb).count_ones();
            let err_inv = ((!self.bit_reg) ^ self.sync_target_lsb).count_ones();
            if err_norm <= 4 || err_inv <= 4 {
                self.collecting = true;
                self.frame_buf.clear();
                self.frame_buf.extend_from_slice(&RS41_SYNC_BYTES);
                self.cur_byte = 0;
                self.bit_idx = 0;
                // Remember polarity via top bit of frame_buf? Better: store un-inverted via bit_reg check:
                if err_inv < err_norm {
                    // Mark inversion by flipping a flag in frame_buf[0] temporarily? No, handle cleanly:
                    self.frame_buf[0] ^= 0xFF; // sentinel cleared before dewhitening
                }
            }
        } else {
            let inverted = self.frame_buf[0] != RS41_SYNC_BYTES[0];
            let b = if inverted { bit ^ 1 } else { bit };
            self.cur_byte |= b << self.bit_idx;
            self.bit_idx += 1;
            if self.bit_idx == 8 {
                self.frame_buf.push(self.cur_byte);
                self.cur_byte = 0;
                self.bit_idx = 0;
                if self.frame_buf.len() >= 320 {
                    self.collecting = false;
                    self.frame_buf[0] = RS41_SYNC_BYTES[0];
                    if let Some(tel) = parse_rs41_frame(&self.frame_buf) {
                        self.decoded_count += 1;
                        let mut desc = format!(
                            "RS41 {} • Ramka #{} • Bat {:.1}V",
                            tel.serial, tel.frame_num, tel.batt_v
                        );
                        if let (Some(lat), Some(lon), Some(alt)) = (tel.lat_deg, tel.lon_deg, tel.alt_m) {
                            desc.push_str(&format!(" • {:.5}°, {:.5}° • {:.0} m", lat, lon, alt));
                        }
                        if let (Some(spd), Some(asc)) = (tel.speed_kmh, tel.ascent_ms) {
                            desc.push_str(&format!(" • {:.1} km/h ({:+.1} m/s)", spd, asc));
                        }
                        if let Some(sats) = tel.sats {
                            desc.push_str(&format!(" • {} sat.", sats));
                        }
                        self.last_sonde = Some(tel);
                        out.push(AdvFrame::new("RS41", desc, None));
                    }
                    self.frame_buf.clear();
                }
            }
        }
    }
}

fn crc16_ccitt_false(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

pub fn parse_rs41_frame(raw: &[u8]) -> Option<Rs41Telemetry> {
    if raw.len() < 120 {
        return None;
    }
    let mut frame = vec![0u8; raw.len()];
    for (i, &b) in raw.iter().enumerate() {
        frame[i] = b ^ RS41_MASK[i % 64];
    }

    let mut serial = String::new();
    let mut frame_num = 0u16;
    let mut batt_v = 0.0f32;
    let mut lat_deg = None;
    let mut lon_deg = None;
    let mut alt_m = None;
    let mut speed_kmh = None;
    let mut ascent_ms = None;
    let mut sats = None;
    let mut valid_subframes = 0u32;

    // Walk TLV subframes starting at byte 56 (0x38)
    let mut pos = 56usize;
    while pos + 4 <= frame.len() {
        let sub_id = frame[pos];
        let sub_len = frame[pos + 1] as usize;
        if sub_id == 0x00 || sub_id == 0xFF || sub_len == 0 || pos + 2 + sub_len + 2 > frame.len() {
            break;
        }
        let payload = &frame[pos + 2..pos + 2 + sub_len];
        let rx_crc = u16::from_le_bytes([frame[pos + 2 + sub_len], frame[pos + 2 + sub_len + 1]]);
        if crc16_ccitt_false(payload) == rx_crc {
            valid_subframes += 1;
            if sub_id == 0x79 && payload.len() >= 11 {
                frame_num = u16::from_le_bytes([payload[0], payload[1]]);
                serial = payload[2..10]
                    .iter()
                    .copied()
                    .filter(|b| b.is_ascii_graphic())
                    .map(|b| b as char)
                    .collect();
                batt_v = payload[10] as f32 / 10.0;
            } else if sub_id == 0x7B && payload.len() >= 19 {
                let ex = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as f64 / 100.0;
                let ey = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as f64 / 100.0;
                let ez = i32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]) as f64 / 100.0;
                let vx = i16::from_le_bytes([payload[12], payload[13]]) as f64 / 100.0;
                let vy = i16::from_le_bytes([payload[14], payload[15]]) as f64 / 100.0;
                let vz = i16::from_le_bytes([payload[16], payload[17]]) as f64 / 100.0;
                sats = Some(payload[18]);
                if let Some((lat, lon, alt, spd, asc)) = ecef_to_wgs84_and_vel(ex, ey, ez, vx, vy, vz) {
                    lat_deg = Some(lat);
                    lon_deg = Some(lon);
                    alt_m = Some(alt);
                    speed_kmh = Some(spd);
                    ascent_ms = Some(asc);
                }
            }
        }
        pos += 2 + sub_len + 2;
    }

    if valid_subframes == 0 || serial.is_empty() {
        return None;
    }
    Some(Rs41Telemetry {
        serial,
        frame_num,
        batt_v,
        lat_deg,
        lon_deg,
        alt_m,
        speed_kmh,
        ascent_ms,
        sats,
    })
}

fn ecef_to_wgs84_and_vel(
    x: f64,
    y: f64,
    z: f64,
    vx: f64,
    vy: f64,
    vz: f64,
) -> Option<(f64, f64, f64, f32, f32)> {
    let r = (x * x + y * y + z * z).sqrt();
    if !(6_000_000.0..=6_600_000.0).contains(&r) {
        return None;
    }
    const A: f64 = 6_378_137.0;
    const B: f64 = 6_356_752.314245;
    const E2: f64 = 1.0 - (B * B) / (A * A);
    const EP2: f64 = (A * A - B * B) / (B * B);

    let p = (x * x + y * y).sqrt();
    let lon = y.atan2(x);
    let theta = (z * A).atan2(p * B);
    let st = theta.sin();
    let ct = theta.cos();
    let lat = (z + EP2 * B * st * st * st).atan2(p - E2 * A * ct * ct * ct);
    let sl = lat.sin();
    let cl = lat.cos();
    let n = A / (1.0 - E2 * sl * sl).sqrt();
    let alt = p / cl.max(1e-9) - n;

    // Project ECEF velocity into ENU (East, North, Up)
    let v_up = cl * lon.cos() * vx + cl * lon.sin() * vy + sl * vz;
    let v_east = -lon.sin() * vx + lon.cos() * vy;
    let v_north = -sl * lon.cos() * vx - sl * lon.sin() * vy + cl * vz;
    let horiz_kmh = ((v_east * v_east + v_north * v_north).sqrt() * 3.6) as f32;
    Some((lat.to_degrees(), lon.to_degrees(), alt, horiz_kmh, v_up as f32))
}

/// Real-time NOAA Weather Radio SAME / EAS (520.833 bps AFSK: 1562.5 Hz = 0, 2083.3 Hz = 1) decoder.
struct NoaaSameDecoder {
    phase: f32,
    shift_byte: u8,
    preamble_hits: u8,
    collecting: bool,
    bit_cnt: u8,
    cur_byte: u8,
    msg_buf: String,
    alerts_decoded: u32,
}

impl NoaaSameDecoder {
    fn new() -> Self {
        Self {
            phase: 0.0,
            shift_byte: 0,
            preamble_hits: 0,
            collecting: false,
            bit_cnt: 0,
            cur_byte: 0,
            msg_buf: String::new(),
            alerts_decoded: 0,
        }
    }

    fn reset(&mut self) {
        self.preamble_hits = 0;
        self.collecting = false;
        self.msg_buf.clear();
    }

    fn feed_audio(&mut self, audio: &[f32], fs: f32, out: &mut Vec<AdvFrame>) {
        // 520.833 bps -> 92.16 samples/bit at 48 kHz; evaluate exact fractional bit windows
        let spb = fs / 520.8333;
        let win = (spb.round() as usize).max(16);
        let mut pos_f = self.phase;
        while (pos_f as usize) + win <= audio.len() {
            let start = pos_f.round() as usize;
            let end = (start + win).min(audio.len());
            let chunk = &audio[start..end];
            let m1 = goertzel_db(chunk, fs, 2083.33);
            let m0 = goertzel_db(chunk, fs, 1562.50);
            if (m1 - m0).abs() > 4.0 && m1.max(m0) > -42.0 {
                let bit = if m1 > m0 { 1u8 } else { 0u8 };
                self.feed_bit(bit, out);
            } else if self.collecting && !self.msg_buf.is_empty() {
                self.flush_message(out);
            }
            pos_f += spb;
        }
        self.phase = (pos_f - audio.len() as f32).max(0.0);
    }

    fn feed_bit(&mut self, bit: u8, out: &mut Vec<AdvFrame>) {
        if !self.collecting {
            self.shift_byte = (self.shift_byte >> 1) | (bit << 7); // LSB-first byte assembly
            if self.shift_byte == 0xAB {
                self.preamble_hits = self.preamble_hits.saturating_add(1);
                if self.preamble_hits >= 4 {
                    self.collecting = true;
                    self.bit_cnt = 0;
                    self.cur_byte = 0;
                    self.msg_buf.clear();
                }
            }
        } else {
            self.cur_byte = (self.cur_byte >> 1) | (bit << 7);
            self.bit_cnt += 1;
            if self.bit_cnt == 8 {
                let b = self.cur_byte;
                self.cur_byte = 0;
                self.bit_cnt = 0;
                if b == 0xAB && self.msg_buf.is_empty() {
                    return; // Still inside preamble
                }
                if (0x20..=0x7E).contains(&b) {
                    self.msg_buf.push(b as char);
                    if self.msg_buf.len() >= 180 {
                        self.flush_message(out);
                    }
                } else {
                    self.flush_message(out);
                }
            }
        }
    }

    fn flush_message(&mut self, out: &mut Vec<AdvFrame>) {
        self.collecting = false;
        self.preamble_hits = 0;
        let msg = self.msg_buf.trim().to_string();
        self.msg_buf.clear();
        if let Some(idx) = msg.find("ZCZC-") {
            let body = &msg[idx..];
            self.alerts_decoded += 1;
            let human = describe_same_header(body);
            out.push(AdvFrame::new("SAME-EAS", human, Some(body.to_string())));
        } else if msg.contains("NNNN") {
            out.push(AdvFrame::new("SAME-EAS", "Koniec komunikatu alarmowego (NNNN)", None));
        }
    }
}

fn describe_same_header(hdr: &str) -> String {
    let parts: Vec<&str> = hdr.split('-').collect();
    if parts.len() >= 4 {
        let org = parts[1];
        let evt = parts[2];
        let evt_desc = match evt {
            "TOR" => "Ostrzeżenie przed tornadem",
            "SVR" => "Ostrzeżenie przed gwałtowną burzą",
            "FFW" => "Powódź błyskawiczna",
            "FLW" => "Ostrzeżenie powodziowe",
            "WSW" => "Burza zimowa",
            "EAN" => "Alarm krajowy (EAN)",
            "RWT" => "Tygodniowy test systemu (RWT)",
            "RMT" => "Miesięczny test systemu (RMT)",
            "CEM" => "Alarm cywilny (CEM)",
            _ => evt,
        };
        return format!("{} ({} / {}) • Strefa {}", evt_desc, org, evt, parts[3]);
    }
    format!("Komunikat SAME: {}", hdr)
}

pub struct ScienceWeatherEngine {
    power_hist: VecDeque<f32>,
    pulsar_bins: Vec<f32>,
    pulsar_counts: Vec<u32>,
    pulsar_sample_idx: u64,
    time_low: bool,
    time_run: u32,
    time_bits: Vec<u8>,
    rs41: Rs41Decoder,
    same: NoaaSameDecoder,
    event_count: u32,
    uvb_in_buzz: bool,
    uvb_buzz_count: u32,
    uvb_silence_blocks: u32,
    elf_acc: f32,
    elf_cnt: u32,
    elf_ring: VecDeque<f32>,
    blocks_seen: u64,
}

impl ScienceWeatherEngine {
    pub fn new() -> Self {
        Self {
            power_hist: VecDeque::with_capacity(180),
            pulsar_bins: vec![0.0; 64],
            pulsar_counts: vec![0; 64],
            pulsar_sample_idx: 0,
            time_low: false,
            time_run: 0,
            time_bits: Vec::with_capacity(64),
            rs41: Rs41Decoder::new(),
            same: NoaaSameDecoder::new(),
            event_count: 0,
            uvb_in_buzz: false,
            uvb_buzz_count: 0,
            uvb_silence_blocks: 0,
            elf_acc: 0.0,
            elf_cnt: 0,
            elf_ring: VecDeque::with_capacity(256),
            blocks_seen: 0,
        }
    }

    pub fn reset(&mut self) {
        self.power_hist.clear();
        self.pulsar_bins.fill(0.0);
        self.pulsar_counts.fill(0);
        self.pulsar_sample_idx = 0;
        self.time_bits.clear();
        self.rs41.reset();
        self.same.reset();
        self.event_count = 0;
        self.uvb_buzz_count = 0;
        self.uvb_silence_blocks = 0;
        self.elf_ring.clear();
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
        tune_freq_hz: u64,
        s_meter_db: f32,
    ) -> Option<AdvTelemetry> {
        self.blocks_seen += 1;
        let alert_db = param_f64(params, "alert_db", 6.0) as f32;
        let mut metrics = Vec::new();
        let mut frames = Vec::new();
        let mut visual: Option<AdvVisual> = None;

        if self.power_hist.len() >= 160 {
            self.power_hist.pop_front();
        }
        self.power_hist.push_back(s_meter_db);
        let avg_db = self.power_hist.iter().sum::<f32>() / self.power_hist.len().max(1) as f32;
        let delta_db = s_meter_db - avg_db;

        // Per-block full protocol decoders
        if profile == "radiosonde" || profile == "horus" {
            self.rs41.feed_iq(baseband_iq, baseband_rate, &mut frames);
        } else if profile == "noaa_same" {
            self.same.feed_audio(audio_f32, 48_000.0, &mut frames);
        } else if profile == "pulsar" {
            let period_ms = param_f64(params, "period_ms", 714.52).clamp(1.0, 10_000.0);
            let n_bins = (param_f64(params, "bins", 64.0) as usize).clamp(16, 256);
            if self.pulsar_bins.len() != n_bins {
                self.pulsar_bins = vec![0.0; n_bins];
                self.pulsar_counts = vec![0; n_bins];
            }
            let period_samples = (period_ms * 1e-3 * baseband_rate as f64).max(16.0);
            for c in baseband_iq {
                let phase_frac = (self.pulsar_sample_idx as f64 % period_samples) / period_samples;
                let b = ((phase_frac * n_bins as f64) as usize).min(n_bins - 1);
                self.pulsar_bins[b] += c.norm_sqr();
                self.pulsar_counts[b] = self.pulsar_counts[b].saturating_add(1);
                self.pulsar_sample_idx += 1;
            }
        } else if profile == "time_signal" || profile == "eczas" {
            self.process_time_signal(baseband_iq, baseband_rate, profile, &mut frames);
        } else if profile == "schumann" {
            for c in baseband_iq {
                self.elf_acc += c.norm();
                self.elf_cnt += 1;
                if self.elf_cnt >= 240 {
                    if self.elf_ring.len() >= 256 {
                        self.elf_ring.pop_front();
                    }
                    self.elf_ring.push_back(self.elf_acc / 240.0);
                    self.elf_acc = 0.0;
                    self.elf_cnt = 0;
                }
            }
        } else if profile == "uvb76" {
            let buzz_db = goertzel_db(audio_f32, 48_000.0, 110.0)
                .max(goertzel_db(audio_f32, 48_000.0, 220.0));
            let is_buzz = buzz_db > -26.0;
            if is_buzz && !self.uvb_in_buzz {
                self.uvb_buzz_count += 1;
                self.uvb_silence_blocks = 0;
            } else if !is_buzz {
                self.uvb_silence_blocks += 1;
                if self.uvb_silence_blocks == 150 {
                    frames.push(AdvFrame::new(
                        "UVB-76",
                        "ALARM: Przerwanie brzęczyka UVB-76 (>4 s) — możliwy komunikat głosowy!",
                        None,
                    ));
                }
            }
            self.uvb_in_buzz = is_buzz;
        } else if (profile == "sferics" || profile == "meteor" || profile == "radio_jove" || profile == "solar")
            && delta_db > alert_db
        {
            self.event_count += 1;
            if self.blocks_seen % 6 == 0 {
                frames.push(AdvFrame::new(
                    profile.to_uppercase(),
                    format!(
                        "Zdarzenie #{} (+{:.1} dB ponad tło, {:.1} dBFS @ {:.4} MHz)",
                        self.event_count,
                        delta_db,
                        s_meter_db,
                        tune_freq_hz as f64 / 1e6
                    ),
                    None,
                ));
            }
        }

        if self.blocks_seen % 5 != 0 && frames.is_empty() {
            return None;
        }

        match profile {
            "radiosonde" | "horus" => {
                metrics.push(AdvMetric::new("Dekoder", "Vaisala RS41 (4800 GFSK CRC-16)", "", "ok"));
                metrics.push(AdvMetric::new("Odebrane ramki", format!("{}", self.rs41.decoded_count), "CRC OK", if self.rs41.decoded_count > 0 { "ok" } else { "info" }));
                if let Some(ref s) = self.rs41.last_sonde {
                    metrics.push(AdvMetric::new("Sonda / Ramka", format!("{} #{}", s.serial, s.frame_num), "", "ok"));
                    if let Some(alt) = s.alt_m {
                        metrics.push(AdvMetric::new("Wysokość GPS", format!("{:.0}", alt), "m n.p.m.", "ok"));
                    }
                    if let (Some(lat), Some(lon)) = (s.lat_deg, s.lon_deg) {
                        metrics.push(AdvMetric::new("Pozycja WGS-84", format!("{:.4}°, {:.4}°", lat, lon), "", "info"));
                    }
                    metrics.push(AdvMetric::new("Bateria", format!("{:.1}", s.batt_v), "V", if s.batt_v >= 2.2 { "ok" } else { "warn" }));
                } else {
                    metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                }
                visual = Some(AdvVisual::Waveform {
                    title: "Obwiednia telemetrii radiosondy 400–406 MHz".to_string(),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "noaa_same" => {
                let m1562 = goertzel_db(audio_f32, 48_000.0, 1562.5);
                let m2083 = goertzel_db(audio_f32, 48_000.0, 2083.3);
                metrics.push(AdvMetric::new("Odebrane alerty SAME", format!("{}", self.same.alerts_decoded), "ZCZC", if self.same.alerts_decoded > 0 { "ok" } else { "info" }));
                metrics.push(AdvMetric::new("SPACE 1562.5 / MARK 2083.3", format!("{:.0} / {:.0}", m1562, m2083), "dB", "info"));
                metrics.push(AdvMetric::new("Status", "Dekoder 520.83 Bd AFSK aktywny", "", "ok"));
            }
            "pulsar" => {
                let mut profile_pts: Vec<f32> = self
                    .pulsar_bins
                    .iter()
                    .zip(self.pulsar_counts.iter())
                    .map(|(&s, &c)| if c > 0 { s / c as f32 } else { 0.0 })
                    .collect();
                let mx = profile_pts.iter().copied().fold(1e-9f32, f32::max);
                let mn = profile_pts.iter().copied().fold(f32::MAX, f32::min);
                for v in &mut profile_pts {
                    *v = ((*v - mn) / (mx - mn).max(1e-9)).clamp(0.0, 1.0);
                }
                let period_ms = param_f64(params, "period_ms", 714.52);
                let folds = (self.pulsar_sample_idx as f64 / (period_ms * 1e-3 * baseband_rate as f64).max(1.0)) as u64;
                metrics.push(AdvMetric::new("Okres P0", format!("{:.2}", period_ms), "ms", "ok"));
                metrics.push(AdvMetric::new("Złożonych epok", format!("{}", folds), "obrotów", "ok"));
                metrics.push(AdvMetric::new("Przedziały fazy", format!("{}", profile_pts.len()), "binów", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: format!("Złożony profil impulsu pulsara (P0 = {:.2} ms)", period_ms),
                    points: profile_pts,
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "schumann" => {
                let elf: Vec<f32> = self.elf_ring.iter().copied().collect();
                let m1 = goertzel_db(&elf, 200.0, 7.83);
                let m2 = goertzel_db(&elf, 200.0, 14.3);
                let m3 = goertzel_db(&elf, 200.0, 20.8);
                let m4 = goertzel_db(&elf, 200.0, 27.3);
                metrics.push(AdvMetric::new("Mod 1 (7.83 Hz)", format!("{:.1}", m1), "dB", "ok"));
                metrics.push(AdvMetric::new("Mod 2 (14.3 Hz)", format!("{:.1}", m2), "dB", "info"));
                metrics.push(AdvMetric::new("Mod 3 (20.8 Hz)", format!("{:.1}", m3), "dB", "info"));
                metrics.push(AdvMetric::new("Mod 4 (27.3 Hz)", format!("{:.1}", m4), "dB", "info"));
                let spec: Vec<f32> = (1..=50).map(|hz| goertzel_db(&elf, 200.0, hz as f32)).collect();
                visual = Some(AdvVisual::Spectrum {
                    title: "Widmo ELF rezonansu Schumanna (1–50 Hz)".to_string(),
                    bins: spec,
                    span_hz: 50.0,
                });
            }
            "time_signal" | "eczas" => {
                let lbl = if profile == "eczas" { "e-Czas 225 kHz (PR1)" } else { "DCF77 / MSF / WWVB" };
                metrics.push(AdvMetric::new("Standard", lbl, "", "ok"));
                metrics.push(AdvMetric::new("Zebrane bity minuty", format!("{}/59", self.time_bits.len()), "bit", "ok"));
                metrics.push(AdvMetric::new("Poziom nośnej", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: format!("Obwiednia znaczników sekundowych ({})", lbl),
                    points: sample_envelope_points(baseband_iq, 128),
                    min_y: 0.0,
                    max_y: 1.0,
                });
            }
            "uvb76" => {
                metrics.push(AdvMetric::new("Impulsy brzęczyka", format!("{}", self.uvb_buzz_count), "szt.", "ok"));
                metrics.push(AdvMetric::new("Stan", if self.uvb_in_buzz { "BRZĘCZYK AKTYWNY" } else { "Przerwa / Głos" }, "", if self.uvb_in_buzz { "ok" } else { "warn" }));
                metrics.push(AdvMetric::new("Poziom RF", format!("{:.1}", s_meter_db), "dBFS", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Historia sygnału UVB-76 (4625 kHz)".to_string(),
                    points: self.power_hist.iter().copied().collect(),
                    min_y: -120.0,
                    max_y: -10.0,
                });
            }
            "fading" => {
                let mn = self.power_hist.iter().copied().fold(0.0f32, f32::min);
                let mx = self.power_hist.iter().copied().fold(-140.0f32, f32::max);
                metrics.push(AdvMetric::new("Głębokość zaniku QSB", format!("{:.1}", (mx - mn).max(0.0)), "dB", "ok"));
                metrics.push(AdvMetric::new("Średni poziom", format!("{:.1}", avg_db), "dBFS", "info"));
                metrics.push(AdvMetric::new("Min / Max", format!("{:.1} / {:.1}", mn, mx), "dBFS", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: "Przebieg zaników propagacyjnych QSB (dBFS)".to_string(),
                    points: self.power_hist.iter().copied().collect(),
                    min_y: (mn - 6.0).min(-120.0),
                    max_y: (mx + 6.0).max(-10.0),
                });
            }
            _ => {
                metrics.push(AdvMetric::new("Bieżąca moc", format!("{:.2}", s_meter_db), "dBFS", "ok"));
                metrics.push(AdvMetric::new("Tło (QDC / śr.)", format!("{:.2}", avg_db), "dBFS", "info"));
                metrics.push(AdvMetric::new("Odchylenie (Δ)", format!("{:+.2}", delta_db), "dB", if delta_db > alert_db { "warn" } else { "ok" }));
                metrics.push(AdvMetric::new("Zarejestrowane zdarzenia", format!("{}", self.event_count), "szt.", "info"));
                visual = Some(AdvVisual::Waveform {
                    title: format!("Rejestrator mocy {} (dBFS)", profile.to_uppercase()),
                    points: self.power_hist.iter().copied().collect(),
                    min_y: (avg_db - 20.0).max(-130.0),
                    max_y: (avg_db + 25.0).min(0.0),
                });
            }
        }

        Some(AdvTelemetry {
            feature_id: feature_id.to_string(),
            status: format!("Monitor naukowy aktywny ({:.4} MHz)", tune_freq_hz as f64 / 1e6),
            metrics,
            frames,
            visual,
        })
    }

    fn process_time_signal(
        &mut self,
        iq: &[Complex32],
        fs: f32,
        profile: &str,
        frames: &mut Vec<AdvFrame>,
    ) {
        if iq.len() < 32 {
            return;
        }
        let avg = iq.iter().map(|c| c.norm()).sum::<f32>() / iq.len() as f32;
        if avg < 1e-4 {
            return;
        }
        let drop_thresh = avg * 0.55;
        let step = 24usize;
        let dt_ms = step as f32 * 1000.0 / fs;
        for c in iq.iter().step_by(step) {
            let is_low = c.norm() < drop_thresh;
            if is_low == self.time_low {
                self.time_run += 1;
            } else {
                let dur_ms = self.time_run as f32 * dt_ms;
                if self.time_low && (60.0..=260.0).contains(&dur_ms) {
                    let bit = if dur_ms > 150.0 { 1u8 } else { 0u8 };
                    self.time_bits.push(bit);
                    if self.time_bits.len() > 60 {
                        self.time_bits.remove(0);
                    }
                } else if !self.time_low && dur_ms > 1400.0 && self.time_bits.len() >= 58 {
                    if let Some(decoded) = decode_dcf77_bcd(&self.time_bits) {
                        frames.push(AdvFrame::new(
                            if profile == "eczas" { "e-Czas" } else { "DCF77" },
                            decoded,
                            None,
                        ));
                    }
                    self.time_bits.clear();
                }
                self.time_low = is_low;
                self.time_run = 1;
            }
        }
    }
}

fn decode_dcf77_bcd(bits: &[u8]) -> Option<String> {
    if bits.len() < 59 || bits[20] != 1 {
        return None;
    }
    let bcd = |start: usize, weights: &[u8]| -> u8 {
        weights
            .iter()
            .enumerate()
            .map(|(i, &w)| bits.get(start + i).copied().unwrap_or(0) * w)
            .sum()
    };
    let min = bcd(21, &[1, 2, 4, 8, 10, 20, 40]);
    let hour = bcd(29, &[1, 2, 4, 8, 10, 20]);
    let day = bcd(36, &[1, 2, 4, 8, 10, 20]);
    let month = bcd(45, &[1, 2, 4, 8, 10]);
    let year = bcd(50, &[1, 2, 4, 8, 10, 20, 40, 80]);
    if min > 59 || hour > 23 || day == 0 || day > 31 || month == 0 || month > 12 {
        return None;
    }
    Some(format!(
        "Czas wzorcowy: 20{:02}-{:02}-{:02} {:02}:{:02}:00 CET/CEST",
        year, month, day, hour, min
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn test_dcf77_bcd_timecode_decode() {
        let mut bits = vec![0u8; 59];
        bits[20] = 1;
        bits[21] = 1; bits[23] = 1; bits[25] = 1; bits[26] = 1;
        bits[31] = 1; bits[33] = 1;
        bits[36] = 1; bits[41] = 1;
        bits[46] = 1; bits[49] = 1;
        bits[51] = 1; bits[52] = 1; bits[55] = 1;
        let s = decode_dcf77_bcd(&bits).expect("valid DCF77 frame");
        assert!(s.contains("2026-12-21 14:35:00"), "Got: {}", s);
    }

    #[test]
    fn test_vaisala_rs41_4800_gfsk_end_to_end_gps_decode() {
        // Construct authentic 320-byte RS41 frame with STATUS (0x79) + GPSPOS (0x7B) over Warsaw (52.23°N, 21.01°E, 12500m)
        let mut plain = vec![0u8; 320];
        // Unmasked header bytes so XOR with RS41_MASK[0..8] yields RS41_SYNC_BYTES
        for i in 0..8 {
            plain[i] = RS41_SYNC_BYTES[i] ^ RS41_MASK[i];
        }
        // Subframe 0x79 (STATUS) at offset 56
        let mut pos = 56usize;
        let mut status = vec![0u8; 40];
        status[0..2].copy_from_slice(&1234u16.to_le_bytes());
        status[2..10].copy_from_slice(b"S4109876");
        status[10] = 29; // 2.9V
        plain[pos] = 0x79;
        plain[pos + 1] = status.len() as u8;
        plain[pos + 2..pos + 2 + status.len()].copy_from_slice(&status);
        let c1 = crc16_ccitt_false(&status);
        plain[pos + 2 + status.len()..pos + 4 + status.len()].copy_from_slice(&c1.to_le_bytes());
        pos += 4 + status.len();

        // Subframe 0x7B (GPSPOS): Warsaw ~52.23°N, 21.01°E, 12500 m -> ECEF
        let lat = 52.23_f64.to_radians();
        let lon = 21.01_f64.to_radians();
        let alt = 12_500.0_f64;
        let a = 6_378_137.0_f64;
        let e2 = 1.0 - (6_356_752.314245_f64 / a).powi(2);
        let n = a / (1.0 - e2 * lat.sin().powi(2)).sqrt();
        let ex = ((n + alt) * lat.cos() * lon.cos() * 100.0).round() as i32;
        let ey = ((n + alt) * lat.cos() * lon.sin() * 100.0).round() as i32;
        let ez = ((n * (1.0 - e2) + alt) * lat.sin() * 100.0).round() as i32;
        let mut gps = vec![0u8; 21];
        gps[0..4].copy_from_slice(&ex.to_le_bytes());
        gps[4..8].copy_from_slice(&ey.to_le_bytes());
        gps[8..12].copy_from_slice(&ez.to_le_bytes());
        gps[12..14].copy_from_slice(&0i16.to_le_bytes());
        gps[14..16].copy_from_slice(&0i16.to_le_bytes());
        gps[16..18].copy_from_slice(&500i16.to_le_bytes());
        gps[18] = 9;
        plain[pos] = 0x7B;
        plain[pos + 1] = gps.len() as u8;
        plain[pos + 2..pos + 2 + gps.len()].copy_from_slice(&gps);
        let c2 = crc16_ccitt_false(&gps);
        plain[pos + 2 + gps.len()..pos + 4 + gps.len()].copy_from_slice(&c2.to_le_bytes());

        // Scramble with RS41_MASK and modulate as 4800 bps FSK at 48 kSPS (10 samples/bit)
        let mut scrambled = vec![0u8; 320];
        for i in 0..320 {
            scrambled[i] = plain[i] ^ RS41_MASK[i % 64];
        }
        let mut iq = Vec::new();
        let mut ph = 0.0f32;
        // 32 bits leading preamble
        for _ in 0..320 {
            iq.push(Complex32::new(1.0, 0.0));
        }
        for &byte in &scrambled {
            for k in 0..8 {
                let bit = (byte >> k) & 1;
                let df = if bit != 0 { 2400.0f32 } else { -2400.0f32 };
                for _ in 0..10 {
                    ph = (ph + TAU * df / 48_000.0) % TAU;
                    iq.push(Complex32::new(ph.cos(), ph.sin()));
                }
            }
        }

        let mut dec = Rs41Decoder::new();
        let mut frames = Vec::new();
        dec.feed_iq(&iq, 48_000.0, &mut frames);
        assert_eq!(frames.len(), 1, "Expected 1 decoded RS41 frame");
        assert!(frames[0].text.contains("S4109876"), "Got: {}", frames[0].text);
        assert!(frames[0].text.contains("52.23"), "Got: {}", frames[0].text);
        assert!(frames[0].text.contains("12500 m"), "Got: {}", frames[0].text);
    }

    #[test]
    fn test_noaa_same_520bd_afsk_end_to_end() {
        let mut dec = NoaaSameDecoder::new();
        let mut frames = Vec::new();
        let msg = b"ZCZC-WXR-TOR-012095+0030-3551200-KMLB/NWS-";
        let mut bytes = vec![0xABu8; 16];
        bytes.extend_from_slice(msg);
        bytes.push(0x00);

        let fs = 48_000.0f32;
        let spb = fs / 520.8333;
        let mut audio = Vec::new();
        let mut ph = 0.0f32;
        let mut frac = 0.0f32;
        for &b in &bytes {
            for k in 0..8 {
                let bit = (b >> k) & 1;
                let f = if bit != 0 { 2083.33f32 } else { 1562.50f32 };
                frac += spb;
                let n = frac.floor() as usize;
                frac -= n as f32;
                for _ in 0..n {
                    ph = (ph + TAU * f / fs) % TAU;
                    audio.push(0.6 * ph.sin());
                }
            }
        }
        // Trailing silence to flush
        audio.extend(std::iter::repeat(0.0f32).take(4800));
        dec.feed_audio(&audio, fs, &mut frames);
        assert_eq!(frames.len(), 1, "Expected 1 SAME alert");
        assert!(frames[0].text.contains("Ostrzeżenie przed tornadem"), "Got: {}", frames[0].text);
    }
}
