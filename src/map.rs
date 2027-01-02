//! Amateur Radio & RF Station Map Tracker (APRS 2m, Maidenhead QTH for FT8/WSPR/M17/PSK/CW, ADS-B).
//!
//! Decodes geographic coordinates from received digital frames, computes Great-Circle distance (km)
//! and initial bearing (deg) relative to the Admin-configured server QTH, persists recent contacts
//! in `mandarinsdr_map_stations.json`, and broadcasts live updates over WebSocket.

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;
use tracing::{debug, info};

use crate::dsp::digital::DigitalMessage;

const MAP_STATIONS_FILE: &str = "mandarinsdr_map_stations.json";
const MAX_STORED_STATIONS: usize = 250;

fn default_true() -> bool {
    true
}

fn default_unverified() -> String {
    "unverified".to_string()
}

#[derive(Debug, Clone)]
struct CachedVerify {
    found: bool,
    source: String,
    detail: String,
    lat: Option<f64>,
    lon: Option<f64>,
    grid: Option<String>,
    checked_at_ms: u64,
    ttl_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AprsTelemetryDefs {
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub units: Vec<String>,
    /// Up to 5 channels of (a, b, c) quadratic coefficients: val = a*v^2 + b*v + c
    #[serde(default)]
    pub eqns: Vec<[f64; 3]>,
    #[serde(default)]
    pub raw_values: Vec<f64>,
    #[serde(default)]
    pub raw_seq: Option<u16>,
    #[serde(default)]
    pub raw_bits: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryChannelVal {
    pub label: String,
    pub value: f64,
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AprsTelemetry {
    pub seq: u16,
    pub timestamp_ms: u64,
    pub channels: Vec<TelemetryChannelVal>,
    #[serde(default)]
    pub bits: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AprsWeather {
    pub temp_c: Option<f32>,
    pub humidity_pct: Option<u8>,
    pub pressure_hpa: Option<f32>,
    pub wind_dir_deg: Option<u16>,
    pub wind_ms: Option<f32>,
    pub wind_gust_ms: Option<f32>,
    pub rain_1h_mm: Option<f32>,
    pub rain_24h_mm: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StationFix {
    pub callsign: String,
    pub protocol: String,
    pub freq_hz: u64,
    #[serde(default = "default_true")]
    pub has_position: bool,
    pub lat: f64,
    pub lon: f64,
    pub qth_grid: String,
    pub altitude_m: Option<i32>,
    pub via_path: Option<String>,
    pub comment: String,
    #[serde(default)]
    pub status_text: String,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub symbol_name: String,
    #[serde(default)]
    pub voltage_v: Option<f32>,
    #[serde(default)]
    pub weather: Option<AprsWeather>,
    #[serde(default)]
    pub telemetry: Option<AprsTelemetry>,
    #[serde(default)]
    pub telemetry_defs: Option<AprsTelemetryDefs>,
    #[serde(default)]
    pub track: Vec<[f64; 2]>,
    pub distance_km: Option<f64>,
    pub bearing_deg: Option<f64>,
    #[serde(default)]
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
    pub hits: u32,
    /// Station verification level: `"verified"`, `"rf_ok"`, or `"unverified"`.
    #[serde(default = "default_unverified")]
    pub verify_status: String,
    /// Verification authority / method (e.g. `"RadioID"`, `"HamDB"`, `"adsbdb"`, `"RF CRC"`, `"AIS/MMSI"`, `"Admin"`).
    #[serde(default)]
    pub verify_source: String,
    /// Extra verified registry / RF summary (operator name, QTH, aircraft type, hit confirmation).
    #[serde(default)]
    pub verify_detail: String,
    /// Timestamp (ms) when verification was last confirmed.
    #[serde(default)]
    pub verified_at_ms: u64,
    /// Optional explicit Admin override (`Some(true)` = confirmed real, `Some(false)` = marked unverified/suspicious).
    #[serde(default)]
    pub manual_verified: Option<bool>,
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
    verify_cache: RwLock<HashMap<String, CachedVerify>>,
    verify_in_flight: RwLock<HashSet<String>>,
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
                if fix.first_seen_ms == 0 {
                    fix.first_seen_ms = fix.last_seen_ms;
                }
                if fix.has_position {
                    fix.distance_km = Some(round1(haversine_km(sla, slo, fix.lat, fix.lon)));
                    fix.bearing_deg = Some(round1(initial_bearing_deg(sla, slo, fix.lat, fix.lon)));
                }
                apply_rf_verification(fix);
            }
        } else {
            for fix in map.values_mut() {
                if fix.first_seen_ms == 0 {
                    fix.first_seen_ms = fix.last_seen_ms;
                }
                apply_rf_verification(fix);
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
            verify_cache: RwLock::new(HashMap::new()),
            verify_in_flight: RwLock::new(HashSet::new()),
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
                if fix.has_position {
                    if let (Some(sla), Some(slo)) = (new_qth.lat, new_qth.lon) {
                        fix.distance_km = Some(round1(haversine_km(sla, slo, fix.lat, fix.lon)));
                        fix.bearing_deg = Some(round1(initial_bearing_deg(sla, slo, fix.lat, fix.lon)));
                    } else {
                        fix.distance_km = None;
                        fix.bearing_deg = None;
                    }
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

    /// Admin manual verification toggle (`Some(true)` = Verified, `Some(false)` = Unverified, `None` = Auto).
    pub fn set_manual_verification(
        &self,
        callsign: &str,
        verified: Option<bool>,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) -> Option<StationFix> {
        let key = callsign.trim().to_ascii_uppercase();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let updated = {
            let mut map = self.stations.write();
            let entry = map.get_mut(&key)?;
            entry.manual_verified = verified;
            match verified {
                Some(true) => {
                    entry.verify_status = "verified".to_string();
                    entry.verify_source = "Admin".to_string();
                    if entry.verify_detail.is_empty() {
                        entry.verify_detail = "Potwierdzone ręcznie przez administratora".to_string();
                    }
                    entry.verified_at_ms = now_ms;
                }
                Some(false) => {
                    entry.verify_status = "unverified".to_string();
                    entry.verify_source = "Admin".to_string();
                    entry.verify_detail = "Oznaczone jako niezweryfikowane".to_string();
                    entry.verified_at_ms = 0;
                }
                None => {
                    entry.verify_status = "unverified".to_string();
                    entry.verify_source.clear();
                    entry.verify_detail.clear();
                    apply_rf_verification(entry);
                }
            }
            let cloned = entry.clone();
            save_map(&map);
            cloned
        };
        let _ = events_tx.send(serde_json::json!({
            "type": "map_fix",
            "fix": updated,
        }));
        Some(updated)
    }

    /// Remove a single station (e.g. suspected false decode) from the map.
    pub fn delete_station(
        &self,
        callsign: &str,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) -> bool {
        let key = callsign.trim().to_ascii_uppercase();
        let removed = {
            let mut map = self.stations.write();
            let ex = map.remove(&key).is_some();
            if ex {
                save_map(&map);
            }
            ex
        };
        if removed {
            let _ = events_tx.send(serde_json::json!({
                "type": "map_state",
                "qth": self.get_qth(),
                "stations": self.list_stations(),
            }));
        }
        removed
    }

    /// On-demand online re-verification for a station already on the map.
    pub fn trigger_recheck(
        self: &Arc<Self>,
        callsign: &str,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) -> bool {
        let key = callsign.trim().to_ascii_uppercase();
        let proto = {
            let map = self.stations.read();
            map.get(&key).map(|s| s.protocol.clone())
        };
        let Some(protocol) = proto else {
            return false;
        };
        self.maybe_spawn_online_verify(&key, &protocol, events_tx, true);
        true
    }

    /// Inspects any decoded `DigitalMessage` (APRS, FT8, WSPR, M17, PSK31, RTTY, CW, etc.)
    /// and updates or inserts the station record (position, APRS telemetry, weather, status, track)
    /// and broadcasts live `map_fix` updates over WebSocket!
    pub fn ingest_digital_message(
        self: &Arc<Self>,
        msg: &DigitalMessage,
        freq_hz: u64,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) -> Option<StationFix> {
        if msg.kind != "decode" {
            return None;
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        // Rich APRS handler: supports position, telemetry (T#, PARM/UNIT/EQNS), weather, status & comments
        if msg.protocol.eq_ignore_ascii_case("APRS") {
            return self.ingest_aprs_message(msg, freq_hz, now_ms, events_tx);
        }

        let parsed = parse_position_from_message(msg)?;
        let qth = self.qth.read().clone();
        let (dist, brg) = match (qth.lat, qth.lon) {
            (Some(sla), Some(slo)) => (
                Some(round1(haversine_km(sla, slo, parsed.lat, parsed.lon))),
                Some(round1(initial_bearing_deg(sla, slo, parsed.lat, parsed.lon))),
            ),
            _ => (None, None),
        };

        let key = parsed.callsign.to_ascii_uppercase();
        let fix = {
            let mut map = self.stations.write();
            let prev = map.get(&key).cloned();
            let prev_hits = prev.as_ref().map(|f| f.hits).unwrap_or(0);
            let first_seen = prev
                .as_ref()
                .map(|f| if f.first_seen_ms > 0 { f.first_seen_ms } else { f.last_seen_ms })
                .unwrap_or(now_ms);
            // Never overwrite an exact Maidenhead/APRS fix with an approximate DXCC centroid!
            let keep_prev_coords = parsed.is_approx
                && prev
                    .as_ref()
                    .map(|p| p.has_position && !p.comment.contains("[~DXCC"))
                    .unwrap_or(false);
            let (final_lat, final_lon, final_grid, final_dist, final_brg) = if keep_prev_coords {
                let p = prev.as_ref().unwrap();
                (p.lat, p.lon, p.qth_grid.clone(), p.distance_km, p.bearing_deg)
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
            let mut entry = StationFix {
                callsign: key.clone(),
                protocol: msg.protocol.clone(),
                freq_hz,
                has_position: true,
                lat: final_lat,
                lon: final_lon,
                qth_grid: final_grid,
                altitude_m: parsed.altitude_m.or_else(|| prev.as_ref().and_then(|p| p.altitude_m)),
                via_path: msg.target.clone().or_else(|| prev.as_ref().and_then(|p| p.via_path.clone())),
                comment: parsed.comment,
                status_text: prev.as_ref().map(|p| p.status_text.clone()).unwrap_or_default(),
                symbol: prev.as_ref().map(|p| p.symbol.clone()).unwrap_or_default(),
                symbol_name: prev.as_ref().map(|p| p.symbol_name.clone()).unwrap_or_default(),
                voltage_v: prev.as_ref().and_then(|p| p.voltage_v),
                weather: prev.as_ref().and_then(|p| p.weather.clone()),
                telemetry: prev.as_ref().and_then(|p| p.telemetry.clone()),
                telemetry_defs: prev.as_ref().and_then(|p| p.telemetry_defs.clone()),
                track: prev.as_ref().map(|p| p.track.clone()).unwrap_or_default(),
                distance_km: final_dist,
                bearing_deg: final_brg,
                first_seen_ms: first_seen,
                last_seen_ms: now_ms,
                hits: prev_hits + 1,
                verify_status: prev.as_ref().map(|p| p.verify_status.clone()).unwrap_or_else(default_unverified),
                verify_source: prev.as_ref().map(|p| p.verify_source.clone()).unwrap_or_default(),
                verify_detail: prev.as_ref().map(|p| p.verify_detail.clone()).unwrap_or_default(),
                verified_at_ms: prev.as_ref().map(|p| p.verified_at_ms).unwrap_or(0),
                manual_verified: prev.as_ref().and_then(|p| p.manual_verified),
            };
            apply_rf_verification(&mut entry);
            map.insert(key.clone(), entry.clone());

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
        self.maybe_spawn_online_verify(&key, &msg.protocol, events_tx, false);
        Some(fix)
    }

    fn ingest_aprs_message(
        self: &Arc<Self>,
        msg: &DigitalMessage,
        freq_hz: u64,
        now_ms: u64,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) -> Option<StationFix> {
        let info = msg.text.trim();
        if info.is_empty() {
            return None;
        }
        let pos_opt = parse_aprs_position_full(info);
        let src_call = pos_opt
            .as_ref()
            .and_then(|p| p.obj_name.clone())
            .or_else(|| msg.source.clone())
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())?;

        // Check if this packet defines telemetry PARM/UNIT/EQNS for a target callsign
        let telem_def_update = parse_aprs_telemetry_defs(info);
        let key = telem_def_update
            .as_ref()
            .map(|(target_call, _)| target_call.clone())
            .unwrap_or_else(|| src_call.clone());

        let telem_vals = parse_aprs_telemetry_frame(info);
        let wx_update = parse_aprs_weather(info);
        let voltage_update = extract_voltage_v(info);
        let is_status = info.starts_with('>');
        let qth = self.qth.read().clone();

        let fix = {
            let mut map = self.stations.write();
            let mut entry = map.get(&key).cloned().unwrap_or_else(|| StationFix {
                callsign: key.clone(),
                protocol: "APRS".to_string(),
                freq_hz,
                has_position: false,
                lat: 0.0,
                lon: 0.0,
                qth_grid: String::new(),
                altitude_m: None,
                via_path: None,
                comment: String::new(),
                status_text: String::new(),
                symbol: String::new(),
                symbol_name: String::new(),
                voltage_v: None,
                weather: None,
                telemetry: None,
                telemetry_defs: None,
                track: Vec::new(),
                distance_km: None,
                bearing_deg: None,
                first_seen_ms: now_ms,
                last_seen_ms: now_ms,
                hits: 0,
                verify_status: default_unverified(),
                verify_source: String::new(),
                verify_detail: String::new(),
                verified_at_ms: 0,
                manual_verified: None,
            });

            entry.protocol = "APRS".to_string();
            entry.freq_hz = freq_hz;
            if entry.first_seen_ms == 0 {
                entry.first_seen_ms = now_ms;
            }
            entry.last_seen_ms = now_ms;
            entry.hits = entry.hits.saturating_add(1);
            if let Some(ref via) = msg.target {
                if !via.is_empty() {
                    entry.via_path = Some(via.clone());
                }
            }
            if let Some(v) = voltage_update {
                entry.voltage_v = Some(v);
            }

            // Update position + symbol + track
            if let Some(pos) = pos_opt {
                let lat = (pos.lat * 10_000.0).round() / 10_000.0;
                let lon = (pos.lon * 10_000.0).round() / 10_000.0;
                if entry.has_position {
                    let moved_km = haversine_km(entry.lat, entry.lon, lat, lon);
                    if moved_km >= 0.05 {
                        if entry.track.is_empty() {
                            entry.track.push([entry.lat, entry.lon]);
                        }
                        entry.track.push([lat, lon]);
                        if entry.track.len() > 30 {
                            entry.track.remove(0);
                        }
                    }
                } else {
                    entry.track.push([lat, lon]);
                }
                entry.has_position = true;
                entry.lat = lat;
                entry.lon = lon;
                entry.qth_grid = lat_lon_to_maidenhead(lat, lon);
                if pos.alt_m.is_some() {
                    entry.altitude_m = pos.alt_m;
                }
                if !pos.symbol.is_empty() {
                    entry.symbol = pos.symbol;
                    entry.symbol_name = pos.symbol_name;
                }
                if !pos.comment.is_empty() {
                    entry.comment = pos.comment;
                }
                if let (Some(sla), Some(slo)) = (qth.lat, qth.lon) {
                    entry.distance_km = Some(round1(haversine_km(sla, slo, lat, lon)));
                    entry.bearing_deg = Some(round1(initial_bearing_deg(sla, slo, lat, lon)));
                }
            } else if !entry.has_position {
                // Fallback: extract Maidenhead locator from status/comment if present
                if let Some((lat, lon, grid)) = extract_maidenhead_from_text(info) {
                    entry.has_position = true;
                    entry.lat = (lat * 10_000.0).round() / 10_000.0;
                    entry.lon = (lon * 10_000.0).round() / 10_000.0;
                    entry.qth_grid = grid;
                    if let (Some(sla), Some(slo)) = (qth.lat, qth.lon) {
                        entry.distance_km = Some(round1(haversine_km(sla, slo, entry.lat, entry.lon)));
                        entry.bearing_deg = Some(round1(initial_bearing_deg(sla, slo, entry.lat, entry.lon)));
                    }
                }
            }

            // Update status text (`>...`)
            if is_status {
                let st = info[1..].trim();
                if !st.is_empty() {
                    entry.status_text = st.chars().take(180).collect();
                }
            } else if telem_def_update.is_none()
                && telem_vals.is_none()
                && wx_update.is_none()
                && !info.starts_with(['!', '=', '/', '@', ';'])
                && entry.comment.is_empty()
            {
                entry.comment = info.chars().take(180).collect();
            }

            // Update weather metrics
            if let Some(wx) = wx_update {
                entry.weather = Some(wx);
                if entry.symbol_name.is_empty() {
                    entry.symbol = "/_".to_string();
                    entry.symbol_name = "Stacja pogodowa".to_string();
                }
            }

            // Update telemetry definitions (PARM / UNIT / EQNS)
            if let Some((_, def_kind)) = telem_def_update {
                let defs = entry.telemetry_defs.get_or_insert_with(AprsTelemetryDefs::default);
                match def_kind {
                    TelemDefKind::Parm(labels) => defs.labels = labels,
                    TelemDefKind::Unit(units) => defs.units = units,
                    TelemDefKind::Eqns(eqns) => defs.eqns = eqns,
                }
                if let Some(seq) = defs.raw_seq {
                    entry.telemetry = Some(build_aprs_telemetry(
                        seq,
                        &defs.raw_values,
                        &defs.raw_bits,
                        defs,
                        now_ms,
                    ));
                }
            }

            // Update live telemetry frame (`T#seq,a1,a2,a3,a4,a5,bits`)
            if let Some((seq, vals, bits)) = telem_vals {
                let defs = entry.telemetry_defs.get_or_insert_with(AprsTelemetryDefs::default);
                defs.raw_seq = Some(seq);
                defs.raw_values = vals.clone();
                defs.raw_bits = bits.clone();
                entry.telemetry = Some(build_aprs_telemetry(seq, &vals, &bits, defs, now_ms));
            }

            apply_rf_verification(&mut entry);
            map.insert(key.clone(), entry.clone());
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
        self.maybe_spawn_online_verify(&key, "APRS", events_tx, false);
        Some(fix)
    }

    /// Spawns a non-blocking, cached online lookup (RadioID.net, HamDB, adsbdb) to verify
    /// that a decoded callsign or aircraft ICAO24 actually exists in public radio registries.
    fn maybe_spawn_online_verify(
        self: &Arc<Self>,
        callsign: &str,
        protocol: &str,
        events_tx: &broadcast::Sender<serde_json::Value>,
        force: bool,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return; // Skip network lookups in synchronous unit tests
        };
        let key = callsign.trim().to_ascii_uppercase();
        if key.is_empty() {
            return;
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        if !force {
            // Skip if Admin explicitly overrode verification or cache is still fresh
            if let Some(st) = self.stations.read().get(&key) {
                if st.manual_verified.is_some() {
                    return;
                }
            }
            if let Some(cached) = self.verify_cache.read().get(&key).cloned() {
                if now_ms.saturating_sub(cached.checked_at_ms) < cached.ttl_ms {
                    if cached.found {
                        self.apply_online_verify_result(&key, &cached, events_tx);
                    }
                    return;
                }
            }
        }

        {
            let mut fl = self.verify_in_flight.write();
            if !fl.insert(key.clone()) {
                return; // Lookup already running
            }
        }

        let store = Arc::clone(self);
        let proto = protocol.to_string();
        let tx = events_tx.clone();
        handle.spawn(async move {
            let res = perform_online_lookup(&key, &proto).await;
            store.verify_in_flight.write().remove(&key);
            if let Some(cached) = res {
                store.verify_cache.write().insert(key.clone(), cached.clone());
                store.apply_online_verify_result(&key, &cached, &tx);
            }
        });
    }

    fn apply_online_verify_result(
        &self,
        key: &str,
        cached: &CachedVerify,
        events_tx: &broadcast::Sender<serde_json::Value>,
    ) {
        let qth = self.qth.read().clone();
        let updated = {
            let mut map = self.stations.write();
            let Some(entry) = map.get_mut(key) else {
                return;
            };
            if entry.manual_verified.is_some() {
                return;
            }
            if cached.found {
                entry.verify_status = "verified".to_string();
                let has_crc = is_crc_protocol(&entry.protocol);
                entry.verify_source = if has_crc {
                    format!("{} + CRC", cached.source)
                } else {
                    cached.source.clone()
                };
                entry.verify_detail = cached.detail.clone();
                entry.verified_at_ms = cached.checked_at_ms;
                // If station only had an approximate DXCC centroid and registry provides exact QTH, refine it!
                if entry.comment.contains("[~DXCC") {
                    if let (Some(la), Some(lo)) = (cached.lat, cached.lon) {
                        if (-90.0..=90.0).contains(&la) && (-180.0..=180.0).contains(&lo) && (la.abs() > 0.01 || lo.abs() > 0.01) {
                            entry.lat = (la * 10_000.0).round() / 10_000.0;
                            entry.lon = (lo * 10_000.0).round() / 10_000.0;
                            entry.has_position = true;
                            if let Some(ref g) = cached.grid {
                                if !g.is_empty() {
                                    entry.qth_grid = g.clone();
                                }
                            } else {
                                entry.qth_grid = lat_lon_to_maidenhead(la, lo);
                            }
                            if let (Some(sla), Some(slo)) = (qth.lat, qth.lon) {
                                entry.distance_km = Some(round1(haversine_km(sla, slo, entry.lat, entry.lon)));
                                entry.bearing_deg = Some(round1(initial_bearing_deg(sla, slo, entry.lat, entry.lon)));
                            }
                        }
                    }
                }
            } else {
                // Registry returned clean NOT_FOUND; keep RF verification tier and note registry status
                apply_rf_verification(entry);
                if entry.verify_status != "verified" && entry.verify_detail.contains("sprawdzanie") {
                    entry.verify_detail = "Brak wpisu w publicznej bazie (tylko odbiór RF)".to_string();
                }
            }
            let cloned = entry.clone();
            save_map(&map);
            cloned
        };
        let _ = events_tx.send(serde_json::json!({
            "type": "map_fix",
            "fix": updated,
        }));
    }
}

fn is_crc_protocol(proto: &str) -> bool {
    matches!(
        proto.to_ascii_uppercase().as_str(),
        "APRS" | "FT8" | "FT4" | "WSPR" | "AIS" | "ADS-B" | "ADSB" | "ACARS" | "M17"
    )
}

/// Strip APRS SSID (`-2`, `-9`) and portable prefixes/suffixes (`SP9ABC/P`, `DL/SP9ABC`) to get base amateur callsign.
pub fn extract_base_callsign(raw: &str) -> String {
    let s = raw.trim().to_ascii_uppercase();
    // Strip SSID `-0`..`-15`
    let no_ssid = s.split('-').next().unwrap_or(&s);
    // For slash calls like `SP9ABC/P` or `DL/SP9ABC`, pick the longest alphanumeric segment containing a digit
    if no_ssid.contains('/') {
        no_ssid
            .split('/')
            .filter(|p| p.len() >= 3 && p.chars().any(|c| c.is_ascii_digit()) && p.chars().any(|c| c.is_ascii_alphabetic()))
            .max_by_key(|p| p.len())
            .unwrap_or(no_ssid)
            .to_string()
    } else {
        no_ssid.to_string()
    }
}

/// Returns true if string is a valid 6-hex-digit ICAO24 aircraft address.
fn extract_icao24_hex(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_uppercase();
    let hex = s.strip_prefix("ICAO:").or_else(|| s.strip_prefix("ICAO ")).unwrap_or(&s);
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex.to_string())
    } else {
        None
    }
}

/// Validates a 9-digit Maritime Mobile Service Identity (AIS MMSI) and maps its 3-digit MID to flag country.
fn check_ais_mmsi(raw: &str) -> Option<(String, &'static str)> {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() != 9 {
        return None;
    }
    let mid: u16 = digits[0..3].parse().ok()?;
    let country = match mid {
        261 => "Polska",
        211 | 218 => "Niemcy",
        219 | 220 => "Dania",
        265 | 266 => "Szwecja",
        230 => "Finlandia",
        257..=259 => "Norwegia",
        232..=235 => "Wielka Brytania",
        244..=246 => "Holandia",
        226..=228 => "Francja",
        247 => "Włochy",
        224 | 225 => "Hiszpania",
        273 => "Rosja",
        276 => "Estonia",
        275 => "Łotwa",
        277 => "Litwa",
        303 | 338 | 366..=369 => "USA",
        201..=775 => "MMSI ITU",
        _ => return None,
    };
    Some((digits, country))
}

/// Layer 1 default state before automatic multi-database online verification completes.
/// Only online registries (RadioID / HamDB / Callook / adsbdb / hexdb) or ITU AIS/MMSI mark "verified".
pub fn apply_rf_verification(entry: &mut StationFix) {
    if let Some(m) = entry.manual_verified {
        entry.verify_status = if m { "verified" } else { "unverified" }.to_string();
        if entry.verify_source.is_empty() {
            entry.verify_source = "Admin".to_string();
        }
        return;
    }
    // Preserve existing online registry verification (RadioID / HamDB / Callook / adsbdb / hexdb / AIS)
    if entry.verify_status == "verified" && !entry.verify_source.is_empty() && entry.verify_source != "RF CRC" {
        return;
    }

    let proto = entry.protocol.to_ascii_uppercase();
    if proto == "AIS" {
        if let Some((mmsi, flag)) = check_ais_mmsi(&entry.callsign) {
            entry.verify_status = "verified".to_string();
            entry.verify_source = "AIS/MMSI".to_string();
            entry.verify_detail = format!("MMSI {} • Bandera: {} • ITU MID", mmsi, flag);
            entry.verified_at_ms = entry.last_seen_ms;
            return;
        }
    }

    entry.verify_status = "unverified".to_string();
    entry.verify_source.clear();
    entry.verify_detail.clear();
}

fn parse_radioid_json(json: &serde_json::Value) -> Option<(String, Option<f64>, Option<f64>, Option<String>)> {
    let arr = json.get("results")?.as_array()?;
    let first = arr.first()?;
    let fname = first.get("fname").and_then(|v| v.as_str()).unwrap_or("").trim();
    let sname = first.get("surname").and_then(|v| v.as_str()).unwrap_or("").trim();
    let city = first.get("city").and_then(|v| v.as_str()).unwrap_or("").trim();
    let country = first.get("country").and_then(|v| v.as_str()).unwrap_or("").trim();
    let id = first.get("id").and_then(|v| v.as_u64());

    let mut parts = Vec::new();
    let full_name = format!("{} {}", fname, sname).trim().to_string();
    if !full_name.is_empty() {
        parts.push(full_name);
    }
    let loc = match (city.is_empty(), country.is_empty()) {
        (false, false) => format!("{}, {}", city, country),
        (false, true) => city.to_string(),
        (true, false) => country.to_string(),
        (true, true) => String::new(),
    };
    if !loc.is_empty() {
        parts.push(loc);
    }
    if let Some(dmr_id) = id {
        parts.push(format!("ID {}", dmr_id));
    }
    if parts.is_empty() {
        parts.push("Zarejestrowany znak (RadioID)".to_string());
    }
    Some((parts.join(" • "), None, None, None))
}

fn parse_hamdb_json(json: &serde_json::Value) -> Option<(String, Option<f64>, Option<f64>, Option<String>)> {
    let h = json.get("hamdb")?;
    let status = h.get("messages")?.get("status")?.as_str()?;
    if !status.eq_ignore_ascii_case("OK") {
        return None;
    }
    let cs = h.get("callsign")?;
    let fname = cs.get("fname").and_then(|v| v.as_str()).unwrap_or("").trim();
    let name = cs.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
    let city = cs.get("addr2").and_then(|v| v.as_str()).unwrap_or("").trim();
    let country = cs.get("country").and_then(|v| v.as_str()).unwrap_or("").trim();
    let grid = cs.get("grid").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let lat = cs.get("lat").and_then(|v| v.as_str()).and_then(|s| s.trim().parse::<f64>().ok());
    let lon = cs.get("lon").and_then(|v| v.as_str()).and_then(|s| s.trim().parse::<f64>().ok());

    let mut parts = Vec::new();
    let full = format!("{} {}", fname, name).trim().to_string();
    if !full.is_empty() {
        parts.push(full);
    }
    let loc = match (city.is_empty(), country.is_empty()) {
        (false, false) => format!("{}, {}", city, country),
        (false, true) => city.to_string(),
        (true, false) => country.to_string(),
        (true, true) => String::new(),
    };
    if !loc.is_empty() {
        parts.push(loc);
    }
    if let Some(ref g) = grid {
        parts.push(format!("QTH {}", g));
    }
    if parts.is_empty() {
        parts.push("Zarejestrowany znak (HamDB)".to_string());
    }
    Some((parts.join(" • "), lat, lon, grid))
}

fn parse_adsbdb_json(json: &serde_json::Value) -> Option<String> {
    let ac = json.get("response")?.get("aircraft")?;
    let reg = ac.get("registration").and_then(|v| v.as_str()).unwrap_or("").trim();
    let typ = ac.get("type").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mfr = ac.get("manufacturer").and_then(|v| v.as_str()).unwrap_or("").trim();
    let owner = ac.get("registered_owner").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut parts = Vec::new();
    if !reg.is_empty() {
        parts.push(reg.to_string());
    }
    let model = format!("{} {}", mfr, typ).trim().to_string();
    if !model.is_empty() {
        parts.push(model);
    }
    if !owner.is_empty() {
        parts.push(owner.to_string());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" • "))
    }
}

fn parse_radioid_repeater_json(json: &serde_json::Value) -> Option<(String, Option<f64>, Option<f64>, Option<String>)> {
    let r = json.get("results")?.as_array()?.first()?;
    let city = r.get("city").and_then(|v| v.as_str()).unwrap_or("").trim();
    let country = r.get("country").and_then(|v| v.as_str()).unwrap_or("").trim();
    let trustee = r.get("trustee").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut parts = Vec::new();
    if !city.is_empty() && !country.is_empty() {
        parts.push(format!("{}, {}", city, country));
    } else if !country.is_empty() {
        parts.push(country.to_string());
    }
    if !trustee.is_empty() {
        parts.push(format!("Opiekun: {}", trustee));
    }
    if parts.is_empty() {
        parts.push("Przemiennik / Stacja (RadioID)".to_string());
    }
    let lat = r.get("latitude").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
    let lon = r.get("longitude").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
    let grid = match (lat, lon) {
        (Some(la), Some(lo)) if la.abs() <= 90.0 && lo.abs() <= 180.0 && (la.abs() > 0.01 || lo.abs() > 0.01) => {
            Some(lat_lon_to_maidenhead(la, lo))
        }
        _ => None,
    };
    Some((parts.join(" • "), lat, lon, grid))
}

fn parse_callook_json(json: &serde_json::Value) -> Option<(String, Option<f64>, Option<f64>, Option<String>)> {
    if !json.get("status").and_then(|v| v.as_str()).unwrap_or("").eq_ignore_ascii_case("VALID") {
        return None;
    }
    let name = json.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
    let class = json.get("current").and_then(|c| c.get("operClass")).and_then(|v| v.as_str()).unwrap_or("").trim();
    let loc = json.get("location");
    let lat = loc.and_then(|l| l.get("latitude")).and_then(|v| v.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| v.as_f64()));
    let lon = loc.and_then(|l| l.get("longitude")).and_then(|v| v.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| v.as_f64()));
    let grid = loc
        .and_then(|l| l.get("gridsquare"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| s.len() >= 4);
    let mut parts = Vec::new();
    if !name.is_empty() {
        parts.push(name.to_string());
    }
    if !class.is_empty() {
        parts.push(format!("Klasa {}", class));
    }
    if parts.is_empty() {
        parts.push("Zarejestrowany znak (Callook)".to_string());
    }
    Some((parts.join(" • "), lat, lon, grid))
}

fn parse_hexdb_json(json: &serde_json::Value) -> Option<String> {
    let reg = json.get("Registration").and_then(|v| v.as_str()).unwrap_or("").trim();
    let typ = json.get("Type").and_then(|v| v.as_str()).unwrap_or("").trim();
    let owner = json.get("RegisteredOwners").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut parts = Vec::new();
    if !reg.is_empty() { parts.push(reg.to_string()); }
    if !typ.is_empty() { parts.push(typ.to_string()); }
    if !owner.is_empty() { parts.push(owner.to_string()); }
    if parts.is_empty() { None } else { Some(parts.join(" • ")) }
}

async fn perform_online_lookup(callsign: &str, protocol: &str) -> Option<CachedVerify> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .user_agent("RadioServer-MandarinSDR/0.3")
        .build()
        .ok()?;

    let proto = protocol.to_ascii_uppercase();

    // 1. Aviation ADS-B / ACARS: query adsbdb.com + hexdb.io IN PARALLEL
    if proto == "ADS-B" || proto == "ADSB" || proto == "ACARS" {
        if let Some(icao) = extract_icao24_hex(callsign) {
            let url_adsb = format!("https://api.adsbdb.com/v0/aircraft/{}", icao);
            let url_hexdb = format!("https://hexdb.io/api/v1/aircraft/{}", icao);
            let (r_adsb, r_hexdb) = tokio::join!(
                async {
                    match client.get(&url_adsb).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            let det = resp.json::<serde_json::Value>().await.ok().and_then(|j| parse_adsbdb_json(&j));
                            (true, det)
                        }
                        _ => (false, None),
                    }
                },
                async {
                    match client.get(&url_hexdb).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            let det = resp.json::<serde_json::Value>().await.ok().and_then(|j| parse_hexdb_json(&j));
                            (true, det)
                        }
                        _ => (false, None),
                    }
                }
            );
            if let Some(detail) = r_adsb.1 {
                return Some(CachedVerify {
                    found: true,
                    source: "adsbdb".to_string(),
                    detail,
                    lat: None,
                    lon: None,
                    grid: None,
                    checked_at_ms: now_ms,
                    ttl_ms: 86_400_000,
                });
            }
            if let Some(detail) = r_hexdb.1 {
                return Some(CachedVerify {
                    found: true,
                    source: "hexdb.io".to_string(),
                    detail,
                    lat: None,
                    lon: None,
                    grid: None,
                    checked_at_ms: now_ms,
                    ttl_ms: 86_400_000,
                });
            }
            let net_ok = r_adsb.0 || r_hexdb.0;
            return Some(CachedVerify {
                found: false,
                source: String::new(),
                detail: String::new(),
                lat: None,
                lon: None,
                grid: None,
                checked_at_ms: now_ms,
                ttl_ms: if net_ok { 3_600_000 } else { 300_000 },
            });
        }
        return None;
    }

    // AIS MMSI is verified offline via ITU MID table
    if proto == "AIS" {
        return None;
    }

    // 2. Amateur Radio Callsign lookup: query ALL 4 public registries IN PARALLEL!
    //    (RadioID Users + RadioID Repeaters + HamDB.org + Callook.info)
    let base = extract_base_callsign(callsign);
    if base.len() < 3 || base.len() > 10 || !base.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }

    let rid_user_url = format!("https://radioid.net/api/dmr/user/?callsign={}", base);
    let rid_rpt_url = format!("https://radioid.net/api/dmr/repeater/?callsign={}", base);
    let ham_url = format!("https://api.hamdb.org/v1/{}/json/mandarinsdr", base);
    let callook_url = format!("https://callook.info/{}/json", base);

    let (r_rid, r_rpt, r_ham, r_callook) = tokio::join!(
        async {
            match client.get(&rid_user_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let parsed = resp.json::<serde_json::Value>().await.ok().and_then(|j| parse_radioid_json(&j));
                    (true, parsed)
                }
                _ => (false, None),
            }
        },
        async {
            match client.get(&rid_rpt_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let parsed = resp.json::<serde_json::Value>().await.ok().and_then(|j| parse_radioid_repeater_json(&j));
                    (true, parsed)
                }
                _ => (false, None),
            }
        },
        async {
            match client.get(&ham_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let parsed = resp.json::<serde_json::Value>().await.ok().and_then(|j| parse_hamdb_json(&j));
                    (true, parsed)
                }
                _ => (false, None),
            }
        },
        async {
            match client.get(&callook_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let parsed = resp.json::<serde_json::Value>().await.ok().and_then(|j| parse_callook_json(&j));
                    (true, parsed)
                }
                _ => (false, None),
            }
        }
    );

    let mut hits: Vec<(&'static str, String, Option<f64>, Option<f64>, Option<String>)> = Vec::new();
    for (src, res) in [
        ("RadioID", r_rid.1),
        ("RadioID Repeater", r_rpt.1),
        ("HamDB", r_ham.1),
        ("Callook", r_callook.1),
    ] {
        if let Some((det, lat, lon, grid)) = res {
            hits.push((src, det, lat, lon, grid));
        }
    }

    if !hits.is_empty() {
        let sources: Vec<&str> = hits.iter().map(|h| h.0).collect();
        let best_lat_lon = hits.iter().find(|h| h.2.is_some() && h.3.is_some());
        let best_grid = hits.iter().find_map(|h| h.4.clone());
        let primary_detail = hits[0].1.clone();
        let src_label = sources.join(" + ");
        debug!("Verified {} via [{}]: {}", base, src_label, primary_detail);
        return Some(CachedVerify {
            found: true,
            source: src_label,
            detail: primary_detail,
            lat: best_lat_lon.and_then(|h| h.2),
            lon: best_lat_lon.and_then(|h| h.3),
            grid: best_grid,
            checked_at_ms: now_ms,
            ttl_ms: 86_400_000,
        });
    }

    let had_network_ok = r_rid.0 || r_rpt.0 || r_ham.0 || r_callook.0;
    Some(CachedVerify {
        found: false,
        source: String::new(),
        detail: String::new(),
        lat: None,
        lon: None,
        grid: None,
        checked_at_ms: now_ms,
        ttl_ms: if had_network_ok { 86_400_000 } else { 300_000 },
    })
}

