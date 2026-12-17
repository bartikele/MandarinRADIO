//! Background Scheduled Multi-Channel Audio Recorder & Replay Engine.
//!
//! Features:
//! - Controlled globally by Admin (`recording_enabled` in AppConfig).
//! - Each user can arm up to **3 channels simultaneously**, scheduling up to **24 h** ahead / duration.
//! - **Non-WFM channels** (NFM, AM, DMR, SSB, Airband, etc.): VOX/carrier-squelch triggered recording;
//!   **first channel to start transmitting locks the recorder until transmission ends** (never preempted
//!   by the other armed channels!).
//! - **FM Broadcast (`WFM`)**: continuous time-shift recording across the scheduled window so users
//!   can scrub and rewind freely.
//! - **Per-user quota: 30 hours** of stored audio (`MAX_USER_RECORDING_SECS = 30 * 3600`); automatic
//!   **7-day retention cleanup** deletes expired segments automatically.
//! - Supports full playback + **arbitrary start..end fragment slicing & WAV download**!

use anyhow::{bail, Result};
use parking_lot::RwLock;
use rustfft::num_complex::Complex32;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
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
const REC_SAMPLE_RATE: u32 = 8_000; // Clean 8 kHz mono 16-bit PCM WAV (~16 KB/s -> ~57 MB/hour)
const DEMOD_OUT_RATE: usize = 48_000;
const DECIM_FACTOR: usize = DEMOD_OUT_RATE / (REC_SAMPLE_RATE as usize); // 6x decimation

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingSchedule {
    pub id: String,
    pub username: String,
    pub channel_name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    /// Continuous recording for FM radio (`WFM`), VOX/carrier-squelch for all other modes
    pub continuous_fm: bool,
    #[serde(default = "default_squelch")]
    pub squelch_db: f32,
    pub start_ts: u64, // Unix epoch seconds
    pub end_ts: u64,   // Unix epoch seconds (max start + 24h, max now + 24h)
    pub created_at: u64,
}

