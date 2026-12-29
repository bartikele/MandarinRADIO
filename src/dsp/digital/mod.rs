pub mod aviation_maritime;
pub mod dmr;
pub mod dstar;
pub mod external;
pub mod ftx;
pub mod ism433;
pub mod m17;
pub mod native;
pub mod nxdn;
pub mod p25;
pub mod sstv;
pub mod stqc;
pub mod tetra;
pub mod voice_common;
pub mod wx_sat;
pub mod ysf;

use rustfft::num_complex::Complex32;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::DemodMode;
use crate::dsp::demod::DemodOutput;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigitalMessage {
    pub protocol: String,
    pub timestamp_ms: u64,
    pub source: Option<String>,
    pub target: Option<String>,
    pub text: String,
    pub snr_db: Option<f32>,
    pub kind: String, // "decode", "metadata", "status"
}

/// Per-timeslot live status for TDMA/FDMA digital voice protocols (DMR TS1/TS2, TETRA TS1..TS4, P25 FDMA/TDMA).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoiceSlotInfo {
    /// 1-based slot number (DMR: 1..=2, TETRA: 1..=4, P25 Phase 2: 1..=2, P25 Phase 1 FDMA: 1)
    pub slot: u8,
    /// Short slot badge label ("TS1", "TS2", "TS3", "TS4", "FDMA")
    pub label: String,
    /// Whether this slot currently has active voice/data/carrier traffic
    pub active: bool,
    /// Whether this slot is the currently audible/selected slot
    pub audible: bool,
    /// Optional per-slot talkgroup / destination ID ("TG 260", "PRIV 2601234", "GSSI 1001")
    pub tg: Option<String>,
    /// Optional per-slot source ID ("2601234")
    pub src: Option<String>,
    /// Optional per-slot call / channel state ("BS Voice", "Traffic", "Control", "LDU1")
    pub state: Option<String>,
    /// Encrypted flag if detected
    pub encrypted: bool,
}

/// Structured real-time telemetry snapshot for DMR, TETRA, and P25 (Color Code / NAC, Time Slot, TG, SRC).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoiceMetaSnapshot {
    /// Protocol mode id: "dmr", "tetra", "p25"
    pub mode: String,
    /// Display protocol badge: "DMR", "TETRA", "P25"
    pub protocol: String,
    /// Whether carrier / frame sync is currently locked
    pub synced: bool,
    /// Label for Color Code / NAC field: "Color Code" (DMR/TETRA) or "NAC" (P25)
    pub cc_label: String,
    /// Formatted Color Code / NAC value (e.g. "CC 1", "CC 24", "0x293")
    pub cc_value: Option<String>,
    /// Raw numeric Color Code / NAC if decoded
    pub cc_num: Option<u16>,
    /// Currently active 1-based time slot (1..=2 for DMR/P25 P2, 1..=4 for TETRA, 1 for P25 FDMA)
    pub active_slot: Option<u8>,
    /// Total TDMA slots for this protocol (2 for DMR, 4 for TETRA, 1 for P25 Phase 1 FDMA, 2 for P25 Phase 2 TDMA)
    pub total_slots: u8,
    /// Formatted active slot text (e.g. "TS1", "TS2", "TS1 (BSCH)", "FDMA (Phase 1)")
    pub slot_text: Option<String>,
    /// Per-slot status array
    pub slots: Vec<VoiceSlotInfo>,
    /// Active TalkGroup / Destination (e.g. "TG 260", "GSSI 500", "PRIV 12345")
    pub talkgroup: Option<String>,
    /// Active Source Radio ID
    pub source_id: Option<String>,
    /// Frame / Mode / Network summary (e.g. "BS Voice", "TMO FN:12 MN:34", "LDU1 • Phase 1")
    pub call_mode: Option<String>,
    /// Optional network identity (e.g. TETRA "MCC 260 • MNC 1234", P25 "SysID 0x3A2 • Site 4")
    pub network: Option<String>,
    /// Whether current transmission is encrypted
    pub encrypted: bool,
}

impl DigitalMessage {
    pub fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn decode(protocol: &str, text: impl Into<String>) -> Self {
        Self {
            protocol: protocol.to_string(),
            timestamp_ms: Self::now_ms(),
            source: None,
            target: None,
            text: text.into(),
            snr_db: None,
            kind: "decode".to_string(),
        }
    }

    pub fn with_meta(
        protocol: &str,
        source: Option<String>,
        target: Option<String>,
        text: impl Into<String>,
        snr_db: Option<f32>,
    ) -> Self {
        Self {
            protocol: protocol.to_string(),
            timestamp_ms: Self::now_ms(),
            source,
            target,
            text: text.into(),
            snr_db,
            kind: "decode".to_string(),
        }
    }