fn save_map(map: &HashMap<String, StationFix>) {
    #[cfg(not(test))]
    {
        let list: Vec<&StationFix> = map.values().collect();
        if let Ok(json) = serde_json::to_string_pretty(&list) {
            let _ = std::fs::write(MAP_STATIONS_FILE, json);
        }
    }
    #[cfg(test)]
    {
        let _ = map;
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

    // 1b. Direct GEO:lat,lon coordinates from AIS ships & ACARS aircraft position reports!
    if let Some(pos) = msg.text.find("GEO:") {
        let rest = &msg.text[pos + 4..];
        let token: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | ','))
            .collect();
        if let Some((la_s, lo_s)) = token.split_once(',') {
            if let (Ok(lat), Ok(lon)) = (la_s.parse::<f64>(), lo_s.parse::<f64>()) {
                if (-89.9..=89.9).contains(&lat) && (-180.0..=180.0).contains(&lon) {
                    let call = msg
                        .source
                        .clone()
                        .unwrap_or_else(|| msg.protocol.clone());
                    let clean_comment = msg
                        .text
                        .replace(&format!("GEO:{}", token), "")
                        .replace("•  •", "•")
                        .trim()
                        .chars()
                        .take(140)
                        .collect();
                    return Some(ParsedPos {
                        callsign: call,
                        lat,
                        lon,
                        grid: None,
                        altitude_m: None,
                        comment: clean_comment,
                        is_approx: false,
                    });
                }
            }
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

struct ParsedAprsFull {
    lat: f64,
    lon: f64,
    alt_m: Option<i32>,
    comment: String,
    obj_name: Option<String>,
    symbol: String,
    symbol_name: String,
}

fn aprs_symbol_name(tbl: char, code: char) -> &'static str {
    match (tbl, code) {
        (_, '#') => "Digipeater",
        (_, '&') => "Bramka IGate / LoRa",
        (_, '_') => "Stacja pogodowa",
        ('/', '-') => "Baza / Dom",
        ('/', '>') | ('\\', '>') => "Samochód",
        ('/', 'k') | ('/', 'u') => "Pojazd / Ciężarówka",
        ('/', '[') => "Pieszy / Ręczniak",
        ('/', 'b') => "Rower",
        ('/', 'O') => "Balon / Sonda",
        ('/', '\'') | ('/', '^') => "Samolot",
        ('/', 's') | ('/', 'Y') => "Statek / Jacht",
        ('/', 'r') => "Przemiennik",
        ('/', 'I') => "TCP/IP / IGate",
        ('/', 'n') | ('\\', 'n') => "Węzeł sieci",
        (_, 'L') => "LoRa APRS",
        _ => "Stacja APRS",
    }
}

fn parse_aprs_position_full(info: &str) -> Option<ParsedAprsFull> {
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
            &info[8..]
        }
        b';' => {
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

    let alt_m = info.find("/A=").and_then(|pos| {
        info.get(pos + 3..pos + 9)
            .and_then(|s| s.parse::<i32>().ok())
            .map(|ft| (ft as f64 * 0.3048).round() as i32)
    });

    // Case A: Uncompressed DDMM.mmN / DDDMM.mmE
    if bb.len() >= 19 && bb[0].is_ascii_digit() && bb[1].is_ascii_digit() && bb[4] == b'.' {
        let lat_deg: f64 = body[0..2].parse().ok()?;
        let lat_min: f64 = body[2..7].parse().ok()?;
        let mut lat = lat_deg + lat_min / 60.0;
        match bb[7] {
            b'N' | b'n' => {}
            b'S' | b's' => lat = -lat,
            _ => return None,
        }
        if bb[14] != b'.' {
            return None;
        }
        let lon_deg: f64 = body[9..12].parse().ok()?;
        let lon_min: f64 = body[12..17].parse().ok()?;
        let mut lon = lon_deg + lon_min / 60.0;
        match bb[17] {
            b'E' | b'e' => {}
            b'W' | b'w' => lon = -lon,
            _ => return None,
        }
        if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
            let tbl = bb[8] as char;
            let code = bb[18] as char;
            let raw_c = body.get(19..).unwrap_or("").trim();
            let comment = raw_c.chars().take(180).collect();
            return Some(ParsedAprsFull {
                lat,
                lon,
                alt_m,
                comment,
                obj_name,
                symbol: format!("{}{}", tbl, code),
                symbol_name: aprs_symbol_name(tbl, code).to_string(),
            });
        }
    }

    // Case B: Compressed Base91 (`/YYYYXXXX$csT`)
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
                let tbl = bb[0] as char;
                let code = bb[9] as char;
                let comment = body.get(13..).unwrap_or("").trim().chars().take(180).collect();
                return Some(ParsedAprsFull {
                    lat,
                    lon,
                    alt_m,
                    comment,
                    obj_name,
                    symbol: format!("{}{}", tbl, code),
                    symbol_name: aprs_symbol_name(tbl, code).to_string(),
                });
            }
        }
    }

    None
}

