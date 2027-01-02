//! Async Pluggable External Decoder Bridge (OpenWebRX-compatible architecture).
//!
//! Automatically detects installed external binaries (both on Windows `.exe` and Linux/Raspberry Pi 4)
//! and streams baseband audio/IQ into them asynchronously via stdin/stdout/stderr:
//! - FreeDV (`freedv_rx`)
//! - RADE-L / RADE-U (`rade_rx`)
//! - M17 Codec2 audio (`m17-demod`)
//! - TETRA (`tetra-rx`)
//! - DMR / YSF / D-Star / P25 / NXDN (`dsd-fme`)
//! - DRM (`dream`)
//! - HD Radio / NRSC-5 (`nrsc5`)
//! - FT8 / WSPR (`jt9` / `wsprd`)
//! - ADS-B (`dump1090`)

use parking_lot::RwLock;
use rustfft::num_complex::Complex32;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static BATCH_JOB_SEQ: AtomicU64 = AtomicU64::new(1);
static DECODER_INSTALL_STATE: OnceLock<RwLock<HashMap<String, (bool, Option<String>)>>> = OnceLock::new();

fn install_state_map() -> &'static RwLock<HashMap<String, (bool, Option<String>)>> {
    DECODER_INSTALL_STATE.get_or_init(|| RwLock::new(HashMap::new()))
}
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::config::DemodMode;
use crate::dsp::digital::DigitalMessage;

#[derive(Debug, Clone, Serialize)]
pub struct DecoderStatus {
    pub tool: &'static str,
    pub modes: &'static str,
    pub available: bool,
    pub resolved_path: Option<String>,
    pub install_hint: &'static str,
    pub installing: bool,
    pub last_message: Option<String>,
}

const KNOWN_TOOLS: &[(&str, &str, &str)] = &[
    ("freedv_rx", "FreeDV (700D/700E/1600/2020)", "codec2 / freedv_rx"),
    ("rade_rx", "RADE-L / RADE-U (FreeDV Radio Autoencoder)", "drowe67/radae (RADE v1)"),
    ("m17-demod", "M17 Digital Voice (Codec2 audio)", "mobilinkd/m17-cxx-demod"),
    ("tetra-rx", "TETRA Trunked Radio Voice", "osmo-tetra / tetra-kit"),
    ("dsd-fme", "YSF / D-Star / P25 / NXDN", "lwvmobile/dsd-fme"),
    ("dream", "DRM (Digital Radio Mondiale)", "dream DRM CLI"),
    ("nrsc5", "HDR / HD Radio (NRSC-5 IBOC)", "theori-io/nrsc5"),
    ("jt9", "FT8 / FT4 / JS8 / DIG", "WSJT-X (jt9)"),
    ("wsprd", "WSPR Weak-Signal", "WSJT-X (wsprd)"),
    ("dump1090", "ADS-B 1090 MHz Aircraft", "dump1090-mutability / readsb"),
];

fn binary_aliases(name: &str) -> Vec<&str> {
    match name {
        "dump1090" => vec!["dump1090", "dump1090-mutability", "dump1090-fa", "readsb"],
        "freedv_rx" => vec!["freedv_rx", "freedv"],
        "m17-demod" => vec!["m17-demod", "m17-cxx-demod"],
        "tetra-rx" => vec!["tetra-rx", "tetra_rx"],
        "dsd-fme" => vec!["dsd-fme", "dsd"],
        "rade_rx" => vec!["rade_rx", "rade-rx"],
        other => vec![other],
    }
}

