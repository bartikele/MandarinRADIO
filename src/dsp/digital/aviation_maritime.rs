//! Native Pure-Rust Aviation & Maritime Digital Decoders:
//! 1. **ACARS VHF** (131.550 / 131.725 / 131.525 MHz — 2400 bps AM-MSK, ARINC 618 + CRC-16)
//! 2. **AIS Maritime** (161.975 / 162.025 MHz — 9600 bps GMSK/FM, NRZI + HDLC + X.25 CRC-16 + ITU-R M.1371)

use rustfft::num_complex::Complex32;
use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;

use super::DigitalMessage;
use crate::dsp::fast_atan2;

// ============================================================================
// 1. ACARS VHF (2400 bps AM-MSK, ARINC 618) — 4-Phase Coherent Matched Filter
// ============================================================================

/// Precomputed 40-bit ACARS sync pattern (LSB-first per byte):
/// `+` (0x2B), `*` (0xAA with odd parity), SYN (0x16), SYN (0x16), SOH (0x01)
const ACARS_SYNC40: u64 = {
    const BYTES: [u8; 5] = [0x2B, 0xAA, 0x16, 0x16, 0x01];
    let mut v = 0u64;
    let mut i = 0;
    while i < 5 {
        let mut k = 0;
        while k < 8 {
            v = (v << 1) | (((BYTES[i] >> k) & 1) as u64);
            k += 1;
        }
        i += 1;
    }
    v
};

const ACARS_MASK40: u64 = (1u64 << 40) - 1;
const ACARS_SPB: usize = 20; // 48_000 Hz / 2400 bps = exact 20 samples/bit

#[derive(Clone)]
struct AcarsLane {
    offset: usize,
    prev_hi: bool,
    shift40: u64,
    in_frame: bool,
    inverted: bool,
    bit_cnt: u8,
    cur_byte: u8,
    raw_bytes: Vec<u8>,
}

impl AcarsLane {
    fn new(offset: usize) -> Self {
        Self {
            offset,
            prev_hi: false,
            shift40: 0,
            in_frame: false,
            inverted: false,
            bit_cnt: 0,
            cur_byte: 0,
            raw_bytes: Vec::with_capacity(256),
        }
    }

    fn reset(&mut self) {
        self.prev_hi = false;
        self.shift40 = 0;
        self.in_frame = false;
        self.inverted = false;
        self.bit_cnt = 0;
        self.cur_byte = 0;
        self.raw_bytes.clear();
    }

