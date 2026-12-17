//! Amateur Radio & RF Station Map Tracker (APRS 2m, Maidenhead QTH for FT8/WSPR/M17/PSK/CW, ADS-B).
//!
//! Decodes geographic coordinates from received digital frames, computes Great-Circle distance (km)
//! and initial bearing (deg) relative to the Admin-configured server QTH, persists recent contacts
//! in `mandarinsdr_map_stations.json`, and broadcasts live updates over WebSocket.

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;
use tracing::info;

use crate::dsp::digital::DigitalMessage;

const MAP_STATIONS_FILE: &str = "mandarinsdr_map_stations.json";
const MAX_STORED_STATIONS: usize = 250;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StationFix {
    pub callsign: String,
    pub protocol: String,
    pub freq_hz: u64,
    pub lat: f64,
    pub lon: f64,
    pub qth_grid: String,
    pub altitude_m: Option<i32>,
    pub via_path: Option<String>,
    pub comment: String,
    pub distance_km: Option<f64>,
    pub bearing_deg: Option<f64>,
    pub last_seen_ms: u64,
    pub hits: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerQth {
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub name: String,
    pub grid: Option<String>,
}

pub struct MapStore {
    stations: RwLock<HashMap<String, StationFix>>,
    qth: RwLock<ServerQth>,
}

impl MapStore {
    pub fn load_or_new(lat: Option<f64>, lon: Option<f64>, name: String) -> Self {
        let grid = match (lat, lon) {
            (Some(la), Some(lo)) => Some(lat_lon_to_maidenhead(la, lo)),
            _ => None,
        };
        let qth = ServerQth { lat, lon, name, grid };

        let mut map: HashMap<String, StationFix> = if Path::new(MAP_STATIONS_FILE).is_file() {
            std::fs::read_to_string(MAP_STATIONS_FILE)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<StationFix>>(&s).ok())
                .map(|v| v.into_iter().map(|f| (f.callsign.clone(), f)).collect())
                .unwrap_or_default()
        } else {
            HashMap::new()
        };

        if let (Some(sla), Some(slo)) = (qth.lat, qth.lon) {
            for fix in map.values_mut() {
                fix.distance_km = Some(round1(haversine_km(sla, slo, fix.lat, fix.lon)));
                fix.bearing_deg = Some(round1(initial_bearing_deg(sla, slo, fix.lat, fix.lon)));
            }
        }
        if !map.is_empty() {
            info!(
                "Loaded {} mapped RF stations from {}",
                map.len(),
                MAP_STATIONS_FILE
            );
        }

        Self {
            stations: RwLock::new(map),
            qth: RwLock::new(qth),
        }
    }

    pub fn get_qth(&self) -> ServerQth {
        self.qth.read().clone()
    }

    /// Erases all mapped stations and resets receiver QTH location (Danger Zone Reconfigure).
    pub fn reset_all(&self, events_tx: &broadcast::Sender<serde_json::Value>) {
        {
            let mut map = self.stations.write();
            map.clear();
        }
        let empty_qth = ServerQth {
            lat: None,
            lon: None,
            name: "RadioServer QTH".to_string(),
            grid: None,
        };
        *self.qth.write() = empty_qth.clone();
        let _ = std::fs::remove_file(MAP_STATIONS_FILE);
        let _ = events_tx.send(serde_json::json!({
            "type": "map_state",
            "qth": empty_qth,
            "stations": [],
        }));
    }

    pub fn set_qth(
        &self,
        lat: Option<f64>,
        lon: Option<f64>,
        name: String,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) -> ServerQth {
        let grid = match (lat, lon) {
            (Some(la), Some(lo)) => Some(lat_lon_to_maidenhead(la, lo)),
            _ => None,
        };
        let new_qth = ServerQth { lat, lon, name, grid };
        *self.qth.write() = new_qth.clone();

        {
            let mut map = self.stations.write();
            for fix in map.values_mut() {
                if let (Some(sla), Some(slo)) = (new_qth.lat, new_qth.lon) {
                    fix.distance_km = Some(round1(haversine_km(sla, slo, fix.lat, fix.lon)));
                    fix.bearing_deg = Some(round1(initial_bearing_deg(sla, slo, fix.lat, fix.lon)));
                } else {
                    fix.distance_km = None;
                    fix.bearing_deg = None;
                }
            }
            save_map(&map);
        }

        let _ = events_tx.send(serde_json::json!({
            "type": "map_state",
            "qth": new_qth,
            "stations": self.list_stations(),
        }));
        new_qth
    }

    pub fn list_stations(&self) -> Vec<StationFix> {
        let mut list: Vec<StationFix> = self.stations.read().values().cloned().collect();
        list.sort_by(|a, b| b.last_seen_ms.cmp(&a.last_seen_ms));
        list
    }

    pub fn clear(&self, events_tx: &broadcast::Sender<serde_json::Value>) {
        self.stations.write().clear();
        let _ = std::fs::write(MAP_STATIONS_FILE, "[]");
        let _ = events_tx.send(serde_json::json!({
            "type": "map_state",
            "qth": self.get_qth(),
            "stations": Vec::<StationFix>::new(),
        }));
    }

    /// Inspects any decoded `DigitalMessage` (APRS, FT8, WSPR, M17, PSK31, RTTY, CW, etc.)
    /// and if it contains a valid geographic position or Maidenhead QTH locator, records it
    /// on the map and broadcasts it live!
    pub fn ingest_digital_message(
        &self,
        msg: &DigitalMessage,
        freq_hz: u64,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) -> Option<StationFix> {
        let parsed = parse_position_from_message(msg)?;
        let qth = self.qth.read().clone();
        let (dist, brg) = match (qth.lat, qth.lon) {
            (Some(sla), Some(slo)) => (
                Some(round1(haversine_km(sla, slo, parsed.lat, parsed.lon))),
                Some(round1(initial_bearing_deg(sla, slo, parsed.lat, parsed.lon))),
            ),
            _ => (None, None),
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let key = parsed.callsign.to_ascii_uppercase();
        let fix = {
            let mut map = self.stations.write();
            let prev = map.get(&key).cloned();
            let prev_hits = prev.as_ref().map(|f| f.hits).unwrap_or(0);
            // Never overwrite an exact Maidenhead/APRS fix with an approximate DXCC centroid!
            let keep_prev_coords = parsed.is_approx
                && prev
                    .as_ref()
                    .map(|p| !p.comment.contains("[~DXCC"))
                    .unwrap_or(false);
            let (final_lat, final_lon, final_grid, final_dist, final_brg) = if keep_prev_coords {
                let p = prev.unwrap();
                (p.lat, p.lon, p.qth_grid, p.distance_km, p.bearing_deg)
            } else {
                (
                    (parsed.lat * 10_000.0).round() / 10_000.0,
                    (parsed.lon * 10_000.0).round() / 10_000.0,
                    parsed
                        .grid
                        .unwrap_or_else(|| lat_lon_to_maidenhead(parsed.lat, parsed.lon)),
                    dist,
                    brg,
                )
            };
            let entry = StationFix {
                callsign: key.clone(),
                protocol: msg.protocol.clone(),
                freq_hz,
                lat: final_lat,
                lon: final_lon,
                qth_grid: final_grid,
                altitude_m: parsed.altitude_m,
                via_path: msg.target.clone(),
                comment: parsed.comment,
                distance_km: final_dist,
                bearing_deg: final_brg,
                last_seen_ms: now_ms,
                hits: prev_hits + 1,
            };
            map.insert(key, entry.clone());

            // Evict oldest entries if above cap
            if map.len() > MAX_STORED_STATIONS {
                if let Some(oldest_k) = map
                    .iter()
                    .min_by_key(|(_, v)| v.last_seen_ms)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_k);
                }
            }
            save_map(&map);
            entry
        };

        let _ = events_tx.send(serde_json::json!({
            "type": "map_fix",
            "fix": fix,
        }));
        Some(fix)
    }
}