pub fn find_binary(name: &str) -> Option<PathBuf> {
    let mut candidates: Vec<String> = Vec::new();
    for alias in binary_aliases(name) {
        if cfg!(windows) {
            candidates.push(format!("{}.exe", alias));
        }
        candidates.push(alias.to_string());
    }

    // 1. Check local ./decoders/ directory first
    for cand in &candidates {
        let local = PathBuf::from("decoders").join(cand);
        if local.is_file() {
            return Some(local);
        }
    }

    // 2. Check standard Linux install locations explicitly (in case systemd PATH omits /usr/local/bin)
    #[cfg(not(windows))]
    for dir in ["/usr/local/bin", "/usr/bin", "/opt/mandarinsdr/bin"] {
        for cand in &candidates {
            let p = PathBuf::from(dir).join(cand);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    // 3. Check system PATH
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for cand in &candidates {
                let p = dir.join(cand);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub fn probe_all_decoders() -> Vec<DecoderStatus> {
    let st = install_state_map().read();
    KNOWN_TOOLS
        .iter()
        .map(|&(tool, modes, hint)| {
            let found = find_binary(tool);
            let (installing, last_message) = st
                .get(tool)
                .cloned()
                .unwrap_or((false, None));
            DecoderStatus {
                tool,
                modes,
                available: found.is_some(),
                resolved_path: found.map(|p| p.to_string_lossy().to_string()),
                install_hint: hint,
                installing,
                last_message,
            }
        })
        .collect()
}

pub fn is_known_decoder_tool(tool: &str) -> bool {
    tool == "all" || KNOWN_TOOLS.iter().any(|&(t, _, _)| t == tool)
}

/// Installs one external decoder (`freedv_rx`, `dsd-fme`, `dump1090`, etc.) or `"all"`
/// using `sudo -n /usr/bin/mandarinsdr-ctl install-decoders <tool>` on Linux / Raspberry Pi.
pub async fn install_external_decoder(tool: &str) -> Result<String, String> {
    if !is_known_decoder_tool(tool) {
        return Err(format!("Nieznany dekoder: {}", tool));
    }
    let targets: Vec<&'static str> = if tool == "all" {
        KNOWN_TOOLS
            .iter()
            .filter(|&&(t, _, _)| find_binary(t).is_none())
            .map(|&(t, _, _)| t)
            .collect()
    } else {
        if find_binary(tool).is_some() {
            return Ok(format!("Dekoder '{}' jest już zainstalowany i gotowy.", tool));
        }
        KNOWN_TOOLS
            .iter()
            .filter(|&&(t, _, _)| t == tool)
            .map(|&(t, _, _)| t)
            .collect()
    };

    if targets.is_empty() {
        return Ok("Wszystkie zewnętrzne dekodery są już zainstalowane i gotowe!".to_string());
    }

    if cfg!(windows) {
        let msg = format!(
            "Wbudowany silnik Rust DSP działa natywnie na Windows; opcjonalne narzędzia ({}) można umieścić w katalogu ./decoders/.",
            targets.join(", ")
        );
        let mut st = install_state_map().write();
        for &t in &targets {
            st.insert(t.to_string(), (false, Some(msg.clone())));
        }
        return Ok(msg);
    }

    {
        let mut st = install_state_map().write();
        for &t in &targets {
            st.insert(
                t.to_string(),
                (true, Some("Instalowanie dekodera w systemie (APT / budowanie)...".to_string())),
            );
        }
    }

    let mut cmd = Command::new("sudo");
    cmd.arg("-n")
        .arg("/usr/bin/mandarinsdr-ctl")
        .arg("install-decoders");
    if tool == "all" {
        cmd.arg("all");
    } else {
        for &t in &targets {
            cmd.arg(t);
        }
    }

    let res = cmd.output().await;
    let summary = match res {
        Ok(out) if out.status.success() => {
            let installed_now: Vec<&str> = targets
                .iter()
                .copied()
                .filter(|t| find_binary(t).is_some())
                .collect();
            if installed_now.len() == targets.len() {
                format!("Zainstalowano i gotowe: {}.", installed_now.join(", "))
            } else if !installed_now.is_empty() {
                format!(
                    "Gotowe: {} (pozostałe korzystają z wbudowanego silnika Rust DSP).",
                    installed_now.join(", ")
                )
            } else {
                let tail = String::from_utf8_lossy(&out.stdout);
                let last_line = tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                if last_line.is_empty() {
                    "Instalacja zakończona — sprawdź logi systemu (wbudowany silnik Rust DSP działa natywnie).".to_string()
                } else {
                    format!("Zakończono: {}", last_line)
                }
            }
        }
        Ok(out) => {
            let err_s = String::from_utf8_lossy(&out.stderr);
            let out_s = String::from_utf8_lossy(&out.stdout);
            let detail = err_s.trim().lines().last().or_else(|| out_s.trim().lines().last()).unwrap_or("błąd instalacji");
            format!("Instalacja nie powiodła się ({}): {}", out.status.code().unwrap_or(-1), detail)
        }
        Err(e) => format!(
            "Brak uprawnień sudo/mandarinsdr-ctl ({}) — uruchom ręcznie: sudo mandarinsdr-ctl install-decoders {}",
            e,
            tool
        ),
    };

    {
        let mut st = install_state_map().write();
        for &t in &targets {
            let ok = find_binary(t).is_some();
            st.insert(
                t.to_string(),
                (
                    false,
                    if ok {
                        None
                    } else {
                        Some(summary.clone())
                    },
                ),
            );
        }
    }

    Ok(summary)
}

struct WavBatchCapture {
    mode: DemodMode,
    bin_path: PathBuf,
    /// UTC slot period in seconds (120s for WSPR, 15s for JT9/FT8)
    period_secs: u64,
    /// Target capture duration inside each slot before triggering decode
    capture_samples_12k: usize,
    /// Exact WAV length expected by the decoder (zero-padded so jt9/wsprd NEVER hit EOF!)
    wav_exact_samples_12k: usize,
    active_slot_id: Option<u64>,
    decoded_this_slot: bool,
    slot_start_unix: u64,
    pcm_12k: Vec<i16>,
    decim_acc: i32,
    decim_cnt: usize,
    msg_tx: mpsc::Sender<DigitalMessage>,
}

impl WavBatchCapture {
    fn new(mode: DemodMode, bin_path: PathBuf, msg_tx: mpsc::Sender<DigitalMessage>) -> Self {
        let (period_secs, capture_samples_12k, wav_exact_samples_12k) = match mode {
            DemodMode::Wspr => (120, 114 * 12_000, 114 * 12_000),
            _ => (15, 14_400 * 12, 15 * 12_000), // Capture 14.4s, zero-pad to exact 15.0s (180,000 samples) for jt9!
        };
        Self {
            mode,
            bin_path,
            period_secs,
            capture_samples_12k,
            wav_exact_samples_12k,
            active_slot_id: None,
            decoded_this_slot: false,
            slot_start_unix: 0,
            pcm_12k: Vec::with_capacity(wav_exact_samples_12k.min(1_400_000)),
            decim_acc: 0,
            decim_cnt: 0,
            msg_tx,
        }
    }

    fn feed_48k(&mut self, pcm_48k: &[i16], tune_freq_hz: u64) {
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let slot_id = now_s / self.period_secs;
        let sec_in_slot = now_s % self.period_secs;

        // If we crossed into a new UTC slot, flush previous slot if not yet decoded and reset cleanly
        if let Some(prev_slot) = self.active_slot_id {
            if slot_id != prev_slot {
                if !self.decoded_this_slot {
                    let min_samples = (self.capture_samples_12k / 2).max(12_000 * 6);
                    if self.pcm_12k.len() >= min_samples {
                        self.flush_and_decode(tune_freq_hz);
                    }
                }
                self.pcm_12k.clear();
                self.active_slot_id = Some(slot_id);
                self.decoded_this_slot = false;
                self.slot_start_unix = slot_id * self.period_secs;
                self.decim_acc = 0;
                self.decim_cnt = 0;
            }
        } else {
            // Start capturing if we're in the first third of a UTC cycle; otherwise wait for next clean cycle boundary
            if sec_in_slot <= self.period_secs / 3 {
                self.active_slot_id = Some(slot_id);
                self.decoded_this_slot = false;
                self.slot_start_unix = slot_id * self.period_secs;
                self.pcm_12k.clear();
                self.decim_acc = 0;
                self.decim_cnt = 0;
            } else {
                return;
            }
        }

        if self.decoded_this_slot {
            return;
        }

        // 4:1 box-filter decimation 48 kHz -> 12 kHz mono PCM (exact rate required by wsprd & jt9)
        for &s in pcm_48k {
            self.decim_acc += s as i32;
            self.decim_cnt += 1;
            if self.decim_cnt == 4 {
                if self.pcm_12k.len() < self.capture_samples_12k {
                    self.pcm_12k.push((self.decim_acc / 4) as i16);
                }
                self.decim_acc = 0;
                self.decim_cnt = 0;
            }
        }

        // Trigger decode as soon as the capture window completes (once per UTC slot!)
        if self.pcm_12k.len() >= self.capture_samples_12k {
            self.flush_and_decode(tune_freq_hz);
            self.decoded_this_slot = true;
        }
    }

    fn flush_and_decode(&mut self, tune_freq_hz: u64) {
        if self.pcm_12k.is_empty() {
            return;
        }
        let mut samples = std::mem::take(&mut self.pcm_12k);
        // Zero-pad (or clamp) to exact frame length so jt9 (180,000) & wsprd (1,368,000) NEVER hit EOF!
        samples.resize(self.wav_exact_samples_12k, 0);
        let bin_path = self.bin_path.clone();
        let mode = self.mode;
        let slot_unix = self.slot_start_unix;
        let msg_tx = self.msg_tx.clone();

        tokio::spawn(async move {
            // Isolate every batch job in its own unique subdirectory so multiple concurrent
            // WebSDR clients/tabs in DIG or WSPR mode NEVER overwrite or delete each other's WAV!
            let job_seq = BATCH_JOB_SEQ.fetch_add(1, Ordering::Relaxed);
            let work_dir = std::env::temp_dir()
                .join(format!(
                    "mandarinsdr_{}_{}",
                    if mode == DemodMode::Wspr { "wspr" } else { "jt9" },
                    std::process::id()
                ))
                .join(format!("job_{}", job_seq));
            let fname = if mode == DemodMode::Wspr {
                format_yymmdd_hhmm_wav(slot_unix)
            } else {
                format_yymmdd_hhmmss_wav(slot_unix)
            };
            let wav_path = work_dir.join(&fname);
            let wav_path_w = wav_path.clone();
            let work_dir_w = work_dir.clone();
            let write_res = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                std::fs::create_dir_all(&work_dir_w)?;
                let wav_bytes = encode_wav_12k_mono_i16(&samples);
                std::fs::write(&wav_path_w, &wav_bytes)
            })
            .await;
            if !matches!(write_res, Ok(Ok(()))) {
                warn!("Failed to write temporary WAV for {}", bin_path.display());
                let work_dir_clean = work_dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = std::fs::remove_dir_all(&work_dir_clean);
                })
                .await;
                return;
            }

            let mut cmd = Command::new(&bin_path);
            cmd.current_dir(&work_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if mode == DemodMode::Wspr {
                let dial_mhz = format!("{:.6}", (tune_freq_hz as f64) / 1_000_000.0);
                cmd.arg("-w")
                    .arg("-f")
                    .arg(dial_mhz)
                    .arg("-a")
                    .arg(&work_dir)
                    .arg(&wav_path);
            } else {
                cmd.arg("--ft8")
                    .arg("-p")
                    .arg("15")
                    .arg("-d")
                    .arg("2")
                    .arg("-a")
                    .arg(&work_dir)
                    .arg(&wav_path);
            }

            let out_res = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                cmd.output(),
            )
            .await;

            let work_dir_del = work_dir.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = std::fs::remove_dir_all(&work_dir_del);
            })
            .await;

            match out_res {
                Ok(Ok(output)) => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let mut decoded_any = false;
                    for line in stdout.lines() {
                        let trimmed = line.trim();
                        if trimmed.is_empty()
                            || trimmed.starts_with('<')
                            || trimmed.contains("EOF on input file")
                        {
                            continue;
                        }
                        if mode == DemodMode::Wspr {
                            if let Some(msg) = parse_wsprd_output_line(trimmed) {
                                decoded_any = true;
                                let _ = msg_tx.try_send(msg);
                            }
                        } else {
                            decoded_any = true;
                            let _ = msg_tx.try_send(DigitalMessage::decode(
                                mode.spec().label,
                                trimmed,
                            ));
                        }
                    }
                    if !decoded_any && !output.status.success() {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let err_line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                        if !err_line.is_empty() {
                            let _ = msg_tx.try_send(DigitalMessage::status(
                                mode.spec().label,
                                format!("Dekoder {}: {}", bin_path.display(), err_line.trim()),
                            ));
                        }
                    }
                }
                Ok(Err(e)) => {
                    warn!("Batch decoder {} failed: {}", bin_path.display(), e);
                }
                Err(_) => {
                    debug!("Batch decoder {} timed out", bin_path.display());
                }
            }
        });
    }
}

