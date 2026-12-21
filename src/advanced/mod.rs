//! RadioServer Advanced PC Mode Suite ("Tryb Zaawansowany").
//!
//! Unifies all 36 categories / ~400 RF decoders, analyzers, meters, monitors, satellite receivers,
//! TV/FPV decoders, Plug & Play Codec Installer, and Custom Mode Builder behind a zero-overhead
//! engine that only runs when the user enables an advanced module on PC.

pub mod catalog;
pub mod comms_paging;
pub mod hf_modes;
pub mod installer;
pub mod meters;
pub mod nav_radar;
pub mod rfi;
pub mod science_weather;
pub mod wideband_iot;

use anyhow::{bail, Result};
use parking_lot::RwLock;
use rustfft::num_complex::Complex32;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::DemodMode;
use catalog::{AdvCategoryInfo, AdvEngineKind, AdvFeatureSpec};

const CUSTOM_MODES_FILE: &str = "radioserver_custom_modes.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvMetric {
    pub label: String,
    pub value: String,
    pub unit: String,
    pub status: String, // "ok" | "warn" | "info"
}

impl AdvMetric {
    pub fn new(
        label: impl Into<String>,
        value: impl Into<String>,
        unit: impl Into<String>,
        status: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            unit: unit.into(),
            status: status.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvFrame {
    pub tag: String,
    pub text: String,
    pub hex: Option<String>,
    pub timestamp_ms: u64,
}

impl AdvFrame {
    pub fn new(tag: impl Into<String>, text: impl Into<String>, hex: Option<String>) -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            tag: tag.into(),
            text: text.into(),
            hex,
            timestamp_ms: ts,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AdvVisual {
    Waveform {
        title: String,
        points: Vec<f32>,
        min_y: f32,
        max_y: f32,
    },
    Spectrum {
        title: String,
        bins: Vec<f32>,
        span_hz: f32,
    },
    Constellation {
        title: String,
        points: Vec<[f32; 2]>,
    },
    Gauge {
        label: String,
        value: f32,
        min: f32,
        max: f32,
        unit: String,
    },
    GrayscaleImage {
        title: String,
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvTelemetry {
    pub feature_id: String,
    pub status: String,
    pub metrics: Vec<AdvMetric>,
    pub frames: Vec<AdvFrame>,
    pub visual: Option<AdvVisual>,
}

/// User-defined mode created with Custom Mode Builder (persisted to JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomModeDef {
    pub id: String,
    pub name: String,
    pub description: String,
    pub default_freq_hz: u64,
    pub default_mode: DemodMode,
    pub low_cut_hz: f32,
    pub high_cut_hz: f32,
    pub demod_type: String,
    pub baud_rate: f64,
    pub shift_hz: f64,
    pub sync_hex: String,
    pub frame_bytes: usize,
    pub crc_type: String,
    pub created_at: u64,
}

pub struct CustomModeStore {
    items: RwLock<Vec<CustomModeDef>>,
}

impl CustomModeStore {
    pub fn load_or_default() -> Self {
        let items = if Path::new(CUSTOM_MODES_FILE).exists() {
            std::fs::read_to_string(CUSTOM_MODES_FILE)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<CustomModeDef>>(&s).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            items: RwLock::new(items),
        }
    }

    pub fn list(&self) -> Vec<CustomModeDef> {
        self.items.read().clone()
    }

    pub fn upsert(&self, mut def: CustomModeDef) -> Result<CustomModeDef> {
        def.name = def.name.trim().to_string();
        if def.name.is_empty() {
            bail!("Podaj nazwę własnego trybu.");
        }
        def.default_freq_hz = def
            .default_freq_hz
            .clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ);
        if def.id.trim().is_empty() {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            def.id = format!("custom_{}", ms);
        }
        if def.created_at == 0 {
            def.created_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
        }
        let mut list = self.items.write();
        if let Some(existing) = list.iter_mut().find(|x| x.id == def.id) {
            *existing = def.clone();
        } else {
            list.push(def.clone());
        }
        if let Ok(json) = serde_json::to_string_pretty(&*list) {
            let _ = std::fs::write(CUSTOM_MODES_FILE, json);
        }
        Ok(def)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut list = self.items.write();
        let before = list.len();
        list.retain(|x| x.id != id);
        if list.len() == before {
            bail!("Nie znaleziono trybu o ID {}.", id);
        }
        if let Ok(json) = serde_json::to_string_pretty(&*list) {
            let _ = std::fs::write(CUSTOM_MODES_FILE, json);
        }
        Ok(())
    }
}

/// Active advanced module selection & per-function parameters (per WebSocket client).
#[derive(Debug, Clone, Default)]
pub struct ActiveAdvancedConfig {
    pub active_feature_id: Option<String>,
    pub params: HashMap<String, Value>,
}

/// Per-client zero-overhead dispatcher for all Advanced Mode DSP engines.
pub struct AdvancedEngine {
    features: Vec<AdvFeatureSpec>,
    active_id: Option<String>,
    active_engine: Option<AdvEngineKind>,
    active_profile: String,
    params: HashMap<String, Value>,
    meters: meters::RfMetersEngine,
    rfi: rfi::RfiHunterEngine,
    nav_radar: nav_radar::NavRadarEngine,
    science: science_weather::ScienceWeatherEngine,
    hf_modes: hf_modes::HfModesEngine,
    comms: comms_paging::CommsPagingEngine,
    wideband: wideband_iot::WidebandIotEngine,
}

impl AdvancedEngine {
    pub fn new() -> Self {
        Self {
            features: catalog::build_catalog(),
            active_id: None,
            active_engine: None,
            active_profile: String::new(),
            params: HashMap::new(),
            meters: meters::RfMetersEngine::new(),
            rfi: rfi::RfiHunterEngine::new(),
            nav_radar: nav_radar::NavRadarEngine::new(),
            science: science_weather::ScienceWeatherEngine::new(),
            hf_modes: hf_modes::HfModesEngine::new(),
            comms: comms_paging::CommsPagingEngine::new(),
            wideband: wideband_iot::WidebandIotEngine::new(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active_id.is_some()
    }

    pub fn configure(&mut self, feature_id: Option<String>, params: HashMap<String, Value>) {
        let changed = self.active_id != feature_id;
        self.params = params;
        if !changed {
            return;
        }
        self.active_id = feature_id.clone();
        self.meters.reset();
        self.rfi.reset();
        self.nav_radar.reset();
        self.science.reset();
        self.hf_modes.reset();
        self.comms.reset();
        self.wideband.reset();

        if let Some(ref fid) = feature_id {
            if let Some(spec) = self.features.iter().find(|f| f.id == fid.as_str()) {
                self.active_engine = Some(spec.engine);
                self.active_profile = spec.profile.to_string();
            } else if fid.starts_with("custom_") {
                self.active_engine = Some(AdvEngineKind::CustomBuilder);
                self.active_profile = "builder".to_string();
            } else {
                self.active_engine = None;
                self.active_profile.clear();
            }
        } else {
            self.active_engine = None;
            self.active_profile.clear();
        }
    }

    /// Runs the currently selected Advanced Mode engine (zero CPU when inactive!).
    /// Returns optional telemetry frame and optional replacement descrambled PCM audio.
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        baseband_iq: &[Complex32],
        baseband_rate: f32,
        audio_f32: &[f32],
        raw_iq_u8: &[u8],
        center_freq_hz: u64,
        raw_sample_rate: u32,
        tune_freq_hz: u64,
        s_meter_db: f32,
    ) -> (Option<AdvTelemetry>, Option<Vec<i16>>) {
        let (fid, eng) = match (&self.active_id, self.active_engine) {
            (Some(id), Some(e)) => (id.clone(), e),
            _ => return (None, None),
        };
        let profile = self.active_profile.clone();

        match eng {
            AdvEngineKind::Meter => (
                self.meters.process(
                    &fid,
                    &profile,
                    &self.params,
                    baseband_iq,
                    baseband_rate,
                    audio_f32,
                    raw_iq_u8,
                    tune_freq_hz,
                    s_meter_db,
                ),
                None,
            ),
            AdvEngineKind::Rfi => (
                self.rfi.process(
                    &fid,
                    &profile,
                    &self.params,
                    baseband_iq,
                    baseband_rate,
                    raw_iq_u8,
                    center_freq_hz,
                    raw_sample_rate,
                    tune_freq_hz,
                ),
                None,
            ),
            AdvEngineKind::NavRadar => self.nav_radar.process(
                &fid,
                &profile,
                &self.params,
                baseband_iq,
                baseband_rate,
                audio_f32,
                raw_iq_u8,
                raw_sample_rate,
                tune_freq_hz,
                s_meter_db,
            ),
            AdvEngineKind::ScienceWeather => (
                self.science.process(
                    &fid,
                    &profile,
                    &self.params,
                    baseband_iq,
                    baseband_rate,
                    audio_f32,
                    tune_freq_hz,
                    s_meter_db,
                ),
                None,
            ),
            AdvEngineKind::HfModes => (
                self.hf_modes.process(
                    &fid,
                    &profile,
                    &self.params,
                    baseband_iq,
                    audio_f32,
                    tune_freq_hz,
                    s_meter_db,
                ),
                None,
            ),
            AdvEngineKind::CommsPaging => (
                self.comms.process(
                    &fid,
                    &profile,
                    &self.params,
                    baseband_iq,
                    baseband_rate,
                    audio_f32,
                    raw_iq_u8,
                    center_freq_hz,
                    raw_sample_rate,
                    tune_freq_hz,
                    s_meter_db,
                ),
                None,
            ),
            AdvEngineKind::WidebandIot | AdvEngineKind::CustomBuilder => (
                self.wideband.process(
                    &fid,
                    &profile,
                    &self.params,
                    baseband_iq,
                    baseband_rate,
                    audio_f32,
                    raw_iq_u8,
                    center_freq_hz,
                    raw_sample_rate,
                    tune_freq_hz,
                    s_meter_db,
                ),
                None,
            ),
        }
    }
}

pub fn catalog_payload(custom_modes: &[CustomModeDef]) -> serde_json::Value {
    let features = catalog::build_catalog();
    let categories: Vec<AdvCategoryInfo> = catalog::list_categories(&features);
    serde_json::json!({
        "categories": categories,
        "features": features,
        "custom_modes": custom_modes,
        "total_features": features.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_advanced_catalog_complete_and_unique() {
        let feats = catalog::build_catalog();
        let cats = catalog::list_categories(&feats);
        assert!(feats.len() >= 385, "Expected >= 385 features, got {}", feats.len());
        assert!(cats.len() >= 33, "Expected >= 33 categories, got {}", cats.len());
        let mut seen = std::collections::HashSet::new();
        for f in &feats {
            assert!(seen.insert(f.id), "Duplicate feature id: {}", f.id);
            assert!(!f.params.is_empty(), "Feature {} must have configurable params", f.id);
        }
    }
}
