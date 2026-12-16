use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::sdr::DirectSamplingMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendMode {
    Usb,
    #[serde(rename = "rtl_tcp")]
    RtlTcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HardwareModel {
    Auto,
    #[serde(rename = "v3")]
    BlogV3,
    #[serde(rename = "v4")]
    BlogV4,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub setup_completed: bool,
    pub show_startup_wizard: bool,
    pub backend_mode: BackendMode,
    pub usb_device_index: usize,
    pub rtl_tcp_addr: String,
    pub hardware_model: HardwareModel,
    pub center_freq_hz: u64,
    pub sample_rate: u32,
    pub default_mode: DemodMode,
    pub gain_auto: bool,
    pub gain_tenths_db: i32,
    pub ppm: i32,
    pub direct_sampling: DirectSamplingMode,
    pub v4_notch_filter: bool,
    pub bias_tee: bool,
    pub rtl_agc: bool,
    pub fft_size: usize,
    pub waterfall_fps: u32,
    pub waterfall_smoothing: f32,
    /// Server receiver location (QTH) configured by Admin for amateur radio distance/bearing map
    pub server_lat: Option<f64>,
    pub server_lon: Option<f64>,
    pub server_qth_name: String,
    /// Persistent single-operator receiver state (synced live across all connected sessions & restored on restart)
    pub last_tune_freq_hz: u64,
    pub last_mode: DemodMode,
    pub last_low_cut_hz: f32,
    pub last_high_cut_hz: f32,
    pub last_squelch_db: f32,
    pub last_volume: f32,
    pub last_agc: bool,
    pub last_nr: bool,
    pub last_deemphasis_us: f32,
    pub last_fm_enhance: bool,
    pub last_fm_dehiss: bool,
    pub last_fm_bass_db: f32,
    pub last_fm_clarity_db: f32,
    pub last_dab_sid: Option<u32>,
    pub last_tone_mode: String,
    pub last_ctcss_hz: f32,
    pub last_dcs_code: u16,
    pub last_dcs_inverted: bool,
    /// Built-in rtl_tcp relay server (shares RTL-SDR over LAN to SDR#, SDR++, GQRX, etc.)
    pub rtltcp_server_enabled: bool,
    pub rtltcp_server_bind: String,
    pub rtltcp_server_port: u16,
    pub rtltcp_server_allow_control: bool,
    /// Wi-Fi / LAN streaming optimization settings for rtl_tcp
    pub rtltcp_profile: String,       // "wifi" | "wifi_weak" | "lan" | "custom"
    pub rtltcp_buffer_mb: u32,        // 2..=32 MB deep per-client jitter buffer
    pub rtltcp_sndbuf_kb: u32,        // 128..=4096 KB kernel TCP SO_SNDBUF
    pub rtltcp_coalesce_kb: u32,      // 64..=512 KB vectored write coalescing
    pub rtltcp_nodelay: bool,         // false = smoother Wi-Fi A-MPDU, true = min latency LAN
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            setup_completed: false,
            show_startup_wizard: false,
            backend_mode: BackendMode::Usb,
            usb_device_index: 0,
            rtl_tcp_addr: "127.0.0.1:1234".to_string(),
            hardware_model: HardwareModel::Auto,
            center_freq_hz: 100_000_000,
            sample_rate: 2_048_000,
            default_mode: DemodMode::Wfm,
            gain_auto: true,
            gain_tenths_db: 297,
            ppm: 0,
            direct_sampling: DirectSamplingMode::AutoHf,
            v4_notch_filter: true,
            bias_tee: false,
            rtl_agc: false,
            fft_size: 4096,
            waterfall_fps: 30,
            waterfall_smoothing: 0.45,
            server_lat: None,
            server_lon: None,
            server_qth_name: "MandarinSDR QTH".to_string(),
            last_tune_freq_hz: 100_000_000,
            last_mode: DemodMode::Wfm,
            last_low_cut_hz: -110_000.0,
            last_high_cut_hz: 110_000.0,
            last_squelch_db: -120.0,
            last_volume: 0.75,
            last_agc: true,
            last_nr: false,
            last_deemphasis_us: 50.0,
            last_fm_enhance: true,
            last_fm_dehiss: true,
            last_fm_bass_db: 2.5,
            last_fm_clarity_db: 2.0,
            last_dab_sid: None,
            last_tone_mode: "off".to_string(),
            last_ctcss_hz: 88.5,
            last_dcs_code: 23,
            last_dcs_inverted: false,
            rtltcp_server_enabled: false,
            rtltcp_server_bind: "0.0.0.0".to_string(),
            rtltcp_server_port: 1234,
            rtltcp_server_allow_control: true,
            rtltcp_profile: "wifi".to_string(),
            rtltcp_buffer_mb: 8,
            rtltcp_sndbuf_kb: 2048,
            rtltcp_coalesce_kb: 256,
            rtltcp_nodelay: false,
        }
    }
}