    pub fn status(protocol: &str, text: impl Into<String>) -> Self {
        Self {
            protocol: protocol.to_string(),
            timestamp_ms: Self::now_ms(),
            source: None,
            target: None,
            text: text.into(),
            snr_db: None,
            kind: "status".to_string(),
        }
    }
}

/// Unified per-client digital decoder dispatcher combining pure-Rust native decoders
/// and the async external decoder bridge.
pub struct DigitalEngine {
    active_mode: DemodMode,
    last_freq_hz: u64,
    cw: native::CwDecoder,
    rds: native::RdsDecoder,
    rtty: native::RttyDecoder,
    psk31: native::Psk31Decoder,
    pocsag: native::PocsagDecoder,
    aprs: native::AprsDecoder,
    tetra: tetra::TetraDecoder,
    adsb: native::AdsbDecoder,
    dmr: dmr::DmrDecoder,
    p25: p25::P25Decoder,
    nxdn: nxdn::NxdnDecoder,
    ysf: ysf::YsfDecoder,
    m17: m17::M17VoiceDecoder,
    dstar: dstar::DStarDecoder,
    ft8: ftx::FtxDecoder,
    ft4: ftx::FtxDecoder,
    sstv: sstv::SstvNativeDecoder,
    pending_sstv: Vec<sstv::SstvOutput>,
    ism433: ism433::Ism433Decoder,
    pending_ism433: Vec<ism433::Ism433Reading>,
    stqc: stqc::StqcDecoder,
    acars: aviation_maritime::AcarsNativeDecoder,
    ais: aviation_maritime::AisNativeDecoder,
    noaa_apt: wx_sat::NoaaAptNativeDecoder,
    meteor: wx_sat::MeteorLrptNativeDecoder,
    ext_bridge: external::ExternalDecoderBridge,
    status_emitted: bool,
    last_voice_meta: Option<VoiceMetaSnapshot>,
}

impl DigitalEngine {
    pub fn new() -> Self {
        Self {
            active_mode: DemodMode::Wfm,
            last_freq_hz: 0,
            cw: native::CwDecoder::new(48_000.0, 700.0),
            rds: native::RdsDecoder::new(crate::dsp::demod::WFM_BASEBAND_RATE as f32),
            rtty: native::RttyDecoder::new(48_000.0),
            psk31: native::Psk31Decoder::new(48_000.0),
            pocsag: native::PocsagDecoder::new(48_000.0, 1200.0),
            aprs: native::AprsDecoder::new(48_000.0),
            tetra: tetra::TetraDecoder::new(48_000.0),
            adsb: native::AdsbDecoder::new(),
            dmr: dmr::DmrDecoder::new(),
            p25: p25::P25Decoder::new(),
            nxdn: nxdn::NxdnDecoder::new(),
            ysf: ysf::YsfDecoder::new(),
            m17: m17::M17VoiceDecoder::new(),
            dstar: dstar::DStarDecoder::new(),
            ft8: ftx::FtxDecoder::new(ftx::FtxKind::Ft8),
            ft4: ftx::FtxDecoder::new(ftx::FtxKind::Ft4),
            sstv: sstv::SstvNativeDecoder::new(),
            pending_sstv: Vec::new(),
            ism433: ism433::Ism433Decoder::new(),
            pending_ism433: Vec::new(),
            stqc: stqc::StqcDecoder::new(48_000.0),
            acars: aviation_maritime::AcarsNativeDecoder::new(),
            ais: aviation_maritime::AisNativeDecoder::new(),
            noaa_apt: wx_sat::NoaaAptNativeDecoder::new(),
            meteor: wx_sat::MeteorLrptNativeDecoder::new(),
            ext_bridge: external::ExternalDecoderBridge::new(),
            status_emitted: false,
            last_voice_meta: None,
        }
    }

    pub fn notify_tune_freq(&mut self, freq_hz: u64) {
        if self.last_freq_hz != 0 && (freq_hz as i64 - self.last_freq_hz as i64).abs() > 40_000 {
            self.rds.reset();
            self.rtty.reset();
            self.aprs.reset();
            self.tetra.reset();
            self.dmr.reset();
            self.p25.reset();
            self.nxdn.reset();
            self.ysf.reset();
            self.m17.reset();
            self.dstar.reset();
            self.ft8.reset();
            self.ft4.reset();
            self.sstv.reset();
            self.ism433.reset();
            self.stqc.reset();
            self.acars.reset();
            self.ais.reset();
            self.noaa_apt.reset();
            self.meteor.reset();
        }
        self.last_freq_hz = freq_hz;
    }