enum TelemDefKind {
    Parm(Vec<String>),
    Unit(Vec<String>),
    Eqns(Vec<[f64; 3]>),
}

fn parse_aprs_telemetry_defs(info: &str) -> Option<(String, TelemDefKind)> {
    // Format: `:CALLSIGN :PARM.a,b,c,d,e` / `UNIT.` / `EQNS.`
    if !info.starts_with(':') || info.len() < 16 {
        return None;
    }
    if info.as_bytes().get(10) != Some(&b':') {
        return None;
    }
    let target = info[1..10].trim().to_ascii_uppercase();
    if target.is_empty() {
        return None;
    }
    let rest = &info[11..];
    if let Some(body) = rest.strip_prefix("PARM.") {
        let labels: Vec<String> = body
            .split(',')
            .take(5)
            .map(|s| s.trim().to_string())
            .collect();
        return Some((target, TelemDefKind::Parm(labels)));
    }
    if let Some(body) = rest.strip_prefix("UNIT.") {
        let units: Vec<String> = body
            .split(',')
            .take(5)
            .map(|s| s.trim().to_string())
            .collect();
        return Some((target, TelemDefKind::Unit(units)));
    }
    if let Some(body) = rest.strip_prefix("EQNS.") {
        let nums: Vec<f64> = body
            .split(',')
            .map(|s| s.trim().parse::<f64>().unwrap_or(0.0))
            .collect();
        let mut eqns = Vec::with_capacity(5);
        for ch in 0..5 {
            let a = nums.get(ch * 3).copied().unwrap_or(0.0);
            let b = nums.get(ch * 3 + 1).copied().unwrap_or(1.0);
            let c = nums.get(ch * 3 + 2).copied().unwrap_or(0.0);
            eqns.push([a, b, c]);
        }
        return Some((target, TelemDefKind::Eqns(eqns)));
    }
    None
}

