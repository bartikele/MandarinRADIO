//! Background Scheduled Multi-Channel Audio Recorder & Replay Engine (High-Quality MP3).
//!
//! Features:
//! - Controlled globally by Admin (`recording_enabled` in AppConfig).
//! - Each user can arm up to **3 channels simultaneously** (or 1 exclusive continuous Broadcast FM),
//!   scheduling up to **24 h** ahead / duration — with **NO artificial 1-hour split**.
//! - **Studio-grade 48 kHz, 160 kbps CBR Mono MP3** encoding via LAME (`mp3lame-encoder`, Quality::Best),
//!   recording the full enhanced 48 kHz DSP audio (`audio_pcm`) with zero downsampling distortion.
//! - **Unified Program Recording (`RecordingEntry`)**: all transmission bursts (e.g. from a repeater
//!   with pauses between transmissions) for the same schedule are stored inside ONE unified recording
//!   entry with individual `clips: Vec<RecordedClip>`. The Replay timeline displays the full hourly
//!   span with visible gaps where there was silence, while playback & MP3 download seamlessly stitch
//!   all clips together on exact MPEG-1 Layer III frame boundaries!
//! - **Per-user quota: 30 hours** of stored audio (`MAX_USER_QUOTA_SECS = 30 * 3600`); automatic
//!   **7-day retention cleanup** deletes expired recordings automatically.

use anyhow::{anyhow, bail, Result};
use mp3lame_encoder::{Bitrate, Builder as LameBuilder, Encoder as LameEncoder, FlushNoGap, Mode as LameMode, MonoPcm, Quality as LameQuality, VbrMode};
use parking_lot::RwLock;
use rustfft::num_complex::Complex32;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;
use tracing::{info, warn};

use crate::config::{AppConfig, DemodMode};
use crate::dsp::{
    ddc::DigitalDownConverter,
    demod::{ChannelParams, Demodulator},
};
use crate::sdr::IqBlock;

const RECORDINGS_DB_FILE: &str = "radioserver_recordings.json";
const RECORDINGS_DIR: &str = "recordings";
pub const MAX_SCHEDULES_PER_USER: usize = 3;
pub const MAX_SCHEDULE_WINDOW_SECS: u64 = 24 * 3600;
pub const MAX_USER_QUOTA_SECS: u64 = 30 * 3600; // 30 hours per user
pub const RETENTION_SECS: u64 = 7 * 24 * 3600; // 7 days auto-delete

/// Full-bandwidth 48 kHz audio directly from DSP (no downsampling!) encoded to 160 kbps CBR mono MP3.
/// MPEG-1 Layer III @ 48 kHz = 1152 samples/frame = exact 24.0 ms per frame (480 bytes @ 160 kbps).
const REC_SAMPLE_RATE: u32 = 48_000;
const REC_BITRATE_KBPS: u32 = 160;
const MP3_FRAME_SECS_48K: f64 = 1152.0 / 48_000.0; // 0.024 s
const DEMOD_OUT_RATE: usize = 48_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingSchedule {
    pub id: String,
    pub username: String,
    pub channel_name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    /// Continuous recording for FM radio (`WFM`), VOX/carrier-squelch for all other modes
    pub continuous_fm: bool,
    /// When true (default), dynamically tracks the channel's RF noise floor and triggers
    /// on SNR jumps (`snr_threshold_db` above floor) so weak signals visible on waterfall
    /// are ALWAYS captured without false-triggering on elevated band noise!
    #[serde(default = "default_auto_squelch")]
    pub auto_squelch: bool,
    /// Trigger SNR above adaptive noise floor (dB) when `auto_squelch` is true (default 4.5 dB).
    #[serde(default = "default_snr_threshold_db")]
    pub snr_threshold_db: f32,
    /// Manual absolute carrier threshold (dBFS) used when `auto_squelch` is false.
    #[serde(default = "default_squelch")]
    pub squelch_db: f32,
    /// BETA Smart Auto-Cut: records continuously with squelch wide open, automatically learns
    /// the channel's background noise/hiss profile, and stitches ONLY real transmissions together!
    #[serde(default)]
    pub smart_autocut_beta: bool,
    pub start_ts: u64, // Unix epoch seconds
    pub end_ts: u64,   // Unix epoch seconds (max start + 24h, max now + 24h)
    pub created_at: u64,
}

fn default_auto_squelch() -> bool {
    true
}

fn default_snr_threshold_db() -> f32 {
    4.5
}

fn default_squelch() -> f32 {
    -88.0
}

/// A single recorded transmission burst (or continuous FM stream) inside a unified `RecordingEntry`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedClip {
    pub id: String,
    pub started_at: u64,
    pub ended_at: u64,
    pub duration_secs: f64,
    /// Cumulative start offset (seconds) of this clip inside the seamlessly stitched MP3 stream
    #[serde(default)]
    pub stitched_offset_secs: f64,
    pub file_rel: String,
    pub size_bytes: u64,
}

/// Unified recording entry representing an entire scheduled program (up to 24 h),
/// keeping all VOX/repeater transmissions grouped together with gaps preserved on the timeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingEntry {
    pub id: String,
    pub username: String,
    pub schedule_id: String,
    pub channel_name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    pub continuous_fm: bool,
    /// Scheduled window start (or first clip start) used to render the hourly timeline scale
    pub window_start_ts: u64,
    /// Scheduled window end (or last clip end) used to render the hourly timeline scale
    pub window_end_ts: u64,
    /// First recorded transmission timestamp
    pub started_at: u64,
    /// Last recorded transmission timestamp
    pub ended_at: u64,
    /// Total stitched active audio duration across all clips (seconds)
    pub duration_secs: f64,
    pub sample_rate: u32,
    #[serde(default = "default_bitrate")]
    pub bitrate_kbps: u32,
    pub size_bytes: u64,
    #[serde(default)]
    pub clips: Vec<RecordedClip>,
}

