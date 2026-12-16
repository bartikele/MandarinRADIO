pub mod rtl_tcp;
pub mod rtlsdr_usb;
pub mod rtltcp_server;

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::config::HardwareModel;

/// Zero-copy shared block of raw interleaved 8-bit unsigned I/Q samples
/// directly from RTL2832U (I0, Q0, I1, Q1, ...), tagged with the hardware state
/// at the moment the block was captured.
#[derive(Debug, Clone)]
pub struct IqBlock {
    pub samples: Arc<Vec<u8>>,
    pub center_freq_hz: u64,
    pub sample_rate: u32,
    #[allow(dead_code)]
    pub seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirectSamplingMode {
    Off,
    IBranch,
    QBranch,
    /// RTL-SDR Blog V3 smart mode: automatically enables Q-branch direct sampling
    /// below 24 MHz and quadrature R820T2 tuner at >= 24 MHz!
    AutoHf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunerChip {
    R820T2,
    R828D,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RfBandPath {
    Disconnected,
    QuadratureR820T2,
    V3DirectSamplingI,
    V3DirectSamplingQ,
    V4HfUpconverter,
    V4VhfCable1,
    V4UhfAir,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsbDeviceEntry {
    pub index: usize,
    pub name: String,
    pub manufacturer: String,
    pub serial: String,
    pub vid: u16,
    pub pid: u16,
    pub detected_model: HardwareModel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareState {
    pub connected: bool,
    pub error_message: Option<String>,
    pub backend: String,
    pub device_name: String,
    pub detected_model: HardwareModel,
    pub tuner_chip: TunerChip,
    pub rf_band_path: RfBandPath,
    pub is_blog_v4: bool,
    pub v4_upconverter_active: bool,
    pub v4_notch_filter: bool,
    pub center_freq_hz: u64,
    pub sample_rate: u32,
    pub gain_auto: bool,
    pub gain_tenths_db: i32,
    pub ppm: i32,
    pub direct_sampling: DirectSamplingMode,
    pub direct_sampling_active: bool,
    pub bias_tee: bool,
    pub rtl_agc: bool,
    pub available_gains_tenths_db: Vec<i32>,
    pub dropped_blocks: u64,
    pub blocks_per_sec: f32,
}

impl HardwareState {
    pub fn disconnected(center_freq_hz: u64, sample_rate: u32, reason: impl Into<String>) -> Self {
        Self {
            connected: false,
            error_message: Some(reason.into()),
            backend: "disconnected".to_string(),
            device_name: "BRAK ODBIORNIKA RTL-SDR".to_string(),
            detected_model: HardwareModel::Auto,
            tuner_chip: TunerChip::None,
            rf_band_path: RfBandPath::Disconnected,
            is_blog_v4: false,
            v4_upconverter_active: false,
            v4_notch_filter: true,
            center_freq_hz,
            sample_rate,
            gain_auto: true,
            gain_tenths_db: 297,
            ppm: 0,
            direct_sampling: DirectSamplingMode::AutoHf,
            direct_sampling_active: false,
            bias_tee: false,
            rtl_agc: false,
            available_gains_tenths_db: R820T_GAINS_TENTHS_DB.to_vec(),
            dropped_blocks: 0,
            blocks_per_sec: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum HardwareCommand {
    SetCenterFreq(u64),
    SetSampleRate(u32),
    SetGainAuto(bool),
    SetGainTenthsDb(i32),
    SetPpm(i32),
    SetDirectSampling(DirectSamplingMode),
    SetBiasTee(bool),
    SetRtlAgc(bool),
    SetV4NotchFilter(bool),
}

/// Standard R820T / R820T2 / R828D gain steps (in tenths of a dB) from Osmocom librtlsdr
pub const R820T_GAINS_TENTHS_DB: &[i32] = &[
    0, 9, 14, 27, 37, 77, 87, 125, 144, 157, 166, 197, 207, 229, 254, 280, 297, 328, 338, 364,
    372, 386, 402, 421, 434, 439, 445, 480, 496,
];