fn save_map(map: &HashMap<String, StationFix>) {
    let list: Vec<&StationFix> = map.values().collect();
    if let Ok(json) = serde_json::to_string_pretty(&list) {
        let _ = std::fs::write(MAP_STATIONS_FILE, json);
    }
}

struct ParsedPos {
    callsign: String,
    lat: f64,
    lon: f64,
    grid: Option<String>,
    altitude_m: Option<i32>,
    comment: String,
    is_approx: bool,
}

fn parse_position_from_message(msg: &DigitalMessage) -> Option<ParsedPos> {
    if msg.kind != "decode" {
        return None;
    }

    // 1. APRS position packets (uncompressed, compressed Base91, objects)
    if msg.protocol.eq_ignore_ascii_case("APRS") {
        if let Some((lat, lon, alt_m, comment, obj_name)) = parse_aprs_position(&msg.text) {
            let call = obj_name
                .or_else(|| msg.source.clone())
                .unwrap_or_else(|| "APRS".to_string());
            return Some(ParsedPos {
                callsign: call,
                lat,
                lon,
                grid: None,
                altitude_m: alt_m,
                comment,
                is_approx: false,
            });
        }
    }

    // 2. Maidenhead QTH locator in FT8, FT4, WSPR, PSK31, RTTY, CW, M17, FreeDV, APRS comments
    if let Some((lat, lon, grid)) = extract_maidenhead_from_text(&msg.text) {
        let call = msg
            .source
            .clone()
            .or_else(|| extract_callsign_from_text(&msg.text))
            .unwrap_or_else(|| format!("{}@{}", msg.protocol, grid));
        return Some(ParsedPos {
            callsign: call,
            lat,
            lon,
            grid: Some(grid),
            altitude_m: None,
            comment: msg.text.chars().take(120).collect(),
            is_approx: false,
        });
    }

    // 3. ITU Amateur Callsign Prefix -> Country/DXCC centroid fallback for RTTY, FT8, FT4, CW, PSK31
    // (Allows plotting RTTY/FT8/FT4 stations on the map even when they send a report or CQ without a grid!)
    let proto_u = msg.protocol.to_ascii_uppercase();
    if matches!(proto_u.as_str(), "RTTY" | "FT8" | "FT4" | "WSPR" | "PSK31" | "CW") {
        let call = msg
            .source
            .clone()
            .or_else(|| extract_callsign_from_text(&msg.text));
        if let Some(call) = call {
            if let Some((lat, lon, country)) = lookup_dxcc_by_callsign(&call) {
                let base_comment: String = msg.text.chars().take(90).collect();
                return Some(ParsedPos {
                    callsign: call,
                    lat,
                    lon,
                    grid: None,
                    altitude_m: None,
                    comment: format!("{} [~DXCC: {}]", base_comment, country),
                    is_approx: true,
                });
            }
        }
    }

    None
}

