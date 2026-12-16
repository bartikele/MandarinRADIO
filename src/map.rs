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
            let prev_hits = map.get(&key).map(|f| f.hits).unwrap_or(0);
            let entry = StationFix {
                callsign: key.clone(),
                protocol: msg.protocol.clone(),
                freq_hz,
                lat: (parsed.lat * 10_000.0).round() / 10_000.0,
                lon: (parsed.lon * 10_000.0).round() / 10_000.0,
                qth_grid: parsed
                    .grid
                    .unwrap_or_else(|| lat_lon_to_maidenhead(parsed.lat, parsed.lon)),
                altitude_m: parsed.altitude_m,
                via_path: msg.target.clone(),
                comment: parsed.comment,
                distance_km: dist,
                bearing_deg: brg,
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
            });
        }
    }

    // 2. Maidenhead QTH locator in FT8, WSPR, PSK31, RTTY, CW, M17, FreeDV, APRS comments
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
        });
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
    for tok in text.split_whitespace() {
        let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != '-');
        if (4..=10).contains(&clean.len())
            && clean.chars().any(|c| c.is_ascii_digit())
            && clean.chars().any(|c| c.is_ascii_alphabetic())
            && clean != "CQ"
            && maidenhead_to_lat_lon(clean).is_none()
        {
            return Some(clean.to_ascii_uppercase());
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
    }
}