    pub fn take_sstv_updates(&mut self) -> Vec<sstv::SstvOutput> {
        std::mem::take(&mut self.pending_sstv)
    }

    /// Reset live SSTV / NOAA APT / METEOR-M2 image decoders (called when user clicks Clear).
    pub fn reset_image_decoders(&mut self) {
        self.sstv.reset();
        self.noaa_apt.reset();
        self.meteor.reset();
        self.pending_sstv.clear();
    }

    pub fn take_ism433_updates(&mut self) -> Vec<ism433::Ism433Reading> {
        std::mem::take(&mut self.pending_ism433)
    }

    pub fn set_nxdn_scrambler_key(&mut self, key: u16) {
        self.nxdn.set_scrambler_key(key);
    }

    pub fn set_p25_trunking(&mut self, enabled: bool, tg_filter: u16, current_freq_hz: u64) {
        self.p25.set_trunking_config(enabled, tg_filter, current_freq_hz);
    }

    pub fn take_p25_trunk_action(&mut self) -> Option<p25::P25TrunkAction> {
        self.p25.take_trunk_action()
    }

    pub fn is_voice_synced(&self, mode: DemodMode) -> bool {
        match mode {
            DemodMode::Dmr => self.dmr.is_synced(),
            DemodMode::P25 => self.p25.is_synced(),
            DemodMode::Tetra => self.tetra.is_synced(),
            DemodMode::Nxdn => self.nxdn.is_synced(),
            DemodMode::Ysf => self.ysf.is_synced(),
            DemodMode::M17 => self.m17.is_synced(),
            DemodMode::DStar => self.dstar.is_synced(),
            DemodMode::Sstv => self.sstv.is_receiving(),
            DemodMode::NoaaApt => self.noaa_apt.is_receiving(),
            DemodMode::Meteor => self.meteor.is_locked(),
            _ => false,
        }
    }

    pub fn take_rds_update(&mut self, stereo: bool) -> Option<native::RdsSnapshot> {
        self.rds.take_snapshot_if_dirty(stereo)
    }

    /// Return structured live DMR / TETRA / P25 telemetry (Color Code / NAC, Time Slot, TG, SRC)
    /// whenever the state changes since the previous push.
    pub fn take_voice_meta_update(&mut self, mode: DemodMode) -> Option<VoiceMetaSnapshot> {
        let cur = match mode {
            DemodMode::Dmr => Some(self.dmr.voice_meta()),
            DemodMode::Tetra => Some(self.tetra.voice_meta()),
            DemodMode::P25 => Some(self.p25.voice_meta()),
            _ => None,
        };
        if cur != self.last_voice_meta {
            self.last_voice_meta = cur.clone();
            cur
        } else {
            None
        }
    }

    pub fn set_mode(&mut self, mode: DemodMode) -> Option<DigitalMessage> {
        if self.active_mode == mode && self.status_emitted {
            return None;
        }
        self.active_mode = mode;
        self.status_emitted = true;
        self.last_voice_meta = None;
        self.ext_bridge.stop();

        let spec = mode.spec();
        if let Some(tool) = spec.external_tool {
            if self.ext_bridge.try_start(mode, tool) {
                return Some(DigitalMessage::status(
                    spec.label,
                    format!("External decoder '{}' started and streaming live.", tool),
                ));
            } else if !spec.native_decoder {
                return Some(DigitalMessage::status(
                    spec.label,
                    format!(
                        "Baseband & RF analyzer active. For full {} audio/frame decoding install '{}' on PATH (or run deploy/install-pi4-decoders.sh).",
                        spec.label, tool
                    ),
                ));
            } else {
                return Some(DigitalMessage::status(
                    spec.label,
                    format!(
                        "Native Rust {} decoder active (optional '{}' not found on PATH).",
                        spec.label, tool
                    ),
                ));
            }
        } else if spec.is_digital || matches!(mode, DemodMode::Cw | DemodMode::Wfm) {
            return Some(DigitalMessage::status(
                spec.label,
                format!("Native Rust {} decoder active.", spec.label),
            ));
        }
        None
    }