/// Parses standard APRS position payloads:
/// - `!DDMM.mmN/DDDMM.mmE...` or `=DDMM.mmN/...`
/// - `/HHMMSShDDMM.mmN/...` or `@HHMMSShDDMM.mmN/...`
/// - `;OBJECT   *HHMMSShDDMM.mmN/...`
/// - Compressed Base91: `!/YYYYXXXX$csT`
pub fn parse_aprs_position(info: &str) -> Option<(f64, f64, Option<i32>, String, Option<String>)> {
    let b = info.as_bytes();
    if b.len() < 14 {
        return None;
    }

    let mut obj_name: Option<String> = None;
    let body: &str = match b[0] {
        b'!' | b'=' => &info[1..],
        b'/' | b'@' => {
            if info.len() < 8 {
                return None;
            }
            &info[8..] // skip 7-char timestamp (HHMMSSh / DDHHMMz)
        }
        b';' => {
            // APRS Object: `;` + 9-char name + `*` or `_` + 7-char timestamp + position
            if info.len() < 18 {
                return None;
            }
            let name = info[1..10].trim();
            if !name.is_empty() {
                obj_name = Some(name.to_string());
            }
            &info[18..]
        }
        _ => return None,
    };

    let bb = body.as_bytes();
    if bb.len() < 10 {
        return None;
    }

    // Extract optional altitude `/A=xxxxxx` (feet -> meters)
    let alt_m = info.find("/A=").and_then(|pos| {
        info.get(pos + 3..pos + 9)
            .and_then(|s| s.parse::<i32>().ok())
            .map(|ft| (ft as f64 * 0.3048).round() as i32)
    });

    // Case A: Uncompressed DDMM.mmN / DDDMM.mmE (19 bytes minimum: 8 lat + 1 sym_tbl + 9 lon + 1 sym_code)
    if bb.len() >= 19 && bb[0].is_ascii_digit() && bb[1].is_ascii_digit() && bb[4] == b'.' {
        let lat_deg: f64 = body[0..2].parse().ok()?;
        let lat_min: f64 = body[2..7].parse().ok()?;
        let lat_hemi = bb[7];
        let mut lat = lat_deg + lat_min / 60.0;
        match lat_hemi {
            b'N' | b'n' => {}
            b'S' | b's' => lat = -lat,
            _ => return None,
        }

        if bb[14] != b'.' {
            return None;
        }
        let lon_deg: f64 = body[9..12].parse().ok()?;
        let lon_min: f64 = body[12..17].parse().ok()?;
        let lon_hemi = bb[17];
        let mut lon = lon_deg + lon_min / 60.0;
        match lon_hemi {
            b'E' | b'e' => {}
            b'W' | b'w' => lon = -lon,
            _ => return None,
        }

        if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
            let comment = body.get(19..).unwrap_or("").trim().chars().take(120).collect();
            return Some((lat, lon, alt_m, comment, obj_name));
        }
    }

    // Case B: Compressed Base91 (`/YYYYXXXX$csT`, 13 bytes)
    if bb.len() >= 13 && matches!(bb[0], b'/' | b'\\' | b'A'..=b'Z' | b'0'..=b'9') {
        let y = &bb[1..5];
        let x = &bb[5..9];
        if y.iter().chain(x.iter()).all(|&c| (33..=124).contains(&c)) {
            let yv = (y[0] - 33) as f64 * 753_571.0
                + (y[1] - 33) as f64 * 8_281.0
                + (y[2] - 33) as f64 * 91.0
                + (y[3] - 33) as f64;
            let xv = (x[0] - 33) as f64 * 753_571.0
                + (x[1] - 33) as f64 * 8_281.0
                + (x[2] - 33) as f64 * 91.0
                + (x[3] - 33) as f64;
            let lat = 90.0 - yv / 380_926.0;
            let lon = -180.0 + xv / 190_463.0;
            if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
                let comment = body.get(13..).unwrap_or("").trim().chars().take(120).collect();
                return Some((lat, lon, alt_m, comment, obj_name));
            }
        }
    }

    None
}