/// Formats Unix seconds as `YYMMDD_HHMM.wav` (exact UTC filename expected by `wsprd`).
pub fn format_yymmdd_hhmm_wav(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:02}{:02}{:02}_{:02}{:02}.wav",
        (y.rem_euclid(100)) as u32,
        m,
        d,
        hh,
        mm
    )
}

/// Formats Unix seconds as `YYMMDD_HHMMSS.wav` (exact 15s UTC filename expected by `jt9`).
pub fn format_yymmdd_hhmmss_wav(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:02}{:02}{:02}_{:02}{:02}{:02}.wav",
        (y.rem_euclid(100)) as u32,
        m,
        d,
        hh,
        mm,
        ss
    )
}

/// Howard Hinnant days-since-1970-01-01 to civil `(year, month, day)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

/// Encodes 12,000 Hz 16-bit mono signed PCM samples into a valid RIFF/WAVE `.wav` buffer.
pub fn encode_wav_12k_mono_i16(samples: &[i16]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let sample_rate = 12_000u32;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Parses a `wsprd` stdout decode line:
/// `HHMM SNR DT FREQ_MHZ DRIFT CALLSIGN GRID POWER_DBM`
pub fn parse_wsprd_output_line(line: &str) -> Option<DigitalMessage> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 8 {
        return None;
    }
    let utc = parts[0];
    let snr: f32 = parts[1].parse().ok()?;
    let dt = parts[2];
    let freq_mhz = parts[3];
    let drift = parts[4];
    let call = parts[5].trim_matches(|c| c == '<' || c == '>');
    let grid = parts[6];
    let pwr_dbm = parts[7];
    let text = format!(
        "{} UTC | {} ({}) | {} MHz | SNR {:+.0} dB | DT {}s | Drift {} | {} dBm",
        utc, call, grid, freq_mhz, snr, dt, drift, pwr_dbm
    );
    Some(DigitalMessage::with_meta(
        "WSPR",
        Some(call.to_string()),
        Some(grid.to_string()),
        text,
        Some(snr),
    ))
}