fn parse_aprs_telemetry_frame(info: &str) -> Option<(u16, Vec<f64>, String)> {
    let body = info.strip_prefix("T#")?;
    let parts: Vec<&str> = body.split(',').collect();
    if parts.len() < 6 {
        return None;
    }
    let seq = parts[0].trim().parse::<u16>().unwrap_or(0);
    let mut vals = Vec::with_capacity(5);
    for p in &parts[1..6] {
        vals.push(p.trim().parse::<f64>().unwrap_or(0.0));
    }
    let bits = parts
        .get(6)
        .map(|s| s.trim().chars().take(8).collect::<String>())
        .unwrap_or_default();
    Some((seq, vals, bits))
}

fn build_aprs_telemetry(
    seq: u16,
    raw_vals: &[f64],
    bits: &str,
    defs: &AprsTelemetryDefs,
    now_ms: u64,
) -> AprsTelemetry {
    let mut channels = Vec::with_capacity(5);
    for (i, &v) in raw_vals.iter().take(5).enumerate() {
        let label = defs
            .labels
            .get(i)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("Ch{}", i + 1));
        let unit = defs.units.get(i).cloned().unwrap_or_default();
        let [a, b, c] = defs.eqns.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
        let scaled = a * v * v + b * v + c;
        let rounded = (scaled * 100.0).round() / 100.0;
        channels.push(TelemetryChannelVal {
            label,
            value: rounded,
            unit,
        });
    }
    AprsTelemetry {
        seq,
        timestamp_ms: now_ms,
        channels,
        bits: bits.to_string(),
    }
}