fn default_squelch() -> f32 {
    -68.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingSegment {
    pub id: String,
    pub username: String,
    pub schedule_id: String,
    pub channel_name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    pub continuous_fm: bool,
    pub started_at: u64,
    pub ended_at: u64,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub file_rel: String,
    pub size_bytes: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecordingsDb {
    schedules: Vec<RecordingSchedule>,
    segments: Vec<RecordingSegment>,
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
    pub segments: Vec<RecordingSegment>,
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

    pub fn user_overview(&self, username: &str, enabled: bool) -> UserRecordingOverview {
        self.purge_expired();
        let db = self.db.read();
        let schedules: Vec<RecordingSchedule> = db
            .schedules
            .iter()
            .filter(|s| s.username.eq_ignore_ascii_case(username))
            .cloned()
            .collect();
        let mut segments: Vec<RecordingSegment> = db
            .segments
            .iter()
            .filter(|s| s.username.eq_ignore_ascii_case(username))
            .cloned()
            .collect();
        segments.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        let used: f64 = segments.iter().map(|s| s.duration_secs).sum();
        UserRecordingOverview {
            enabled,
            max_channels: MAX_SCHEDULES_PER_USER,
            max_hours_ahead: 24,
            quota_limit_secs: MAX_USER_QUOTA_SECS,
            quota_used_secs: (used * 10.0).round() / 10.0,
            retention_days: 7,
            active_recording_channel: self.active_channel.read().clone(),
            schedules,
            segments,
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
    ) -> Result<RecordingSchedule> {
        let now = now_secs();
        let clean_name = channel_name.trim().to_string();
        if clean_name.is_empty() {
            bail!("Podaj nazwę kanału do nagrywania.");
        }
        if freq_hz < 100_000 || freq_hz > 2_200_000_000 {
            bail!("Częstotliwość poza zakresem RTL-SDR.");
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
        // Drop expired finished schedules for this user first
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
            .segments
            .iter()
            .filter(|s| s.username.eq_ignore_ascii_case(username))
            .map(|s| s.duration_secs)
            .sum();
        if used_secs >= MAX_USER_QUOTA_SECS as f64 {
            bail!("Przekroczono limit 30 godzin nagrań. Usuń stare nagrania w zakładce Replay lub poczekaj na automatyczne czyszczenie (7 dni).");
        }

        let sched = RecordingSchedule {
            id: format!("sch_{}", now_millis()),
            username: username.to_string(),
            channel_name: clean_name,
            freq_hz,
            mode,
            continuous_fm: matches!(mode, DemodMode::Wfm),
            squelch_db: squelch_db.unwrap_or(-68.0).clamp(-115.0, -10.0),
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

    pub fn delete_segment(&self, username: &str, id: &str, is_admin: bool) -> Result<()> {
        let mut db = self.db.write();
        let mut removed_file: Option<String> = None;
        db.segments.retain(|s| {
            if s.id == id && (is_admin || s.username.eq_ignore_ascii_case(username)) {
                removed_file = Some(s.file_rel.clone());
                false
            } else {
                true
            }
        });
        let Some(rel) = removed_file else {
            bail!("Nie znaleziono nagrania.");
        };
        let _ = fs::remove_file(Path::new(RECORDINGS_DIR).join(rel));
        save_db(&db);
        Ok(())
    }

    pub fn get_segment_for_user(
        &self,
        username: &str,
        id: &str,
        is_admin: bool,
    ) -> Option<(RecordingSegment, PathBuf)> {
        let db = self.db.read();
        let seg = db
            .segments
            .iter()
            .find(|s| s.id == id && (is_admin || s.username.eq_ignore_ascii_case(username)))?
            .clone();
        let path = Path::new(RECORDINGS_DIR).join(&seg.file_rel);
        if path.is_file() {
            Some((seg, path))
        } else {
            None
        }
    }

    pub fn rename_user(&self, old_username: &str, new_username: &str) {
        let mut db = self.db.write();
        for s in &mut db.schedules {
            if s.username.eq_ignore_ascii_case(old_username) {
                s.username = new_username.to_string();
            }
        }
        for seg in &mut db.segments {
            if seg.username.eq_ignore_ascii_case(old_username) {
                seg.username = new_username.to_string();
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
        let mut to_remove = Vec::new();
        db.segments.retain(|seg| {
            if seg.ended_at < cutoff {
                to_remove.push(seg.file_rel.clone());
                changed = true;
                false
            } else {
                true
            }
        });
        for rel in to_remove {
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
            db.segments.clear();
        }
        *self.active_channel.write() = None;
        let _ = fs::remove_file(RECORDINGS_DB_FILE);
        let _ = fs::remove_dir_all(RECORDINGS_DIR);
        let _ = fs::create_dir_all(RECORDINGS_DIR);
    }

    fn user_quota_remaining(&self, username: &str) -> f64 {
        let db = self.db.read();
        let used: f64 = db
            .segments
            .iter()
            .filter(|s| s.username.eq_ignore_ascii_case(username))
            .map(|s| s.duration_secs)
            .sum();
        (MAX_USER_QUOTA_SECS as f64 - used).max(0.0)
    }

    fn register_segment(&self, seg: RecordingSegment) {
        let mut db = self.db.write();
        db.segments.push(seg);
        save_db(&db);
    }
}

/// Slices a 16-bit mono WAV file between `start_s` and `end_s` and returns a valid WAV buffer!
pub fn slice_wav_fragment(path: &Path, start_s: Option<f64>, end_s: Option<f64>) -> Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; 44];
    f.read_exact(&mut hdr)?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        bail!("Nieprawidłowy plik WAV.");
    }
    let sample_rate = u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]).max(8000);
    let data_bytes = f.metadata()?.len().saturating_sub(44);
    let total_samples = (data_bytes / 2) as usize;
    let s0 = start_s
        .map(|s| (s.max(0.0) * sample_rate as f64) as usize)
        .unwrap_or(0)
        .min(total_samples);
    let s1 = end_s
        .map(|e| (e.max(0.0) * sample_rate as f64) as usize)
        .unwrap_or(total_samples)
        .clamp(s0, total_samples);
    let count = s1.saturating_sub(s0);
    let byte_len = count * 2;
    f.seek(SeekFrom::Start(44 + (s0 as u64) * 2))?;
    let mut pcm = vec![0u8; byte_len];
    f.read_exact(&mut pcm)?;
    let mut out = Vec::with_capacity(44 + byte_len);
    out.extend_from_slice(&build_wav_header(sample_rate, byte_len as u32));
    out.extend_from_slice(&pcm);
    Ok(out)
}

fn build_wav_header(sample_rate: u32, data_bytes: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * 2;
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM format
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // Mono
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes()); // Block align
    h[34..36].copy_from_slice(&16u16.to_le_bytes()); // Bits per sample
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

struct ActiveRecSession {
    schedule: RecordingSchedule,
    seg_id: String,
    file_rel: String,
    file: File,
    started_at: u64,
    samples_written: u64,
    last_signal_ts: tokio::time::Instant,
    ddc: DigitalDownConverter,
    demod: Demodulator,
    decim_acc: f32,
    decim_cnt: usize,
}

impl ActiveRecSession {
    fn open(sched: RecordingSchedule) -> Result<Self> {
        let now = now_secs();
        let seg_id = format!("rec_{}", now_millis());
        let file_rel = format!("{}.wav", seg_id);
        let _ = fs::create_dir_all(RECORDINGS_DIR);
        let full = Path::new(RECORDINGS_DIR).join(&file_rel);
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&full)?;
        file.write_all(&build_wav_header(REC_SAMPLE_RATE, 0))?;

        let (lo, hi) = match sched.mode {
            DemodMode::Wfm => (-110_000.0, 110_000.0),
            DemodMode::Am | DemodMode::Sam => (-5_000.0, 5_000.0),
            DemodMode::Usb => (200.0, 2_800.0),
            DemodMode::Lsb => (-2_800.0, -200.0),
            DemodMode::Cw => (-400.0, 400.0),
            _ => (-6_250.0, 6_250.0),
        };
        let ddc_rate = Demodulator::required_ddc_rate(sched.mode);
        Ok(Self {
            schedule: sched,
            seg_id,
            file_rel,
            file,
            started_at: now,
            samples_written: 0,
            last_signal_ts: tokio::time::Instant::now(),
            ddc: DigitalDownConverter::new(ddc_rate, lo, hi),
            demod: Demodulator::new(),
            decim_acc: 0.0,
            decim_cnt: 0,
        })
    }

    fn write_audio(&mut self, audio_48k: &[f32]) {
        let mut out_bytes = Vec::with_capacity((audio_48k.len() / DECIM_FACTOR + 1) * 2);
        for &s in audio_48k {
            self.decim_acc += s;
            self.decim_cnt += 1;
            if self.decim_cnt >= DECIM_FACTOR {
                let avg = (self.decim_acc / DECIM_FACTOR as f32).clamp(-1.0, 1.0);
                let pcm = (avg * 32767.0) as i16;
                out_bytes.extend_from_slice(&pcm.to_le_bytes());
                self.samples_written += 1;
                self.decim_acc = 0.0;
                self.decim_cnt = 0;
            }
        }
        if !out_bytes.is_empty() {
            let _ = self.file.write_all(&out_bytes);
        }
    }

    fn finalize(mut self, mgr: &RecorderManager) {
        let data_bytes = (self.samples_written * 2) as u32;
        let duration_secs = self.samples_written as f64 / REC_SAMPLE_RATE as f64;
        if duration_secs < 0.8 {
            // Discard ultra-short squelch blips (< 0.8 s)
            drop(self.file);
            let _ = fs::remove_file(Path::new(RECORDINGS_DIR).join(&self.file_rel));
            return;
        }
        if self.file.seek(SeekFrom::Start(0)).is_ok() {
            let _ = self.file.write_all(&build_wav_header(REC_SAMPLE_RATE, data_bytes));
            let _ = self.file.flush();
        }
        let seg = RecordingSegment {
            id: self.seg_id,
            username: self.schedule.username,
            schedule_id: self.schedule.id,
            channel_name: self.schedule.channel_name,
            freq_hz: self.schedule.freq_hz,
            mode: self.schedule.mode,
            continuous_fm: self.schedule.continuous_fm,
            started_at: self.started_at,
            ended_at: now_secs(),
            duration_secs: (duration_secs * 10.0).round() / 10.0,
            sample_rate: REC_SAMPLE_RATE,
            file_rel: self.file_rel,
            size_bytes: 44 + data_bytes as u64,
        };
        info!(
            "Saved recording {} ({} {:.1}s) for {}",
            seg.id, seg.channel_name, seg.duration_secs, seg.username
        );
        mgr.register_segment(seg);
    }
}

/// Background multi-channel scheduled recorder task.
/// Monitors armed schedules in the live IQ stream:
/// - First channel to break squelch locks recording until transmission finishes (never interrupted by channels 2/3!).
/// - WFM schedules record continuously across their window (split neatly into 1-hour replay blocks!).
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
    let mut probe_ddc = DigitalDownConverter::new(DEMOD_OUT_RATE as u32, -6_250.0, 6_250.0);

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
                // Close idle active recording if no IQ arrives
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
        if let Some(mut rec) = active.take() {
            let still_armed = armed.iter().any(|s| s.id == rec.schedule.id);
            let offset = rec.schedule.freq_hz as i64 - block.center_freq_hz as i64;
            let quota_ok = mgr.user_quota_remaining(&rec.schedule.username)
                > (rec.samples_written as f64 / REC_SAMPLE_RATE as f64 + 1.0);
            let hour_rollover = rec.schedule.continuous_fm
                && (rec.samples_written >= (REC_SAMPLE_RATE as u64) * 3600);

            if !still_armed || offset.abs() > half_span || !quota_ok || hour_rollover {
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
                let mut params = ChannelParams::default();
                params.mode = rec.schedule.mode;
                params.squelch_db = if rec.schedule.continuous_fm {
                    -120.0
                } else {
                    rec.schedule.squelch_db
                };
                params.volume = 1.0;
                let res = rec.demod.demodulate(&bb_buf, &params);

                if rec.schedule.continuous_fm || res.squelch_open {
                    rec.last_signal_ts = tokio::time::Instant::now();
                    rec.write_audio(&res.audio_f32);
                    active = Some(rec);
                } else if rec.last_signal_ts.elapsed() < Duration::from_millis(1600) {
                    // Brief carrier hang time so brief fades don't split a single conversation
                    rec.write_audio(&res.audio_f32);
                    active = Some(rec);
                } else {
                    rec.finalize(&mgr);
                    *mgr.active_channel.write() = None;
                }
            }
            continue;
        }

        // No active recording yet — monitor armed schedules inside current RF passband!
        for sched in armed {
            let offset = sched.freq_hz as i64 - block.center_freq_hz as i64;
            if offset.abs() > half_span {
                continue;
            }
            if mgr.user_quota_remaining(&sched.username) < 5.0 {
                continue;
            }
            if sched.continuous_fm {
                match ActiveRecSession::open(sched.clone()) {
                    Ok(rec) => {
                        *mgr.active_channel.write() = Some(sched.channel_name.clone());
                        active = Some(rec);
                        break;
                    }
                    Err(e) => warn!("Failed to start FM recording: {}", e),
                }
            } else {
                // Quick carrier power check via DDC
                bb_buf.clear();
                probe_ddc.process_block(
                    &block.samples,
                    block.sample_rate,
                    offset as f64,
                    &mut bb_buf,
                );
                if !bb_buf.is_empty() {
                    let pwr: f32 = bb_buf.iter().map(|c| c.norm_sqr()).sum::<f32>()
                        / bb_buf.len() as f32;
                    let db = 10.0 * (pwr + 1e-12).log10();
                    if db >= sched.squelch_db {
                        match ActiveRecSession::open(sched.clone()) {
                            Ok(rec) => {
                                *mgr.active_channel.write() = Some(sched.channel_name.clone());
                                active = Some(rec);
                                break;
                            }
                            Err(e) => warn!("Failed to start VOX recording: {}", e),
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