impl AppConfig {
    pub const FILE_NAME: &'static str = "rustsdr.json";

    pub fn load_or_default() -> Self {
        let p = Path::new(Self::FILE_NAME);
        if p.is_file() {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Ok(cfg) = serde_json::from_str::<Self>(&raw) {
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(Self::FILE_NAME, json)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DemodMode {
    // Analog & Baseband
    Wfm,
    Fm,
    Am,
    Sam,
    Lsb,
    Usb,
    Cw,
    Data,
    // Digital Voice
    M17,
    #[serde(rename = "freedv")]
    FreeDv,
    #[serde(rename = "radel")]
    RadeL,
    #[serde(rename = "radeu")]
    RadeU,
    Tetra,
    Dmr,
    Ysf,
    #[serde(rename = "dstar")]
    DStar,
    P25,
    Nxdn,
    // Digital Broadcast
    Drm,
    Dab,
    Hdr,
    // Digital Data & Text
    Dig,
    Aprs,
    Pocsag,
    Rtty,
    Psk31,
    Ft8,
    Wspr,
    Adsb,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeSpec {
    pub id: DemodMode,
    pub label: &'static str,
    pub category: &'static str,
    pub default_low_cut: f32,
    pub default_high_cut: f32,
    pub is_digital: bool,
    pub native_decoder: bool,
    pub external_tool: Option<&'static str>,
    pub description: &'static str,
}

impl DemodMode {
    pub fn spec(self) -> ModeSpec {
        match self {
            DemodMode::Wfm => ModeSpec {
                id: self,
                label: "WFM",
                category: "analog",
                default_low_cut: -110_000.0,
                default_high_cut: 110_000.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Wideband Broadcast FM (240 kSPS) + Stereo + Native IEC 62106 RDS + FM Enhancer",
            },
            DemodMode::Fm => ModeSpec {
                id: self,
                label: "FM",
                category: "analog",
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Narrowband FM (VHF/UHF/PMR/Ham) + Squelch + CTCSS / DCS",
            },
            DemodMode::Am => ModeSpec {
                id: self,
                label: "AM",
                category: "analog",
                default_low_cut: -4_500.0,
                default_high_cut: 4_500.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Amplitude Modulation (Airband, MW, SW)",
            },
            DemodMode::Sam => ModeSpec {
                id: self,
                label: "SAM",
                category: "analog",
                default_low_cut: -4_500.0,
                default_high_cut: 4_500.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Synchronous AM (PLL carrier lock, fading resistant)",
            },
            DemodMode::Lsb => ModeSpec {
                id: self,
                label: "LSB",
                category: "analog",
                default_low_cut: -2_800.0,
                default_high_cut: -200.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Lower Sideband SSB (< 10 MHz HF Ham)",
            },
            DemodMode::Usb => ModeSpec {
                id: self,
                label: "USB",
                category: "analog",
                default_low_cut: 200.0,
                default_high_cut: 2_800.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Upper Sideband SSB (> 10 MHz HF/VHF Ham)",
            },
            DemodMode::Cw => ModeSpec {
                id: self,
                label: "CW",
                category: "analog",
                default_low_cut: 400.0,
                default_high_cut: 1_000.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Continuous Wave Morse + Native adaptive CW text decoder",
            },
            DemodMode::Data => ModeSpec {
                id: self,
                label: "DATA",
                category: "analog",
                default_low_cut: 100.0,
                default_high_cut: 3_200.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Flat wideband un-filtered audio pass-through for external apps",
            },
            DemodMode::M17 => ModeSpec {
                id: self,
                label: "M17",
                category: "digital_voice",
                default_low_cut: -7_000.0,
                default_high_cut: 7_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "M17 4FSK — Wbudowany dekoder mowy Codec2 3200 + LSF/LICH znaki",
            },
            DemodMode::FreeDv => ModeSpec {
                id: self,
                label: "FreeDV",
                category: "digital_voice",
                default_low_cut: 200.0,
                default_high_cut: 2_800.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("freedv_rx"),
                description: "FreeDV HF Digital Voice (700D/700E/1600/2020 via freedv_rx)",
            },
            DemodMode::RadeL => ModeSpec {
                id: self,
                label: "RADE-L",
                category: "digital_voice",
                default_low_cut: -2_600.0,
                default_high_cut: -200.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("rade_rx"),
                description: "FreeDV RADE v1 Radio Autoencoder (LSB)",
            },
            DemodMode::RadeU => ModeSpec {
                id: self,
                label: "RADE-U",
                category: "digital_voice",
                default_low_cut: 200.0,
                default_high_cut: 2_600.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("rade_rx"),
                description: "FreeDV RADE v1 Radio Autoencoder (USB)",
            },
            DemodMode::Tetra => ModeSpec {
                id: self,
                label: "TETRA",
                category: "digital_voice",
                default_low_cut: -12_500.0,
                default_high_cut: 12_500.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("tetra-rx"),
                description: "TETRA pi/4-DQPSK 25 kHz Trunked Radio (native burst detect + tetra-rx)",
            },
            DemodMode::Dmr => ModeSpec {
                id: self,
                label: "DMR",
                category: "digital_voice",
                default_low_cut: -7_000.0,
                default_high_cut: 7_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "DMR Tier I/II/III (BS/MS/DMO TS1 & TS2) — Wbudowany dekoder mowy AMBE+2 (TG/ID/CC)",
            },
            DemodMode::Ysf => ModeSpec {
                id: self,
                label: "YSF",
                category: "digital_voice",
                default_low_cut: -7_000.0,
                default_high_cut: 7_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "Yaesu System Fusion C4FM (DN / VW / V/D1) — Wbudowany dekoder mowy AMBE+2 & IMBE",
            },
            DemodMode::DStar => ModeSpec {
                id: self,
                label: "D-Star",
                category: "digital_voice",
                default_low_cut: -6_500.0,
                default_high_cut: 6_500.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "D-Star GMSK — Wbudowany dekoder mowy AMBE 3600x2400 + Slow Data TXT",
            },
            DemodMode::P25 => ModeSpec {
                id: self,
                label: "P25",
                category: "digital_voice",
                default_low_cut: -7_000.0,
                default_high_cut: 7_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "APCO Project 25 Phase 1 — Wbudowany dekoder mowy C4FM + IMBE 7200 (NAC/LDU1/LDU2)",
            },
            DemodMode::Nxdn => ModeSpec {
                id: self,
                label: "NXDN",
                category: "digital_voice",
                default_low_cut: -6_000.0,
                default_high_cut: 6_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "NXDN48 & NXDN96 (NEXEDGE/IDAS) — Wbudowany dekoder mowy 4FSK + AMBE+2",
            },
            DemodMode::Drm => ModeSpec {
                id: self,
                label: "DRM",
                category: "broadcast",
                default_low_cut: -5_000.0,
                default_high_cut: 5_000.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("dream"),
                description: "Digital Radio Mondiale OFDM SW/MW Broadcast (via dream)",
            },
            DemodMode::Dab => ModeSpec {
                id: self,
                label: "DAB/DAB+",
                category: "broadcast",
                default_low_cut: -768_000.0,
                default_high_cut: 768_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "DAB/DAB+ Band III 1.536 MHz OFDM + HE-AAC Audio + DLS + MOT Icons (Built-in)",
            },
            DemodMode::Hdr => ModeSpec {
                id: self,
                label: "HDR",
                category: "broadcast",
                default_low_cut: -200_000.0,
                default_high_cut: 200_000.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("nrsc5"),
                description: "HD Radio / NRSC-5 IBOC Digital FM/AM (via nrsc5)",
            },
            DemodMode::Dig => ModeSpec {
                id: self,
                label: "DIG",
                category: "digital_data",
                default_low_cut: 100.0,
                default_high_cut: 3_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("jt9"),
                description: "Universal Digital Data USB (FT8/FT4/JS8/SSTV/Multi-decoder)",
            },
            DemodMode::Aprs => ModeSpec {
                id: self,
                label: "APRS",
                category: "digital_data",
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "APRS / AX.25 1200 baud AFSK Packet Radio (100% Native Rust)",
            },
            DemodMode::Pocsag => ModeSpec {
                id: self,
                label: "POCSAG",
                category: "digital_data",
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "POCSAG 512/1200/2400 baud Pager (100% Native Rust)",
            },
            DemodMode::Rtty => ModeSpec {
                id: self,
                label: "RTTY",
                category: "digital_data",
                default_low_cut: 800.0,
                default_high_cut: 2_600.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "RTTY 45.45 baud 170 Hz Shift ITA2 Baudot (100% Native Rust)",
            },
            DemodMode::Psk31 => ModeSpec {
                id: self,
                label: "PSK31",
                category: "digital_data",
                default_low_cut: 800.0,
                default_high_cut: 2_200.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "BPSK31 31.25 baud Varicode Live Text (100% Native Rust)",
            },
            DemodMode::Ft8 => ModeSpec {
                id: self,
                label: "FT8",
                category: "digital_data",
                default_low_cut: 100.0,
                default_high_cut: 3_000.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("jt9"),
                description: "FT8 Weak-Signal 15s Cycle (via WSJT-X jt9)",
            },
            DemodMode::Wspr => ModeSpec {
                id: self,
                label: "WSPR",
                category: "digital_data",
                default_low_cut: 1_350.0,
                default_high_cut: 1_650.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("wsprd"),
                description: "WSPR Weak-Signal Propagation Reporter (via wsprd)",
            },
            DemodMode::Adsb => ModeSpec {
                id: self,
                label: "ADS-B",
                category: "digital_data",
                default_low_cut: -1_000_000.0,
                default_high_cut: 1_000_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("dump1090"),
                description: "ADS-B 1090 MHz Mode-S Aircraft Transponder (Native DF17 + dump1090)",
            },
        }
    }

    pub fn all_specs() -> Vec<ModeSpec> {
        use DemodMode::*;
        [
            Wfm, Fm, Am, Sam, Lsb, Usb, Cw, Data,
            M17, FreeDv, RadeL, RadeU, Tetra, Dmr, Ysf, DStar, P25, Nxdn,
            Drm, Dab, Hdr,
            Dig, Aprs, Pocsag, Rtty, Psk31, Ft8, Wspr, Adsb,
        ]
        .into_iter()
        .map(DemodMode::spec)
        .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandPreset {
    pub name: &'static str,
    pub group: &'static str,
    pub center_freq_hz: u64,
    pub tune_freq_hz: u64,
    pub sample_rate: u32,
    pub mode: DemodMode,
    pub direct_sampling_hint: bool,
}

pub fn default_presets() -> Vec<BandPreset> {
    vec![
        BandPreset {
            name: "FM Broadcast (88-108 MHz)",
            group: "Broadcast",
            center_freq_hz: 100_000_000,
            tune_freq_hz: 100_000_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Wfm,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "DAB+ Band III (11A-12D)",
            group: "Broadcast",
            center_freq_hz: 223_936_000,
            tune_freq_hz: 223_936_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Dab,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "Airband AM (118-137 MHz)",
            group: "VHF",
            center_freq_hz: 121_500_000,
            tune_freq_hz: 121_500_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Am,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "2m Amateur & APRS (144.8 MHz)",
            group: "VHF",
            center_freq_hz: 145_000_000,
            tune_freq_hz: 144_800_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Aprs,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "NOAA Weather Sat (137.5 MHz)",
            group: "VHF",
            center_freq_hz: 137_500_000,
            tune_freq_hz: 137_620_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Fm,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "TETRA Europe (390-395 MHz)",
            group: "UHF",
            center_freq_hz: 392_000_000,
            tune_freq_hz: 392_000_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Tetra,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "70cm Ham / M17 / DMR (433-439 MHz)",
            group: "UHF",
            center_freq_hz: 433_500_000,
            tune_freq_hz: 433_500_000,
            sample_rate: 2_048_000,
            mode: DemodMode::M17,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "PMR446 Walkie-Talkie",
            group: "UHF",
            center_freq_hz: 446_100_000,
            tune_freq_hz: 446_006_250,
            sample_rate: 1_024_000,
            mode: DemodMode::Fm,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "POCSAG Pagers (169-174 MHz)",
            group: "VHF",
            center_freq_hz: 173_225_000,
            tune_freq_hz: 173_225_000,
            sample_rate: 1_024_000,
            mode: DemodMode::Pocsag,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "ADS-B Aircraft (1090 MHz)",
            group: "L-Band",
            center_freq_hz: 1_090_000_000,
            tune_freq_hz: 1_090_000_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Adsb,
            direct_sampling_hint: false,
        },
        BandPreset {
            name: "80m HF LSB / RADE-L (3.7 MHz - V3 Q-Branch)",
            group: "HF (V3 Direct)",
            center_freq_hz: 3_700_000,
            tune_freq_hz: 3_700_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Lsb,
            direct_sampling_hint: true,
        },
        BandPreset {
            name: "40m HF CW/FT8/LSB (7.074 MHz - V3 Q-Branch)",
            group: "HF (V3 Direct)",
            center_freq_hz: 7_100_000,
            tune_freq_hz: 7_074_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Dig,
            direct_sampling_hint: true,
        },
        BandPreset {
            name: "20m HF USB/FreeDV/RADE-U (14.236 MHz - V3)",
            group: "HF (V3 Direct)",
            center_freq_hz: 14_200_000,
            tune_freq_hz: 14_236_000,
            sample_rate: 2_048_000,
            mode: DemodMode::FreeDv,
            direct_sampling_hint: true,
        },
        BandPreset {
            name: "Shortwave Broadcast AM/SAM/DRM (6-10 MHz)",
            group: "HF (V3 Direct)",
            center_freq_hz: 7_300_000,
            tune_freq_hz: 7_300_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Sam,
            direct_sampling_hint: true,
        },
        BandPreset {
            name: "CB Radio 27 MHz AM/FM",
            group: "HF/VHF",
            center_freq_hz: 27_180_000,
            tune_freq_hz: 27_180_000,
            sample_rate: 2_048_000,
            mode: DemodMode::Am,
            direct_sampling_hint: false,
        },
    ]
}