fn parse_aprs_weather(info: &str) -> Option<AprsWeather> {
    // Look for APRS weather pattern `_...c...s...g...t...` or `.../...g...t...`
    let has_wx_tokens = info.contains("t")
        && (info.contains("g") || info.contains("b") || info.contains("h") || info.starts_with('_'));
    if !has_wx_tokens {
        return None;
    }
    let parse_n = |tag: char, n: usize| -> Option<i32> {
        let bytes = info.as_bytes();
        for i in 0..bytes.len().saturating_sub(n) {
            if bytes[i] == tag as u8 {
                let slice = &info[i + 1..i + 1 + n];
                if slice.bytes().all(|c| c.is_ascii_digit() || c == b'-') {
                    if let Ok(v) = slice.parse::<i32>() {
                        return Some(v);
                    }
                }
            }
        }
        None
    };

    let temp_f = parse_n('t', 3);
    let hum = parse_n('h', 2).map(|h| if h == 0 { 100 } else { h.clamp(1, 100) as u8 });
    let baro = parse_n('b', 5).map(|b| b as f32 / 10.0).filter(|&p| (850.0..=1100.0).contains(&p));
    let wind_dir = parse_n('c', 3).filter(|&d| (0..=360).contains(&d)).map(|d| d as u16);
    let wind_mph = parse_n('s', 3);
    let gust_mph = parse_n('g', 3);
    let rain_1h = parse_n('r', 3).map(|r| ((r as f32 * 0.254) * 10.0).round() / 10.0);
    let rain_24h = parse_n('p', 3).map(|r| ((r as f32 * 0.254) * 10.0).round() / 10.0);

    let temp_c = temp_f
        .map(|f| (((f as f32 - 32.0) * 5.0 / 9.0) * 10.0).round() / 10.0)
        .filter(|&c| (-60.0..=70.0).contains(&c));
    let wind_ms = wind_mph.map(|m| ((m as f32 * 0.44704) * 10.0).round() / 10.0);
    let wind_gust_ms = gust_mph.map(|m| ((m as f32 * 0.44704) * 10.0).round() / 10.0);

    // Require at least 2 weather fields (e.g. temp + hum/pressure/wind) to avoid false matches in comments
    let count = [
        temp_c.is_some(),
        hum.is_some(),
        baro.is_some(),
        wind_ms.is_some(),
        gust_mph.is_some(),
    ]
    .iter()
    .filter(|&&x| x)
    .count();
    if count < 2 {
        return None;
    }

    Some(AprsWeather {
        temp_c,
        humidity_pct: hum,
        pressure_hpa: baro,
        wind_dir_deg: wind_dir,
        wind_ms,
        wind_gust_ms,
        rain_1h_mm: rain_1h,
        rain_24h_mm: rain_24h,
    })
}