pub struct ExternalDecoderBridge {
    in_tx: Option<mpsc::Sender<Vec<u8>>>,
    out_audio_rx: Option<mpsc::Receiver<Vec<i16>>>,
    out_msg_rx: Option<mpsc::Receiver<DigitalMessage>>,
    wav_batch: Option<WavBatchCapture>,
    active_tool: Option<String>,
    expects_iq: bool,
}

impl ExternalDecoderBridge {
    pub fn new() -> Self {
        Self {
            in_tx: None,
            out_audio_rx: None,
            out_msg_rx: None,
            wav_batch: None,
            active_tool: None,
            expects_iq: false,
        }
    }

    pub fn stop(&mut self) {
        self.in_tx = None;
        self.out_audio_rx = None;
        self.out_msg_rx = None;
        self.wav_batch = None;
        self.active_tool = None;
    }

    pub fn try_start(&mut self, mode: DemodMode, tool: &str) -> bool {
        self.stop();
        let Some(bin_path) = find_binary(tool) else {
            return false;
        };

        // File-based UTC batch decoders (`wsprd`, `jt9`) require `.wav` files at 12 kHz mono — NEVER pass `-` on stdin!
        if matches!(mode, DemodMode::Wspr | DemodMode::Dig) || tool == "wsprd" || tool == "jt9" {
            let (msg_tx, msg_rx) = mpsc::channel::<DigitalMessage>(64);
            let cycle_txt = if mode == DemodMode::Wspr {
                "cykle UTC 2 min (12 kHz WAV → wsprd)"
            } else {
                "cykle UTC 15 s (12 kHz WAV → jt9)"
            };
            let _ = msg_tx.try_send(DigitalMessage::status(
                mode.spec().label,
                format!("Dekoder '{}' gotowy — buforowanie audio ({}).", tool, cycle_txt),
            ));
            self.wav_batch = Some(WavBatchCapture::new(mode, bin_path, msg_tx));
            self.out_msg_rx = Some(msg_rx);
            self.active_tool = Some(tool.to_string());
            self.expects_iq = false;
            return true;
        }

        let (args, expects_iq, outputs_pcm): (Vec<&str>, bool, bool) = match mode {
            DemodMode::FreeDv => (vec!["700D", "-", "-"], false, true),
            DemodMode::RadeL | DemodMode::RadeU => (vec!["-", "-"], false, true),
            DemodMode::M17 => (vec!["-l"], false, true),
            DemodMode::Dmr
            | DemodMode::Ysf
            | DemodMode::DStar
            | DemodMode::P25
            | DemodMode::Nxdn => (vec!["-i", "-", "-o", "-", "-fs"], false, true),
            DemodMode::Tetra => (vec!["-r", "-"], true, false),
            DemodMode::Drm => (vec!["-c", "6", "--sigsrate", "48000"], true, true),
            DemodMode::Dab => (vec!["-F", "-"], true, false),
            DemodMode::Hdr => (vec!["-r", "-"], true, false),
            _ => (vec!["-"], false, false),
        };

        let mut cmd = Command::new(&bin_path);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let Ok(mut child) = cmd.spawn() else {
            warn!("Failed to spawn external decoder {}", bin_path.display());
            return false;
        };

        let Some(mut stdin) = child.stdin.take() else {
            return false;
        };
        let Some(mut stdout) = child.stdout.take() else {
            return false;
        };
        let Some(stderr) = child.stderr.take() else {
            return false;
        };

        let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(32);
        let (audio_tx, audio_rx) = mpsc::channel::<Vec<i16>>(32);
        let (msg_tx, msg_rx) = mpsc::channel::<DigitalMessage>(64);
        let label = mode.spec().label.to_string();

        // Writer task
        tokio::spawn(async move {
            while let Some(bytes) = in_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            let _ = child.kill().await;
        });

        // Stdout task (PCM audio or text lines)
        let label_out = label.clone();
        let msg_tx_out = msg_tx.clone();
        tokio::spawn(async move {
            if outputs_pcm {
                let mut buf = vec![0u8; 3840]; // 1920 i16 samples = 40ms @ 48kHz
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let samples_len = n / 2;
                            let mut pcm = Vec::with_capacity(samples_len);
                            for c in buf[..samples_len * 2].chunks_exact(2) {
                                pcm.push(i16::from_le_bytes([c[0], c[1]]));
                            }
                            if audio_tx.try_send(pcm).is_err() {
                                debug!("Dropped external PCM frame (consumer slow)");
                            }
                        }
                    }
                }
            } else {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let _ = msg_tx_out.try_send(DigitalMessage::decode(&label_out, trimmed));
                    }
                }
            }
        });

        // Stderr metadata/status reader task
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let _ = msg_tx.try_send(DigitalMessage::decode(&label, trimmed));
                }
            }
        });

        self.in_tx = Some(in_tx);
        self.out_audio_rx = Some(audio_rx);
        self.out_msg_rx = Some(msg_rx);
        self.active_tool = Some(tool.to_string());
        self.expects_iq = expects_iq;
        true
    }

    pub fn feed_and_poll(
        &mut self,
        pcm_in: &[i16],
        iq_in: &[Complex32],
        tune_freq_hz: u64,
        msgs_out: &mut Vec<DigitalMessage>,
    ) -> Option<Vec<i16>> {
        if let Some(batch) = &mut self.wav_batch {
            batch.feed_48k(pcm_in, tune_freq_hz);
        }
        if let Some(tx) = &self.in_tx {
            if self.expects_iq {
                let mut bytes = Vec::with_capacity(iq_in.len() * 8);
                for c in iq_in {
                    bytes.extend_from_slice(&c.re.to_le_bytes());
                    bytes.extend_from_slice(&c.im.to_le_bytes());
                }
                let _ = tx.try_send(bytes);
            } else {
                let mut bytes = Vec::with_capacity(pcm_in.len() * 2);
                for &s in pcm_in {
                    bytes.extend_from_slice(&s.to_le_bytes());
                }
                let _ = tx.try_send(bytes);
            }
        }

        if let Some(rx) = &mut self.out_msg_rx {
            while let Ok(m) = rx.try_recv() {
                msgs_out.push(m);
            }
        }

        if let Some(rx) = &mut self.out_audio_rx {
            let mut merged = Vec::new();
            while let Ok(chunk) = rx.try_recv() {
                merged.extend_from_slice(&chunk);
            }
            if !merged.is_empty() {
                return Some(merged);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wspr_wav_encoder_filename_and_spot_parser() {
        let wav = encode_wav_12k_mono_i16(&[0, 1000, -1000, 32767]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 12_000);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(wav.len(), 44 + 8);

        // 2026-12-22 18:14:15 UTC -> 261222_1814.wav (wsprd) / 261222_181415.wav (jt9)
        let fname = format_yymmdd_hhmm_wav(1_797_963_255);
        assert!(fname.ends_with(".wav"));
        assert_eq!(fname.len(), 15);
        let fname_jt9 = format_yymmdd_hhmmss_wav(1_797_963_255);
        assert!(fname_jt9.ends_with(".wav"));
        assert_eq!(fname_jt9.len(), 17);

        let spot = parse_wsprd_output_line("1814 -21  0.3 14.097045  0 SP9ABC JO90 23")
            .expect("should parse valid wsprd spot");
        assert_eq!(spot.protocol, "WSPR");
        assert_eq!(spot.source.as_deref(), Some("SP9ABC"));
        assert_eq!(spot.target.as_deref(), Some("JO90"));
        assert_eq!(spot.snr_db, Some(-21.0));
        assert!(spot.text.contains("14.097045 MHz"));
        assert!(spot.text.contains("23 dBm"));
    }
}