/// Converts a 4- or 6-character Maidenhead QTH locator (e.g. "JO82", "JO82lj") to center `(lat, lon)`.
pub fn maidenhead_to_lat_lon(grid: &str) -> Option<(f64, f64)> {
    let b = grid.as_bytes();
    if b.len() != 4 && b.len() != 6 {
        return None;
    }
    let f1 = b[0].to_ascii_uppercase();
    let f2 = b[1].to_ascii_uppercase();
    if !(b'A'..=b'R').contains(&f1) || !(b'A'..=b'R').contains(&f2) {
        return None;
    }
    if !b[2].is_ascii_digit() || !b[3].is_ascii_digit() {
        return None;
    }
    // Reject common non-grid ham tokens like "RR73"
    if f1 == b'R' && f2 == b'R' && b[2] == b'7' && b[3] == b'3' {
        return None;
    }

    let mut lon = -180.0 + (f1 - b'A') as f64 * 20.0 + (b[2] - b'0') as f64 * 2.0;
    let mut lat = -90.0 + (f2 - b'A') as f64 * 10.0 + (b[3] - b'0') as f64 * 1.0;

    if b.len() == 6 {
        let s1 = b[4].to_ascii_lowercase();
        let s2 = b[5].to_ascii_lowercase();
        if !(b'a'..=b'x').contains(&s1) || !(b'a'..=b'x').contains(&s2) {
            return None;
        }
        lon += (s1 - b'a') as f64 * (2.0 / 24.0) + (1.0 / 24.0);
        lat += (s2 - b'a') as f64 * (1.0 / 24.0) + (0.5 / 24.0);
    } else {
        lon += 1.0;
        lat += 0.5;
    }
    Some((lat, lon))
}