fn extract_voltage_v(info: &str) -> Option<f32> {
    // Matches `Batt=4.22V`, `Bat: 12.6V`, `V_Bat=3.95V`, `4.22V`
    let bytes = info.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'V' || bytes[i] == b'v' {
            let mut start = i;
            let mut has_dot = false;
            while start > 0 {
                let c = bytes[start - 1];
                if c.is_ascii_digit() {
                    start -= 1;
                } else if c == b'.' && !has_dot {
                    has_dot = true;
                    start -= 1;
                } else {
                    break;
                }
            }
            if has_dot && start < i {
                if let Ok(v) = info[start..i].parse::<f32>() {
                    if (2.0..=32.0).contains(&v) {
                        return Some((v * 100.0).round() / 100.0);
                    }
                }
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
    let p = parse_aprs_position_full(info)?;
    Some((p.lat, p.lon, p.alt_m, p.comment, p.obj_name))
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

        // Rich APRS telemetry + PARM/UNIT/EQNS + voltage + status merging for SP3KAU-2!
        let (tx, _rx) = broadcast::channel(16);
        let store = Arc::new(MapStore {
            stations: RwLock::new(HashMap::new()),
            qth: RwLock::new(ServerQth {
                lat: Some(52.4064),
                lon: Some(16.9252),
                name: "Test QTH".into(),
                grid: Some("JO82lj".into()),
            }),
            verify_cache: RwLock::new(HashMap::new()),
            verify_in_flight: RwLock::new(HashSet::new()),
        });
        let m_pos = DigitalMessage::with_meta(
            "APRS",
            Some("SP3KAU-2".into()),
            Some("APRS via WIDE1-1*".into()),
            "!5213.78N/01655.51E#Klub LOK LoRa APRS Digi Batt=4.22V",
            None,
        );
        let f1 = store.ingest_digital_message(&m_pos, 144_800_000, &tx).unwrap();
        assert!(f1.has_position);
        assert_eq!(f1.symbol_name, "Digipeater");
        assert_eq!(f1.voltage_v, Some(4.22));
        assert_eq!(f1.verify_status, "unverified");

        let m_parm = DigitalMessage::with_meta("APRS", Some("SP3KAU-2".into()), None, ":SP3KAU-2 :PARM.TX,RX,Digi,V_Bat,V_Ext", None);
        let m_unit = DigitalMessage::with_meta("APRS", Some("SP3KAU-2".into()), None, ":SP3KAU-2 :UNIT.Count,Count,Count,VDC,VDC", None);
        let m_tel = DigitalMessage::with_meta("APRS", Some("SP3KAU-2".into()), None, "T#042,492,939,126,0,0,00000000", None);
        let m_st = DigitalMessage::with_meta("APRS", Some("SP3KAU-2".into()), None, ">System booted at 13:11:54Z W1 TX&RX 434.855MHz 1200bps", None);
        store.ingest_digital_message(&m_parm, 144_800_000, &tx);
        store.ingest_digital_message(&m_unit, 144_800_000, &tx);
        store.ingest_digital_message(&m_tel, 144_800_000, &tx);
        let f2 = store.ingest_digital_message(&m_st, 144_800_000, &tx).unwrap();
        assert_eq!(f2.hits, 5);
        assert!(f2.has_position);
        assert_eq!(f2.verify_status, "unverified");
        assert!(f2.status_text.contains("System booted"));
        let tel = f2.telemetry.expect("telemetry parsed");
        assert_eq!(tel.channels[0].label, "TX");
        assert_eq!(tel.channels[0].value, 492.0);
        assert_eq!(tel.channels[0].unit, "Count");
        assert_eq!(tel.channels[2].label, "Digi");
        assert_eq!(tel.channels[2].value, 126.0);

        // Verify base callsign stripping, registry JSON parsers, AIS MMSI & Admin override
        assert_eq!(extract_base_callsign("SP3KAU-2"), "SP3KAU");
        assert_eq!(extract_base_callsign("DL/SP9ABC/P"), "SP9ABC");
        assert_eq!(check_ais_mmsi("261001234"), Some(("261001234".into(), "Polska")));

        let rid = serde_json::json!({
            "count": 1,
            "results": [{ "callsign": "SP9ABC", "fname": "Jan", "surname": "Kowalski", "city": "Krakow", "country": "Poland", "id": 2601234 }]
        });
        let (rid_det, _, _, _) = parse_radioid_json(&rid).expect("RadioID parsed");
        assert!(rid_det.contains("Jan Kowalski") && rid_det.contains("Krakow") && rid_det.contains("2601234"));

        let ham = serde_json::json!({
            "hamdb": {
                "messages": { "status": "OK" },
                "callsign": { "fname": "Adam", "name": "Nowak", "addr2": "Warsaw", "country": "Poland", "grid": "KO02", "lat": "52.2297", "lon": "21.0122" }
            }
        });
        let (ham_det, hlat, hlon, hgrid) = parse_hamdb_json(&ham).expect("HamDB parsed");
        assert!(ham_det.contains("Adam Nowak") && ham_det.contains("KO02"));
        assert_eq!(hgrid.as_deref(), Some("KO02"));
        assert!((hlat.unwrap() - 52.2297).abs() < 1e-4 && (hlon.unwrap() - 21.0122).abs() < 1e-4);

        let ac = serde_json::json!({
            "response": { "aircraft": { "registration": "SP-LVA", "manufacturer": "Boeing", "type": "737 MAX 8", "registered_owner": "LOT Polish Airlines" } }
        });
        let ac_det = parse_adsbdb_json(&ac).expect("adsbdb parsed");
        assert!(ac_det.contains("SP-LVA") && ac_det.contains("LOT Polish Airlines"));

        let rpt = serde_json::json!({
            "count": 1,
            "results": [{ "callsign": "SR3POZ", "city": "Poznan", "country": "Poland", "trustee": "SP3KAU", "latitude": "52.4064", "longitude": "16.9252" }]
        });
        let (rpt_det, _, _, rpt_grid) = parse_radioid_repeater_json(&rpt).expect("RadioID repeater parsed");
        assert!(rpt_det.contains("Poznan") && rpt_grid.is_some());

        let cl = serde_json::json!({
            "status": "VALID",
            "name": "JOHN DOE",
            "current": { "operClass": "EXTRA" },
            "location": { "latitude": "40.7128", "longitude": "-74.0060", "gridsquare": "FN20" }
        });
        let (cl_det, _, _, cl_grid) = parse_callook_json(&cl).expect("Callook parsed");
        assert!(cl_det.contains("JOHN DOE") && cl_grid.as_deref() == Some("FN20"));

        let hx = serde_json::json!({ "Registration": "SP-LRA", "Type": "B788", "RegisteredOwners": "LOT" });
        let hx_det = parse_hexdb_json(&hx).expect("hexdb parsed");
        assert!(hx_det.contains("SP-LRA") && hx_det.contains("B788"));

        let man = store.set_manual_verification("SP3KAU-2", Some(false), &tx).unwrap();
        assert_eq!(man.verify_status, "unverified");
        assert!(store.delete_station("SP3KAU-2", &tx));
        assert!(store.list_stations().is_empty());
    }
}
