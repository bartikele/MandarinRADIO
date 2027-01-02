//! Admin-defined Global Predefined Channel Catalog (`radioserver_presets.json`).
//!
//! Supports categories: Broadcast FM, Broadcast DAB/DAB+, Amatorskie, Przemiennik,
//! Służby, Lotnictwo, Inne — with station logos, DAB+ sub-station lists, modulation,
//! tone squelch (CTCSS/DCS), DMR traffic type, and transmitter coordinates (lat/lon)
//! so users automatically get nearest-transmitter recommendations relative to server QTH!

use anyhow::{bail, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::DemodMode;
use crate::map::haversine_km;

const PRESETS_FILE: &str = "radioserver_presets.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetCategory {
    BroadcastFm,
    BroadcastDab,
    Amateur,
    Repeater,
    Services,
    Aviation,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DabSubStation {
    pub name: String,
    #[serde(default)]
    pub sid: String,
    #[serde(default)]
    pub logo_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PredefinedChannel {
    pub id: String,
    pub category: PresetCategory,
    pub name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    #[serde(default)]
    pub logo_url: String,
    /// Optional transmitter coordinates (for FM broadcast, DAB+, Repeaters)
    #[serde(default)]
    pub tx_lat: Option<f64>,
    #[serde(default)]
    pub tx_lon: Option<f64>,
    #[serde(default)]
    pub tx_location_name: String,
    /// DAB / DAB+ channel label (e.g. "12A") & stations in this multiplex
    #[serde(default)]
    pub dab_channel: Option<String>,
    #[serde(default)]
    pub dab_stations: Vec<DabSubStation>,
    /// Digital / DMR traffic hint: "auto" | "voice" | "data"
    #[serde(default = "default_dmr_traffic")]
    pub dmr_traffic: String,
    /// Tone squelch: "off" | "ctcss" | "dcs"
    #[serde(default = "default_tone_mode")]
    pub tone_mode: String,
    #[serde(default = "default_ctcss_hz")]
    pub ctcss_hz: f32,
    #[serde(default = "default_dcs_code")]
    pub dcs_code: u16,
    #[serde(default)]
    pub dcs_inverted: bool,
    /// Expected output actions: any subset of ["voice", "data", "image"]
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub created_at: u64,
}

fn default_dmr_traffic() -> String {
    "auto".to_string()
}
fn default_tone_mode() -> String {
    "off".to_string()
}
fn default_ctcss_hz() -> f32 {
    88.5
}
fn default_dcs_code() -> u16 {
    23
}

/// Catalog entry annotated with live distance from the Server QTH and whether it is
/// the closest transmitter for that station name (e.g. RMF FM 96.4 vs 100.6 MHz).
#[derive(Debug, Clone, Serialize)]
pub struct AnnotatedPreset {
    #[serde(flatten)]
    pub channel: PredefinedChannel,
    pub distance_km: Option<f64>,
    pub recommended_nearest: bool,
}

pub struct PresetStore {
    items: RwLock<Vec<PredefinedChannel>>,
}

impl PresetStore {
    pub fn load_or_new() -> Self {
        let items: Vec<PredefinedChannel> = if Path::new(PRESETS_FILE).is_file() {
            std::fs::read_to_string(PRESETS_FILE)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            items: RwLock::new(items),
        }
    }

    pub fn list_annotated(&self, qth_lat: Option<f64>, qth_lon: Option<f64>) -> Vec<AnnotatedPreset> {
        let raw = self.items.read().clone();
        let mut annotated: Vec<AnnotatedPreset> = raw
            .into_iter()
            .map(|ch| {
                let dist = match (qth_lat, qth_lon, ch.tx_lat, ch.tx_lon) {
                    (Some(la1), Some(lo1), Some(la2), Some(lo2)) => {
                        let d = haversine_km(la1, lo1, la2, lo2);
                        Some((d * 10.0).round() / 10.0)
                    }
                    _ => None,
                };
                AnnotatedPreset {
                    channel: ch,
                    distance_km: dist,
                    recommended_nearest: false,
                }
            })
            .collect();

        // For channels sharing the same normalized station name (e.g. "RMF FM" on 96.4 vs 100.6),
        // mark the transmitter closest to the server's QTH as `recommended_nearest = true`!
        let mut best_by_name: HashMap<String, (usize, f64)> = HashMap::new();
        for (idx, item) in annotated.iter().enumerate() {
            if let Some(d) = item.distance_km {
                let key = format!(
                    "{:?}:{}",
                    item.channel.category,
                    item.channel.name.trim().to_ascii_lowercase()
                );
                let replace = best_by_name
                    .get(&key)
                    .map_or(true, |&(_, best_d)| d < best_d);
                if replace {
                    best_by_name.insert(key, (idx, d));
                }
            }
        }
        for (_, (idx, _)) in best_by_name {
            if let Some(entry) = annotated.get_mut(idx) {
                entry.recommended_nearest = true;
            }
        }

        // Sort nearest first (when distances exist), then alphabetically
        annotated.sort_by(|a, b| match (a.distance_km, b.distance_km) {
            (Some(da), Some(db)) => da
                .partial_cmp(&db)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.channel.name.cmp(&b.channel.name)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.channel.name.cmp(&b.channel.name),
        });
        annotated
    }

    pub fn upsert(&self, mut ch: PredefinedChannel) -> Result<PredefinedChannel> {
        ch.name = ch.name.trim().to_string();
        if ch.name.is_empty() {
            bail!("Podaj nazwę kanału.");
        }
        if ch.freq_hz < crate::config::MIN_FREQ_HZ || ch.freq_hz > crate::config::MAX_FREQ_HZ {
            bail!("Częstotliwość poza zakresem odbiornika (50 Hz – 6 GHz).");
        }
        if ch.id.trim().is_empty() {
            ch.id = format!("pre_{}", now_millis());
        }
        if ch.created_at == 0 {
            ch.created_at = now_secs();
        }
        let mut list = self.items.write();
        if let Some(existing) = list.iter_mut().find(|x| x.id == ch.id) {
            *existing = ch.clone();
        } else {
            list.push(ch.clone());
        }
        save_presets(&list);
        Ok(ch)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut list = self.items.write();
        let before = list.len();
        list.retain(|x| x.id != id);
        if list.len() == before {
            bail!("Nie znaleziono predefiniowanego kanału.");
        }
        save_presets(&list);
        Ok(())
    }

    pub fn clear_all(&self) {
        self.items.write().clear();
        let _ = std::fs::remove_file(PRESETS_FILE);
    }

    /// Look up an admin-defined station logo matching a frequency (±55 kHz) and optional name.
    pub fn find_logo_for_freq(&self, freq_hz: u64) -> Option<String> {
        let list = self.items.read();
        list.iter()
            .find(|c| {
                !c.logo_url.is_empty()
                    && (c.freq_hz as i64 - freq_hz as i64).abs() <= 55_000
            })
            .map(|c| c.logo_url.clone())
    }

    /// Backfill: converts any legacy inline `data:image/...` logos in saved presets (and DAB sub-stations)
    /// into optimized multi-format `/api/logos/<id>` URLs and persists `radioserver_presets.json`.
    pub fn migrate_inline_logos(&self, logos: &crate::logos::StationLogoManager) -> usize {
        let mut list = self.items.write();
        let mut migrated = 0usize;
        for ch in list.iter_mut() {
            if let Some(new_url) = logos.ingest_data_url(&ch.logo_url) {
                ch.logo_url = new_url;
                migrated += 1;
            }
            for sub in ch.dab_stations.iter_mut() {
                if let Some(new_url) = logos.ingest_data_url(&sub.logo_url) {
                    sub.logo_url = new_url;
                    migrated += 1;
                }
            }
        }
        if migrated > 0 {
            save_presets(&list);
        }
        migrated
    }
}

fn save_presets(list: &[PredefinedChannel]) {
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = std::fs::write(PRESETS_FILE, json);
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