/// Converts `(lat, lon)` into a 6-character Maidenhead QTH locator (e.g. `JO82lj`).
pub fn lat_lon_to_maidenhead(lat: f64, lon: f64) -> String {
    let adj_lon = (lon + 180.0).clamp(0.0, 359.9999);
    let adj_lat = (lat + 90.0).clamp(0.0, 179.9999);

    let f1 = (adj_lon / 20.0) as u8;
    let f2 = (adj_lat / 10.0) as u8;
    let s1 = ((adj_lon % 20.0) / 2.0) as u8;
    let s2 = (adj_lat % 10.0) as u8;
    let sub1 = (((adj_lon % 2.0) / (2.0 / 24.0)) as u8).min(23);
    let sub2 = (((adj_lat % 1.0) / (1.0 / 24.0)) as u8).min(23);

    format!(
        "{}{}{}{}{}{}",
        (b'A' + f1) as char,
        (b'A' + f2) as char,
        (b'0' + s1) as char,
        (b'0' + s2) as char,
        (b'a' + sub1) as char,
        (b'a' + sub2) as char,
    )
}

pub fn extract_maidenhead_from_text(text: &str) -> Option<(f64, f64, String)> {
    // Prefer 6-char grids over 4-char grids
    let mut best_4: Option<(f64, f64, String)> = None;
    for raw_tok in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        if raw_tok.len() == 6 {
            if let Some((lat, lon)) = maidenhead_to_lat_lon(raw_tok) {
                return Some((lat, lon, format!("{}{}", raw_tok[0..4].to_ascii_uppercase(), raw_tok[4..6].to_ascii_lowercase())));
            }
        } else if raw_tok.len() == 4 && best_4.is_none() {
            // Require uppercase field letters for 4-char grid to avoid false hits in plain prose
            let b = raw_tok.as_bytes();
            if b[0].is_ascii_uppercase() && b[1].is_ascii_uppercase() {
                if let Some((lat, lon)) = maidenhead_to_lat_lon(raw_tok) {
                    best_4 = Some((lat, lon, raw_tok.to_ascii_uppercase()));
                }
            }
        }
    }
    best_4
}

fn extract_callsign_from_text(text: &str) -> Option<String> {
    let toks: Vec<&str> = text
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != '-'))
        .filter(|t| !t.is_empty())
        .collect();
    let is_call = |clean: &str| {
        (3..=10).contains(&clean.len())
            && clean.chars().any(|c| c.is_ascii_digit())
            && clean.chars().any(|c| c.is_ascii_alphabetic())
            && !clean.eq_ignore_ascii_case("CQ")
            && !clean.eq_ignore_ascii_case("DE")
            && !clean.eq_ignore_ascii_case("RR73")
            && !clean.eq_ignore_ascii_case("RTTY")
            && maidenhead_to_lat_lon(clean).is_none()
    };
    // Prefer token right after "DE" (RTTY/CW/PSK31) or 2nd callsign in FT8/FT4 "<DST> <SRC> <GRID>"
    for w in toks.windows(2) {
        if w[0].eq_ignore_ascii_case("DE") && is_call(w[1]) {
            return Some(w[1].to_ascii_uppercase());
        }
    }
    if toks.len() >= 2 && is_call(toks[0]) && is_call(toks[1]) {
        return Some(toks[1].to_ascii_uppercase());
    }
    for clean in toks {
        if is_call(clean) {
            return Some(clean.to_ascii_uppercase());
        }
    }
    None
}