fn default_bitrate() -> u32 {
    REC_BITRATE_KBPS
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecordingsDb {
    #[serde(default)]
    schedules: Vec<RecordingSchedule>,
    #[serde(default)]
    entries: Vec<RecordingEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserRecordingOverview {
    pub enabled: bool,
    pub max_channels: usize,
    pub max_hours_ahead: u64,
    pub quota_limit_secs: u64,
    pub quota_used_secs: f64,
    pub retention_days: u64,
    pub active_recording_channel: Option<String>,
    pub schedules: Vec<RecordingSchedule>,
    pub recordings: Vec<RecordingEntry>,
}

pub struct RecorderManager {
    db: RwLock<RecordingsDb>,
    active_channel: RwLock<Option<String>>,
}

impl RecorderManager {
    pub fn load_or_new() -> Self {
        let _ = fs::create_dir_all(RECORDINGS_DIR);
        let db: RecordingsDb = if Path::new(RECORDINGS_DB_FILE).is_file() {
            fs::read_to_string(RECORDINGS_DB_FILE)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            RecordingsDb::default()
        };
        let mgr = Self {
            db: RwLock::new(db),
            active_channel: RwLock::new(None),
        };
        mgr.purge_expired();
        mgr
    }

    pub fn active_channel(&self) -> Option<String> {
        self.active_channel.read().clone()
    }

    pub fn user_overview(&self, username: &str, enabled: bool) -> UserRecordingOverview {
        self.purge_expired();
        let db = self.db.read();
        let schedules: Vec<RecordingSchedule> = db
            .schedules
            .iter()
            .filter(|s| s.username.eq_ignore_ascii_case(username))
            .cloned()
            .collect();
        let mut recordings: Vec<RecordingEntry> = db
            .entries
            .iter()
            .filter(|e| e.username.eq_ignore_ascii_case(username) && !e.clips.is_empty())
            .cloned()
            .collect();
        recordings.sort_by(|a, b| b.ended_at.cmp(&a.ended_at));
        let used: f64 = recordings.iter().map(|e| e.duration_secs).sum();
        UserRecordingOverview {
            enabled,
            max_channels: MAX_SCHEDULES_PER_USER,
            max_hours_ahead: 24,
            quota_limit_secs: MAX_USER_QUOTA_SECS,
            quota_used_secs: (used * 10.0).round() / 10.0,
            retention_days: 7,
            active_recording_channel: self.active_channel.read().clone(),
            schedules,
            recordings,
        }
    }

    pub fn add_schedule(
        &self,
        username: &str,
        channel_name: String,
        freq_hz: u64,
        mode: DemodMode,
        start_ts: u64,
        end_ts: u64,
        squelch_db: Option<f32>,
        auto_squelch: Option<bool>,
        snr_threshold_db: Option<f32>,
        smart_autocut_beta: Option<bool>,
    ) -> Result<RecordingSchedule> {
        let now = now_secs();
        let clean_name = channel_name.trim().to_string();
        if clean_name.is_empty() {
            bail!("Podaj nazwę kanału do nagrywania.");
        }
        if freq_hz < crate::config::MIN_FREQ_HZ || freq_hz > crate::config::MAX_FREQ_HZ {
            bail!("Częstotliwość poza zakresem odbiornika (50 Hz – 6 GHz).");
        }
        if end_ts <= start_ts + 10 {
            bail!("Czas zakończenia musi być późniejszy niż czas rozpoczęcia.");
        }
        if end_ts - start_ts > MAX_SCHEDULE_WINDOW_SECS {
            bail!("Maksymalny zakres pojedynczego harmonogramu nagrywania to 24 godziny.");
        }
        if end_ts > now + MAX_SCHEDULE_WINDOW_SECS + 300 {
            bail!("Nagrywanie można zaplanować maksymalnie do 24 godzin w przód.");
        }

        let mut db = self.db.write();
        db.schedules.retain(|s| s.end_ts > now);

        let user_scheds: Vec<&RecordingSchedule> = db
            .schedules
            .iter()
            .filter(|s| s.username.eq_ignore_ascii_case(username))
            .collect();
        let want_continuous = matches!(mode, DemodMode::Wfm);
        if user_scheds.iter().any(|s| s.continuous_fm) {
            bail!("Masz już zaplanowane nagrywanie ciągłe (Broadcast FM) — nie można dodać kolejnych kanałów jednocześnie.");
        }
        if want_continuous && !user_scheds.is_empty() {
            bail!("Nagrywanie ciągłe (Broadcast FM) wymaga wyłączności — usuń pozostałe harmonogramy, aby je ustawić.");
        }
        if user_scheds.len() >= MAX_SCHEDULES_PER_USER {
            bail!(
                "Możesz ustawić nagrywanie na maksymalnie {} kanałach jednocześnie.",
                MAX_SCHEDULES_PER_USER
            );
        }

        let used_secs: f64 = db
            .entries
            .iter()
            .filter(|e| e.username.eq_ignore_ascii_case(username))
            .map(|e| e.duration_secs)
            .sum();
        if used_secs >= MAX_USER_QUOTA_SECS as f64 {
            bail!("Przekroczono limit 30 godzin nagrań. Usuń stare nagrania w zakładce Replay lub poczekaj na automatyczne czyszczenie (7 dni).");
        }

        let want_autocut = !want_continuous && smart_autocut_beta.unwrap_or(false);
        let sched = RecordingSchedule {
            id: format!("sch_{}", now_millis()),
            username: username.to_string(),
            channel_name: clean_name,
            freq_hz,
            mode,
            continuous_fm: want_continuous,
            auto_squelch: auto_squelch.unwrap_or(true),
            snr_threshold_db: snr_threshold_db.unwrap_or(4.5).clamp(2.0, 24.0),
            squelch_db: squelch_db.unwrap_or(-88.0).clamp(-115.0, -10.0),
            smart_autocut_beta: want_autocut,
            start_ts,
            end_ts,
            created_at: now,
        };
        db.schedules.push(sched.clone());
        save_db(&db);
        Ok(sched)
    }

    pub fn delete_schedule(&self, username: &str, id: &str, is_admin: bool) -> Result<()> {
        let mut db = self.db.write();
        let before = db.schedules.len();
        db.schedules.retain(|s| {
            !(s.id == id && (is_admin || s.username.eq_ignore_ascii_case(username)))
        });
        if db.schedules.len() == before {
            bail!("Nie znaleziono harmonogramu.");
        }
        save_db(&db);
        Ok(())
    }

    pub fn delete_recording(&self, username: &str, id: &str, is_admin: bool) -> Result<()> {
        let mut db = self.db.write();
        let mut files_to_remove: Vec<String> = Vec::new();
        let before = db.entries.len();
        db.entries.retain(|e| {
            if e.id == id && (is_admin || e.username.eq_ignore_ascii_case(username)) {
                for c in &e.clips {
                    files_to_remove.push(c.file_rel.clone());
                }
                false
            } else {
                true
            }
        });
        if db.entries.len() == before {
            bail!("Nie znaleziono nagrania.");
        }
        for rel in files_to_remove {
            let _ = fs::remove_file(Path::new(RECORDINGS_DIR).join(rel));
        }
        save_db(&db);
        Ok(())
    }

    pub fn get_entry_for_user(
        &self,
        username: &str,
        id: &str,
        is_admin: bool,
    ) -> Option<RecordingEntry> {
        let db = self.db.read();
        db.entries
            .iter()
            .find(|e| e.id == id && (is_admin || e.username.eq_ignore_ascii_case(username)))
            .cloned()
    }

    pub fn rename_user(&self, old_username: &str, new_username: &str) {
        let mut db = self.db.write();
        for s in &mut db.schedules {
            if s.username.eq_ignore_ascii_case(old_username) {
                s.username = new_username.to_string();
            }
        }
        for e in &mut db.entries {
            if e.username.eq_ignore_ascii_case(old_username) {
                e.username = new_username.to_string();
            }
        }
        save_db(&db);
    }

    pub fn purge_expired(&self) {
        let now = now_secs();
        let cutoff = now.saturating_sub(RETENTION_SECS);
        let mut db = self.db.write();
        let mut changed = false;
        let before_sched = db.schedules.len();
        db.schedules.retain(|s| s.end_ts > now);
        if db.schedules.len() != before_sched {
            changed = true;
        }
        let mut files_to_remove = Vec::new();
        db.entries.retain(|entry| {
            if entry.ended_at < cutoff {
                for c in &entry.clips {
                    files_to_remove.push(c.file_rel.clone());
                }
                changed = true;
                false
            } else {
                true
            }
        });
        for rel in files_to_remove {
            let _ = fs::remove_file(Path::new(RECORDINGS_DIR).join(rel));
        }
        if changed {
            save_db(&db);
        }
    }

    pub fn clear_all(&self) {
        {
            let mut db = self.db.write();
            db.schedules.clear();
            db.entries.clear();
        }
        *self.active_channel.write() = None;
        let _ = fs::remove_file(RECORDINGS_DB_FILE);
        let _ = fs::remove_dir_all(RECORDINGS_DIR);
        let _ = fs::create_dir_all(RECORDINGS_DIR);
    }

    fn user_quota_remaining(&self, username: &str) -> f64 {
        let db = self.db.read();
        let used: f64 = db
            .entries
            .iter()
            .filter(|e| e.username.eq_ignore_ascii_case(username))
            .map(|e| e.duration_secs)
            .sum();
        (MAX_USER_QUOTA_SECS as f64 - used).max(0.0)
    }

    /// Appends a finished clip into the unified `RecordingEntry` for its schedule
    /// (so all repeater/VOX transmissions in one schedule appear as ONE unified recording!).
    fn register_clip(&self, sched: &RecordingSchedule, clip: RecordedClip) {
        let mut db = self.db.write();
        if let Some(entry) = db.entries.iter_mut().find(|e| {
            e.schedule_id == sched.id && e.username.eq_ignore_ascii_case(&sched.username)
        }) {
            entry.clips.push(clip);
            entry.clips.sort_by_key(|c| c.started_at);
            let mut offset = 0.0f64;
            let mut total_bytes = 0u64;
            for c in &mut entry.clips {
                c.stitched_offset_secs = (offset * 100.0).round() / 100.0;
                offset += c.duration_secs;
                total_bytes = total_bytes.saturating_add(c.size_bytes);
            }
            if let Some(first) = entry.clips.first() {
                entry.started_at = first.started_at;
                entry.window_start_ts = entry.window_start_ts.min(first.started_at);
            }
            if let Some(last) = entry.clips.last() {
                entry.ended_at = last.ended_at;
                entry.window_end_ts = entry.window_end_ts.max(last.ended_at);
            }
            entry.duration_secs = (offset * 10.0).round() / 10.0;
            entry.size_bytes = total_bytes;
        } else {
            let mut first_clip = clip;
            first_clip.stitched_offset_secs = 0.0;
            let entry = RecordingEntry {
                id: format!("rec_{}", sched.id),
                username: sched.username.clone(),
                schedule_id: sched.id.clone(),
                channel_name: sched.channel_name.clone(),
                freq_hz: sched.freq_hz,
                mode: sched.mode,
                continuous_fm: sched.continuous_fm,
                window_start_ts: sched.start_ts.min(first_clip.started_at),
                window_end_ts: sched.end_ts.max(first_clip.ended_at),
                started_at: first_clip.started_at,
                ended_at: first_clip.ended_at,
                duration_secs: first_clip.duration_secs,
                sample_rate: REC_SAMPLE_RATE,
                bitrate_kbps: REC_BITRATE_KBPS,
                size_bytes: first_clip.size_bytes,
                clips: vec![first_clip],
            };
            db.entries.push(entry);
        }
        save_db(&db);
    }
}

/// Parses valid MPEG-1 Layer III frame byte ranges `(offset, length)` inside an MP3 buffer.
/// Guarantees clean frame-aligned stitching and slicing with zero corrupted headers or clicks.
fn parse_mp3_frames(data: &[u8]) -> Vec<(usize, usize)> {
    const BITRATES_V1_L3: [usize; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const SAMPLERATES_V1: [usize; 4] = [44_100, 48_000, 32_000, 0];

    let mut frames = Vec::new();
    let mut i = 0usize;
    while i + 4 <= data.len() {
        let b0 = data[i];
        let b1 = data[i + 1];
        let b2 = data[i + 2];
        // Sync word (11 ones), MPEG-1 (version == 3), Layer III (layer == 1)
        if b0 == 0xFF && (b1 & 0xE0) == 0xE0 && ((b1 >> 3) & 0x03) == 3 && ((b1 >> 1) & 0x03) == 1 {
            let br_idx = ((b2 >> 4) & 0x0F) as usize;
            let sr_idx = ((b2 >> 2) & 0x03) as usize;
            let pad = ((b2 >> 1) & 0x01) as usize;
            let br = BITRATES_V1_L3[br_idx];
            let sr = SAMPLERATES_V1[sr_idx];
            if br > 0 && sr > 0 {
                let frame_len = (144_000 * br) / sr + pad;
                if frame_len >= 24 && i + frame_len <= data.len() {
                    frames.push((i, frame_len));
                    i += frame_len;
                    continue;
                }
            }
        }
        i += 1;
    }
    frames
}

/// Stitches all MP3 clips belonging to a unified `RecordingEntry` into ONE seamless MP3 buffer,
/// optionally slicing between `start_s` and `end_s` (in stitched audio seconds) on exact MPEG frame boundaries!
pub fn stitch_entry_mp3(
    entry: &RecordingEntry,
    start_s: Option<f64>,
    end_s: Option<f64>,
) -> Result<Vec<u8>> {
    stitch_mp3_files_from_dir(Path::new(RECORDINGS_DIR), &entry.clips, start_s, end_s)
}

fn stitch_mp3_files_from_dir(
    base_dir: &Path,
    clips: &[RecordedClip],
    start_s: Option<f64>,
    end_s: Option<f64>,
) -> Result<Vec<u8>> {
    let mut all_chunks: Vec<Vec<u8>> = Vec::with_capacity(clips.len());
    let mut frame_refs: Vec<(usize, usize, usize)> = Vec::new(); // (clip_idx, offset, len)

    for clip in clips {
        let p = base_dir.join(&clip.file_rel);
        let Ok(bytes) = fs::read(&p) else {
            continue;
        };
        let frames = parse_mp3_frames(&bytes);
        if frames.is_empty() {
            continue;
        }
        let idx = all_chunks.len();
        for (off, len) in frames {
            frame_refs.push((idx, off, len));
        }
        all_chunks.push(bytes);
    }

    if frame_refs.is_empty() {
        bail!("Brak dostępnych danych audio MP3 dla wybranego nagrania.");
    }

    let total_frames = frame_refs.len();
    let f0 = start_s
        .map(|s| ((s.max(0.0) / MP3_FRAME_SECS_48K).floor() as usize).min(total_frames))
        .unwrap_or(0);
    let f1 = end_s
        .map(|e| ((e.max(0.0) / MP3_FRAME_SECS_48K).ceil() as usize).clamp(f0, total_frames))
        .unwrap_or(total_frames);

    let slice_frames = if f1 > f0 {
        &frame_refs[f0..f1]
    } else {
        &frame_refs[..]
    };

    let total_bytes: usize = slice_frames.iter().map(|(_, _, len)| *len).sum();
    let mut out = Vec::with_capacity(total_bytes);
    for &(cidx, off, len) in slice_frames {
        out.extend_from_slice(&all_chunks[cidx][off..off + len]);
    }
    Ok(out)
}

fn build_mp3_encoder() -> Result<LameEncoder> {
    let enc = LameBuilder::new()
        .ok_or_else(|| anyhow!("Nie można zainicjalizować enkodera LAME MP3"))?
        .with_num_channels(1)
        .map_err(|e| anyhow!("LAME channels: {e}"))?
        .with_sample_rate(REC_SAMPLE_RATE)
        .map_err(|e| anyhow!("LAME sample_rate: {e}"))?
        .with_output_sample_rate(NonZeroU32::new(REC_SAMPLE_RATE))
        .map_err(|e| anyhow!("LAME out_sample_rate: {e}"))?
        .with_mode(LameMode::Mono)
        .map_err(|e| anyhow!("LAME mode: {e}"))?
        .with_brate(Bitrate::Kbps160)
        .map_err(|e| anyhow!("LAME bitrate: {e}"))?
        .with_vbr_mode(VbrMode::Off)
        .map_err(|e| anyhow!("LAME vbr_mode: {e}"))?
        .with_to_write_vbr_tag(false)
        .map_err(|e| anyhow!("LAME vbr_tag: {e}"))?
        .with_quality(LameQuality::Best)
        .map_err(|e| anyhow!("LAME quality: {e}"))?
        .build()
        .map_err(|e| anyhow!("LAME build: {e}"))?;
    Ok(enc)
}

struct ActiveRecSession {
    schedule: RecordingSchedule,
    clip_id: String,
    file_rel: String,
    file: File,
    encoder: LameEncoder,
    mp3_buf: Vec<u8>,
    started_at: u64,
    samples_written: u64,
    bytes_written: u64,
    last_signal_ts: tokio::time::Instant,
    last_flush_ts: tokio::time::Instant,
    /// Locked adaptive RF noise floor (dBFS) measured before this transmission started
    noise_floor_db: f32,
    /// Optional BETA Smart Auto-Cut analyzer (active when `schedule.smart_autocut_beta` is true)
    smart_autocut: Option<SmartAutoCutAnalyzer>,
    ddc: DigitalDownConverter,
    demod: Demodulator,
}

/// BETA Smart Auto-Cut Engine: continuously analyzes demodulated audio in 50 ms frames,
/// automatically learns the channel's background hiss/noise fingerprint (Voice-band 300–2800 Hz
/// vs High-freq Hiss >2.8 kHz + FM quieting + RF floor), discards pure static, and seamlessly
/// stitches active transmissions together with 400 ms pre-roll & click-free 10 ms fades!
struct SmartAutoCutAnalyzer {
    frame_buf: Vec<i16>,
    /// Pre-roll ring of recent 50 ms frames (max 8 frames = 400 ms) so first words are NEVER cut off
    preroll: std::collections::VecDeque<Vec<i16>>,
    // 1-pole filter states (48 kHz)
    dc_state: f32,
    lp_state: f32,
    // Adaptive background noise fingerprint
    warmup_frames: u32,
    bg_vh_db: f32,
    bg_hiss_db: f32,
    bg_rms_db: f32,
    bg_rf_db: f32,
    // Gate state machine
    active: bool,
    need_fade_in: bool,
    has_written_any: bool,
    consec_active: u32,
    hang_frames_left: u32,
}

impl SmartAutoCutAnalyzer {
    const FRAME_SAMPLES: usize = 2400; // 50 ms @ 48 kHz
    const PREROLL_FRAMES: usize = 8;   // 400 ms look-back
    const HANG_FRAMES: u32 = 28;       // 1.4 s natural speech hangover
    const FADE_SAMPLES: usize = 480;   // 10 ms click-free stitch fade

    fn new(initial_rf_db: f32) -> Self {
        Self {
            frame_buf: Vec::with_capacity(Self::FRAME_SAMPLES * 2),
            preroll: std::collections::VecDeque::with_capacity(Self::PREROLL_FRAMES + 1),
            dc_state: 0.0,
            lp_state: 0.0,
            warmup_frames: 0,
            bg_vh_db: 0.0,
            bg_hiss_db: -25.0,
            bg_rms_db: -25.0,
            bg_rf_db: initial_rf_db,
            active: false,
            need_fade_in: false,
            has_written_any: false,
            consec_active: 0,
            hang_frames_left: 0,
        }
    }

    /// Feeds continuous 48 kHz PCM audio and current RF channel power (`cur_rf_db`),
    /// appending ONLY detected non-noise transmissions (stitched cleanly) to `out`.
    fn process(&mut self, pcm: &[i16], cur_rf_db: f32, out: &mut Vec<i16>) {
        self.frame_buf.extend_from_slice(pcm);
        while self.frame_buf.len() >= Self::FRAME_SAMPLES {
            let frame: Vec<i16> = self.frame_buf.drain(..Self::FRAME_SAMPLES).collect();
            self.process_frame(frame, cur_rf_db, out);
        }
    }

    fn process_frame(&mut self, mut frame: Vec<i16>, cur_rf_db: f32, out: &mut Vec<i16>) {
        let mut voice_sq = 0.0f64;
        let mut hiss_sq = 0.0f64;
        let mut total_sq = 0.0f64;

        for &s in &frame {
            let x = s as f32 / 32768.0;
            // Gentle DC blocker (~30 Hz)
            self.dc_state += 0.004 * (x - self.dc_state);
            let ac = x - self.dc_state;
            // 1-pole low-pass (~2.8 kHz @ 48 kHz) separates speech band from FM hiss band
            self.lp_state += 0.27 * (ac - self.lp_state);
            let voice = self.lp_state;
            let hiss = ac - voice;
            voice_sq += (voice * voice) as f64;
            hiss_sq += (hiss * hiss) as f64;
            total_sq += (ac * ac) as f64;
        }

        let inv_n = 1.0 / (frame.len().max(1) as f64);
        let voice_rms = (voice_sq * inv_n).sqrt() as f32;
        let hiss_rms = (hiss_sq * inv_n).sqrt() as f32;
        let total_rms = (total_sq * inv_n).sqrt() as f32;

        let voice_db = 20.0 * (voice_rms + 1e-6).log10();
        let hiss_db = 20.0 * (hiss_rms + 1e-6).log10();
        let total_db = 20.0 * (total_rms + 1e-6).log10();
        let vh_db = voice_db - hiss_db;

        // First 10 frames (0.5 s): establish initial channel background noise profile
        if self.warmup_frames < 10 {
            if self.warmup_frames == 0 {
                self.bg_vh_db = vh_db;
                self.bg_hiss_db = hiss_db;
                self.bg_rms_db = total_db;
                self.bg_rf_db = cur_rf_db;
            } else {
                self.bg_vh_db += 0.25 * (vh_db - self.bg_vh_db);
                self.bg_hiss_db += 0.25 * (hiss_db - self.bg_hiss_db);
                self.bg_rms_db += 0.25 * (total_db - self.bg_rms_db);
                if cur_rf_db < self.bg_rf_db {
                    self.bg_rf_db += 0.35 * (cur_rf_db - self.bg_rf_db);
                } else {
                    self.bg_rf_db += 0.15 * (cur_rf_db - self.bg_rf_db);
                }
            }
            self.warmup_frames += 1;
            self.push_preroll(frame);
            return;
        }

        let voice_delta = vh_db - self.bg_vh_db;
        let hiss_drop = self.bg_hiss_db - hiss_db;
        let rms_jump = total_db - self.bg_rms_db;
        let rf_snr = cur_rf_db - self.bg_rf_db;

        // Classify whether this 50 ms frame contains genuine non-noise activity:
        // 1) Speech/tone spectral dominance over learned static hiss
        // 2) FM carrier quieting (high-freq hiss drops sharply while voice/carrier is present)
        // 3) Clear RF carrier jump accompanied by audio deviation
        // 4) Strong non-hiss audio transient (AM/SSB voice peak)
        let frame_active = (voice_delta >= 5.5 && voice_db > -52.0)
            || (hiss_drop >= 6.0 && (rf_snr >= 2.0 || voice_db > -48.0))
            || (rf_snr >= 4.0 && (voice_delta >= 2.5 || rms_jump.abs() >= 3.0))
            || (rms_jump >= 8.0 && voice_delta >= 1.5);

        if frame_active {
            self.consec_active = self.consec_active.saturating_add(1);
            if !self.active && self.consec_active >= 2 {
                self.active = true;
                self.need_fade_in = true;
                self.hang_frames_left = Self::HANG_FRAMES;
                // Insert subtle 220 ms silence divider between distinct stitched transmissions
                if self.has_written_any {
                    out.resize(out.len() + 10_560, 0);
                }
                // Flush 400 ms pre-roll so the beginning of the transmission is never clipped!
                let mut first = true;
                while let Some(mut pre) = self.preroll.pop_front() {
                    if first {
                        Self::apply_fade_in(&mut pre);
                        first = false;
                        self.need_fade_in = false;
                    }
                    out.extend_from_slice(&pre);
                    self.has_written_any = true;
                }
            }
            if self.active {
                self.hang_frames_left = Self::HANG_FRAMES;
                if self.need_fade_in {
                    Self::apply_fade_in(&mut frame);
                    self.need_fade_in = false;
                }
                out.extend_from_slice(&frame);
                self.has_written_any = true;
            } else {
                self.push_preroll(frame);
            }
        } else {
            self.consec_active = 0;
            if self.active {
                if self.hang_frames_left > 0 {
                    self.hang_frames_left -= 1;
                    if self.hang_frames_left == 0 {
                        Self::apply_fade_out(&mut frame);
                        self.active = false;
                    }
                    out.extend_from_slice(&frame);
                    self.has_written_any = true;
                } else {
                    self.active = false;
                    self.push_preroll(frame);
                }
            } else {
                // Idle background frame -> continuously refine the channel's noise fingerprint!
                self.bg_vh_db += 0.035 * (vh_db - self.bg_vh_db);
                self.bg_hiss_db += 0.035 * (hiss_db - self.bg_hiss_db);
                self.bg_rms_db += 0.035 * (total_db - self.bg_rms_db);
                if cur_rf_db < self.bg_rf_db {
                    self.bg_rf_db += 0.12 * (cur_rf_db - self.bg_rf_db);
                } else if rf_snr < 2.0 {
                    self.bg_rf_db += 0.02 * (cur_rf_db - self.bg_rf_db);
                }
                self.push_preroll(frame);
            }
        }
    }

    fn push_preroll(&mut self, frame: Vec<i16>) {
        if self.preroll.len() >= Self::PREROLL_FRAMES {
            self.preroll.pop_front();
        }
        self.preroll.push_back(frame);
    }

    fn apply_fade_in(samples: &mut [i16]) {
        let n = samples.len().min(Self::FADE_SAMPLES);
        for (i, s) in samples.iter_mut().take(n).enumerate() {
            let g = i as f32 / n as f32;
            *s = (*s as f32 * g) as i16;
        }
    }

    fn apply_fade_out(samples: &mut [i16]) {
        let len = samples.len();
        let n = len.min(Self::FADE_SAMPLES);
        for i in 0..n {
            let g = (n - 1 - i) as f32 / n as f32;
            samples[len - n + i] = (samples[len - n + i] as f32 * g) as i16;
        }
    }
}

impl ActiveRecSession {
    fn open(sched: RecordingSchedule, noise_floor_db: f32) -> Result<Self> {
        let now = now_secs();
        let clip_id = format!("clip_{}", now_millis());
        let file_rel = format!("{}.mp3", clip_id);
        let _ = fs::create_dir_all(RECORDINGS_DIR);
        let full = Path::new(RECORDINGS_DIR).join(&file_rel);
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&full)?;
        let encoder = build_mp3_encoder()?;

        let spec = sched.mode.spec();
        let ddc_rate = Demodulator::required_ddc_rate(sched.mode);
        let smart_autocut = if sched.smart_autocut_beta && !sched.continuous_fm {
            Some(SmartAutoCutAnalyzer::new(noise_floor_db))
        } else {
            None
        };
        Ok(Self {
            schedule: sched,
            clip_id,
            file_rel,
            file,
            encoder,
            mp3_buf: Vec::with_capacity(32_768),
            started_at: now,
            samples_written: 0,
            bytes_written: 0,
            last_signal_ts: tokio::time::Instant::now(),
            last_flush_ts: tokio::time::Instant::now(),
            noise_floor_db,
            smart_autocut,
            ddc: DigitalDownConverter::new(ddc_rate, spec.default_low_cut, spec.default_high_cut),
            demod: Demodulator::new(),
        })
    }

    fn write_audio_pcm(&mut self, audio_pcm_48k: &[i16]) {
        if audio_pcm_48k.is_empty() {
            return;
        }
        self.mp3_buf.clear();
        let need = mp3lame_encoder::max_required_buffer_size(audio_pcm_48k.len());
        if self.mp3_buf.capacity() < need {
            self.mp3_buf.reserve(need - self.mp3_buf.capacity());
        }
        if let Ok(written) = self.encoder.encode_to_vec(MonoPcm(audio_pcm_48k), &mut self.mp3_buf) {
            if written > 0 && self.file.write_all(&self.mp3_buf[..written]).is_ok() {
                self.bytes_written = self.bytes_written.saturating_add(written as u64);
            }
        }
        self.samples_written = self.samples_written.saturating_add(audio_pcm_48k.len() as u64);
        if self.last_flush_ts.elapsed() >= Duration::from_secs(5) {
            let _ = self.file.flush();
            self.last_flush_ts = tokio::time::Instant::now();
        }
    }

    fn finalize(mut self, mgr: &RecorderManager) {
        let duration_secs = self.samples_written as f64 / REC_SAMPLE_RATE as f64;
        if duration_secs < 0.4 {
            // Discard ultra-short squelch glitches (< 0.4 s) while preserving brief tactical PTT calls
            drop(self.file);
            let _ = fs::remove_file(Path::new(RECORDINGS_DIR).join(&self.file_rel));
            return;
        }
        self.mp3_buf.clear();
        if self.mp3_buf.capacity() < 8192 {
            self.mp3_buf.reserve(8192);
        }
        if let Ok(flushed) = self.encoder.flush_to_vec::<FlushNoGap>(&mut self.mp3_buf) {
            if flushed > 0 && self.file.write_all(&self.mp3_buf[..flushed]).is_ok() {
                self.bytes_written = self.bytes_written.saturating_add(flushed as u64);
            }
        }
        let _ = self.file.flush();

        if self.bytes_written == 0 {
            drop(self.file);
            let _ = fs::remove_file(Path::new(RECORDINGS_DIR).join(&self.file_rel));
            return;
        }

        let ended_at = now_secs().max(self.started_at + duration_secs.ceil() as u64);
        let clip = RecordedClip {
            id: self.clip_id,
            started_at: self.started_at,
            ended_at,
            duration_secs: (duration_secs * 10.0).round() / 10.0,
            stitched_offset_secs: 0.0,
            file_rel: self.file_rel,
            size_bytes: self.bytes_written,
        };
        info!(
            "Saved MP3 clip {} ({} {:.1}s, {} B, 48kHz 160kbps) for {}",
            clip.id, self.schedule.channel_name, clip.duration_secs, clip.size_bytes, self.schedule.username
        );
        mgr.register_clip(&self.schedule, clip);
    }
}

/// Per-channel adaptive RF noise floor tracker & sudden-carrier detector.
/// Tracks each armed channel's true noise floor asymmetrically (fast downward, slow upward
/// only when quiet) so sudden transmissions visible on the waterfall trigger immediately
/// even at -85..-95 dBFS, while high-gain static noise never locks the recorder open!
struct AdaptiveChannelProbe {
    ddc: DigitalDownConverter,
    noise_floor_db: f32,
    prev_db: f32,
    initialized: bool,
    warmup_blocks: u8,
}

impl AdaptiveChannelProbe {
    fn new(mode: DemodMode) -> Self {
        let spec = mode.spec();
        Self {
            ddc: DigitalDownConverter::new(
                DEMOD_OUT_RATE as u32,
                spec.default_low_cut,
                spec.default_high_cut,
            ),
            noise_floor_db: -95.0,
            prev_db: -95.0,
            initialized: false,
            warmup_blocks: 0,
        }
    }

    /// Feed measured channel power (`db` in dBFS) and return `(triggered, noise_floor_db)`.
    fn eval_power(&mut self, db: f32, auto_squelch: bool, snr_threshold_db: f32, manual_sq_db: f32) -> (bool, f32) {
        if !self.initialized {
            self.noise_floor_db = db;
            self.prev_db = db;
            self.initialized = true;
            self.warmup_blocks = 1;
            return (false, self.noise_floor_db);
        }

        let jump_db = db - self.prev_db;
        self.prev_db = db;

        if !auto_squelch {
            // Manual absolute dBFS threshold mode
            if db < self.noise_floor_db {
                self.noise_floor_db += 0.25 * (db - self.noise_floor_db);
            }
            return (db >= manual_sq_db, self.noise_floor_db);
        }

        let snr = db - self.noise_floor_db;

        // Warmup first 4 blocks (~130 ms) to settle noise floor, EXCEPT if a strong sudden carrier jumps in!
        if self.warmup_blocks < 4 {
            self.warmup_blocks += 1;
            if db < self.noise_floor_db {
                self.noise_floor_db += 0.45 * (db - self.noise_floor_db);
            } else if snr < snr_threshold_db {
                self.noise_floor_db += 0.15 * (db - self.noise_floor_db);
            }
            if jump_db >= (snr_threshold_db + 1.5).max(5.5) && snr >= snr_threshold_db {
                return (true, self.noise_floor_db);
            }
            return (false, self.noise_floor_db);
        }

        // Trigger immediately on steady SNR above floor OR sudden waterfall carrier jump
        let triggered = snr >= snr_threshold_db
            || (jump_db >= 4.0 && snr >= (snr_threshold_db - 1.0).max(2.5));

        if !triggered {
            // Asymmetric noise-floor adaptation: fast down, gentle up only while clearly idle
            if db < self.noise_floor_db {
                self.noise_floor_db += 0.25 * (db - self.noise_floor_db);
            } else if snr < snr_threshold_db * 0.7 {
                self.noise_floor_db += 0.025 * (db - self.noise_floor_db);
            }
        }
        (triggered, self.noise_floor_db)
    }
}

/// Background multi-channel scheduled recorder task.
/// Monitors armed schedules in the live IQ stream:
/// - First channel to break squelch locks recording until transmission finishes (never interrupted by channels 2/3!).
/// - WFM schedules record continuously across their entire scheduled window (NO 1-hour split!).
/// - Repeater/VOX transmissions for the same schedule are stored inside ONE unified recording entry.
/// - Auto-purges recordings older than 7 days and respects the 30-hour per-user quota.
pub async fn run_background_recorder(
    mgr: Arc<RecorderManager>,
    app_cfg: Arc<RwLock<AppConfig>>,
    mut iq_rx: broadcast::Receiver<IqBlock>,
    paused: Arc<std::sync::atomic::AtomicBool>,
    events_tx: broadcast::Sender<serde_json::Value>,
) {
    let mut active: Option<ActiveRecSession> = None;
    let mut last_purge = tokio::time::Instant::now();
    let mut bb_buf: Vec<Complex32> = Vec::with_capacity(8192);
    let mut probes: HashMap<String, AdaptiveChannelProbe> = HashMap::new();

    loop {
        if last_purge.elapsed() >= Duration::from_secs(300) {
            mgr.purge_expired();
            last_purge = tokio::time::Instant::now();
        }

        let block = match tokio::time::timeout(Duration::from_millis(500), iq_rx.recv()).await {
            Ok(Ok(b)) => b,
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => break,
            Err(_) => {
                if let Some(rec) = active.take() {
                    rec.finalize(&mgr);
                    *mgr.active_channel.write() = None;
                }
                continue;
            }
        };

        let enabled = app_cfg.read().recording_enabled;
        if !enabled || paused.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(rec) = active.take() {
                rec.finalize(&mgr);
                *mgr.active_channel.write() = None;
            }
            continue;
        }

        let now = now_secs();
        let armed: Vec<RecordingSchedule> = mgr
            .db
            .read()
            .schedules
            .iter()
            .filter(|s| s.start_ts <= now && s.end_ts > now)
            .cloned()
            .collect();

        if armed.is_empty() {
            if let Some(rec) = active.take() {
                rec.finalize(&mgr);
                *mgr.active_channel.write() = None;
            }
            continue;
        }

        let half_span = (block.sample_rate as i64) * 45 / 100;

        // If a channel is ALREADY recording, NEVER let another armed channel preempt it!
        // NO artificial 1-hour rollover: continuous recording runs uninterrupted for the full scheduled window.
        if let Some(mut rec) = active.take() {
            let still_armed = armed.iter().any(|s| s.id == rec.schedule.id);
            let offset = rec.schedule.freq_hz as i64 - block.center_freq_hz as i64;
            let quota_ok = mgr.user_quota_remaining(&rec.schedule.username)
                > (rec.samples_written as f64 / REC_SAMPLE_RATE as f64 + 1.0);

            if !still_armed || offset.abs() > half_span || !quota_ok {
                if still_armed && offset.abs() > half_span {
                    let _ = events_tx.send(serde_json::json!({
                        "type": "recording_paused",
                        "channel_name": rec.schedule.channel_name,
                        "freq_hz": rec.schedule.freq_hz,
                        "new_center_freq_hz": block.center_freq_hz,
                        "username": rec.schedule.username,
                        "continuous_fm": rec.schedule.continuous_fm,
                    }));
                }
                rec.finalize(&mgr);
                *mgr.active_channel.write() = None;
            } else {
                bb_buf.clear();
                rec.ddc.process_block(
                    &block.samples,
                    block.sample_rate,
                    offset as f64,
                    &mut bb_buf,
                );
                let spec = rec.schedule.mode.spec();
                let cur_db = if !bb_buf.is_empty() {
                    let pwr: f32 = bb_buf.iter().map(|c| c.norm_sqr()).sum::<f32>()
                        / bb_buf.len() as f32;
                    10.0 * (pwr + 1e-12).log10()
                } else {
                    -120.0
                };
                // Hold threshold has 2 dB hysteresis below trigger so weak/fading speech stays open cleanly
                let hold_thresh_db = if rec.schedule.continuous_fm {
                    -120.0
                } else if rec.schedule.auto_squelch {
                    (rec.noise_floor_db + (rec.schedule.snr_threshold_db - 2.0).max(2.0))
                        .clamp(-115.0, -15.0)
                } else {
                    (rec.schedule.squelch_db - 2.5).clamp(-115.0, -15.0)
                };
                // Slowly track downward if true noise floor drops during idle tail
                if cur_db < rec.noise_floor_db {
                    rec.noise_floor_db += 0.15 * (cur_db - rec.noise_floor_db);
                }

                let mut params = ChannelParams::default();
                params.mode = rec.schedule.mode;
                params.low_cut_hz = spec.default_low_cut;
                params.high_cut_hz = spec.default_high_cut;
                // Give demodulator 4 dB extra margin below hold threshold so audio is NEVER prematurely muted!
                // In BETA Smart Auto-Cut mode, keep demodulator squelch wide open (-125 dBFS) so the
                // audio analyzer sees the full continuous stream and stitches only real transmissions.
                params.squelch_db = if rec.schedule.continuous_fm || rec.schedule.smart_autocut_beta {
                    -125.0
                } else {
                    (hold_thresh_db - 4.0).clamp(-118.0, -15.0)
                };
                params.volume = 1.0;
                // Crystal-clear loud levels: FM enhancer for WFM, clean +6 dB voice boost + compressor for NFM/AM/SSB
                params.audio_gain_db = if rec.schedule.continuous_fm { 0.0 } else { 6.0 };
                params.voice_enhance = !rec.schedule.continuous_fm;
                params.audio_comp = true;
                params.fm_enhance = rec.schedule.continuous_fm;
                params.fm_dehiss = rec.schedule.continuous_fm;

                let res = rec.demod.demodulate(&bb_buf, &params);
                if rec.schedule.smart_autocut_beta && !rec.schedule.continuous_fm {
                    // BETA Smart Auto-Cut: runs continuously across the scheduled window,
                    // learns channel static/hiss, and writes ONLY stitched non-noise transmissions!
                    let mut stitched = Vec::new();
                    if let Some(ref mut analyzer) = rec.smart_autocut {
                        analyzer.process(&res.audio_pcm, cur_db, &mut stitched);
                    }
                    if !stitched.is_empty() {
                        rec.last_signal_ts = tokio::time::Instant::now();
                        rec.write_audio_pcm(&stitched);
                    }
                    active = Some(rec);
                } else {
                    let carrier_present = rec.schedule.continuous_fm || cur_db >= hold_thresh_db;

                    if carrier_present {
                        rec.last_signal_ts = tokio::time::Instant::now();
                        rec.write_audio_pcm(&res.audio_pcm);
                        active = Some(rec);
                    } else if rec.last_signal_ts.elapsed() < Duration::from_millis(2000) {
                        // 2.0 s carrier hang time so brief fades & pauses between words never chop clips
                        rec.write_audio_pcm(&res.audio_pcm);
                        active = Some(rec);
                    } else {
                        // Seed probe noise floor with the latest quiet floor before closing
                        if let Some(p) = probes.get_mut(&rec.schedule.id) {
                            p.noise_floor_db = rec.noise_floor_db;
                        }
                        rec.finalize(&mgr);
                        *mgr.active_channel.write() = None;
                    }
                }
            }
            continue;
        }

        // Prune stale probes for removed/expired schedules
        probes.retain(|id, _| armed.iter().any(|s| &s.id == id));

        // No active recording yet — monitor armed schedules inside current RF passband!
        for sched in armed {
            let offset = sched.freq_hz as i64 - block.center_freq_hz as i64;
            if offset.abs() > half_span {
                continue;
            }
            if mgr.user_quota_remaining(&sched.username) < 5.0 {
                continue;
            }
            if sched.continuous_fm || sched.smart_autocut_beta {
                match ActiveRecSession::open(sched.clone(), -92.0) {
                    Ok(rec) => {
                        *mgr.active_channel.write() = Some(sched.channel_name.clone());
                        active = Some(rec);
                        break;
                    }
                    Err(e) => warn!("Failed to start continuous/smart-autocut MP3 recording: {}", e),
                }
            } else {
                // Dedicated per-channel DDC + adaptive SNR squelch probe
                let probe = probes
                    .entry(sched.id.clone())
                    .or_insert_with(|| AdaptiveChannelProbe::new(sched.mode));
                bb_buf.clear();
                probe.ddc.process_block(
                    &block.samples,
                    block.sample_rate,
                    offset as f64,
                    &mut bb_buf,
                );
                if !bb_buf.is_empty() {
                    let pwr: f32 = bb_buf.iter().map(|c| c.norm_sqr()).sum::<f32>()
                        / bb_buf.len() as f32;
                    let db = 10.0 * (pwr + 1e-12).log10();
                    let (triggered, floor_db) = probe.eval_power(
                        db,
                        sched.auto_squelch,
                        sched.snr_threshold_db,
                        sched.squelch_db,
                    );
                    if triggered {
                        match ActiveRecSession::open(sched.clone(), floor_db) {
                            Ok(rec) => {
                                *mgr.active_channel.write() = Some(sched.channel_name.clone());
                                active = Some(rec);
                                break;
                            }
                            Err(e) => warn!("Failed to start VOX MP3 recording: {}", e),
                        }
                    }
                }
            }
        }
    }

    if let Some(rec) = active.take() {
        rec.finalize(&mgr);
        *mgr.active_channel.write() = None;
    }
}

fn save_db(db: &RecordingsDb) {
    if let Ok(json) = serde_json::to_string_pretty(db) {
        let _ = fs::write(RECORDINGS_DB_FILE, json);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn encode_test_mp3(freq_hz: f32, dur_secs: f32) -> Vec<u8> {
        let mut enc = build_mp3_encoder().expect("LAME init");
        let n = (REC_SAMPLE_RATE as f32 * dur_secs) as usize;
        let pcm: Vec<i16> = (0..n)
            .map(|i| {
                let t = i as f32 / REC_SAMPLE_RATE as f32;
                ((TAU * freq_hz * t).sin() * 18000.0) as i16
            })
            .collect();
        let mut out = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(pcm.len()));
        enc.encode_to_vec(MonoPcm(&pcm), &mut out).expect("encode");
        out.reserve(8192);
        enc.flush_to_vec::<FlushNoGap>(&mut out).expect("flush");
        out
    }

    #[test]
    fn test_mp3_encode_stitch_and_slice() {
        let tmp_dir = std::env::temp_dir().join(format!("radioserver_mp3_test_{}", now_millis()));
        fs::create_dir_all(&tmp_dir).expect("mkdir");

        let mp3_a = encode_test_mp3(440.0, 1.0);
        let mp3_b = encode_test_mp3(880.0, 1.0);
        let frames_a = parse_mp3_frames(&mp3_a);
        let frames_b = parse_mp3_frames(&mp3_b);
        assert!(frames_a.len() >= 40, "expected >=40 MPEG frames in 1s clip, got {}", frames_a.len());
        assert!(frames_b.len() >= 40, "expected >=40 MPEG frames in 1s clip, got {}", frames_b.len());

        fs::write(tmp_dir.join("a.mp3"), &mp3_a).unwrap();
        fs::write(tmp_dir.join("b.mp3"), &mp3_b).unwrap();

        let clips = vec![
            RecordedClip {
                id: "a".into(),
                started_at: 1000,
                ended_at: 1001,
                duration_secs: 1.0,
                stitched_offset_secs: 0.0,
                file_rel: "a.mp3".into(),
                size_bytes: mp3_a.len() as u64,
            },
            RecordedClip {
                id: "b".into(),
                started_at: 1060,
                ended_at: 1061,
                duration_secs: 1.0,
                stitched_offset_secs: 1.0,
                file_rel: "b.mp3".into(),
                size_bytes: mp3_b.len() as u64,
            },
        ];

        // Full stitch combines both clips seamlessly
        let stitched = stitch_mp3_files_from_dir(&tmp_dir, &clips, None, None).expect("stitch");
        let stitched_frames = parse_mp3_frames(&stitched);
        assert_eq!(stitched_frames.len(), frames_a.len() + frames_b.len());
        assert_eq!(stitched[0], 0xFF);
        assert_eq!(stitched[1] & 0xE0, 0xE0);

        // Slice middle 0.5s .. 1.5s across the clip boundary!
        let sliced = stitch_mp3_files_from_dir(&tmp_dir, &clips, Some(0.5), Some(1.5)).expect("slice");
        let sliced_frames = parse_mp3_frames(&sliced);
        assert!(
            (38..=46).contains(&sliced_frames.len()),
            "expected ~42 frames for 1.0s slice, got {}",
            sliced_frames.len()
        );
        assert_eq!(sliced[0], 0xFF);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_adaptive_recorder_squelch_catches_weak_waterfall_signals_and_ignores_high_noise() {
        // Case 1: Quiet band at -92 dBFS -> sudden weak signal at -85 dBFS (+7 dB SNR, well below old -68 dBFS!)
        let mut p1 = AdaptiveChannelProbe::new(DemodMode::Fm);
        for _ in 0..10 {
            let (trig, _) = p1.eval_power(-92.0, true, 4.5, -88.0);
            assert!(!trig, "Steady -92 dBFS noise floor must not trigger");
        }
        let (trig_weak, floor1) = p1.eval_power(-85.0, true, 4.5, -88.0);
        assert!(trig_weak, "Weak +7 dB signal at -85 dBFS must trigger immediately!");
        assert!((floor1 - (-92.0)).abs() < 1.0);

        // Case 2: Noisy high-gain band at -60 dBFS -> must NOT false-trigger on static, triggers cleanly at -53 dBFS
        let mut p2 = AdaptiveChannelProbe::new(DemodMode::Fm);
        for _ in 0..10 {
            let (trig, _) = p2.eval_power(-60.0, true, 4.5, -88.0);
            assert!(!trig, "Elevated -60 dBFS static noise floor must not false-trigger");
        }
        let (trig_hi, _) = p2.eval_power(-53.0, true, 4.5, -88.0);
        assert!(trig_hi, "Signal +7 dB above elevated -60 dBFS floor must trigger!");
    }

    #[test]
    fn test_smart_autocut_beta_learns_fm_hiss_and_stitches_voice_segments() {
        let mut analyzer = SmartAutoCutAnalyzer::new(-90.0);
        let mut out: Vec<i16> = Vec::new();
        let mut rng: u32 = 0x1234_5678;
        let mut next_hiss = |n: usize| -> Vec<i16> {
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                // Deterministic xorshift32 white-noise FM static hiss
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                let norm = ((rng as i32) as f32) / (i32::MAX as f32);
                v.push((norm * 6500.0) as i16);
            }
            v
        };
        let make_voice = |freq_hz: f32, n: usize| -> Vec<i16> {
            (0..n)
                .map(|i| {
                    let t = i as f32 / REC_SAMPLE_RATE as f32;
                    let sig = 0.65 * (TAU * freq_hz * t).sin() + 0.35 * (TAU * (freq_hz * 1.45) * t).sin();
                    (sig * 14000.0) as i16
                })
                .collect()
        };

        // 1.5 s continuous FM static hiss -> learns channel noise, emits ZERO samples!
        let hiss1 = next_hiss(REC_SAMPLE_RATE as usize * 3 / 2);
        analyzer.process(&hiss1, -90.0, &mut out);
        assert!(
            out.is_empty(),
            "Steady channel static hiss must produce 0 stitched samples, got {}",
            out.len()
        );

        // 0.7 s voice transmission #1 (1 kHz formant + FM quieting + RF carrier)
        let voice1 = make_voice(950.0, REC_SAMPLE_RATE as usize * 7 / 10);
        analyzer.process(&voice1, -76.0, &mut out);
        let after_v1 = out.len();
        assert!(after_v1 > 0, "First voice transmission must be captured");

        // 3.0 s static hiss pause -> hangover closes cleanly, remaining hiss discarded
        let hiss2 = next_hiss(REC_SAMPLE_RATE as usize * 3);
        analyzer.process(&hiss2, -90.0, &mut out);
        let after_pause = out.len();

        // 0.7 s voice transmission #2 (780 Hz formant)
        let voice2 = make_voice(780.0, REC_SAMPLE_RATE as usize * 7 / 10);
        analyzer.process(&voice2, -78.0, &mut out);
        assert!(
            out.len() > after_pause + 10_560,
            "Second voice burst must be stitched after silence divider"
        );

        // Final 2.5 s static hiss -> closes smoothly; total stitched output much shorter than 8.4 s input
        let hiss3 = next_hiss(REC_SAMPLE_RATE as usize * 5 / 2);
        analyzer.process(&hiss3, -90.0, &mut out);
        let total_in_samples = hiss1.len() + voice1.len() + hiss2.len() + voice2.len() + hiss3.len();
        assert!(
            out.len() < total_in_samples * 65 / 100,
            "Smart Auto-Cut must discard dead static pauses (out={} vs in={})",
            out.len(),
            total_in_samples
        );
    }
}
