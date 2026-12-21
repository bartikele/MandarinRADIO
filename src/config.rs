use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::sdr::DirectSamplingMode;

/// Full supported receiver tuning range: 50 Hz – 6 GHz
pub const MIN_FREQ_HZ: u64 = 50;
pub const MAX_FREQ_HZ: u64 = 6_000_000_000;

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
    pub last_audio_gain_db: f32,
    pub last_voice_enhance: bool,
    pub last_audio_comp: bool,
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
    /// User-supplied NXDN 15-bit Basic Scrambler key (0 = off, 1..=32767 = active)
    pub last_nxdn_scrambler_key: u16,
    /// P25 Phase 1 Trunking (Control Channel TSBK -> Voice Grant auto-follow)
    pub last_p25_trunking: bool,
    pub last_p25_tg_filter: u16,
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
    /// Admin-controlled background scheduled recording & Replay feature
    pub recording_enabled: bool,
    /// Admin-controlled DMR Virtual Hotspot (BrandMeister / DMR+ / TGIF internet bridge)
    pub dmr_hotspot_enabled: bool,
    pub dmr_hotspot_network: String,   // "brandmeister" | "dmrplus" | "tgif" | "custom"
    pub dmr_hotspot_host: String,
    pub dmr_hotspot_port: u16,
    pub dmr_hotspot_dmr_id: String,
    pub dmr_hotspot_callsign: String,
    pub dmr_hotspot_password: String,
    pub dmr_hotspot_talkgroups: String, // comma-separated TG list, e.g. "260, 2600, 2602, 26099"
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
            last_audio_gain_db: 0.0,
            last_voice_enhance: true,
            last_audio_comp: true,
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
            last_nxdn_scrambler_key: 0,
            last_p25_trunking: false,
            last_p25_tg_filter: 0,
            rtltcp_server_enabled: false,
            rtltcp_server_bind: "0.0.0.0".to_string(),
            rtltcp_server_port: 1234,
            rtltcp_server_allow_control: true,
            rtltcp_profile: "wifi".to_string(),
            rtltcp_buffer_mb: 8,
            rtltcp_sndbuf_kb: 2048,
            rtltcp_coalesce_kb: 256,
            rtltcp_nodelay: false,
            recording_enabled: true,
            dmr_hotspot_enabled: false,
            dmr_hotspot_network: "brandmeister".to_string(),
            dmr_hotspot_host: "master.brandmeister.network".to_string(),
            dmr_hotspot_port: 62031,
            dmr_hotspot_dmr_id: String::new(),
            dmr_hotspot_callsign: String::new(),
            dmr_hotspot_password: String::new(),
            dmr_hotspot_talkgroups: "260, 2600, 2602, 26099, 91".to_string(),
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
    Ft4,
    Wspr,
    Sstv,
    Adsb,
    Acars,
    Ais,
    #[serde(rename = "noaa_apt")]
    NoaaApt,
    Meteor,
    Ism433,
    Stqc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeSpec {
    pub id: DemodMode,
    pub label: &'static str,
    pub category: &'static str,
    /// Underlying analog carrier / demodulation mode (e.g. USB for FT8/RTTY/PSK31, NFM for DMR/APRS/POCSAG, AM for ADS-B)
    pub carrier_mode: DemodMode,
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
                carrier_mode: DemodMode::Wfm,
                default_low_cut: -110_000.0,
                default_high_cut: 110_000.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Wideband Broadcast FM (240 kSPS) + Stereo + Native IEC 62106 RDS + FM Enhancer",
            },
            DemodMode::Fm => ModeSpec {
                id: self,
                label: "NFM",
                category: "analog",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: false,
                native_decoder: true,
                external_tool: None,
                description: "Narrowband FM / NFM (VHF/UHF/PMR/Ham) + Squelch + CTCSS / DCS",
            },
            DemodMode::Am => ModeSpec {
                id: self,
                label: "AM",
                category: "analog",
                carrier_mode: DemodMode::Am,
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
                carrier_mode: DemodMode::Sam,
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
                carrier_mode: DemodMode::Lsb,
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
                carrier_mode: DemodMode::Usb,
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
                carrier_mode: DemodMode::Cw,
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
                carrier_mode: DemodMode::Data,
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
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "M17 4FSK (NFM 12.5 kHz) — Wbudowany dekoder mowy Codec2 3200 + LSF/LICH znaki",
            },
            DemodMode::FreeDv => ModeSpec {
                id: self,
                label: "FreeDV",
                category: "digital_voice",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 200.0,
                default_high_cut: 2_800.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("freedv_rx"),
                description: "FreeDV HF Digital Voice (USB 2.6 kHz — 700D/700E/1600/2020 via freedv_rx)",
            },
            DemodMode::RadeL => ModeSpec {
                id: self,
                label: "RADE-L",
                category: "digital_voice",
                carrier_mode: DemodMode::Lsb,
                default_low_cut: -2_600.0,
                default_high_cut: -200.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("rade_rx"),
                description: "FreeDV RADE v1 Radio Autoencoder (LSB 2.4 kHz)",
            },
            DemodMode::RadeU => ModeSpec {
                id: self,
                label: "RADE-U",
                category: "digital_voice",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 200.0,
                default_high_cut: 2_600.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("rade_rx"),
                description: "FreeDV RADE v1 Radio Autoencoder (USB 2.4 kHz)",
            },
            DemodMode::Tetra => ModeSpec {
                id: self,
                label: "TETRA",
                category: "digital_voice",
                carrier_mode: DemodMode::Data,
                default_low_cut: -12_500.0,
                default_high_cut: 12_500.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("tetra-rx"),
                description: "TETRA pi/4-DQPSK (DATA IQ 25 kHz) Trunked Radio (native burst detect + tetra-rx)",
            },
            DemodMode::Dmr => ModeSpec {
                id: self,
                label: "DMR",
                category: "digital_voice",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "DMR Tier I/II/III (NFM 12.5 kHz, BS/MS/DMO TS1 & TS2) — Wbudowany dekoder mowy AMBE+2",
            },
            DemodMode::Ysf => ModeSpec {
                id: self,
                label: "YSF",
                category: "digital_voice",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "Yaesu System Fusion C4FM (NFM 12.5 kHz, DN / VW / V/D1) — Wbudowany dekoder AMBE+2 & IMBE",
            },
            DemodMode::DStar => ModeSpec {
                id: self,
                label: "D-Star",
                category: "digital_voice",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "D-Star GMSK (NFM 12.5 kHz) — Wbudowany dekoder mowy AMBE 3600x2400 + Slow Data TXT",
            },
            DemodMode::P25 => ModeSpec {
                id: self,
                label: "P25",
                category: "digital_voice",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "APCO Project 25 Phase 1 (NFM 12.5 kHz) — Wbudowany dekoder C4FM + IMBE 7200 + P25 Trunking (TSDU/TSBK)",
            },
            DemodMode::Nxdn => ModeSpec {
                id: self,
                label: "NXDN",
                category: "digital_voice",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "NXDN48 & NXDN96 (NFM 12.5 kHz, NEXEDGE/IDAS) — Wbudowany dekoder 4FSK + AMBE+2 + Scrambler 15-bit",
            },
            DemodMode::Drm => ModeSpec {
                id: self,
                label: "DRM",
                category: "broadcast",
                carrier_mode: DemodMode::Data,
                default_low_cut: -5_000.0,
                default_high_cut: 5_000.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("dream"),
                description: "Digital Radio Mondiale OFDM (DATA IQ 10 kHz, SW/MW via dream)",
            },
            DemodMode::Dab => ModeSpec {
                id: self,
                label: "DAB/DAB+",
                category: "broadcast",
                carrier_mode: DemodMode::Data,
                default_low_cut: -768_000.0,
                default_high_cut: 768_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "DAB/DAB+ Band III (DATA IQ 1.536 MHz OFDM + HE-AAC Audio + DLS + MOT)",
            },
            DemodMode::Hdr => ModeSpec {
                id: self,
                label: "HDR",
                category: "broadcast",
                carrier_mode: DemodMode::Wfm,
                default_low_cut: -200_000.0,
                default_high_cut: 200_000.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("nrsc5"),
                description: "HD Radio / NRSC-5 IBOC Digital FM (WFM 400 kHz via nrsc5)",
            },
            DemodMode::Dig => ModeSpec {
                id: self,
                label: "DIG",
                category: "digital_data",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 100.0,
                default_high_cut: 3_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("jt9"),
                description: "Universal Digital Data (USB 2.9 kHz — FT8/FT4/JS8/SSTV/Multi-decoder)",
            },
            DemodMode::Aprs => ModeSpec {
                id: self,
                label: "APRS",
                category: "digital_data",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -8_000.0,
                default_high_cut: 8_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "APRS / AX.25 1200 baud AFSK Packet Radio (NFM 16 kHz Multi-Slicer, 100% Native Rust)",
            },
            DemodMode::Pocsag => ModeSpec {
                id: self,
                label: "POCSAG",
                category: "digital_data",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "POCSAG 512/1200/2400 baud Pager (NFM 12.5 kHz 2-FSK, 100% Native Rust)",
            },
            DemodMode::Rtty => ModeSpec {
                id: self,
                label: "RTTY",
                category: "digital_data",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 800.0,
                default_high_cut: 2_600.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "RTTY 45.45 baud 170 Hz Shift ITA2 Baudot (USB 1.8 kHz + Mapa)",
            },
            DemodMode::Psk31 => ModeSpec {
                id: self,
                label: "PSK31",
                category: "digital_data",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 800.0,
                default_high_cut: 2_200.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "BPSK31 31.25 baud Varicode Live Text (USB 1.4 kHz, 100% Native Rust)",
            },
            DemodMode::Ft8 => ModeSpec {
                id: self,
                label: "FT8",
                category: "digital_data",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 100.0,
                default_high_cut: 3_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "FT8 Weak-Signal 15s (USB 2.9 kHz — Wbudowany dekoder Rust + Mapa QTH)",
            },
            DemodMode::Ft4 => ModeSpec {
                id: self,
                label: "FT4",
                category: "digital_data",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 100.0,
                default_high_cut: 3_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "FT4 Fast Contest 7.5s (USB 2.9 kHz — Wbudowany dekoder Rust + Mapa QTH)",
            },
            DemodMode::Wspr => ModeSpec {
                id: self,
                label: "WSPR",
                category: "digital_data",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 1_350.0,
                default_high_cut: 1_650.0,
                is_digital: true,
                native_decoder: false,
                external_tool: Some("wsprd"),
                description: "WSPR Weak-Signal Propagation Reporter (USB 300 Hz via wsprd)",
            },
            DemodMode::Sstv => ModeSpec {
                id: self,
                label: "SSTV",
                category: "digital_data",
                carrier_mode: DemodMode::Usb,
                default_low_cut: 200.0,
                default_high_cut: 2_800.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "SSTV Dekoder Obrazów (auto HF USB 2.6 kHz < 30 MHz & VHF ISS NFM 12.5 kHz >= 30 MHz)",
            },
            DemodMode::Adsb => ModeSpec {
                id: self,
                label: "ADS-B",
                category: "digital_data",
                carrier_mode: DemodMode::Am,
                default_low_cut: -1_000_000.0,
                default_high_cut: 1_000_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("dump1090"),
                description: "ADS-B 1090 MHz Mode-S Aircraft Transponder (AM 2 MHz + Native DF17 / dump1090)",
            },
            DemodMode::Ism433 => ModeSpec {
                id: self,
                label: "LPD/ISM 433",
                category: "digital_data",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -12_500.0,
                default_high_cut: 12_500.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "LPD433 / ISM 433 — Czujniki pogodowe i telemetria (NFM + dekoder OOK/ASK 433.92 MHz: Nexus, TFA, Prologue, Auriol, Alecto, Bresser, Oregon, EV1527)",
            },
            DemodMode::Stqc => ModeSpec {
                id: self,
                label: "STQC",
                category: "digital_data",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -6_250.0,
                default_high_cut: 6_250.0,
                is_digital: true,
                native_decoder: true,
                external_tool: None,
                description: "STQC / DSP-50 — Selektywne wywołanie OSP / PSP (NFM 12.5 kHz, tony 980/1197/1446/1795/2105 Hz, 100% Native Rust)",
            },
            DemodMode::Acars => ModeSpec {
                id: self,
                label: "ACARS",
                category: "digital_data",
                carrier_mode: DemodMode::Am,
                default_low_cut: -5_000.0,
                default_high_cut: 5_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("acarsdec"),
                description: "ACARS VHF Lotnictwo — Depesze tekstowe 131.550 / 131.725 MHz (AM-MSK 2400 bps, ARINC 618 + CRC-16, 100% Native Rust)",
            },
            DemodMode::Ais => ModeSpec {
                id: self,
                label: "AIS",
                category: "digital_data",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -12_500.0,
                default_high_cut: 12_500.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("AIS-catcher"),
                description: "AIS Ruch morski — Statki 161.975 / 162.025 MHz (GMSK/FM 9600 bps, MMSI, nazwy, pozycje, kursy + Mapa, 100% Native Rust)",
            },
            DemodMode::NoaaApt => ModeSpec {
                id: self,
                label: "NOAA APT",
                category: "digital_data",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -20_000.0,
                default_high_cut: 20_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("satdump"),
                description: "NOAA 15/18/19 APT (137 MHz) — Satelity pogodowe FM 40 kHz (podnośna 2400 Hz, obrazy Ziemi PNG na żywo!)",
            },
            DemodMode::Meteor => ModeSpec {
                id: self,
                label: "METEOR-M2",
                category: "digital_data",
                carrier_mode: DemodMode::Fm,
                default_low_cut: -65_000.0,
                default_high_cut: 65_000.0,
                is_digital: true,
                native_decoder: true,
                external_tool: Some("satdump"),
                description: "METEOR-M2-3 / M2-4 LRPT (137.900 MHz) — Satelity pogodowe FM/OQPSK 130 kHz (72 ksps CADU + obrazy Ziemi)",
            },
        }
    }

    pub fn all_specs() -> Vec<ModeSpec> {
        use DemodMode::*;
        [
            Wfm, Fm, Am, Sam, Lsb, Usb, Cw, Data,
            M17, FreeDv, RadeL, RadeU, Tetra, Dmr, Ysf, DStar, P25, Nxdn,
            Drm, Dab, Hdr,
            Dig, Aprs, Pocsag, Stqc, Rtty, Psk31, Ft8, Ft4, Wspr, Sstv, Adsb, Acars, Ais, NoaaApt, Meteor, Ism433,
        ]
        .into_iter()
        .map(DemodMode::spec)
        .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub group: &'static str,
    pub min_freq_hz: u64,
    pub max_freq_hz: u64,
    pub center_freq_hz: u64,
    pub tune_freq_hz: u64,
    pub sample_rate: u32,
    pub mode: DemodMode,
    pub direct_sampling_hint: bool,
}