/// Maps standard ITU amateur radio callsign prefixes to approximate DXCC country center coordinates.
/// Used as a fallback for RTTY/FT8/FT4/CW/PSK31 when a station transmits its callsign without a grid locator.
pub fn lookup_dxcc_by_callsign(call: &str) -> Option<(f64, f64, &'static str)> {
    // Strip portable prefixes/suffixes (take base callsign with longest prefix match)
    let upper = call.trim().to_ascii_uppercase();
    let base = upper
        .split('/')
        .max_by_key(|p| p.len())
        .unwrap_or(&upper);
    if base.len() < 3 || !base.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }

    // 2-character prefixes first (more specific), then 1-character prefixes
    const PREFIXES: &[(&str, f64, f64, &str)] = &[
        // Poland (with regional SP1-SP9 rough hints + general)
        ("SP1", 53.43, 14.55, "Polska (Zachodniopomorskie)"),
        ("SP2", 54.35, 18.65, "Polska (Pomorskie)"),
        ("SP3", 52.41, 16.93, "Polska (Wielkopolska)"),
        ("SP4", 53.78, 20.49, "Polska (Warmia-Mazury)"),
        ("SP5", 52.23, 21.01, "Polska (Mazowsze)"),
        ("SP6", 51.11, 17.03, "Polska (Dolny Śląsk)"),
        ("SP7", 51.76, 19.46, "Polska (Łódzkie/Świętokrzyskie)"),
        ("SP8", 50.04, 22.00, "Polska (Podkarpacie/Lubelskie)"),
        ("SP9", 50.26, 19.02, "Polska (Śląsk/Małopolska)"),
        ("SP", 52.07, 19.48, "Polska"),
        ("SQ", 52.07, 19.48, "Polska"),
        ("SO", 52.07, 19.48, "Polska"),
        ("SN", 52.07, 19.48, "Polska"),
        ("HF", 52.07, 19.48, "Polska"),
        ("3Z", 52.07, 19.48, "Polska"),
        // Europe
        ("DL", 51.16, 10.45, "Niemcy"),
        ("DA", 51.16, 10.45, "Niemcy"),
        ("DB", 51.16, 10.45, "Niemcy"),
        ("DC", 51.16, 10.45, "Niemcy"),
        ("DD", 51.16, 10.45, "Niemcy"),
        ("DF", 51.16, 10.45, "Niemcy"),
        ("DG", 51.16, 10.45, "Niemcy"),
        ("DH", 51.16, 10.45, "Niemcy"),
        ("DJ", 51.16, 10.45, "Niemcy"),
        ("DK", 51.16, 10.45, "Niemcy"),
        ("DM", 51.16, 10.45, "Niemcy"),
        ("DO", 51.16, 10.45, "Niemcy"),
        ("OK", 49.82, 15.47, "Czechy"),
        ("OL", 49.82, 15.47, "Czechy"),
        ("OM", 48.67, 19.70, "Słowacja"),
        ("OE", 47.52, 14.55, "Austria"),
        ("HB", 46.82, 8.23, "Szwajcaria"),
        ("PA", 52.13, 5.29, "Holandia"),
        ("PB", 52.13, 5.29, "Holandia"),
        ("PC", 52.13, 5.29, "Holandia"),
        ("PD", 52.13, 5.29, "Holandia"),
        ("PE", 52.13, 5.29, "Holandia"),
        ("PH", 52.13, 5.29, "Holandia"),
        ("ON", 50.50, 4.47, "Belgia"),
        ("OO", 50.50, 4.47, "Belgia"),
        ("LX", 49.82, 6.13, "Luksemburg"),
        ("EA", 40.46, -3.75, "Hiszpania"),
        ("EB", 40.46, -3.75, "Hiszpania"),
        ("EC", 40.46, -3.75, "Hiszpania"),
        ("CT", 39.40, -8.22, "Portugalia"),
        ("SM", 60.13, 18.64, "Szwecja"),
        ("SA", 60.13, 18.64, "Szwecja"),
        ("LA", 60.47, 8.47, "Norwegia"),
        ("LB", 60.47, 8.47, "Norwegia"),
        ("OH", 61.92, 25.75, "Finlandia"),
        ("OZ", 56.26, 9.50, "Dania"),
        ("OU", 56.26, 9.50, "Dania"),
        ("HA", 47.16, 19.50, "Węgry"),
        ("HG", 47.16, 19.50, "Węgry"),
        ("YO", 45.94, 24.97, "Rumunia"),
        ("LZ", 42.73, 25.49, "Bułgaria"),
        ("9A", 45.10, 15.20, "Chorwacja"),
        ("S5", 46.15, 14.99, "Słowenia"),
        ("YU", 44.02, 21.01, "Serbia"),
        ("SV", 39.07, 21.82, "Grecja"),
        ("LY", 55.17, 23.88, "Litwa"),
        ("YL", 56.88, 24.60, "Łotwa"),
        ("ES", 58.60, 25.01, "Estonia"),
        ("UR", 48.38, 31.17, "Ukraina"),
        ("US", 48.38, 31.17, "Ukraina"),
        ("UT", 48.38, 31.17, "Ukraina"),
        ("UW", 48.38, 31.17, "Ukraina"),
        ("UX", 48.38, 31.17, "Ukraina"),
        ("UY", 48.38, 31.17, "Ukraina"),
        ("EU", 53.71, 27.95, "Białoruś"),
        ("EW", 53.71, 27.95, "Białoruś"),
        ("UA", 55.75, 37.62, "Rosja"),
        ("RA", 55.75, 37.62, "Rosja"),
        ("RN", 55.75, 37.62, "Rosja"),
        ("RU", 55.75, 37.62, "Rosja"),
        ("RV", 55.75, 37.62, "Rosja"),
        ("RW", 55.75, 37.62, "Rosja"),
        ("EI", 53.14, -7.69, "Irlandia"),
        ("GM", 56.49, -4.20, "Szkocja"),
        ("GW", 52.13, -3.78, "Walia"),
        ("2E", 52.35, -1.17, "Wielka Brytania"),
        ("TA", 38.96, 35.24, "Turcja"),
        ("4X", 31.05, 34.85, "Izrael"),
        ("IZ", 41.87, 12.57, "Włochy"),
        ("IU", 41.87, 12.57, "Włochy"),
        ("IK", 41.87, 12.57, "Włochy"),
        ("IW", 41.87, 12.57, "Włochy"),
        // World
        ("VE", 56.13, -106.35, "Kanada"),
        ("VA", 56.13, -106.35, "Kanada"),
        ("JA", 36.20, 138.25, "Japonia"),
        ("JH", 36.20, 138.25, "Japonia"),
        ("JR", 36.20, 138.25, "Japonia"),
        ("JF", 36.20, 138.25, "Japonia"),
        ("JG", 36.20, 138.25, "Japonia"),
        ("JI", 36.20, 138.25, "Japonia"),
        ("JJ", 36.20, 138.25, "Japonia"),
        ("JK", 36.20, 138.25, "Japonia"),
        ("JL", 36.20, 138.25, "Japonia"),
        ("JM", 36.20, 138.25, "Japonia"),
        ("JN", 36.20, 138.25, "Japonia"),
        ("JO", 36.20, 138.25, "Japonia"),
        ("JP", 36.20, 138.25, "Japonia"),
        ("JQ", 36.20, 138.25, "Japonia"),
        ("JS", 36.20, 138.25, "Japonia"),
        ("PY", -14.24, -51.93, "Brazylia"),
        ("LU", -38.42, -63.62, "Argentyna"),
        ("VK", -25.27, 133.78, "Australia"),
        ("ZL", -40.90, 174.89, "Nowa Zelandia"),
        ("ZS", -30.56, 22.94, "RPA"),
        ("VU", 20.59, 78.96, "Indie"),
        ("BY", 35.86, 104.20, "Chiny"),
        ("BG", 35.86, 104.20, "Chiny"),
        ("HL", 35.91, 127.77, "Korea Płd."),
        // 1-char ITU allocations (matched last!)
        ("G", 52.35, -1.17, "Wielka Brytania"),
        ("M", 52.35, -1.17, "Wielka Brytania"),
        ("F", 46.23, 2.21, "Francja"),
        ("I", 41.87, 12.57, "Włochy"),
        ("W", 39.83, -98.58, "USA"),
        ("K", 39.83, -98.58, "USA"),
        ("N", 39.83, -98.58, "USA"),
    ];

    for &(pfx, lat, lon, country) in PREFIXES {
        if base.starts_with(pfx) {
            // For 1-letter prefixes (G/M/F/I/W/K/N), require next char to be a digit
            if pfx.len() == 1 {
                if base.as_bytes().get(1).map(|b| b.is_ascii_digit()).unwrap_or(false) {
                    return Some((lat, lon, country));
                }
            } else {
                return Some((lat, lon, country));
            }
        }
    }
    None
}