    /// Process current demodulated audio/baseband/raw IQ block and return any decoded messages
    /// plus optional replacement PCM audio (native DMR AMBE+2 voice or external FreeDV/RADE decoder).
    pub fn process(
        &mut self,
        mode: DemodMode,
        demod: &DemodOutput,
        baseband_iq: &[Complex32],
        raw_iq_u8: &[u8],
        center_freq_hz: u64,
        raw_sample_rate: u32,
        audio: voice_common::VoiceAudioParams,
    ) -> (Vec<DigitalMessage>, Option<Vec<i16>>) {
        let mut msgs = Vec::new();
        if let Some(m) = self.set_mode(mode) {
            msgs.push(m);
        }

        let mut native_audio: Option<Vec<i16>> = None;

        // Feed native pure-Rust decoders
        match mode {
            DemodMode::Wfm => {
                if !demod.wfm_mpx_192k.is_empty() {
                    self.rds.process_coherent(
                        &demod.wfm_mpx_192k,
                        &demod.wfm_pilot_phases,
                        demod.stereo_pilot,
                        &mut msgs,
                    );
                }
            }
            DemodMode::Dmr => {
                // Always replace raw 4FSK discriminator buzzing with decoded AMBE+2 voice (or clean silence when idle!)
                native_audio = Some(self.dmr.process(&demod.audio_f32, audio, &mut msgs));
            }
            DemodMode::P25 => {
                native_audio = Some(self.p25.process(&demod.audio_f32, audio, &mut msgs));
            }
            DemodMode::Nxdn => {
                native_audio = Some(self.nxdn.process(&demod.audio_f32, audio, &mut msgs));
            }
            DemodMode::Ysf => {
                native_audio = Some(self.ysf.process(&demod.audio_f32, audio, &mut msgs));
            }
            DemodMode::M17 => {
                native_audio = Some(self.m17.process(&demod.audio_f32, audio, &mut msgs));
            }
            DemodMode::DStar => {
                native_audio = Some(self.dstar.process(&demod.audio_f32, audio, &mut msgs));
            }
            DemodMode::Cw => {
                self.cw.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Rtty => {
                self.rtty.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Psk31 => {
                self.psk31.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Pocsag => {
                self.pocsag.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Stqc => {
                self.stqc.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Acars => {
                self.acars.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Ais => {
                self.ais.process(baseband_iq, &mut msgs);
            }
            DemodMode::NoaaApt => {
                self.noaa_apt
                    .process(&demod.audio_f32, self.last_freq_hz, &mut msgs, &mut self.pending_sstv);
            }
            DemodMode::Meteor => {
                self.meteor.process(
                    baseband_iq,
                    self.last_freq_hz,
                    demod.s_meter_db,
                    &mut msgs,
                    &mut self.pending_sstv,
                );
            }
            DemodMode::Aprs => {
                self.aprs.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Ft8 => {
                self.ft8.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Ft4 => {
                self.ft4.process(&demod.audio_f32, &mut msgs);
            }
            DemodMode::Sstv => {
                let updates = self.sstv.process(&demod.audio_f32, self.last_freq_hz);
                self.pending_sstv.extend(updates);
            }
            DemodMode::Tetra => {
                self.tetra.process(baseband_iq, demod.s_meter_db, &mut msgs);
            }
            DemodMode::Adsb => {
                if raw_sample_rate >= 1_900_000 {
                    self.adsb.process_raw_iq(raw_iq_u8, &mut msgs);
                }
            }
            DemodMode::Ism433 => {
                let readings = self.ism433.process(
                    baseband_iq,
                    raw_iq_u8,
                    center_freq_hz,
                    raw_sample_rate,
                    self.last_freq_hz,
                    &mut msgs,
                );
                self.pending_ism433.extend(readings);
            }
            _ => {}
        }

        // Passive ISM 433 / LPD433 sensor monitoring whenever tuned inside 433.05–434.79 MHz (even in AM/NFM!)
        if mode != DemodMode::Ism433 && ism433::Ism433Decoder::is_in_433_band(self.last_freq_hz) {
            let readings = self.ism433.process(
                baseband_iq,
                raw_iq_u8,
                center_freq_hz,
                raw_sample_rate,
                self.last_freq_hz,
                &mut msgs,
            );
            self.pending_ism433.extend(readings);
        }

        // Feed active external decoder bridge if running
        let pre_ext_len = msgs.len();
        let ext_audio = self
            .ext_bridge
            .feed_and_poll(&demod.audio_pcm, baseband_iq, self.last_freq_hz, &mut msgs);
        if mode == DemodMode::Tetra {
            for m in &msgs[pre_ext_len..] {
                if m.kind != "status" {
                    self.tetra.ingest_external_line(&m.text);
                }
            }
        }

        (msgs, ext_audio.or(native_audio))
    }
}