macro_rules! band {
    ($id:expr, $name:expr, $group:expr, $min:expr, $max:expr, $center:expr, $tune:expr, $rate:expr, $mode:expr, $ds:expr) => {
        BandPreset {
            id: $id,
            name: $name,
            group: $group,
            min_freq_hz: $min,
            max_freq_hz: $max,
            center_freq_hz: $center,
            tune_freq_hz: $tune,
            sample_rate: $rate,
            mode: $mode,
            direct_sampling_hint: $ds,
        }
    };
}

pub fn default_presets() -> Vec<BandPreset> {
    vec![
        // ---- BROADCAST (Radiofonia i TV) ----
        band!("bc_lw", "LW — Fale długie (148.5–283.5 kHz, PR1 225 kHz)", "Broadcast", 148_500, 283_500, 225_000, 225_000, 1_024_000, DemodMode::Am, true),
        band!("bc_mw", "MW — Fale średnie (526.5–1606.5 kHz)", "Broadcast", 526_500, 1_606_500, 1_000_000, 1_000_000, 1_024_000, DemodMode::Am, true),
        band!("bc_sw120", "SW 120m Broadcast (2.3–2.495 MHz)", "Broadcast", 2_300_000, 2_495_000, 2_400_000, 2_400_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw90", "SW 90m Broadcast (3.2–3.4 MHz)", "Broadcast", 3_200_000, 3_400_000, 3_300_000, 3_300_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw75", "SW 75m Broadcast (3.9–4.0 MHz)", "Broadcast", 3_900_000, 4_000_000, 3_955_000, 3_955_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw60", "SW 60m Broadcast (4.75–5.06 MHz)", "Broadcast", 4_750_000, 5_060_000, 4_900_000, 4_900_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw49", "SW 49m Broadcast (5.9–6.2 MHz)", "Broadcast", 5_900_000, 6_200_000, 6_070_000, 6_070_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw41", "SW 41m Broadcast (7.2–7.45 MHz)", "Broadcast", 7_200_000, 7_450_000, 7_300_000, 7_300_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw31", "SW 31m Broadcast (9.4–9.9 MHz)", "Broadcast", 9_400_000, 9_900_000, 9_650_000, 9_650_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw25", "SW 25m Broadcast (11.6–12.1 MHz)", "Broadcast", 11_600_000, 12_100_000, 11_850_000, 11_850_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw22", "SW 22m Broadcast (13.57–13.87 MHz)", "Broadcast", 13_570_000, 13_870_000, 13_700_000, 13_700_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw19", "SW 19m Broadcast (15.1–15.8 MHz)", "Broadcast", 15_100_000, 15_800_000, 15_400_000, 15_400_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw16", "SW 16m Broadcast (17.48–17.9 MHz)", "Broadcast", 17_480_000, 17_900_000, 17_700_000, 17_700_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw15", "SW 15m Broadcast (18.9–19.02 MHz)", "Broadcast", 18_900_000, 19_020_000, 18_950_000, 18_950_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw13", "SW 13m Broadcast (21.45–21.85 MHz)", "Broadcast", 21_450_000, 21_850_000, 21_650_000, 21_650_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_sw11", "SW 11m Broadcast (25.67–26.1 MHz)", "Broadcast", 25_670_000, 26_100_000, 25_800_000, 25_800_000, 2_048_000, DemodMode::Sam, true),
        band!("bc_oirt", "FM OIRT — Dolny UKF (65.8–74 MHz)", "Broadcast", 65_800_000, 74_000_000, 70_000_000, 70_000_000, 2_048_000, DemodMode::Wfm, false),
        band!("bc_fm", "FM Broadcast — UKF (87.5–108 MHz)", "Broadcast", 87_500_000, 108_000_000, 100_000_000, 100_000_000, 2_048_000, DemodMode::Wfm, false),
        band!("bc_dab3", "DAB / DAB+ Pasmo III (174–240 MHz)", "Broadcast", 174_000_000, 240_000_000, 223_936_000, 223_936_000, 2_048_000, DemodMode::Dab, false),
        band!("bc_dabl", "DAB L-Band (1452–1492 MHz)", "Broadcast", 1_452_000_000, 1_492_000_000, 1_460_000_000, 1_460_000_000, 2_048_000, DemodMode::Dab, false),
        band!("bc_tv_uhf", "TV UHF / DVB-T2 (470–694 MHz)", "Broadcast", 470_000_000, 694_000_000, 530_000_000, 530_000_000, 2_048_000, DemodMode::Wfm, false),

        // ---- AMATORSKIE HF (Pełna tabela IARU Region 1 — LF/MF/HF) ----
        band!("ham_2200m", "2200m Amateur (135.7–137.8 kHz)", "Amatorskie HF", 135_700, 137_800, 136_500, 136_500, 1_024_000, DemodMode::Cw, true),
        band!("ham_630m", "630m Amateur (472–479 kHz)", "Amatorskie HF", 472_000, 479_000, 475_000, 475_000, 1_024_000, DemodMode::Cw, true),
        band!("ham_160m", "160m Amateur (1.81–2.0 MHz)", "Amatorskie HF", 1_810_000, 2_000_000, 1_900_000, 1_850_000, 2_048_000, DemodMode::Lsb, true),
        band!("ham_80m", "80m Amateur (3.5–3.8 MHz)", "Amatorskie HF", 3_500_000, 3_800_000, 3_650_000, 3_700_000, 2_048_000, DemodMode::Lsb, true),
        band!("ham_60m", "60m Amateur (5.3515–5.3665 MHz)", "Amatorskie HF", 5_351_500, 5_366_500, 5_360_000, 5_357_000, 2_048_000, DemodMode::Usb, true),
        band!("ham_40m", "40m Amateur (7.0–7.2 MHz)", "Amatorskie HF", 7_000_000, 7_200_000, 7_100_000, 7_100_000, 2_048_000, DemodMode::Lsb, true),
        band!("ham_30m", "30m Amateur (10.1–10.15 MHz)", "Amatorskie HF", 10_100_000, 10_150_000, 10_125_000, 10_120_000, 2_048_000, DemodMode::Cw, true),
        band!("ham_20m", "20m Amateur (14.0–14.35 MHz)", "Amatorskie HF", 14_000_000, 14_350_000, 14_175_000, 14_200_000, 2_048_000, DemodMode::Usb, true),
        band!("ham_20m_sstv", "20m SSTV (14.230 MHz)", "Amatorskie HF", 14_225_000, 14_235_000, 14_230_000, 14_230_000, 2_048_000, DemodMode::Sstv, true),
        band!("ham_17m", "17m Amateur (18.068–18.168 MHz)", "Amatorskie HF", 18_068_000, 18_168_000, 18_120_000, 18_130_000, 2_048_000, DemodMode::Usb, true),
        band!("ham_15m", "15m Amateur (21.0–21.45 MHz)", "Amatorskie HF", 21_000_000, 21_450_000, 21_225_000, 21_250_000, 2_048_000, DemodMode::Usb, true),
        band!("ham_12m", "12m Amateur (24.89–24.99 MHz)", "Amatorskie HF", 24_890_000, 24_990_000, 24_940_000, 24_940_000, 2_048_000, DemodMode::Usb, true),
        band!("ham_10m", "10m Amateur (28.0–29.7 MHz)", "Amatorskie HF", 28_000_000, 29_700_000, 28_500_000, 28_450_000, 2_048_000, DemodMode::Usb, false),

        // ---- AMATORSKIE VHF / UHF / L-BAND ----
        band!("ham_6m", "6m Amateur (50–52 MHz)", "Amatorskie VHF/UHF", 50_000_000, 52_000_000, 50_500_000, 50_150_000, 2_048_000, DemodMode::Usb, false),
        band!("ham_4m", "4m Amateur (70–70.5 MHz)", "Amatorskie VHF/UHF", 70_000_000, 70_500_000, 70_250_000, 70_200_000, 2_048_000, DemodMode::Fm, false),
        band!("ham_2m", "2m Amateur (144–146 MHz)", "Amatorskie VHF/UHF", 144_000_000, 146_000_000, 145_000_000, 145_500_000, 2_048_000, DemodMode::Fm, false),
        band!("ham_2m_aprs", "2m APRS (144.800 MHz)", "Amatorskie VHF/UHF", 144_775_000, 144_825_000, 145_000_000, 144_800_000, 2_048_000, DemodMode::Aprs, false),
        band!("ham_2m_sstv", "2m SSTV / ISS (145.800 MHz)", "Amatorskie VHF/UHF", 145_775_000, 145_825_000, 145_800_000, 145_800_000, 2_048_000, DemodMode::Sstv, false),
        band!("ham_125m", "1.25m Amateur — USA (222–225 MHz)", "Amatorskie VHF/UHF", 222_000_000, 225_000_000, 223_500_000, 223_500_000, 2_048_000, DemodMode::Fm, false),
        band!("ham_70cm", "70cm Amateur (430–440 MHz)", "Amatorskie VHF/UHF", 430_000_000, 440_000_000, 433_500_000, 433_500_000, 2_048_000, DemodMode::Fm, false),
        band!("ham_70cm_dv", "70cm Digital Voice — DMR / M17 / D-STAR / YSF", "Amatorskie VHF/UHF", 438_500_000, 439_500_000, 438_800_000, 438_800_000, 2_048_000, DemodMode::Dmr, false),
        band!("ham_33cm", "33cm Amateur — USA (902–928 MHz)", "Amatorskie VHF/UHF", 902_000_000, 928_000_000, 915_000_000, 915_000_000, 2_048_000, DemodMode::Fm, false),
        band!("ham_23cm", "23cm Amateur (1240–1300 MHz)", "Amatorskie VHF/UHF", 1_240_000_000, 1_300_000_000, 1_296_200_000, 1_296_200_000, 2_048_000, DemodMode::Usb, false),

        // ---- OBYWATELSKIE / BEZLICENCYJNE (CB / PMR / ISM / LoRa) ----
        band!("cit_cb", "CB Radio 27 MHz — 11m (26.960–27.410 MHz)", "CB / PMR / ISM", 26_960_000, 27_410_000, 27_180_000, 27_180_000, 2_048_000, DemodMode::Am, false),
        band!("cit_pmr446", "PMR446 — Walkie-Talkie & dPMR (446.0–446.2 MHz)", "CB / PMR / ISM", 446_000_000, 446_200_000, 446_100_000, 446_006_250, 2_048_000, DemodMode::Fm, false),
        band!("cit_frs", "FRS / GMRS — USA (462–467 MHz)", "CB / PMR / ISM", 462_000_000, 467_750_000, 462_600_000, 462_562_500, 2_048_000, DemodMode::Fm, false),
        band!("cit_lpd433", "LPD433 / ISM 433 MHz — Czujniki & Pogoda (433.05–434.79 MHz)", "CB / PMR / ISM", 433_050_000, 434_790_000, 433_920_000, 433_920_000, 2_048_000, DemodMode::Ism433, false),
        band!("cit_ism868", "ISM / SRD / LoRa EU 868 MHz (863–870 MHz)", "CB / PMR / ISM", 863_000_000, 870_000_000, 868_300_000, 868_300_000, 2_048_000, DemodMode::Fm, false),
        band!("cit_ism915", "ISM / LoRa US 915 MHz (902–928 MHz)", "CB / PMR / ISM", 902_000_000, 928_000_000, 915_000_000, 915_000_000, 2_048_000, DemodMode::Fm, false),

        // ---- LOTNICTWO I NAWIGACJA ----
        band!("air_ndb", "NDB — Radiolatarnie lotnicze LF/MF (255–526 kHz)", "Lotnictwo", 255_000, 526_000, 380_000, 380_000, 1_024_000, DemodMode::Cw, true),
        band!("air_volmet", "HF Volmet / Lotnictwo oceaniczne (5.450 MHz)", "Lotnictwo", 5_440_000, 5_460_000, 5_450_000, 5_450_000, 2_048_000, DemodMode::Usb, true),
        band!("air_vor", "VOR / ILS — Nawigacja lotnicza (108–118 MHz)", "Lotnictwo", 108_000_000, 117_999_999, 113_000_000, 113_000_000, 2_048_000, DemodMode::Am, false),
        band!("air_vhf", "Airband VHF — Komunikacja lotnicza (118–137 MHz)", "Lotnictwo", 118_000_000, 137_000_000, 121_500_000, 121_500_000, 2_048_000, DemodMode::Am, false),
        band!("air_acars", "ACARS VHF — Depesze lotnicze (131.550 / 131.725 MHz, AM-MSK)", "Lotnictwo", 131_400_000, 131_900_000, 131_550_000, 131_550_000, 2_048_000, DemodMode::Acars, false),
        band!("air_mil", "MilAir UHF — Lotnictwo wojskowe (225–400 MHz)", "Lotnictwo", 225_000_000, 400_000_000, 243_000_000, 243_000_000, 2_048_000, DemodMode::Am, false),
        band!("air_uat", "UAT 978 MHz — ADS-B USA (978 MHz)", "Lotnictwo", 977_000_000, 979_000_000, 978_000_000, 978_000_000, 2_048_000, DemodMode::Adsb, false),
        band!("air_adsb", "ADS-B / Mode-S — Transpondery (1090 MHz)", "Lotnictwo", 1_089_000_000, 1_091_000_000, 1_090_000_000, 1_090_000_000, 2_048_000, DemodMode::Adsb, false),

        // ---- MORSKIE I ŻEGLUGA ----
        band!("mar_navtex", "NAVTEX — Ostrzeżenia morskie (518 / 490 kHz)", "Morskie", 488_000, 520_000, 518_000, 518_000, 1_024_000, DemodMode::Usb, true),
        band!("mar_hf", "Marine HF — Łączność morska (2.182 MHz)", "Morskie", 2_170_000, 2_194_000, 2_182_000, 2_182_000, 2_048_000, DemodMode::Usb, true),
        band!("mar_vhf", "Marine VHF — Kanały morskie (156–162 MHz, Ch16)", "Morskie", 156_000_000, 162_050_000, 156_800_000, 156_800_000, 2_048_000, DemodMode::Fm, false),
        band!("mar_ais", "AIS — Ruch morski i statki (161.975 / 162.025 MHz, GMSK/FM)", "Morskie", 161_950_000, 162_050_000, 162_000_000, 161_975_000, 2_048_000, DemodMode::Ais, false),

        // ---- SŁUŻBY, KOLEJ, TETRA, PAGING, CZAS WZORCOWY, TELEKOM ----
        band!("srv_time_lf", "DCF77 / MSF — Sygnały czasu LF (60–77.5 kHz)", "Służby i Telekom", 59_000, 78_500, 77_500, 77_500, 1_024_000, DemodMode::Cw, true),
        band!("srv_time_hf", "RWM / WWV — Wzorce czasu HF (9.996 MHz)", "Służby i Telekom", 9_990_000, 10_010_000, 9_996_000, 9_996_000, 2_048_000, DemodMode::Am, true),
        band!("srv_vhf_low", "VHF Low Band — Służby (30–50 MHz)", "Służby i Telekom", 30_000_000, 49_999_999, 42_000_000, 42_000_000, 2_048_000, DemodMode::Fm, false),
        band!("srv_vhf_mid", "VHF Mid Band — Służby (66–87.5 MHz)", "Służby i Telekom", 66_000_000, 87_499_999, 78_000_000, 78_000_000, 2_048_000, DemodMode::Fm, false),
        band!("srv_rail", "Kolej PKP / UIC VHF (150.100–150.825 MHz)", "Służby i Telekom", 150_075_000, 150_850_000, 150_400_000, 150_100_000, 2_048_000, DemodMode::Fm, false),
        band!("srv_vhf_hi", "VHF High Band — Służby / PMR (146–174 MHz)", "Służby i Telekom", 146_000_000, 174_000_000, 148_500_000, 148_500_000, 2_048_000, DemodMode::Fm, false),
        band!("srv_stqc", "STQC / DSP-50 — Alarmowanie OSP / PSP (148–150 MHz)", "Służby i Telekom", 148_000_000, 150_000_000, 148_912_500, 148_912_500, 2_048_000, DemodMode::Stqc, false),
        band!("srv_pocsag", "POCSAG / FLEX — Pagery (169–174 MHz)", "Służby i Telekom", 169_000_000, 174_000_000, 173_225_000, 173_225_000, 2_048_000, DemodMode::Pocsag, false),
        band!("srv_tetra", "TETRA Europa — Służby (380–395 MHz)", "Służby i Telekom", 380_000_000, 395_000_000, 392_000_000, 392_000_000, 2_048_000, DemodMode::Tetra, false),
        band!("srv_dmr_com", "TETRA / DMR Komercyjne (410–430 MHz)", "Służby i Telekom", 410_000_000, 429_999_999, 420_000_000, 420_000_000, 2_048_000, DemodMode::Dmr, false),
        band!("srv_uhf_pmr", "UHF PMR / Służby / DMR (440–470 MHz)", "Służby i Telekom", 440_000_000, 470_000_000, 456_000_000, 456_000_000, 2_048_000, DemodMode::Fm, false),
        band!("srv_lte800", "LTE / 5G B20 800 MHz (791–821 MHz)", "Służby i Telekom", 791_000_000, 821_000_000, 806_000_000, 806_000_000, 2_048_000, DemodMode::Fm, false),
        band!("srv_gsmr", "GSM-R Kolej (921–925 MHz)", "Służby i Telekom", 921_000_000, 925_000_000, 923_000_000, 923_000_000, 2_048_000, DemodMode::Fm, false),
        band!("srv_gsm900", "GSM 900 Downlink (925–960 MHz)", "Służby i Telekom", 925_000_000, 960_000_000, 942_000_000, 942_000_000, 2_048_000, DemodMode::Fm, false),

        // ---- SATELITY, POGODA I RADIOASTRONOMIA ----
        band!("sat_noaa", "NOAA 15/18/19 APT — Obrazy Ziemi (137.1 / 137.62 / 137.9125 MHz, FM)", "Satelity i Nauka", 137_000_001, 138_000_000, 137_500_000, 137_620_000, 2_048_000, DemodMode::NoaaApt, false),
        band!("sat_meteor", "METEOR-M2-3 / M2-4 LRPT — Obrazy Ziemi (137.900 MHz, FM/OQPSK)", "Satelity i Nauka", 137_000_001, 138_000_000, 137_500_000, 137_900_000, 2_048_000, DemodMode::Meteor, false),
        band!("sat_ham", "Satelity amatorskie VHF/UHF (435–438 MHz)", "Satelity i Nauka", 435_000_000, 438_000_000, 435_500_000, 435_300_000, 2_048_000, DemodMode::Fm, false),
        band!("sat_uhf", "SATCOM UHF Downlink (240–270 MHz)", "Satelity i Nauka", 240_000_001, 270_000_000, 255_550_000, 255_550_000, 2_048_000, DemodMode::Fm, false),
        band!("sat_sonde", "Sondy meteorologiczne — Radiosonde (400–406 MHz)", "Satelity i Nauka", 400_000_001, 406_000_000, 403_000_000, 403_000_000, 2_048_000, DemodMode::Fm, false),
        band!("sat_epirb", "COSPAS-SARSAT — Radioboje EPIRB (406 MHz)", "Satelity i Nauka", 406_000_001, 406_100_000, 406_025_000, 406_025_000, 2_048_000, DemodMode::Fm, false),
        band!("sat_hi", "Radioastronomia — Linia wodoru HI (1420.405 MHz)", "Satelity i Nauka", 1_400_000_000, 1_427_000_000, 1_420_405_000, 1_420_405_000, 2_048_000, DemodMode::Usb, false),
        band!("sat_inmarsat", "Inmarsat / Iridium — L-Band (1525–1626 MHz)", "Satelity i Nauka", 1_525_000_000, 1_626_500_000, 1_545_000_000, 1_545_000_000, 2_048_000, DemodMode::Usb, false),
        band!("sat_gnss", "GPS L1 / Galileo E1 / GLONASS (1575.42 MHz)", "Satelity i Nauka", 1_574_000_000, 1_577_000_000, 1_575_420_000, 1_575_420_000, 2_048_000, DemodMode::Usb, false),
        band!("sat_hrpt", "HRPT / GOES / Meteor L-Band Pogodowe (1690–1710 MHz)", "Satelity i Nauka", 1_690_000_000, 1_710_000_000, 1_700_000_000, 1_700_000_000, 2_048_000, DemodMode::Usb, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ism433_nfm_carrier_and_default_2048_sample_rate() {
        assert_eq!(AppConfig::default().sample_rate, 2_048_000);
        let spec = DemodMode::Ism433.spec();
        assert_eq!(spec.carrier_mode, DemodMode::Fm);
        let parsed: DemodMode = serde_json::from_str("\"ism433\"").expect("parse ism433");
        assert_eq!(parsed, DemodMode::Ism433);
        let presets = default_presets();
        let lpd = presets.iter().find(|p| p.id == "cit_lpd433").expect("cit_lpd433 preset");
        assert_eq!(lpd.mode, DemodMode::Ism433);
        assert_eq!(lpd.sample_rate, 2_048_000);
    }
}