/// Great-circle Haversine distance in kilometers.
pub fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const R: f64 = 6371.0088;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let r1 = lat1.to_radians();
    let r2 = lat2.to_radians();
    let a = (dlat * 0.5).sin().powi(2) + r1.cos() * r2.cos() * (dlon * 0.5).sin().powi(2);
    2.0 * R * a.sqrt().atan2((1.0 - a).max(0.0).sqrt())
}

/// Initial great-circle azimuth bearing (0..360 deg) from `(lat1, lon1)` toward `(lat2, lon2)`.
pub fn initial_bearing_deg(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r1 = lat1.to_radians();
    let r2 = lat2.to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let y = dlon.sin() * r2.cos();
    let x = r1.cos() * r2.sin() - r1.sin() * r2.cos() * dlon.cos();
    (y.atan2(x).to_degrees() + 360.0) % 360.0
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_aprs_maidenhead_and_distance() {
        // Poznań -> Warszawa (~278 km, ~92 deg E)
        let d = haversine_km(52.4064, 16.9252, 52.2297, 21.0122);
        assert!((d - 278.0).abs() < 4.0, "got distance {}", d);
        let brg = initial_bearing_deg(52.4064, 16.9252, 52.2297, 21.0122);
        assert!(brg > 85.0 && brg < 100.0, "got bearing {}", brg);

        // Maidenhead roundtrip
        let grid = lat_lon_to_maidenhead(52.4064, 16.9252);
        assert_eq!(grid, "JO82lj");
        let (la, lo) = maidenhead_to_lat_lon("JO82lj").unwrap();
        assert!((la - 52.4064).abs() < 0.05 && (lo - 16.9252).abs() < 0.08);

        // Uncompressed APRS packet
        let (alat, alon, alt, comment, _) =
            parse_aprs_position("!5224.38N/01655.51E>Poznan 2m /A=000300").unwrap();
        assert!((alat - 52.4063).abs() < 0.01);
        assert!((alon - 16.9252).abs() < 0.01);
        assert_eq!(alt, Some(91));
        assert!(comment.contains("Poznan"));

        // Maidenhead extraction in FT8 text (must ignore RR73!)
        assert!(extract_maidenhead_from_text("SP3ABC DL1XYZ RR73").is_none());
        let (_, _, g) = extract_maidenhead_from_text("CQ SP3ABC JO82").unwrap();
        assert_eq!(g, "JO82");

        // RTTY callsign-only DXCC fallback + RTTY with Maidenhead grid!
        let rtty_grid = DigitalMessage::with_meta("RTTY", Some("SP9MDR".into()), None, "CQ DE SP9MDR JO90 K", None);
        let pos_grid = parse_position_from_message(&rtty_grid).expect("RTTY grid fix");
        assert_eq!(pos_grid.callsign, "SP9MDR");
        assert!(!pos_grid.is_approx);
        assert_eq!(pos_grid.grid.as_deref(), Some("JO90"));

        let rtty_dxcc = DigitalMessage::with_meta("RTTY", Some("DL1XYZ".into()), None, "CQ TEST DE DL1XYZ K", None);
        let pos_dxcc = parse_position_from_message(&rtty_dxcc).expect("RTTY DXCC fallback fix");
        assert_eq!(pos_dxcc.callsign, "DL1XYZ");
        assert!(pos_dxcc.is_approx);
        assert!(pos_dxcc.comment.contains("Niemcy"));
    }
}