    fn feed_bit(&mut self, bit: u8) -> Option<AcarsParsed> {
        if !self.in_frame {
            self.shift40 = ((self.shift40 << 1) | (bit as u64)) & ACARS_MASK40;
            let err_norm = (self.shift40 ^ ACARS_SYNC40).count_ones();
            let err_inv = ((self.shift40 ^ ACARS_MASK40) ^ ACARS_SYNC40).count_ones();
            if err_norm <= 1 || err_inv <= 1 {
                self.in_frame = true;
                self.inverted = err_inv < err_norm;
                self.raw_bytes.clear();
                self.bit_cnt = 0;
                self.cur_byte = 0;
            }
            return None;
        }

        let b = if self.inverted { bit ^ 1 } else { bit };
        self.cur_byte |= b << self.bit_cnt;
        self.bit_cnt += 1;
        if self.bit_cnt == 8 {
            let byte = self.cur_byte;
            self.cur_byte = 0;
            self.bit_cnt = 0;
            self.raw_bytes.push(byte);

            let n = self.raw_bytes.len();
            // ETX (0x03) or ETB (0x17) followed by 2-byte CRC-16-CCITT
            if n >= 15
                && ((self.raw_bytes[n - 3] & 0x7F) == 0x03
                    || (self.raw_bytes[n - 3] & 0x7F) == 0x17)
            {
                let res = parse_acars_arinc618(&self.raw_bytes);
                self.in_frame = false;
                self.raw_bytes.clear();
                return res;
            }
            if n > 245 {
                self.in_frame = false;
                self.raw_bytes.clear();
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct AcarsParsed {
    pub mode: String,
    pub registration: String,
    pub ack: String,
    pub label: String,
    pub label_desc: &'static str,
    pub block_id: String,
    pub msg_no: String,
    pub flight: String,
    pub text: String,
    pub coords: Option<(f64, f64)>,
}

pub struct AcarsNativeDecoder {
    buf: Vec<f32>,
    cos12: [f32; ACARS_SPB],
    sin12: [f32; ACARS_SPB],
    cos24: [f32; ACARS_SPB],
    sin24: [f32; ACARS_SPB],
    lanes: Vec<AcarsLane>,
    recent_dedup: VecDeque<(String, u64)>,
    sample_clock: u64,
}

impl AcarsNativeDecoder {
    pub fn new() -> Self {
        let mut cos12 = [0.0f32; ACARS_SPB];
        let mut sin12 = [0.0f32; ACARS_SPB];
        let mut cos24 = [0.0f32; ACARS_SPB];
        let mut sin24 = [0.0f32; ACARS_SPB];
        for i in 0..ACARS_SPB {
            let t = i as f32 / 48_000.0;
            cos12[i] = (TAU * 1200.0 * t).cos();
            sin12[i] = (TAU * 1200.0 * t).sin();
            cos24[i] = (TAU * 2400.0 * t).cos();
            sin24[i] = (TAU * 2400.0 * t).sin();
        }
        Self {
            buf: Vec::with_capacity(4096),
            cos12,
            sin12,
            cos24,
            sin24,
            lanes: vec![
                AcarsLane::new(0),
                AcarsLane::new(5),
                AcarsLane::new(10),
                AcarsLane::new(15),
            ],
            recent_dedup: VecDeque::with_capacity(16),
            sample_clock: 0,
        }
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        for l in &mut self.lanes {
            l.reset();
        }
        self.recent_dedup.clear();
        self.sample_clock = 0;
    }

    pub fn process(&mut self, audio_48k: &[f32], out: &mut Vec<DigitalMessage>) {
        if audio_48k.is_empty() {
            return;
        }
        self.buf.extend_from_slice(audio_48k);
        let max_off = 15usize;
        if self.buf.len() < ACARS_SPB + max_off {
            return;
        }

        let steps = (self.buf.len() - max_off) / ACARS_SPB;
        if steps == 0 {
            return;
        }

        for s in 0..steps {
            let base = s * ACARS_SPB;
            self.sample_clock += ACARS_SPB as u64;
            for lane in &mut self.lanes {
                let start = base + lane.offset;
                let w = &self.buf[start..start + ACARS_SPB];
                let mut i12 = 0.0f32;
                let mut q12 = 0.0f32;
                let mut i24 = 0.0f32;
                let mut q24 = 0.0f32;
                let mut e_tot = 0.0f32;
                for k in 0..ACARS_SPB {
                    let x = w[k];
                    e_tot += x * x;
                    i12 += x * self.cos12[k];
                    q12 += x * self.sin12[k];
                    i24 += x * self.cos24[k];
                    q24 += x * self.sin24[k];
                }
                let p12 = i12 * i12 + q12 * q12;
                let p24 = i24 * i24 + q24 * q24;
                // Require clean carrier energy above noise floor
                if e_tot > 1e-6 && (p12 + p24) > e_tot * 1.2 {
                    let hi = p24 > p12;
                    let bit = if hi == lane.prev_hi { 1u8 } else { 0u8 };
                    lane.prev_hi = hi;
                    if let Some(parsed) = lane.feed_bit(bit) {
                        let key = format!(
                            "{}|{}|{}|{}",
                            parsed.registration, parsed.label, parsed.flight, parsed.text
                        );
                        let is_dup = self.recent_dedup.iter().any(|(k, ts)| {
                            k == &key && self.sample_clock.saturating_sub(*ts) < 48_000 * 2
                        });
                        if !is_dup {
                            if self.recent_dedup.len() >= 16 {
                                self.recent_dedup.pop_front();
                            }
                            self.recent_dedup.push_back((key, self.sample_clock));
                            out.push(format_acars_message(&parsed));
                        }
                    }
                } else if lane.in_frame {
                    lane.in_frame = false;
                    lane.raw_bytes.clear();
                }
            }
        }

        let consumed = steps * ACARS_SPB;
        self.buf.drain(0..consumed);
    }
}

fn format_acars_message(p: &AcarsParsed) -> DigitalMessage {
    let src = if !p.flight.is_empty() && !p.registration.is_empty() {
        format!("{} ({})", p.flight, p.registration)
    } else if !p.registration.is_empty() {
        p.registration.clone()
    } else if !p.flight.is_empty() {
        p.flight.clone()
    } else {
        "ACARS".to_string()
    };
    let target = if !p.label.is_empty() {
        Some(format!("{} — {}", p.label, p.label_desc))
    } else {
        None
    };
    let mut parts = Vec::new();
    if !p.registration.is_empty() {
        parts.push(format!("Reg: {}", p.registration));
    }
    if !p.flight.is_empty() {
        parts.push(format!("Lot: {}", p.flight));
    }
    if !p.mode.is_empty() {
        parts.push(format!("Tryb: {}", p.mode));
    }
    if !p.label.is_empty() {
        parts.push(format!("Etykieta: {} ({})", p.label, p.label_desc));
    }
    if !p.block_id.is_empty() || !p.ack.is_empty() {
        let blk = if p.block_id.is_empty() { "-" } else { &p.block_id };
        let ack = if p.ack.is_empty() { "-" } else { &p.ack };
        parts.push(format!("Blok: {}/{}", blk, ack));
    }
    if !p.msg_no.is_empty() {
        parts.push(format!("Nr: {}", p.msg_no));
    }
    if let Some((lat, lon)) = p.coords {
        parts.push(format!("GEO:{:.4},{:.4}", lat, lon));
    }
    let body = if p.text.is_empty() {
        "(brak treści tekstowej)".to_string()
    } else {
        p.text.clone()
    };
    DigitalMessage::with_meta(
        "ACARS",
        Some(src),
        target,
        format!("{} • {}", parts.join(" | "), body),
        None,
    )
}

pub fn acars_label_description(label: &str) -> &'static str {
    match label {
        "_d" => "Potwierdzenie odbioru (ACK)",
        "Q0" => "Test łącza ACARS",
        "Q1" => "Raport odlotu/przylotu (OOOI)",
        "Q2" => "Raport ETA",
        "QA" => "Raport wyjścia z bramki (OUT)",
        "QB" => "Raport startu (OFF)",
        "QC" => "Raport lądowania (ON)",
        "QD" => "Raport kołowania (IN)",
        "H1" => "Depesza operacyjna / FANS-1/A",
        "H2" => "Raport meteorologiczny z samolotu",
        "SA" => "Status łącza (Media Advisory)",
        "SQ" => "Sygnał stacji naziemnej (Squitter)",
        "5U" => "Pogoda lotnicza (METAR / TAF)",
        "5Z" => "Depesza linii lotniczej",
        "80" | "81" | "82" => "Raport pozycji i parametrów lotu",
        "15" | "16" => "Raport pozycji (GPS / FMS)",
        "20" | "21" => "Raport pozycji / paliwa",
        "B6" => "Kontrola ruchu lotniczego (CPDLC/ADS-C)",
        "B9" => "Żądanie ATIS lotniskowego",
        "BA" => "Odpowiedź ATC / DCL",
        _ => "Depesza lotnicza ARINC 618",
    }
}

pub fn acars_crc16(body: &[u8]) -> u16 {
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
    crc
}

pub fn parse_acars_arinc618(raw: &[u8]) -> Option<AcarsParsed> {
    if raw.len() < 15 {
        return None;
    }
    let body = &raw[..raw.len() - 2];
    let rx_crc = u16::from_le_bytes([raw[raw.len() - 2], raw[raw.len() - 1]]);
    if acars_crc16(body) != rx_crc {
        return None;
    }

    // Strip parity MSB and build printable ASCII
    let chars: Vec<u8> = body.iter().map(|&b| b & 0x7F).collect();
    if chars.len() < 13 {
        return None;
    }

    let clean_slice = |s: &[u8]| -> String {
        s.iter()
            .map(|&c| if (0x20..=0x7E).contains(&c) { c as char } else { ' ' })
            .collect::<String>()
            .trim()
            .to_string()
    };

    let mode = clean_slice(&chars[0..1]);
    let registration = clean_slice(&chars[1..8]).trim_start_matches('.').to_string();
    let ack = if chars[8] == 0x15 {
        "NAK".to_string()
    } else {
        clean_slice(&chars[8..9])
    };
    let label = clean_slice(&chars[9..11]);
    let block_id = clean_slice(&chars[11..12]);

    // Check if STX (0x02) follows block_id; downlink messages include 4-char msg_no + 6-char flight_no
    let mut msg_no = String::new();
    let mut flight = String::new();
    let text_start = if chars.len() > 12 && chars[12] == 0x02 {
        13
    } else {
        12
    };
    let text_end = chars.len().saturating_sub(1); // strip trailing ETX/ETB
    let full_text = if text_end > text_start {
        clean_slice(&chars[text_start..text_end])
    } else {
        String::new()
    };

    // Standard downlink prefix: [4-char msg_no][6-char flight_id][free text]
    let text = if full_text.len() >= 10
        && full_text.as_bytes()[0..4]
            .iter()
            .all(|b| b.is_ascii_alphanumeric())
        && full_text.as_bytes()[4..10]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b' ')
        && full_text.as_bytes()[4..6]
            .iter()
            .all(|b| b.is_ascii_uppercase())
    {
        msg_no = full_text[0..4].trim().to_string();
        flight = full_text[4..10].trim().to_string();
        full_text[10..].trim().to_string()
    } else {
        full_text
    };

    let coords = extract_acars_coords(&text);
    let label_desc = acars_label_description(&label);

    Some(AcarsParsed {
        mode,
        registration,
        ack,
        label,
        label_desc,
        block_id,
        msg_no,
        flight,
        text,
        coords,
    })
}

/// Extract aircraft GPS coordinates from common ACARS position reports:
/// e.g. `N5210.4E02058.1`, `N52.173,E020.968`, `POS N52104E020581`
fn extract_acars_coords(text: &str) -> Option<(f64, f64)> {
    let b = text.as_bytes();
    for i in 0..b.len() {
        if b[i] != b'N' && b[i] != b'S' {
            continue;
        }
        let lat_sign = if b[i] == b'S' { -1.0 } else { 1.0 };
        let rest = &text[i + 1..];
        // Find E or W within next 12 bytes
        let ew_pos = rest
            .bytes()
            .take(12)
            .position(|c| c == b'E' || c == b'W');
        let Some(ew_idx) = ew_pos else { continue };
        let lat_raw = rest[..ew_idx].trim_matches(|c: char| c == ' ' || c == ',');
        let lon_sign = if rest.as_bytes()[ew_idx] == b'W' { -1.0 } else { 1.0 };
        let after_ew = &rest[ew_idx + 1..];
        let lon_len = after_ew
            .bytes()
            .take(10)
            .take_while(|c| c.is_ascii_digit() || *c == b'.')
            .count();
        if lat_raw.len() < 4 || lon_len < 5 {
            continue;
        }
        let lon_raw = &after_ew[..lon_len];
        let parse_coord = |s: &str, deg_digits: usize| -> Option<f64> {
            if s.contains('.') {
                let dot = s.find('.')?;
                if dot == deg_digits {
                    // Decimal degrees: e.g. 52.173 / 020.968
                    s.parse::<f64>().ok()
                } else if dot == deg_digits + 2 {
                    // DDMM.m format: e.g. 5210.4 / 02058.1
                    let d: f64 = s[..deg_digits].parse().ok()?;
                    let m: f64 = s[deg_digits..].parse().ok()?;
                    if m < 60.0 {
                        Some(d + m / 60.0)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else if s.len() == deg_digits + 3 {
                // DDMMm tenth-minute format: e.g. 52104 -> 52°10.4'
                let d: f64 = s[..deg_digits].parse().ok()?;
                let m: f64 = s[deg_digits..].parse::<f64>().ok()? / 10.0;
                if m < 60.0 {
                    Some(d + m / 60.0)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let (Some(la), Some(lo)) = (parse_coord(lat_raw, 2), parse_coord(lon_raw, 3)) {
            let lat = la * lat_sign;
            let lon = lo * lon_sign;
            if (-89.9..=89.9).contains(&lat) && (-180.0..=180.0).contains(&lon) {
                return Some((lat, lon));
            }
        }
    }
    None
}

// ============================================================================
// 2. AIS Maritime (161.975 / 162.025 MHz — 9600 bps GMSK/FM, ITU-R M.1371)
// ============================================================================

const AIS_SPB: usize = 5; // 48_000 Hz / 9600 bps = exact 5 samples/bit!

#[derive(Debug, Clone, Default)]
pub struct AisVesselInfo {
    pub mmsi: u32,
    pub name: Option<String>,
    pub callsign: Option<String>,
    pub ship_type: Option<u8>,
    pub destination: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub sog_kn: Option<f32>,
    pub cog_deg: Option<f32>,
    pub heading_deg: Option<u16>,
    pub nav_status: Option<u8>,
}

#[derive(Clone)]
struct AisLane {
    prev_raw: u8,
    shift: u8,
    ones: u8,
    in_frame: bool,
    bits: Vec<u8>,
}

impl AisLane {
    fn new() -> Self {
        Self {
            prev_raw: 0,
            shift: 0,
            ones: 0,
            in_frame: false,
            bits: Vec::with_capacity(512),
        }
    }

    fn reset(&mut self) {
        self.prev_raw = 0;
        self.shift = 0;
        self.ones = 0;
        self.in_frame = false;
        self.bits.clear();
    }

    fn feed_raw_bit(&mut self, raw_bit: u8) -> Option<Vec<u8>> {
        // NRZI: transition = 0, no transition = 1
        let bit = if raw_bit == self.prev_raw { 1u8 } else { 0u8 };
        self.prev_raw = raw_bit;

        self.shift = (self.shift << 1) | bit;
        if self.shift == 0x7E {
            let mut completed = None;
            if self.in_frame && self.bits.len() >= 151 {
                let clean_len = self.bits.len().saturating_sub(7);
                if let Some(payload) = verify_ais_hdlc_frame(&self.bits[..clean_len]) {
                    completed = Some(payload);
                }
            }
            self.bits.clear();
            self.ones = 0;
            self.in_frame = true;
            return completed;
        }

        if self.in_frame {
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
            if self.bits.len() > 640 {
                self.in_frame = false;
                self.bits.clear();
            }
        }
        None
    }
}

pub struct AisNativeDecoder {
    prev_iq: Complex32,
    disc_hist: [f32; 3],
    dc_est: f32,
    sample_idx: usize,
    lanes: [AisLane; AIS_SPB],
    vessels: HashMap<u32, AisVesselInfo>,
    recent_crc: VecDeque<(u64, u64)>,
    sample_clock: u64,
}

impl AisNativeDecoder {
    pub fn new() -> Self {
        Self {
            prev_iq: Complex32::new(1.0, 0.0),
            disc_hist: [0.0; 3],
            dc_est: 0.0,
            sample_idx: 0,
            lanes: std::array::from_fn(|_| AisLane::new()),
            vessels: HashMap::new(),
            recent_crc: VecDeque::with_capacity(24),
            sample_clock: 0,
        }
    }

    pub fn reset(&mut self) {
        self.prev_iq = Complex32::new(1.0, 0.0);
        self.disc_hist = [0.0; 3];
        self.dc_est = 0.0;
        self.sample_idx = 0;
        for l in &mut self.lanes {
            l.reset();
        }
        self.recent_crc.clear();
    }

    /// Processes 48 kSPS baseband complex IQ (9600 bps GMSK = 5 samples/bit).
    pub fn process(&mut self, iq_48k: &[Complex32], out: &mut Vec<DigitalMessage>) {
        if iq_48k.is_empty() {
            return;
        }
        for &c in iq_48k {
            let prod = c * self.prev_iq.conj();
            self.prev_iq = c;
            let disc = fast_atan2(prod.im, prod.re);
            // 3-tap Gaussian matched smoothing filter + slow DC offset tracker
            self.disc_hist[0] = self.disc_hist[1];
            self.disc_hist[1] = self.disc_hist[2];
            self.disc_hist[2] = disc;
            let filt = 0.25 * self.disc_hist[0] + 0.50 * self.disc_hist[1] + 0.25 * self.disc_hist[2];
            self.dc_est = self.dc_est * 0.9992 + filt * 0.0008;
            let centered = filt - self.dc_est;

            let lane_idx = self.sample_idx % AIS_SPB;
            self.sample_idx = self.sample_idx.wrapping_add(1);
            self.sample_clock = self.sample_clock.wrapping_add(1);

            let raw_bit = if centered >= 0.0 { 1u8 } else { 0u8 };
            if let Some(payload) = self.lanes[lane_idx].feed_raw_bit(raw_bit) {
                // Hash payload to deduplicate across the 5 phase lanes
                let mut h = 0xCBF29CE484222325u64;
                for &b in &payload {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100000001B3);
                }
                let is_dup = self.recent_crc.iter().any(|&(ph, ts)| {
                    ph == h && self.sample_clock.saturating_sub(ts) < 48_000
                });
                if !is_dup {
                    if self.recent_crc.len() >= 24 {
                        self.recent_crc.pop_front();
                    }
                    self.recent_crc.push_back((h, self.sample_clock));
                    if let Some(msg) = self.decode_and_merge_payload(&payload) {
                        out.push(msg);
                    }
                }
            }
        }
    }

    fn decode_and_merge_payload(&mut self, payload: &[u8]) -> Option<DigitalMessage> {
        if payload.len() < 16 {
            return None;
        }
        let msg_type = get_bits_u32(payload, 0, 6) as u8;
        let mmsi = get_bits_u32(payload, 8, 30);
        if mmsi == 0 || mmsi > 999_999_999 {
            return None;
        }

        let entry = self
            .vessels
            .entry(mmsi)
            .or_insert_with(|| AisVesselInfo {
                mmsi,
                ..Default::default()
            });

        match msg_type {
            // Class A Position Report (Types 1, 2, 3)
            1 | 2 | 3 if payload.len() >= 21 => {
                let nav_st = get_bits_u32(payload, 38, 4) as u8;
                let sog_raw = get_bits_u32(payload, 50, 10);
                let lon_raw = get_bits_i32(payload, 61, 28);
                let lat_raw = get_bits_i32(payload, 89, 27);
                let cog_raw = get_bits_u32(payload, 116, 12);
                let hdg_raw = get_bits_u32(payload, 128, 9) as u16;

                entry.nav_status = Some(nav_st);
                if sog_raw < 1023 {
                    entry.sog_kn = Some(sog_raw as f32 * 0.1);
                }
                if cog_raw < 3600 {
                    entry.cog_deg = Some(cog_raw as f32 * 0.1);
                }
                if hdg_raw < 360 {
                    entry.heading_deg = Some(hdg_raw);
                }
                let lat = lat_raw as f64 / 600_000.0;
                let lon = lon_raw as f64 / 600_000.0;
                if lat.abs() <= 90.0 && lon.abs() <= 180.0 && (lat_raw != 0x3412140) {
                    entry.lat = Some(lat);
                    entry.lon = Some(lon);
                }
            }
            // Base Station Report (Type 4)
            4 if payload.len() >= 21 => {
                let lon_raw = get_bits_i32(payload, 79, 28);
                let lat_raw = get_bits_i32(payload, 107, 27);
                let lat = lat_raw as f64 / 600_000.0;
                let lon = lon_raw as f64 / 600_000.0;
                if lat.abs() <= 90.0 && lon.abs() <= 180.0 {
                    entry.lat = Some(lat);
                    entry.lon = Some(lon);
                }
                if entry.name.is_none() {
                    entry.name = Some(format!("Stacja bazowa AIS {}", mmsi));
                }
            }
            // Class A Static & Voyage Related Data (Type 5)
            5 if payload.len() >= 53 => {
                let call = decode_ais_6bit_str(payload, 70, 7);
                let name = decode_ais_6bit_str(payload, 112, 20);
                let stype = get_bits_u32(payload, 232, 8) as u8;
                let dest = decode_ais_6bit_str(payload, 302, 20);
                if !call.is_empty() {
                    entry.callsign = Some(call);
                }
                if !name.is_empty() {
                    entry.name = Some(name);
                }
                if stype > 0 {
                    entry.ship_type = Some(stype);
                }
                if !dest.is_empty() {
                    entry.destination = Some(dest);
                }
            }
            // Class B CS Position Report (Type 18) & Extended (Type 19)
            18 | 19 if payload.len() >= 21 => {
                let sog_raw = get_bits_u32(payload, 46, 10);
                let lon_raw = get_bits_i32(payload, 57, 28);
                let lat_raw = get_bits_i32(payload, 85, 27);
                let cog_raw = get_bits_u32(payload, 112, 12);
                let hdg_raw = get_bits_u32(payload, 124, 9) as u16;
                if sog_raw < 1023 {
                    entry.sog_kn = Some(sog_raw as f32 * 0.1);
                }
                if cog_raw < 3600 {
                    entry.cog_deg = Some(cog_raw as f32 * 0.1);
                }
                if hdg_raw < 360 {
                    entry.heading_deg = Some(hdg_raw);
                }
                let lat = lat_raw as f64 / 600_000.0;
                let lon = lon_raw as f64 / 600_000.0;
                if lat.abs() <= 90.0 && lon.abs() <= 180.0 && (lat_raw != 0x3412140) {
                    entry.lat = Some(lat);
                    entry.lon = Some(lon);
                }
                if msg_type == 19 && payload.len() >= 39 {
                    let name = decode_ais_6bit_str(payload, 143, 20);
                    if !name.is_empty() {
                        entry.name = Some(name);
                    }
                    let stype = get_bits_u32(payload, 263, 8) as u8;
                    if stype > 0 {
                        entry.ship_type = Some(stype);
                    }
                }
            }
            // Aid-to-Navigation Report (Type 21: Buoy / Lighthouse)
            21 if payload.len() >= 34 => {
                let name = decode_ais_6bit_str(payload, 43, 20);
                let lon_raw = get_bits_i32(payload, 164, 28);
                let lat_raw = get_bits_i32(payload, 192, 27);
                if !name.is_empty() {
                    entry.name = Some(format!("AtoN: {}", name));
                }
                let lat = lat_raw as f64 / 600_000.0;
                let lon = lon_raw as f64 / 600_000.0;
                if lat.abs() <= 90.0 && lon.abs() <= 180.0 {
                    entry.lat = Some(lat);
                    entry.lon = Some(lon);
                }
            }
            // Class B Static Data Report (Type 24 Part A = Name, Part B = Callsign & Ship Type)
            24 if payload.len() >= 20 => {
                let part = get_bits_u32(payload, 38, 2);
                if part == 0 {
                    let name = decode_ais_6bit_str(payload, 40, 20);
                    if !name.is_empty() {
                        entry.name = Some(name);
                    }
                } else if part == 1 && payload.len() >= 21 {
                    let stype = get_bits_u32(payload, 40, 8) as u8;
                    let call = decode_ais_6bit_str(payload, 90, 7);
                    if stype > 0 {
                        entry.ship_type = Some(stype);
                    }
                    if !call.is_empty() {
                        entry.callsign = Some(call);
                    }
                }
            }
            _ => {}
        }

        let v = entry.clone();
        // Keep vessel registry bounded
        if self.vessels.len() > 512 {
            self.vessels.clear();
            self.vessels.insert(mmsi, v.clone());
        }

        Some(format_ais_message(&v, msg_type))
    }
}

fn format_ais_message(v: &AisVesselInfo, msg_type: u8) -> DigitalMessage {
    let title = match (&v.name, &v.callsign) {
        (Some(n), Some(c)) => format!("{} [{}]", n, c),
        (Some(n), None) => n.clone(),
        (None, Some(c)) => format!("MMSI {} [{}]", v.mmsi, c),
        (None, None) => format!("MMSI {:09}", v.mmsi),
    };

    let mut parts = vec![format!("MMSI {:09} (Typ {})", v.mmsi, msg_type)];
    if let Some(st) = v.ship_type {
        parts.push(ais_ship_type_pl(st).to_string());
    }
    if let (Some(lat), Some(lon)) = (v.lat, v.lon) {
        parts.push(format!("GEO:{:.5},{:.5}", lat, lon));
    }
    if let Some(sog) = v.sog_kn {
        parts.push(format!("SOG {:.1} kn", sog));
    }
    if let Some(cog) = v.cog_deg {
        parts.push(format!("Kurs {:.1}°", cog));
    }
    if let Some(hdg) = v.heading_deg {
        parts.push(format!("Dziób {}°", hdg));
    }
    if let Some(ns) = v.nav_status {
        parts.push(ais_nav_status_pl(ns).to_string());
    }
    if let Some(ref dest) = v.destination {
        parts.push(format!("Cel: {}", dest));
    }

    DigitalMessage::with_meta(
        "AIS",
        Some(title),
        v.destination.clone(),
        parts.join(" • "),
        None,
    )
}

pub fn verify_ais_hdlc_frame(bits: &[u8]) -> Option<Vec<u8>> {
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
    // Verify X.25 CRC-16 FCS (reflected 0x8408, init 0xFFFF -> valid residual 0xF0B8)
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
    // Strip 2-byte FCS -> ITU-R M.1371 MSB-first payload
    bytes.truncate(bytes.len() - 2);
    Some(bytes)
}

fn get_bits_u32(bytes: &[u8], start_bit: usize, len: usize) -> u32 {
    let mut v = 0u32;
    for i in 0..len {
        let idx = start_bit + i;
        let b = bytes.get(idx / 8).copied().unwrap_or(0);
        let bit = (b >> (7 - (idx % 8))) & 1;
        v = (v << 1) | (bit as u32);
    }
    v
}

fn get_bits_i32(bytes: &[u8], start_bit: usize, len: usize) -> i32 {
    let u = get_bits_u32(bytes, start_bit, len);
    let sign_bit = 1u32 << (len - 1);
    if (u & sign_bit) != 0 {
        let mask = !((1u32 << len) - 1);
        (u | mask) as i32
    } else {
        u as i32
    }
}

/// ITU-R M.1371 6-bit ASCII table (0..31 -> '@'..'_', 32..63 -> ' '..'?')
fn decode_ais_6bit_str(bytes: &[u8], start_bit: usize, num_chars: usize) -> String {
    let mut s = String::with_capacity(num_chars);
    for i in 0..num_chars {
        let code = get_bits_u32(bytes, start_bit + i * 6, 6) as u8;
        if code == 0 {
            break; // '@' terminator / padding
        }
        let ch = if code < 32 {
            (code + 64) as char
        } else {
            code as char
        };
        s.push(ch);
    }
    s.trim().trim_end_matches('@').trim().to_string()
}

fn ais_nav_status_pl(code: u8) -> &'static str {
    match code {
        0 => "W drodze (silnik)",
        1 => "Na kotwicy",
        2 => "Niekierowany",
        3 => "Ograniczona manewrowość",
        4 => "Ograniczony zanurzeniem",
        5 => "Przycumowany",
        6 => "Na mieliźnie",
        7 => "Połów ryb",
        8 => "Pod żaglami",
        14 => "AIS-SART (Alarm!)",
        _ => "Status nieokreślony",
    }
}

fn ais_ship_type_pl(code: u8) -> &'static str {
    match code {
        30 => "Kuter rybacki",
        31 | 32 | 52 => "Holownik",
        35 => "Okręt wojskowy",
        36 => "Żaglowiec / Jacht",
        37 => "Łódź rekreacyjna",
        40..=49 => "Jednostka szybka (HSC)",
        50 => "Pilotówka",
        51 => "SAR (Ratowniczy)",
        55 => "Straż przybrzeżna / Policja",
        60..=69 => "Statek pasażerski / Prom",
        70..=79 => "Statek towarowy / Kontenerowiec",
        80..=89 => "Tankowiec",
        _ => "Jednostka morska",
    }
}

// ============================================================================
// Unit Tests (Real End-to-End Synthetic Waveforms!)
// ============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    fn add_odd_parity(b: u8) -> u8 {
        let b7 = b & 0x7F;
        if (b7.count_ones() % 2) == 0 {
            b7 | 0x80
        } else {
            b7
        }
    }

    fn synth_acars_msk_audio(frame_bytes: &[u8], lead_silence: usize) -> Vec<f32> {
        // Prepend bit-sync 0xFF, 0xFF, '+', '*', SYN, SYN, SOH
        let mut wire = vec![0xFFu8, 0xFF, 0x2B, 0xAA, 0x16, 0x16, 0x01];
        wire.extend_from_slice(frame_bytes);
        wire.push(0x7F);

        let mut bits = Vec::new();
        for &byte in &wire {
            for k in 0..8 {
                bits.push((byte >> k) & 1);
            }
        }

        let mut audio = vec![0.0f32; lead_silence];
        let mut sym_hi = false;
        let mut phase = 0.0f32;
        for &bit in &bits {
            if bit == 0 {
                sym_hi = !sym_hi;
            }
            let freq = if sym_hi { 2400.0 } else { 1200.0 };
            for _ in 0..ACARS_SPB {
                audio.push(0.6 * phase.sin());
                phase = (phase + TAU * freq / 48_000.0) % TAU;
            }
        }
        audio.extend(vec![0.0f32; 200]);
        audio
    }

    #[test]
    fn test_acars_am_msk_2400bps_end_to_end_with_coords() {
        let mut body = Vec::new();
        // Mode '2', Reg '..SP-LVA' (7), ACK '!', Label '80', Block '1', STX, MsgNo 'M01A', Flight 'LO0381', text, ETX
        let payload = "2.SP-LVA!801\x02M01ALO0381POS N5210.4E02058.1 FL350\x03";
        for b in payload.bytes() {
            body.push(add_odd_parity(b));
        }
        let crc = acars_crc16(&body);
        let mut full = body.clone();
        full.extend_from_slice(&crc.to_le_bytes());

        // Arbitrary sample offset (7 samples!) proves 4-phase timing recovery works without alignment!
        let audio = synth_acars_msk_audio(&full, 37);
        let mut dec = AcarsNativeDecoder::new();
        let mut msgs = Vec::new();
        dec.process(&audio, &mut msgs);

        assert_eq!(msgs.len(), 1, "expected 1 decoded ACARS message, got {:?}", msgs);
        let m = &msgs[0];
        assert_eq!(m.protocol, "ACARS");
        assert!(m.text.contains("SP-LVA"), "missing registration: {}", m.text);
        assert!(m.text.contains("LO0381"), "missing flight: {}", m.text);
        assert!(m.text.contains("GEO:52.1733,20.9683"), "missing parsed GPS coords: {}", m.text);
    }

    fn put_bits(bytes: &mut [u8], start_bit: usize, len: usize, val: u32) {
        for i in 0..len {
            let bit = ((val >> (len - 1 - i)) & 1) as u8;
            let idx = start_bit + i;
            if bit != 0 {
                bytes[idx / 8] |= 1 << (7 - (idx % 8));
            }
        }
    }

    fn put_ais_6bit_str(bytes: &mut [u8], start_bit: usize, s: &str, width: usize) {
        let mut chars = s.chars();
        for i in 0..width {
            let ch = chars.next().unwrap_or(' ');
            let u = ch as u8;
            let code = if u >= 64 { u - 64 } else { u } & 0x3F;
            put_bits(bytes, start_bit + i * 6, 6, code as u32);
        }
    }

    fn synth_ais_gmsk_iq(payload: &[u8], lead_samples: usize) -> Vec<Complex32> {
        // Compute X.25 FCS
        let mut crc = 0xFFFFu16;
        for &b in payload {
            crc ^= b as u16;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0x8408;
                } else {
                    crc >>= 1;
                }
            }
        }
        let fcs = !crc;
        let mut frame = payload.to_vec();
        frame.push((fcs & 0xFF) as u8);
        frame.push((fcs >> 8) as u8);

        // Build HDLC bit stream with preamble + 0x7E + bit-stuffed body + 0x7E
        let mut bits = Vec::new();
        for _ in 0..24 {
            bits.push(1);
            bits.push(0);
        }
        for b in [0, 1, 1, 1, 1, 1, 1, 0] {
            bits.push(b);
        }
        let mut ones = 0u8;
        for &byte in &frame {
            for k in 0..8 {
                let bit = (byte >> k) & 1;
                bits.push(bit);
                if bit == 1 {
                    ones += 1;
                    if ones == 5 {
                        bits.push(0);
                        ones = 0;
                    }
                } else {
                    ones = 0;
                }
            }
        }
        for b in [0, 1, 1, 1, 1, 1, 1, 0] {
            bits.push(b);
        }

        // NRZI encode + 9600 bps GMSK FM modulation at 48 kSPS (5 samples/bit)
        let mut iq = vec![Complex32::new(1.0, 0.0); lead_samples];
        let mut nrzi = 0u8;
        let mut phase = 0.0f32;
        let dphi = TAU * 2400.0 / 48_000.0;
        for &b in &bits {
            if b == 0 {
                nrzi ^= 1;
            }
            let dir = if nrzi == 1 { 1.0 } else { -1.0 };
            for _ in 0..AIS_SPB {
                phase = (phase + dir * dphi).rem_euclid(TAU);
                iq.push(Complex32::new(phase.cos(), phase.sin()));
            }
        }
        iq.extend(vec![Complex32::new(1.0, 0.0); 40]);
        iq
    }

    #[test]
    fn test_ais_gmsk_9600_ship_name_and_position_merge() {
        let mmsi: u32 = 261001234;
        // 1. Type 5 Static packet (Name: DAR POMORZA, Callsign: SP2DAR, Type 36 = Sailing, Dest: GDYNIA)
        let mut p5 = vec![0u8; 53];
        put_bits(&mut p5, 0, 6, 5);
        put_bits(&mut p5, 8, 30, mmsi);
        put_ais_6bit_str(&mut p5, 70, "SP2DAR", 7);
        put_ais_6bit_str(&mut p5, 112, "DAR POMORZA", 20);
        put_bits(&mut p5, 232, 8, 36);
        put_ais_6bit_str(&mut p5, 302, "GDYNIA", 20);

        // 2. Type 1 Position report (54.5189°N, 18.5550°E, SOG 12.4 kt, COG 85.5°, Heading 86°)
        let mut p1 = vec![0u8; 21];
        put_bits(&mut p1, 0, 6, 1);
        put_bits(&mut p1, 8, 30, mmsi);
        put_bits(&mut p1, 38, 4, 8); // Under way sailing
        put_bits(&mut p1, 50, 10, 124); // 12.4 kn
        put_bits(&mut p1, 61, 28, (18.5550 * 600_000.0) as i32 as u32);
        put_bits(&mut p1, 89, 27, (54.5189 * 600_000.0) as i32 as u32);
        put_bits(&mut p1, 116, 12, 855); // 85.5 deg
        put_bits(&mut p1, 128, 9, 86); // 86 deg

        let mut iq = synth_ais_gmsk_iq(&p5, 13);
        iq.extend(synth_ais_gmsk_iq(&p1, 29));

        let mut dec = AisNativeDecoder::new();
        let mut msgs = Vec::new();
        dec.process(&iq, &mut msgs);

        assert_eq!(msgs.len(), 2, "expected 2 AIS packets, got {:?}", msgs);
        let pos_msg = &msgs[1];
        assert_eq!(pos_msg.protocol, "AIS");
        assert!(pos_msg.source.as_deref().unwrap_or("").contains("DAR POMORZA"));
        assert!(pos_msg.text.contains("GEO:54.51890,18.55500"), "text: {}", pos_msg.text);
        assert!(pos_msg.text.contains("SOG 12.4 kn"), "text: {}", pos_msg.text);
        assert!(pos_msg.text.contains("Kurs 85.5°"), "text: {}", pos_msg.text);
        assert!(pos_msg.text.contains("GDYNIA"), "text: {}", pos_msg.text);
    }
}
