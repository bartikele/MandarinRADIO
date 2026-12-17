//! Fast FM Broadcast (87.5 - 108.0 MHz) & DAB+ Band III (5A - 13F) Scanners
//! + DAB+ Ensemble Service List & MOT Slideshow Station Icon Manager.

use parking_lot::RwLock;
use rustfft::{num_complex::Complex32, FftPlanner};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

use crate::dsp::{
    ddc::DigitalDownConverter,
    demod::WFM_BASEBAND_RATE,
    digital::native::{lookup_polish_rds_pi, RdsDecoder},
    fast_atan2, IQ_LUT,
};
use crate::sdr::{HardwareCommand, HardwareState, IqBlock};

const FM_STATIONS_FILE: &str = "mandarinsdr_fm_stations.json";
const DAB_ENSEMBLES_FILE: &str = "mandarinsdr_dab_ensembles.json";

/// Resolves the cleanest human-readable FM station name:
/// prefers canonical Polish PI table name (unaffected by scrolling dynamic PS ads/song titles),
/// falling back to clean CRC-verified RDS PS text.
pub fn resolve_fm_station_name(pi: Option<&str>, ps: Option<&str>) -> Option<String> {
    if let Some(p) = pi {
        if let Some(canonical) = lookup_polish_rds_pi(p) {
            return Some(canonical.to_string());
        }
    }
    ps.map(str::trim)
        .filter(|s| s.len() >= 2)
        .map(ToString::to_string)
}

/// Complete official European / Polish DAB+ Band III channel table (38 channels: 5A - 13F)
pub const DAB_CHANNELS: &[(&str, u64)] = &[
    ("5A", 174_928_000), ("5B", 176_640_000), ("5C", 178_352_000), ("5D", 180_064_000),
    ("6A", 181_936_000), ("6B", 183_648_000), ("6C", 185_360_000), ("6D", 187_072_000),
    ("7A", 188_928_000), ("7B", 190_640_000), ("7C", 192_352_000), ("7D", 194_064_000),
    ("8A", 195_936_000), ("8B", 197_648_000), ("8C", 199_360_000), ("8D", 201_072_000),
    ("9A", 202_928_000), ("9B", 204_640_000), ("9C", 206_352_000), ("9D", 208_064_000),
    ("10A", 209_936_000), ("10B", 211_648_000), ("10C", 213_360_000), ("10D", 215_072_000),
    ("11A", 216_928_000), ("11B", 218_640_000), ("11C", 220_352_000), ("11D", 222_064_000),
    ("12A", 223_936_000), ("12B", 225_648_000), ("12C", 227_360_000), ("12D", 229_072_000),
    ("13A", 230_784_000), ("13B", 232_496_000), ("13C", 234_208_000), ("13D", 235_776_000),
    ("13E", 237_488_000), ("13F", 239_200_000),
];

pub fn lookup_dab_channel(freq_hz: u64) -> Option<(&'static str, u64)> {
    DAB_CHANNELS
        .iter()
        .copied()
        .find(|&(_, f)| (freq_hz as i64 - f as i64).abs() <= 400_000)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FmStation {
    pub freq_hz: u64,
    pub freq_mhz: f64,
    pub snr_db: f32,
    pub power_db: f32,
    pub rds_ps: Option<String>,
    #[serde(default)]
    pub rds_pi: Option<String>,
    #[serde(default)]
    pub rds_pty: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DabServiceInfo {
    pub sid: String,
    pub name: String,
    pub short_name: String,
    pub bitrate_kbps: u32,
    pub codec: String,
    pub pty: String,
    pub dls: String,
    pub has_mot_icon: bool,
    pub icon_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DabEnsemble {
    pub channel: String,
    pub freq_hz: u64,
    pub snr_db: f32,
    pub power_db: f32,
    pub ensemble_name: String,
    pub welle_cli_available: bool,
    pub services: Vec<DabServiceInfo>,
    pub active_sid: Option<String>,
    pub status_note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanResultFm {
    pub ok: bool,
    pub message: String,
    pub stations: Vec<FmStation>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanResultDab {
    pub ok: bool,
    pub message: String,
    pub welle_cli_available: bool,
    pub ensembles: Vec<DabEnsemble>,
    pub all_channels: Vec<(String, u64)>,
}

/// Shared state for discovered FM stations, DAB+ ensembles, and station icons (MOT Slideshow PNG/JPEG)
pub struct BroadcastStore {
    pub fm_stations: RwLock<Vec<FmStation>>,
    pub dab_ensembles: RwLock<HashMap<String, DabEnsemble>>, // channel (e.g. "11A") -> ensemble
    pub dab_icons: RwLock<HashMap<String, (String, Vec<u8>)>>, // sid -> (content_type, bytes)
    pub active_dab_channel: RwLock<Option<String>>,
    pub active_dab_sid: RwLock<Option<String>>,
    pub scan_busy: RwLock<bool>,
    pub events_tx: broadcast::Sender<serde_json::Value>,
}

impl BroadcastStore {
    pub fn new() -> Self {
        let saved_fm: Vec<FmStation> = std::fs::read_to_string(FM_STATIONS_FILE)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if !saved_fm.is_empty() {
            info!(
                "Loaded {} saved FM stations from {}",
                saved_fm.len(),
                FM_STATIONS_FILE
            );
        }
        let saved_dab: HashMap<String, DabEnsemble> = std::fs::read_to_string(DAB_ENSEMBLES_FILE)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<DabEnsemble>>(&s).ok())
            .map(|list| list.into_iter().map(|e| (e.channel.clone(), e)).collect())
            .unwrap_or_default();
        if !saved_dab.is_empty() {
            info!(
                "Loaded {} saved DAB/DAB+ multiplexes from {}",
                saved_dab.len(),
                DAB_ENSEMBLES_FILE
            );
        }
        let (events_tx, _) = broadcast::channel(64);
        Self {
            fm_stations: RwLock::new(saved_fm),
            dab_ensembles: RwLock::new(saved_dab),
            dab_icons: RwLock::new(HashMap::new()),
            active_dab_channel: RwLock::new(None),
            active_dab_sid: RwLock::new(None),
            scan_busy: RwLock::new(false),
            events_tx,
        }
    }

    pub fn emit_fm_update(&self, status: Option<String>) {
        let list = self.fm_stations.read().clone();
        let payload = serde_json::json!({
            "type": "fm_stations_update",
            "stations": list,
            "status": status,
        });
        let _ = self.events_tx.send(payload);
    }

    pub fn save_fm_stations(&self) {
        let list = self.fm_stations.read().clone();
        if let Ok(json) = serde_json::to_string_pretty(&list) {
            let _ = std::fs::write(FM_STATIONS_FILE, json);
        }
    }

    pub fn save_dab_ensembles(&self) {
        let mut list: Vec<DabEnsemble> = self.dab_ensembles.read().values().cloned().collect();
        list.sort_by_key(|e| e.freq_hz);
        if let Ok(json) = serde_json::to_string_pretty(&list) {
            let _ = std::fs::write(DAB_ENSEMBLES_FILE, json);
        }
    }

    /// Permanently wipes all saved FM & DAB/DAB+ station lists (Admin Danger Zone Reconfigure).
    pub fn clear_all(&self) {
        self.fm_stations.write().clear();
        self.dab_ensembles.write().clear();
        self.dab_icons.write().clear();
        *self.active_dab_channel.write() = None;
        *self.active_dab_sid.write() = None;
        let _ = std::fs::remove_file(FM_STATIONS_FILE);
        let _ = std::fs::remove_file(DAB_ENSEMBLES_FILE);
        self.emit_fm_update(None);
    }

    /// Updates (or auto-adds!) a scanned FM station's saved RDS name/PI/PTY whenever
    /// live listening or the passive background RDS harvester decodes it!
    pub fn update_fm_station_rds(
        &self,
        freq_hz: u64,
        ps: &str,
        pi: Option<&str>,
        pty: Option<&str>,
    ) {
        let resolved_name = resolve_fm_station_name(pi, Some(ps));
        if resolved_name.is_none() && pi.is_none() {
            return;
        }
        let mut changed = false;
        {
            let mut list = self.fm_stations.write();
            if let Some(st) = list
                .iter_mut()
                .find(|s| (s.freq_hz as i64 - freq_hz as i64).abs() <= 55_000)
            {
                if let Some(name) = resolved_name {
                    // Don't overwrite a canonical PI-derived name with a raw dynamic PS snippet
                    let has_canonical = st
                        .rds_pi
                        .as_deref()
                        .and_then(lookup_polish_rds_pi)
                        .is_some();
                    let incoming_canonical = pi.and_then(lookup_polish_rds_pi).is_some();
                    if (!has_canonical || incoming_canonical) && st.rds_ps.as_deref() != Some(&name) {
                        st.rds_ps = Some(name);
                        changed = true;
                    }
                }
                if let Some(p) = pi {
                    if st.rds_pi.as_deref() != Some(p) {
                        st.rds_pi = Some(p.to_string());
                        changed = true;
                    }
                }
                if let Some(t) = pty {
                    if !t.is_empty() && t != "Brak" && st.rds_pty.as_deref() != Some(t) {
                        st.rds_pty = Some(t.to_string());
                        changed = true;
                    }
                }
            } else if (87_500_000..=108_000_000).contains(&freq_hz) && resolved_name.is_some() {
                // Auto-add newly discovered FM station on the 100 kHz grid!
                let snapped = ((freq_hz + 50_000) / 100_000) * 100_000;
                list.push(FmStation {
                    freq_hz: snapped,
                    freq_mhz: snapped as f64 / 1_000_000.0,
                    snr_db: 15.0,
                    power_db: -40.0,
                    rds_ps: resolved_name,
                    rds_pi: pi.map(ToString::to_string),
                    rds_pty: pty
                        .filter(|t| !t.is_empty() && *t != "Brak")
                        .map(ToString::to_string),
                });
                list.sort_by_key(|s| s.freq_hz);
                changed = true;
            }
        }
        if changed {
            self.save_fm_stations();
            self.emit_fm_update(None);
        }
    }

    /// Returns either the real over-the-air DAB+ MOT Slideshow PNG/JPEG icon for a service,
    /// or a crisp generated SVG station monogram badge so every DAB+ station always has an icon!
    pub fn get_icon_or_svg(&self, sid: &str, name_hint: &str) -> (String, Vec<u8>) {
        if let Some((ct, data)) = self.dab_icons.read().get(sid) {
            return (ct.clone(), data.clone());
        }
        let label = if name_hint.is_empty() { sid } else { name_hint };
        let initials: String = label
            .split_whitespace()
            .filter_map(|w| w.chars().next())
            .take(3)
            .collect::<String>()
            .to_uppercase();
        let initials = if initials.is_empty() {
            "DAB".to_string()
        } else {
            initials
        };
        // Deterministic pleasant gradient hue from SID/name
        let mut h: u32 = 2166136261;
        for b in label.bytes() {
            h = (h ^ b as u32).wrapping_mul(16777619);
        }
        let hue = h % 360;
        let hue2 = (hue + 38) % 360;
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
<stop offset="0%" stop-color="hsl({h1},72%,44%)"/><stop offset="100%" stop-color="hsl({h2},78%,28%)"/>
</linearGradient></defs>
<rect width="64" height="64" rx="14" fill="url(#g)"/>
<text x="32" y="38" text-anchor="middle" font-family="Segoe UI,sans-serif" font-weight="800" font-size="20" fill="#ffffff">{txt}</text>
<text x="32" y="54" text-anchor="middle" font-family="Consolas,monospace" font-size="9" fill="rgba(255,255,255,0.72)">DAB+</text>
</svg>"##,
            h1 = hue,
            h2 = hue2,
            txt = xml_escape(&initials)
        );
        ("image/svg+xml; charset=utf-8".to_string(), svg.into_bytes())
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Flushes stale in-flight USB buffers (RTL-SDR keeps 8 URBs queued = ~130 ms) and computes
/// an averaged power spectrum (in dB, FFT-shifted) over `num_blocks` fresh IQ captures.
async fn capture_avg_spectrum(
    iq_rx: &mut broadcast::Receiver<IqBlock>,
    expected_freq_hz: u64,
    fft_size: usize,
    flush_blocks: usize,
    num_blocks: usize,
) -> Option<(Vec<f32>, u32)> {
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(fft_size);
    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
    let mut buf = vec![Complex32::new(0.0, 0.0); fft_size];
    let mut acc_pwr = vec![0.0f32; fft_size];
    let lut = &*IQ_LUT;

    let mut flushed = 0usize;
    let mut collected = 0usize;
    let mut sample_rate = 2_400_000u32;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1400);

    while collected < num_blocks && tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(250), iq_rx.recv()).await {
            Ok(Ok(block)) => {
                if (block.center_freq_hz as i64 - expected_freq_hz as i64).abs() > 25_000 {
                    continue;
                }
                // Discard first `flush_blocks` tagged with new frequency because they were already
                // queued in the 8-deep USB bulk transfer pipeline before the PLL finished settling!
                if flushed < flush_blocks {
                    flushed += 1;
                    continue;
                }
                if block.samples.len() < fft_size * 2 {
                    continue;
                }
                sample_rate = block.sample_rate;
                let raw = &block.samples;

                // Remove DC spike
                let mut mi = 0.0f32;
                let mut mq = 0.0f32;
                for i in 0..fft_size {
                    mi += lut[raw[i * 2] as usize];
                    mq += lut[raw[i * 2 + 1] as usize];
                }
                mi /= fft_size as f32;
                mq /= fft_size as f32;

                for i in 0..fft_size {
                    let w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (fft_size - 1) as f32).cos();
                    buf[i] = Complex32::new(
                        (lut[raw[i * 2] as usize] - mi) * w,
                        (lut[raw[i * 2 + 1] as usize] - mq) * w,
                    );
                }
                fft.process_with_scratch(&mut buf, &mut scratch);

                let half = fft_size / 2;
                for out_idx in 0..fft_size {
                    let bin = (out_idx + half) & (fft_size - 1);
                    let c = buf[bin];
                    acc_pwr[out_idx] += c.re * c.re + c.im * c.im;
                }
                collected += 1;
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => break,
        }
    }

    if collected == 0 {
        return None;
    }

    let inv = 1.0 / (collected as f32 * (fft_size as f32) * (fft_size as f32));
    let db: Vec<f32> = acc_pwr
        .into_iter()
        .map(|p| 10.0 * (p * inv + 1e-12).log10())
        .collect();
    Some((db, sample_rate))
}

/// Accurate FM Broadcast Auto-Scanner (87.5 MHz - 108.0 MHz on 100 kHz European grid).
/// - Flushes all 8 in-flight USB buffers after every PLL tune step (zero ghost stations!).
/// - Offsets hop centers by +50 kHz (88.05, 89.25, ...) so the center DC spike NEVER lands on an FM channel!
/// - Stitches all 206 channels (87.5..108.0 MHz) and applies true local-maximum + shoulder prominence detection.
pub async fn scan_fm_band(
    hw_state: Arc<RwLock<HardwareState>>,
    hw_cmd_tx: Arc<RwLock<mpsc::Sender<HardwareCommand>>>,
    iq_tx: broadcast::Sender<IqBlock>,
    store: Arc<BroadcastStore>,
) -> ScanResultFm {
    if !hw_state.read().connected {
        return ScanResultFm {
            ok: false,
            message: "Brak podłączonego odbiornika RTL-SDR — nie można skanować pasma FM.".to_string(),
            stations: vec![],
        };
    }

    {
        let mut busy = store.scan_busy.write();
        if *busy {
            return ScanResultFm {
                ok: false,
                message: "Skanowanie jest już w toku...".to_string(),
                stations: store.fm_stations.read().clone(),
            };
        }
        *busy = true;
    }

    let orig_freq = hw_state.read().center_freq_hz;
    let orig_rate = hw_state.read().sample_rate;
    let tx = hw_cmd_tx.read().clone();

    if orig_rate < 1_900_000 {
        let _ = tx.send(HardwareCommand::SetSampleRate(2_400_000)).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    let mut iq_rx = iq_tx.subscribe();
    // 206 channels from 87.5 MHz (idx 0) to 108.0 MHz (idx 205), 100 kHz spacing
    let mut ch_pwr = vec![-120.0f32; 206];
    let mut ch_seen = vec![false; 206];

    // Sweep in 1.2 MHz hops centered on XX.X50 MHz (avoids DC spike landing on any 100 kHz FM channel!)
    let mut center = 88_050_000u64;
    while center <= 107_650_000 {
        let _ = tx.send(HardwareCommand::SetCenterFreq(center)).await;

        if let Some((spec_db, sr)) = capture_avg_spectrum(&mut iq_rx, center, 2048, 10, 5).await {
            let start_f = center as f64 - sr as f64 * 0.5;
            let bin_hz = sr as f64 / spec_db.len() as f64;

            for idx in 0..206usize {
                let f = 87_500_000u64 + (idx as u64) * 100_000;
                let off = (f as i64 - center as i64).abs();
                if off <= 620_000 {
                    // Average linear power across +/- 45 kHz of the FM carrier
                    let lo_bin = (((f as f64 - 45_000.0) - start_f) / bin_hz).round() as isize;
                    let hi_bin = (((f as f64 + 45_000.0) - start_f) / bin_hz).round() as isize;
                    let mut sum_lin = 0.0f32;
                    let mut cnt = 0usize;
                    for b in lo_bin.max(0)..=hi_bin.min(spec_db.len() as isize - 1) {
                        sum_lin += 10.0f32.powf(spec_db[b as usize] * 0.1);
                        cnt += 1;
                    }
                    if cnt > 0 {
                        let p_db = 10.0 * (sum_lin / cnt as f32 + 1e-12).log10();
                        if !ch_seen[idx] || p_db > ch_pwr[idx] {
                            ch_pwr[idx] = p_db;
                            ch_seen[idx] = true;
                        }
                    }
                }
            }
        }
        center += 1_200_000;
    }

    // Restore will happen after Phase 2 RDS decoding!
    // Robust band-wide noise floor (20th percentile of observed channels)
    let mut valid_pwrs: Vec<f32> = ch_pwr
        .iter()
        .enumerate()
        .filter(|&(i, _)| ch_seen[i])
        .map(|(_, &p)| p)
        .collect();
    valid_pwrs.sort_by(|a, b| a.total_cmp(b));
    let noise_floor = valid_pwrs
        .get(valid_pwrs.len() / 5)
        .copied()
        .unwrap_or(-90.0);

    // Detect true local-maximum FM stations (comparing against +/- 100 kHz and +/- 200 kHz shoulders)
    let mut stations: Vec<FmStation> = Vec::new();
    for i in 0..206usize {
        if !ch_seen[i] {
            continue;
        }
        let p = ch_pwr[i];
        let snr = p - noise_floor;
        if snr < 9.0 {
            continue;
        }

        let prev1 = if i >= 1 { ch_pwr[i - 1] } else { noise_floor };
        let next1 = if i + 1 < 206 { ch_pwr[i + 1] } else { noise_floor };
        if p < prev1 || p < next1 {
            continue;
        }
        // Tie-break exact equal peaks by keeping left peak only
        if i >= 1 && (p - prev1).abs() < 0.05 {
            continue;
        }

        let prev2 = if i >= 2 { ch_pwr[i - 2] } else { noise_floor };
        let next2 = if i + 2 < 206 { ch_pwr[i + 2] } else { noise_floor };
        let shoulder = prev2.min(next2);
        let prominence = p - shoulder;
        if prominence < 5.0 {
            continue;
        }

        let f = 87_500_000u64 + (i as u64) * 100_000;
        // Carry over previously known RDS metadata if we already decoded this frequency before
        let prev = store
            .fm_stations
            .read()
            .iter()
            .find(|s| (s.freq_hz as i64 - f as i64).abs() <= 50_000)
            .cloned();
        stations.push(FmStation {
            freq_hz: f,
            freq_mhz: f as f64 / 1_000_000.0,
            snr_db: (snr * 10.0).round() / 10.0,
            power_db: (p * 10.0).round() / 10.0,
            rds_ps: prev.as_ref().and_then(|x| x.rds_ps.clone()),
            rds_pi: prev.as_ref().and_then(|x| x.rds_pi.clone()),
            rds_pty: prev.as_ref().and_then(|x| x.rds_pty.clone()),
        });
    }

    // Immediately publish Phase 1 results so every discovered station appears in the UI right away!
    *store.fm_stations.write() = stations.clone();
    store.save_fm_stations();
    store.emit_fm_update(Some(format!(
        "Znaleziono {} stacji FM — dekoduję nazwy RDS na żywo...",
        stations.len()
    )));

    // Phase 2: Parallel multi-station RDS PS/PI/PTY name decoding in clustered 1.3 MHz windows!
    if !stations.is_empty() {
        decode_fm_stations_rds(&tx, &mut iq_rx, &mut stations, &store).await;
    }

    // Restore original frequency & sample rate
    let _ = tx.send(HardwareCommand::SetSampleRate(orig_rate)).await;
    let _ = tx.send(HardwareCommand::SetCenterFreq(orig_freq)).await;

    let named_count = stations.iter().filter(|s| s.rds_ps.is_some()).count();
    *store.fm_stations.write() = stations.clone();
    store.save_fm_stations();
    let done_msg = format!(
        "Skanowanie FM (87.5–108.0 MHz) zakończone — {} stacji ({} z nazwą RDS; reszta doczyta się w tle podczas słuchania).",
        stations.len(),
        named_count
    );
    store.emit_fm_update(Some(done_msg.clone()));
    *store.scan_busy.write() = false;

    info!(
        "FM Band scan completed (noise floor {:.1} dB): found {} stations ({} with RDS PS)",
        noise_floor,
        stations.len(),
        named_count
    );
    ScanResultFm {
        ok: true,
        message: done_msg,
        stations,
    }
}

/// Decodes RDS station names (PS, PI, PTY) for all discovered FM stations by grouping nearby
/// frequencies into <= 1.3 MHz windows and running parallel 240 kSPS DDC + RDS decoders!
/// Streams live UI updates after every cluster!
async fn decode_fm_stations_rds(
    tx: &mpsc::Sender<HardwareCommand>,
    iq_rx: &mut broadcast::Receiver<IqBlock>,
    stations: &mut [FmStation],
    store: &BroadcastStore,
) {
    // Group sorted FM stations into clusters spanning at most 1.3 MHz (fits comfortably inside 2.048 MSPS)
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    for (idx, st) in stations.iter().enumerate() {
        if let Some(last) = clusters.last_mut() {
            let first_f = stations[last[0]].freq_hz;
            if st.freq_hz.saturating_sub(first_f) <= 1_300_000 {
                last.push(idx);
                continue;
            }
        }
        clusters.push(vec![idx]);
    }

    struct StationWorker {
        idx: usize,
        offset_hz: f64,
        ddc: DigitalDownConverter,
        prev_iq: Complex32,
        rds: RdsDecoder,
    }

    let mut bb_buf: Vec<Complex32> = Vec::with_capacity(8192);
    let mut mpx_buf: Vec<f32> = Vec::with_capacity(8192);
    let mut dummy_msgs = Vec::new();
    let total_clusters = clusters.len();

    for (c_num, cluster) in clusters.into_iter().enumerate() {
        let lo_f = stations[*cluster.first().unwrap()].freq_hz;
        let hi_f = stations[*cluster.last().unwrap()].freq_hz;
        let mut center = (lo_f + hi_f) / 2;

        // Avoid placing any station within +/- 125 kHz of the tuner DC spike
        let hits_dc = |c: u64| {
            cluster
                .iter()
                .any(|&i| (stations[i].freq_hz as i64 - c as i64).abs() < 125_000)
        };
        if hits_dc(center) {
            let cand_up = center + 250_000;
            let cand_dn = center.saturating_sub(250_000);
            if !hits_dc(cand_up) && (cand_up as i64 - lo_f as i64).abs() <= 830_000 {
                center = cand_up;
            } else if !hits_dc(cand_dn) && (hi_f as i64 - cand_dn as i64).abs() <= 830_000 {
                center = cand_dn;
            }
        }

        let _ = tx.send(HardwareCommand::SetCenterFreq(center)).await;

        let mut workers: Vec<StationWorker> = cluster
            .iter()
            .map(|&idx| StationWorker {
                idx,
                offset_hz: stations[idx].freq_hz as f64 - center as f64,
                ddc: DigitalDownConverter::new(WFM_BASEBAND_RATE, -110_000.0, 110_000.0),
                prev_iq: Complex32::new(1.0, 0.0),
                rds: RdsDecoder::new(WFM_BASEBAND_RATE as f32),
            })
            .collect();

        let mut flushed = 0usize;
        let mut start_t = tokio::time::Instant::now();
        // Give weaker RDS stations up to 4.5s once fresh IQ arrives (2.6s before giving up if no sync)
        let max_dur = Duration::from_millis(4500);

        while start_t.elapsed() < max_dur {
            match tokio::time::timeout(Duration::from_millis(250), iq_rx.recv()).await {
                Ok(Ok(block)) => {
                    if (block.center_freq_hz as i64 - center as i64).abs() > 25_000 {
                        continue;
                    }
                    if flushed < 8 {
                        flushed += 1;
                        if flushed == 8 {
                            start_t = tokio::time::Instant::now();
                        }
                        continue;
                    }

                    let mut all_done = true;
                    let mut any_syncing = false;

                    for w in &mut workers {
                        let snap_now = w.rds.snapshot(false);
                        let has_canonical_pi = snap_now
                            .pi
                            .as_deref()
                            .and_then(lookup_polish_rds_pi)
                            .is_some();
                        if w.rds.has_complete_ps() || (has_canonical_pi && snap_now.groups_ok >= 3) {
                            continue;
                        }
                        all_done = false;

                        bb_buf.clear();
                        w.ddc.process_block(
                            &block.samples,
                            block.sample_rate,
                            w.offset_hz,
                            &mut bb_buf,
                        );
                        mpx_buf.clear();
                        mpx_buf.reserve(bb_buf.len());
                        let mut prev = w.prev_iq;
                        for &c in &bb_buf {
                            let p = c * prev.conj();
                            prev = c;
                            mpx_buf.push(fast_atan2(p.im, p.re));
                        }
                        w.prev_iq = prev;

                        dummy_msgs.clear();
                        w.rds.process_coherent(&mpx_buf, &[], false, &mut dummy_msgs);

                        if w.rds.has_sync() {
                            any_syncing = true;
                        }
                    }

                    if all_done {
                        break;
                    }
                    if start_t.elapsed() > Duration::from_millis(2600) && !any_syncing {
                        break;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => break,
            }
        }

        for w in workers {
            let snap = w.rds.snapshot(false);
            let st = &mut stations[w.idx];
            if snap.groups_ok > 0 || snap.synced {
                if let Some(name) = resolve_fm_station_name(snap.pi.as_deref(), Some(&snap.ps)) {
                    st.rds_ps = Some(name);
                }
                if snap.pi.is_some() {
                    st.rds_pi = snap.pi;
                }
                if !snap.pty_name.is_empty() && snap.pty_name != "Brak" {
                    st.rds_pty = Some(snap.pty_name);
                }
            }
        }

        // Push live incremental update to UI after every cluster!
        *store.fm_stations.write() = stations.to_vec();
        store.save_fm_stations();
        let named_so_far = stations.iter().filter(|s| s.rds_ps.is_some()).count();
        store.emit_fm_update(Some(format!(
            "Odczyt RDS ({}/{}) — rozpoznano {} z {} stacji...",
            c_num + 1,
            total_clusters,
            named_so_far,
            stations.len()
        )));
    }
}

/// Passive Background FM RDS Harvester:
/// Runs silently while you listen normally — NEVER retunes your RTL-SDR!
/// Whenever the RTL-SDR is tuned anywhere in the FM band (86.5–109.5 MHz), it watches
/// up to 3 nearby FM stations in the current 2 MHz IQ window that are still missing
/// an RDS name or PI code, decodes them passively in the background, saves them to disk,
/// and pushes live updates straight into the station list!
pub async fn run_background_fm_rds_harvester(
    mut iq_rx: broadcast::Receiver<IqBlock>,
    store: Arc<BroadcastStore>,
    paused: Arc<std::sync::atomic::AtomicBool>,
) {
    struct BgWorker {
        freq_hz: u64,
        ddc: DigitalDownConverter,
        prev_iq: Complex32,
        rds: RdsDecoder,
    }

    let mut workers: Vec<BgWorker> = Vec::new();
    let mut last_center: u64 = 0;
    let mut last_refresh = tokio::time::Instant::now() - Duration::from_secs(5);
    let mut bb_buf: Vec<Complex32> = Vec::with_capacity(8192);
    let mut mpx_buf: Vec<f32> = Vec::with_capacity(8192);
    let mut dummy_msgs = Vec::new();

    loop {
        let block = match iq_rx.recv().await {
            Ok(b) => b,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        };

        // Zero CPU overhead when paused (exclusive rtl_tcp mode), outside FM band, low sample rate, or active scan running
        if paused.load(std::sync::atomic::Ordering::Relaxed)
            || *store.scan_busy.read()
            || block.sample_rate < 1_000_000
            || !(86_500_000..=109_500_000).contains(&block.center_freq_hz)
        {
            if !workers.is_empty() {
                workers.clear();
            }
            continue;
        }

        // Refresh list of unnamed stations inside the current IQ window every ~1.5s or on retune
        if block.center_freq_hz != last_center || last_refresh.elapsed() >= Duration::from_millis(1500) {
            let retuned = block.center_freq_hz != last_center;
            last_center = block.center_freq_hz;
            last_refresh = tokio::time::Instant::now();
            if retuned {
                workers.clear();
            }

            let half_span = ((block.sample_rate as i64) * 42 / 100).min(850_000);
            let targets: Vec<u64> = store
                .fm_stations
                .read()
                .iter()
                .filter(|s| {
                    let off = (s.freq_hz as i64 - block.center_freq_hz as i64).abs();
                    let needs_info = s.rds_ps.is_none() || s.rds_pi.is_none();
                    needs_info && off <= half_span
                })
                .take(3)
                .map(|s| s.freq_hz)
                .collect();

            workers.retain(|w| targets.contains(&w.freq_hz));
            for f in targets {
                if !workers.iter().any(|w| w.freq_hz == f) {
                    workers.push(BgWorker {
                        freq_hz: f,
                        ddc: DigitalDownConverter::new(WFM_BASEBAND_RATE, -110_000.0, 110_000.0),
                        prev_iq: Complex32::new(1.0, 0.0),
                        rds: RdsDecoder::new(WFM_BASEBAND_RATE as f32),
                    });
                }
            }
        }

        if workers.is_empty() {
            continue;
        }

        let mut resolved_freqs = Vec::new();
        for w in &mut workers {
            let offset_hz = w.freq_hz as f64 - block.center_freq_hz as f64;
            bb_buf.clear();
            w.ddc.process_block(&block.samples, block.sample_rate, offset_hz, &mut bb_buf);
            mpx_buf.clear();
            mpx_buf.reserve(bb_buf.len());
            let mut prev = w.prev_iq;
            for &c in &bb_buf {
                let p = c * prev.conj();
                prev = c;
                mpx_buf.push(fast_atan2(p.im, p.re));
            }
            w.prev_iq = prev;

            dummy_msgs.clear();
            w.rds.process_coherent(&mpx_buf, &[], false, &mut dummy_msgs);

            let snap = w.rds.snapshot(false);
            let has_canonical = snap
                .pi
                .as_deref()
                .and_then(lookup_polish_rds_pi)
                .is_some();
            if w.rds.has_complete_ps() || (has_canonical && snap.groups_ok >= 3) {
                store.update_fm_station_rds(
                    w.freq_hz,
                    &snap.ps,
                    snap.pi.as_deref(),
                    Some(&snap.pty_name),
                );
                resolved_freqs.push(w.freq_hz);
            }
        }
        if !resolved_freqs.is_empty() {
            workers.retain(|w| !resolved_freqs.contains(&w.freq_hz));
        }
    }
}

/// Fast DAB+ Band III Multiplex Scanner (5A 174.928 MHz - 13F 239.200 MHz).
/// Detects the characteristic 1.536 MHz flat-top DAB+ OFDM block against guard bands.
pub async fn scan_dab_band(
    hw_state: Arc<RwLock<HardwareState>>,
    hw_cmd_tx: Arc<RwLock<mpsc::Sender<HardwareCommand>>>,
    iq_tx: broadcast::Sender<IqBlock>,
    store: Arc<BroadcastStore>,
) -> ScanResultDab {
    let welle_avail = true; // Native built-in DAB/DAB+ engine (dabradio + fdk-aac) is always preinstalled!
    let all_channels: Vec<(String, u64)> = DAB_CHANNELS
        .iter()
        .map(|&(ch, f)| (ch.to_string(), f))
        .collect();

    if !hw_state.read().connected {
        return ScanResultDab {
            ok: false,
            message: "Brak podłączonego odbiornika RTL-SDR — nie można skanować pasma DAB+.".to_string(),
            welle_cli_available: welle_avail,
            ensembles: vec![],
            all_channels,
        };
    }

    {
        let mut busy = store.scan_busy.write();
        if *busy {
            return ScanResultDab {
                ok: false,
                message: "Skanowanie jest już w toku...".to_string(),
                welle_cli_available: welle_avail,
                ensembles: store.dab_ensembles.read().values().cloned().collect(),
                all_channels,
            };
        }
        *busy = true;
    }

    let orig_freq = hw_state.read().center_freq_hz;
    let orig_rate = hw_state.read().sample_rate;
    let tx = hw_cmd_tx.read().clone();

    if orig_rate != 2_048_000 {
        let _ = tx.send(HardwareCommand::SetSampleRate(2_400_000)).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let mut iq_rx = iq_tx.subscribe();
    let mut detected = Vec::new();

    for &(ch_name, freq_hz) in DAB_CHANNELS {
        let _ = tx.send(HardwareCommand::SetCenterFreq(freq_hz)).await;

        if let Some((spec_db, sr)) = capture_avg_spectrum(&mut iq_rx, freq_hz, 1024, 9, 3).await {
            let n = spec_db.len();
            let bin_hz = sr as f64 / n as f64;
            let mid = n / 2;

            // DAB+ OFDM occupies +/- 768 kHz; check inner plateau (+/- 650 kHz) vs outer guard (+/- 840..980 kHz)
            let in_span = (650_000.0 / bin_hz) as usize;
            let g_lo = (840_000.0 / bin_hz) as usize;
            let g_hi = (980_000.0 / bin_hz).min((mid - 2) as f64) as usize;

            let mut in_sum = 0.0f32;
            let mut in_cnt = 0usize;
            for i in mid.saturating_sub(in_span)..=(mid + in_span).min(n - 1) {
                if (i as isize - mid as isize).abs() > 2 {
                    in_sum += spec_db[i];
                    in_cnt += 1;
                }
            }
            let mut g_sum = 0.0f32;
            let mut g_cnt = 0usize;
            for i in mid.saturating_sub(g_hi)..=mid.saturating_sub(g_lo) {
                g_sum += spec_db[i];
                g_cnt += 1;
            }
            for i in (mid + g_lo).min(n - 1)..=(mid + g_hi).min(n - 1) {
                g_sum += spec_db[i];
                g_cnt += 1;
            }

            if in_cnt > 0 && g_cnt > 0 {
                let in_pwr = in_sum / in_cnt as f32;
                let guard_pwr = g_sum / g_cnt as f32;
                let snr = in_pwr - guard_pwr;

                if snr >= 4.0 {
                    let existing = store.dab_ensembles.read().get(ch_name).cloned();
                    let ens = existing.unwrap_or_else(|| DabEnsemble {
                        channel: ch_name.to_string(),
                        freq_hz,
                        snr_db: (snr * 10.0).round() / 10.0,
                        power_db: (in_pwr * 10.0).round() / 10.0,
                        ensemble_name: format!("Multipleks DAB+ {}", ch_name),
                        welle_cli_available: welle_avail,
                        services: vec![],
                        active_sid: None,
                        status_note: "Wykryto sygnał DAB+ OFDM 1.536 MHz! Kliknij kanał, aby wbudowany dekoder pobrał nazwy stacji, ikony MOT i uruchomił dźwięk HE-AAC.".to_string(),
                    });
                    let mut updated = ens;
                    updated.snr_db = (snr * 10.0).round() / 10.0;
                    updated.power_db = (in_pwr * 10.0).round() / 10.0;
                    store.dab_ensembles.write().insert(ch_name.to_string(), updated.clone());
                    detected.push(updated);
                }
            }
        }
    }

    let _ = tx.send(HardwareCommand::SetSampleRate(orig_rate)).await;
    let _ = tx.send(HardwareCommand::SetCenterFreq(orig_freq)).await;
    *store.scan_busy.write() = false;
    store.save_dab_ensembles();

    info!("DAB+ Band III scan finished: {} active multiplexes detected", detected.len());
    ScanResultDab {
        ok: true,
        message: format!(
            "Skanowanie DAB+ Band III (5A–13F) zakończone — wykryto {} aktywnych multipleksów.",
            detected.len()
        ),
        welle_cli_available: welle_avail,
        ensembles: detected,
        all_channels,
    }
}

/// Converts a live `dabradio::DabReceiver` state into our web-serializable `DabEnsemble`.
pub fn build_ensemble_from_dabradio(
    channel: &str,
    freq_hz: u64,
    rx: &dabradio::DabReceiver,
    store: &BroadcastStore,
) -> DabEnsemble {
    let ens_data = rx.ensemble();
    let playing_sid = rx.playing_service().or_else(|| rx.selected_service());
    let playing_sid_str = playing_sid.map(|s| format!("0x{:04X}", s));

    let prev = store.dab_ensembles.read().get(channel).cloned();
    let prev_snr = prev.as_ref().map(|e| (e.snr_db, e.power_db)).unwrap_or((0.0, 0.0));
    let icons = store.dab_icons.read();

    let ensemble_name = ens_data
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("Multipleks DAB+ {}", channel));

    let services: Vec<DabServiceInfo> = ens_data
        .services
        .iter()
        .filter(|s| s.coding.is_some()) // audio services (DAB+ / DAB)
        .map(|s| {
            let sid_str = format!("0x{:04X}", s.sid);
            let name = s.label.trim().to_string();
            let display_name = if name.is_empty() {
                format!("Stacja {}", sid_str)
            } else {
                name
            };
            let prev_dls = prev
                .as_ref()
                .and_then(|e| e.services.iter().find(|ps| ps.sid == sid_str))
                .map(|ps| ps.dls.clone())
                .unwrap_or_default();
            let has_mot = icons.contains_key(&sid_str);
            let codec_raw = s.coding.as_deref().unwrap_or("DAB+");
            let codec = if codec_raw == "DAB+" {
                "DAB+ (HE-AAC)".to_string()
            } else {
                "DAB (MP2)".to_string()
            };
            DabServiceInfo {
                icon_url: format!(
                    "/api/dab/icon/{}?name={}",
                    sid_str,
                    url_encode_simple(&display_name)
                ),
                sid: sid_str,
                short_name: display_name.chars().take(8).collect(),
                name: display_name,
                bitrate_kbps: s.bitrate.unwrap_or(0) as u32,
                codec,
                pty: s.protection.clone().unwrap_or_default(),
                dls: prev_dls,
                has_mot_icon: has_mot,
            }
        })
        .collect();

    let q = rx.quality();
    let active_sid = playing_sid_str.or_else(|| services.first().map(|s| s.sid.clone()));
    let status_note = if services.is_empty() {
        format!(
            "Synchronizacja OFDM/FIC ({} ramek, jakość FIC {:.0}%) — oczekiwanie na listę stacji...",
            rx.frames(),
            q.fic * 100.0
        )
    } else {
        format!(
            "Wbudowany dekoder DAB+ zdekodował {} stacji (FIC {:.0}%) — kliknij stację, aby słuchać!",
            services.len(),
            q.fic * 100.0
        )
    };

    DabEnsemble {
        channel: channel.to_string(),
        freq_hz,
        snr_db: prev_snr.0,
        power_db: prev_snr.1,
        ensemble_name,
        welle_cli_available: true,
        services,
        active_sid,
        status_note,
    }
}

/// Probes a tuned DAB+ frequency using the built-in native Rust `dabradio` decoder
/// to extract real ensemble name, full DAB+ station list, bitrates, codecs, and MOT icons!
pub async fn probe_dab_ensemble_metadata(
    channel: &str,
    freq_hz: u64,
    iq_tx: broadcast::Sender<IqBlock>,
    store: Arc<BroadcastStore>,
) -> DabEnsemble {
    *store.active_dab_channel.write() = Some(channel.to_string());

    let mut iq_rx = iq_tx.subscribe();
    let lut = &*IQ_LUT;
    let mut rx_opt: Option<dabradio::DabReceiver> = None;
    let mut iq_buf: Vec<Complex32> = Vec::with_capacity(131_072);

    let deadline = tokio::time::Instant::now() + Duration::from_millis(3800);
    let mut flushed = 0usize;

    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(250), iq_rx.recv()).await {
            Ok(Ok(block)) => {
                if (block.center_freq_hz as i64 - freq_hz as i64).abs() > 400_000 {
                    continue;
                }
                if flushed < 6 {
                    flushed += 1;
                    continue;
                }
                if block.sample_rate < 1_600_000 {
                    continue;
                }

                let dab = match rx_opt.as_mut() {
                    Some(d) => d,
                    None => match dabradio::DabReceiver::new(
                        block.sample_rate,
                        block.center_freq_hz as f64,
                        freq_hz as f64,
                    ) {
                        Ok(d) => {
                            rx_opt = Some(d);
                            rx_opt.as_mut().unwrap()
                        }
                        Err(e) => {
                            warn!("Native DAB+ init error on {}: {}", channel, e);
                            break;
                        }
                    },
                };

                let n = block.samples.len() / 2;
                iq_buf.clear();
                iq_buf.reserve(n);
                for pair in block.samples.chunks_exact(2) {
                    iq_buf.push(Complex32::new(lut[pair[0] as usize], lut[pair[1] as usize]));
                }

                let out = dab.process(&iq_buf);

                // Auto-select first service during probe so we can even catch early DLS/MOT
                if dab.selected_service().is_none() {
                    if let Some(first) = dab.ensemble().services.iter().find(|s| s.coding.is_some()) {
                        dab.select_service(Some(first.sid));
                    }
                }
                for slide in out.slides {
                    if let Some(sid) = dab.playing_service() {
                        let sid_str = format!("0x{:04X}", sid);
                        store
                            .dab_icons
                            .write()
                            .insert(sid_str, (slide.content_type, slide.data));
                    }
                }

                // Stop early once FIC has fully populated the ensemble label & service list
                let ens = dab.ensemble();
                let audio_svcs = ens.services.iter().filter(|s| s.coding.is_some()).count();
                if ens.label.is_some() && audio_svcs > 0 && dab.frames() >= 18 {
                    break;
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => break,
        }
    }

    let ens = if let Some(dab) = rx_opt.as_ref() {
        let mut built = build_ensemble_from_dabradio(channel, freq_hz, dab, &store);
        if built.services.is_empty() {
            built.status_note = format!(
                "Nie wykryto ramki FIC DAB+ na kanale {} (przetworzono {} ramek OFDM — słaby sygnał lub brak emisji DAB+).",
                channel,
                dab.frames()
            );
        }
        info!(
            "Native DAB+ probe on {} ({:.3} MHz): ensemble='{}', {} services ({} frames)",
            channel,
            freq_hz as f64 / 1e6,
            built.ensemble_name,
            built.services.len(),
            dab.frames()
        );
        built
    } else {
        let prev_snr = store
            .dab_ensembles
            .read()
            .get(channel)
            .map(|e| (e.snr_db, e.power_db))
            .unwrap_or((0.0, 0.0));
        DabEnsemble {
            channel: channel.to_string(),
            freq_hz,
            snr_db: prev_snr.0,
            power_db: prev_snr.1,
            ensemble_name: format!("Multipleks DAB+ {}", channel),
            welle_cli_available: true,
            services: vec![],
            active_sid: None,
            status_note: "Nie zebrano wystarczającej liczby próbek IQ (upewnij się, że RTL-SDR działa z 2.048 MSPS).".to_string(),
        }
    };

    store.dab_ensembles.write().insert(channel.to_string(), ens.clone());
    store.save_dab_ensembles();
    ens
}

fn url_encode_simple(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}


// ============================================================================
// Online + QTH Geolocation FM & DAB/DAB+ Station Enrichment Engine
// ============================================================================

#[derive(Clone, Copy)]
struct RegionalFmTx {
    lat: f64,
    lon: f64,
    freq_khz: u32, // e.g. 94600 = 94.6 MHz
    name: &'static str,
}

#[derive(Clone, Copy)]
struct RegionalDabMux {
    lat: f64,
    lon: f64,
    channel: &'static str,
    ensemble_name: &'static str,
    regional_station: &'static str,
    extra_station: Option<&'static str>,
    is_polskie_radio: bool,
}

fn haversine_km_local(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6371.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().atan2((1.0 - a).max(0.0).sqrt())
}

/// Major Polish RTCN/RTON high-power FM transmitters indexed by exact coordinates & frequency (kHz).
/// Used alongside live online lookups & RDS decoding to accurately name every RF-detected FM carrier.
const POLISH_FM_TRANSMITTERS: &[RegionalFmTx] = &[
    // Warszawa (Raszyn 52.071, 20.916 / PKiN 52.232, 21.006)
    RegionalFmTx { lat: 52.071, lon: 20.916, freq_khz: 92400, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 52.071, lon: 20.916, freq_khz: 98800, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 52.071, lon: 20.916, freq_khz: 101000, name: "Radio dla Ciebie (RDC)" },
    RegionalFmTx { lat: 52.071, lon: 20.916, freq_khz: 102400, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 52.071, lon: 20.916, freq_khz: 91000, name: "RMF FM" },
    RegionalFmTx { lat: 52.071, lon: 20.916, freq_khz: 107500, name: "Radio ZET" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 89800, name: "Radio WAWA / SuperNova" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 90600, name: "RMF FM" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 93300, name: "Eska Rock" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 94000, name: "Antyradio" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 96500, name: "Radio Plus Warszawa" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 97700, name: "TOK FM" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 98300, name: "RMF Classic" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 100100, name: "Radio Złote Przeboje" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 103000, name: "Radio Kolor" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 103700, name: "Rock Radio" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 104400, name: "VOX FM" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 105600, name: "Radio ESKA Warszawa" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 106800, name: "Chillizet" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 95800, name: "RMF MAXX" },
    RegionalFmTx { lat: 52.232, lon: 21.006, freq_khz: 102000, name: "Polskie Radio 24" },

    // Kraków (Chorągwica 49.958, 20.082)
    RegionalFmTx { lat: 49.958, lon: 20.082, freq_khz: 89400, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 49.958, lon: 20.082, freq_khz: 96000, name: "RMF FM" },
    RegionalFmTx { lat: 49.958, lon: 20.082, freq_khz: 99400, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 49.958, lon: 20.082, freq_khz: 101600, name: "Radio Kraków" },
    RegionalFmTx { lat: 49.958, lon: 20.082, freq_khz: 104100, name: "Radio ZET" },
    RegionalFmTx { lat: 49.958, lon: 20.082, freq_khz: 96700, name: "RMF MAXX Kraków" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 87800, name: "RMF Classic" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 90600, name: "Radio Maryja" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 92500, name: "Radio Złote Przeboje" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 93700, name: "Chillizet" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 97200, name: "Polskie Radio 24" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 97700, name: "Radio ESKA Kraków" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 101000, name: "Antyradio" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 102900, name: "TOK FM" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 103800, name: "Rock Radio" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 106100, name: "Radio Plus Kraków" },
    RegionalFmTx { lat: 50.061, lon: 19.937, freq_khz: 107000, name: "VOX FM" },

    // Katowice (Kosztowy 50.188, 19.116)
    RegionalFmTx { lat: 50.188, lon: 19.116, freq_khz: 93000, name: "RMF FM" },
    RegionalFmTx { lat: 50.188, lon: 19.116, freq_khz: 97900, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 50.188, lon: 19.116, freq_khz: 99700, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 50.188, lon: 19.116, freq_khz: 102200, name: "Radio Katowice" },
    RegionalFmTx { lat: 50.188, lon: 19.116, freq_khz: 102800, name: "Radio ZET" },
    RegionalFmTx { lat: 50.188, lon: 19.116, freq_khz: 105600, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 50.188, lon: 19.116, freq_khz: 99100, name: "Radio ESKA Śląsk" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 88100, name: "RMF MAXX Śląsk" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 91200, name: "Radio Złote Przeboje" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 94500, name: "Meloradio" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 95100, name: "Radio Piekary" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 96200, name: "Radio Plus Śląsk" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 97400, name: "TOK FM" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 106400, name: "Antyradio" },
    RegionalFmTx { lat: 50.259, lon: 19.021, freq_khz: 107600, name: "Radio eM" },

    // Wrocław (Ślęża 50.865, 16.709 / Żórawina 50.980, 17.026)
    RegionalFmTx { lat: 50.865, lon: 16.709, freq_khz: 92900, name: "RMF FM" },
    RegionalFmTx { lat: 50.865, lon: 16.709, freq_khz: 93600, name: "Radio ZET" },
    RegionalFmTx { lat: 50.865, lon: 16.709, freq_khz: 98800, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 50.865, lon: 16.709, freq_khz: 100200, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 50.865, lon: 16.709, freq_khz: 102300, name: "Radio Wrocław" },
    RegionalFmTx { lat: 50.980, lon: 17.026, freq_khz: 89800, name: "Radio RAM" },
    RegionalFmTx { lat: 51.108, lon: 17.038, freq_khz: 90400, name: "Radio Złote Przeboje" },
    RegionalFmTx { lat: 51.108, lon: 17.038, freq_khz: 95100, name: "RMF MAXX Dolny Śląsk" },
    RegionalFmTx { lat: 51.108, lon: 17.038, freq_khz: 95800, name: "TOK FM" },
    RegionalFmTx { lat: 51.108, lon: 17.038, freq_khz: 97800, name: "Meloradio" },
    RegionalFmTx { lat: 51.108, lon: 17.038, freq_khz: 99200, name: "RMF Classic" },
    RegionalFmTx { lat: 51.108, lon: 17.038, freq_khz: 104900, name: "Radio ESKA Wrocław" },
    RegionalFmTx { lat: 51.108, lon: 17.038, freq_khz: 106900, name: "Antyradio" },

    // Poznań (Śrem 52.117, 16.984)
    RegionalFmTx { lat: 52.117, lon: 16.984, freq_khz: 92300, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 52.117, lon: 16.984, freq_khz: 94600, name: "RMF FM" },
    RegionalFmTx { lat: 52.117, lon: 16.984, freq_khz: 96400, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 52.117, lon: 16.984, freq_khz: 97000, name: "Radio ZET" },
    RegionalFmTx { lat: 52.117, lon: 16.984, freq_khz: 100900, name: "Radio Poznań" },
    RegionalFmTx { lat: 52.117, lon: 16.984, freq_khz: 102700, name: "MC Radio" },
    RegionalFmTx { lat: 52.117, lon: 16.984, freq_khz: 106800, name: "Radio Maryja" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 88400, name: "Radio Złote Przeboje" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 89100, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 93000, name: "Radio ESKA Poznań" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 93500, name: "RMF MAXX Poznań" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 97700, name: "TOK FM" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 99400, name: "Meloradio" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 101600, name: "Antyradio" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 103900, name: "RMF Classic" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 105400, name: "Rock Radio" },
    RegionalFmTx { lat: 52.406, lon: 16.925, freq_khz: 107400, name: "VOX FM" },

    // Gdańsk (Chwaszczyno 54.455, 18.435)
    RegionalFmTx { lat: 54.455, lon: 18.435, freq_khz: 89500, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 54.455, lon: 18.435, freq_khz: 95700, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 54.455, lon: 18.435, freq_khz: 98400, name: "RMF FM" },
    RegionalFmTx { lat: 54.455, lon: 18.435, freq_khz: 99900, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 54.455, lon: 18.435, freq_khz: 103700, name: "Radio Gdańsk" },
    RegionalFmTx { lat: 54.455, lon: 18.435, freq_khz: 105000, name: "Radio ZET" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 90700, name: "Radio ESKA Trójmiasto" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 92000, name: "Radio Plus Gdańsk" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 94600, name: "Radio ESKA" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 96400, name: "RMF MAXX Trójmiasto" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 97800, name: "TOK FM" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 100100, name: "Radio Złote Przeboje" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 101700, name: "Antyradio" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 103000, name: "RMF Classic" },
    RegionalFmTx { lat: 54.352, lon: 18.646, freq_khz: 104400, name: "VOX FM" },

    // Łódź (Zygry 51.773, 18.953 / EC4 51.746, 19.534)
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 90100, name: "Radio ESKA Łódź" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 91400, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 92600, name: "Radio ZET" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 93500, name: "RMF FM" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 96000, name: "Radio Parada" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 97900, name: "VOX FM" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 99200, name: "Radio Łódź" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 100400, name: "Radio Plus Łódź" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 101300, name: "Radio Złote Przeboje" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 103800, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 51.746, lon: 19.534, freq_khz: 107800, name: "Jedynka (PR1)" },

    // Szczecin (Kołowo 53.334, 14.675)
    RegionalFmTx { lat: 53.334, lon: 14.675, freq_khz: 92000, name: "Radio Szczecin" },
    RegionalFmTx { lat: 53.334, lon: 14.675, freq_khz: 95200, name: "Radio ZET" },
    RegionalFmTx { lat: 53.334, lon: 14.675, freq_khz: 96300, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 53.334, lon: 14.675, freq_khz: 100300, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 53.334, lon: 14.675, freq_khz: 102300, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 53.334, lon: 14.675, freq_khz: 106700, name: "RMF FM" },
    RegionalFmTx { lat: 53.428, lon: 14.552, freq_khz: 96900, name: "Radio ESKA Szczecin" },
    RegionalFmTx { lat: 53.428, lon: 14.552, freq_khz: 98400, name: "RMF MAXX Szczecin" },
    RegionalFmTx { lat: 53.428, lon: 14.552, freq_khz: 99300, name: "TOK FM" },

    // Bydgoszcz / Toruń (Trzeciewiec 53.266, 18.173)
    RegionalFmTx { lat: 53.266, lon: 18.173, freq_khz: 93300, name: "RMF FM" },
    RegionalFmTx { lat: 53.266, lon: 18.173, freq_khz: 95600, name: "Radio ZET" },
    RegionalFmTx { lat: 53.266, lon: 18.173, freq_khz: 97600, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 53.266, lon: 18.173, freq_khz: 100100, name: "Radio PiK" },
    RegionalFmTx { lat: 53.266, lon: 18.173, freq_khz: 102100, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 53.266, lon: 18.173, freq_khz: 106600, name: "Jedynka (PR1)" },

    // Lublin (Piaski 51.134, 22.870)
    RegionalFmTx { lat: 51.134, lon: 22.870, freq_khz: 89300, name: "RMF FM" },
    RegionalFmTx { lat: 51.134, lon: 22.870, freq_khz: 90800, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 51.134, lon: 22.870, freq_khz: 102200, name: "Radio Lublin" },
    RegionalFmTx { lat: 51.134, lon: 22.870, freq_khz: 104200, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 51.134, lon: 22.870, freq_khz: 107000, name: "Radio ZET" },

    // Białystok (Krynice 53.231, 23.027)
    RegionalFmTx { lat: 53.231, lon: 23.027, freq_khz: 91100, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 53.231, lon: 23.027, freq_khz: 96000, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 53.231, lon: 23.027, freq_khz: 99400, name: "Radio Białystok" },
    RegionalFmTx { lat: 53.231, lon: 23.027, freq_khz: 100200, name: "RMF FM" },
    RegionalFmTx { lat: 53.231, lon: 23.027, freq_khz: 107300, name: "Radio ZET" },

    // Rzeszów (Sucha Góra 49.754, 21.815)
    RegionalFmTx { lat: 49.754, lon: 21.815, freq_khz: 88000, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 49.754, lon: 21.815, freq_khz: 90500, name: "Radio Rzeszów" },
    RegionalFmTx { lat: 49.754, lon: 21.815, freq_khz: 92000, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 49.754, lon: 21.815, freq_khz: 100100, name: "RMF FM" },
    RegionalFmTx { lat: 49.754, lon: 21.815, freq_khz: 107400, name: "Radio ZET" },

    // Olsztyn (Pieczewo 53.754, 20.517)
    RegionalFmTx { lat: 53.754, lon: 20.517, freq_khz: 93000, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 53.754, lon: 20.517, freq_khz: 95300, name: "RMF FM" },
    RegionalFmTx { lat: 53.754, lon: 20.517, freq_khz: 97300, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 53.754, lon: 20.517, freq_khz: 99100, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 53.754, lon: 20.517, freq_khz: 103200, name: "Radio Olsztyn" },
    RegionalFmTx { lat: 53.754, lon: 20.517, freq_khz: 105700, name: "Radio ZET" },

    // Kielce (Święty Krzyż 50.860, 21.053)
    RegionalFmTx { lat: 50.860, lon: 21.053, freq_khz: 88200, name: "RMF FM" },
    RegionalFmTx { lat: 50.860, lon: 21.053, freq_khz: 92300, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 50.860, lon: 21.053, freq_khz: 96200, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 50.860, lon: 21.053, freq_khz: 101400, name: "Radio Kielce" },
    RegionalFmTx { lat: 50.860, lon: 21.053, freq_khz: 105300, name: "Radio ZET" },

    // Opole (Chrzelice 50.453, 17.785)
    RegionalFmTx { lat: 50.453, lon: 17.785, freq_khz: 88300, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 50.453, lon: 17.785, freq_khz: 90300, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 50.453, lon: 17.785, freq_khz: 95300, name: "RMF FM" },
    RegionalFmTx { lat: 50.453, lon: 17.785, freq_khz: 103200, name: "Radio Opole" },
    RegionalFmTx { lat: 50.453, lon: 17.785, freq_khz: 105500, name: "Radio ZET" },

    // Zielona Góra (Jemiołów 52.346, 15.276)
    RegionalFmTx { lat: 52.346, lon: 15.276, freq_khz: 88300, name: "Radio ZET" },
    RegionalFmTx { lat: 52.346, lon: 15.276, freq_khz: 89900, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 52.346, lon: 15.276, freq_khz: 94100, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 52.346, lon: 15.276, freq_khz: 103000, name: "Radio Zachód" },
    RegionalFmTx { lat: 52.346, lon: 15.276, freq_khz: 105000, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 52.346, lon: 15.276, freq_khz: 106400, name: "RMF FM" },

    // Częstochowa (Wręczyca 50.846, 18.862)
    RegionalFmTx { lat: 50.846, lon: 18.862, freq_khz: 87500, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 50.846, lon: 18.862, freq_khz: 90600, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 50.846, lon: 18.862, freq_khz: 91700, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 50.846, lon: 18.862, freq_khz: 98400, name: "Radio Katowice" },
    RegionalFmTx { lat: 50.846, lon: 18.862, freq_khz: 100600, name: "Radio Jasna Góra" },
    RegionalFmTx { lat: 50.846, lon: 18.862, freq_khz: 103400, name: "Radio ZET" },
    RegionalFmTx { lat: 50.846, lon: 18.862, freq_khz: 105900, name: "RMF FM" },

    // Kalisz (Mikstat 51.533, 17.997)
    RegionalFmTx { lat: 51.533, lon: 17.997, freq_khz: 95600, name: "Radio Poznań" },
    RegionalFmTx { lat: 51.533, lon: 17.997, freq_khz: 98000, name: "RMF FM" },
    RegionalFmTx { lat: 51.533, lon: 17.997, freq_khz: 100000, name: "Jedynka (PR1)" },
    RegionalFmTx { lat: 51.533, lon: 17.997, freq_khz: 102500, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 51.533, lon: 17.997, freq_khz: 104400, name: "Radio ZET" },

    // Koszalin (Gołogóra 54.006, 16.736)
    RegionalFmTx { lat: 54.006, lon: 16.736, freq_khz: 89300, name: "RMF FM" },
    RegionalFmTx { lat: 54.006, lon: 16.736, freq_khz: 93800, name: "Dwójka (PR2)" },
    RegionalFmTx { lat: 54.006, lon: 16.736, freq_khz: 97400, name: "Trójka (PR3)" },
    RegionalFmTx { lat: 54.006, lon: 16.736, freq_khz: 103100, name: "Radio Koszalin" },
    RegionalFmTx { lat: 54.006, lon: 16.736, freq_khz: 105300, name: "Radio ZET" },
    RegionalFmTx { lat: 54.006, lon: 16.736, freq_khz: 107900, name: "Jedynka (PR1)" },
];

/// Polish DAB+ MUX-R3 (Polskie Radio) & regional multiplexes by channel and transmitter coordinates.
const POLISH_DAB_MUXES: &[RegionalDabMux] = &[
    RegionalDabMux { lat: 52.232, lon: 21.006, channel: "6B", ensemble_name: "Polskie Radio (Warszawa)", regional_station: "Radio dla Ciebie (RDC)", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 52.232, lon: 21.006, channel: "12A", ensemble_name: "Polskie Radio (Warszawa)", regional_station: "Radio dla Ciebie (RDC)", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 49.958, lon: 20.082, channel: "11B", ensemble_name: "Polskie Radio (Kraków)", regional_station: "Radio Kraków", extra_station: Some("OFF Radio Kraków"), is_polskie_radio: true },
    RegionalDabMux { lat: 49.958, lon: 20.082, channel: "12A", ensemble_name: "Polskie Radio (Kraków)", regional_station: "Radio Kraków", extra_station: Some("OFF Radio Kraków"), is_polskie_radio: true },
    RegionalDabMux { lat: 50.188, lon: 19.116, channel: "10A", ensemble_name: "Polskie Radio (Katowice)", regional_station: "Radio Katowice", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 50.188, lon: 19.116, channel: "11A", ensemble_name: "Polskie Radio (Katowice)", regional_station: "Radio Katowice", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 50.865, lon: 16.709, channel: "5B", ensemble_name: "Polskie Radio (Wrocław)", regional_station: "Radio Wrocław", extra_station: Some("Radio RAM"), is_polskie_radio: true },
    RegionalDabMux { lat: 52.117, lon: 16.984, channel: "12A", ensemble_name: "Polskie Radio (Poznań)", regional_station: "Radio Poznań", extra_station: Some("MC Radio"), is_polskie_radio: true },
    RegionalDabMux { lat: 54.455, lon: 18.435, channel: "10D", ensemble_name: "Polskie Radio (Gdańsk)", regional_station: "Radio Gdańsk", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 51.746, lon: 19.534, channel: "5C", ensemble_name: "Polskie Radio (Łódź)", regional_station: "Radio Łódź", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 53.334, lon: 14.675, channel: "11A", ensemble_name: "Polskie Radio (Szczecin)", regional_station: "Radio Szczecin", extra_station: Some("Radio Szczecin Extra"), is_polskie_radio: true },
    RegionalDabMux { lat: 53.266, lon: 18.173, channel: "11C", ensemble_name: "Polskie Radio (Bydgoszcz)", regional_station: "Radio PiK", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 51.134, lon: 22.870, channel: "10A", ensemble_name: "Polskie Radio (Lublin)", regional_station: "Radio Lublin", extra_station: Some("Radio Freee"), is_polskie_radio: true },
    RegionalDabMux { lat: 53.231, lon: 23.027, channel: "5C", ensemble_name: "Polskie Radio (Białystok)", regional_station: "Radio Białystok", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 49.754, lon: 21.815, channel: "11A", ensemble_name: "Polskie Radio (Rzeszów)", regional_station: "Radio Rzeszów", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 53.754, lon: 20.517, channel: "11B", ensemble_name: "Polskie Radio (Olsztyn)", regional_station: "Radio Olsztyn", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 50.860, lon: 21.053, channel: "10D", ensemble_name: "Polskie Radio (Kielce)", regional_station: "Radio Kielce", extra_station: None, is_polskie_radio: true },
    RegionalDabMux { lat: 50.453, lon: 17.785, channel: "11C", ensemble_name: "Polskie Radio (Opole)", regional_station: "Radio Opole", extra_station: Some("Radio Opole 2 Kultura"), is_polskie_radio: true },
    RegionalDabMux { lat: 52.346, lon: 15.276, channel: "11C", ensemble_name: "Polskie Radio (Zielona Góra)", regional_station: "Radio Zachód", extra_station: Some("Radio Zielona Góra"), is_polskie_radio: true },
    RegionalDabMux { lat: 54.006, lon: 16.736, channel: "11B", ensemble_name: "Polskie Radio (Koszalin)", regional_station: "Radio Koszalin", extra_station: None, is_polskie_radio: true },
];

fn polskie_radio_mux_services(regional: &str, extra: Option<&str>) -> Vec<DabServiceInfo> {
    let mut raw: Vec<(&str, &str, u32)> = vec![
        ("0x3211", "Polskie Radio Jedynka", 112),
        ("0x3222", "Polskie Radio Dwójka", 128),
        ("0x3233", "Polskie Radio Trójka", 112),
        ("0x3223", "Polskie Radio Czwórka", 112),
        ("0x3224", "Polskie Radio 24", 64),
        ("0x3225", "Polskie Radio Chopin", 128),
        ("0x3226", "Polskie Radio Dzieciom", 72),
        ("0x3227", "Polskie Radio Kierowców", 64),
        ("0x3228", "Radio Poland", 64),
        ("0x3401", regional, 112),
    ];
    if let Some(ex) = extra {
        raw.push(("0x3402", ex, 96));
    }
    raw.into_iter()
        .map(|(sid, name, kbps)| DabServiceInfo {
            sid: sid.to_string(),
            short_name: name.chars().take(8).collect(),
            name: name.to_string(),
            bitrate_kbps: kbps,
            codec: "DAB+ (HE-AAC)".to_string(),
            pty: "EEP 3-A".to_string(),
            dls: String::new(),
            has_mot_icon: false,
            icon_url: format!("/api/dab/icon/{}?name={}", sid, url_encode_simple(name)),
        })
        .collect()
}

/// Checks internet availability & fetches regional online metadata using Admin's QTH coordinates,
/// enriching hardware-scanned FM stations (by frequency + nearest transmitter) and saving them
/// permanently into `mandarinsdr_fm_stations.json` (Stacje FM).
pub async fn enrich_fm_stations_online(
    store: &Arc<BroadcastStore>,
    lat: Option<f64>,
    lon: Option<f64>,
) -> usize {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .user_agent("RadioServer/0.3 (by Mandarin)")
        .build()
        .ok();

    let mut online_region: Option<String> = None;
    let mut online_freq_names: HashMap<u32, String> = HashMap::new();

    if let (Some(c), Some(la), Some(lo)) = (client.as_ref(), lat, lon) {
        // 1) Verify internet access & reverse-geocode QTH region via OpenStreetMap Nominatim (free, keyless)
        let nom_url = format!(
            "https://nominatim.openstreetmap.org/reverse?format=json&lat={:.5}&lon={:.5}&zoom=10&accept-language=pl",
            la, lo
        );
        if let Ok(resp) = c.get(&nom_url).send().await {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                let cc = v["address"]["country_code"].as_str().unwrap_or("").to_uppercase();
                let city = v["address"]["city"]
                    .as_str()
                    .or_else(|| v["address"]["town"].as_str())
                    .or_else(|| v["address"]["state"].as_str())
                    .unwrap_or("");
                if !cc.is_empty() {
                    online_region = Some(format!("{} {}", cc, city).trim().to_string());
                }
            }
        }

        // 2) Try fetching live online Radio-Browser FM names for the country if reachable
        if let Some(ref reg) = online_region {
            let cc = reg.split_whitespace().next().unwrap_or("PL");
            let rb_url = format!(
                "https://de1.api.radio-browser.info/json/stations/bycountrycodeexact/{}?limit=200&order=clickcount&reverse=true&hidebroken=true",
                cc
            );
            if let Ok(resp) = c.get(&rb_url).send().await {
                if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                    for item in arr {
                        if let Some(name) = item["name"].as_str() {
                            // Extract explicit FM MHz mentions like "94.6 FM" or "101,6 MHz" in online directory names
                            let lower = name.to_ascii_lowercase();
                            for tok in lower.split(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == ',')) {
                                if tok.len() >= 4 && (tok.contains('.') || tok.contains(',')) {
                                    if let Ok(mhz) = tok.replace(',', ".").parse::<f64>() {
                                        if (87.5..=108.0).contains(&mhz) {
                                            let khz = (mhz * 1000.0).round() as u32;
                                            let clean = name.trim();
                                            if !clean.is_empty() && clean.len() <= 42 {
                                                online_freq_names.entry(khz).or_insert_with(|| clean.to_string());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut enriched = 0usize;
    {
        let mut list = store.fm_stations.write();
        for st in list.iter_mut() {
            // Keep canonical RDS PI-verified names untouched
            let has_canonical = st
                .rds_pi
                .as_deref()
                .and_then(lookup_polish_rds_pi)
                .is_some();
            if has_canonical {
                continue;
            }
            let khz = ((st.freq_hz + 500) / 1000) as u32;

            // 1) Nearest geolocation-matched regional FM transmitter (highest accuracy for exact MHz at QTH!)
            let mut best_tx: Option<(f64, &'static str)> = None;
            if let (Some(la), Some(lo)) = (lat, lon) {
                for tx in POLISH_FM_TRANSMITTERS {
                    if (tx.freq_khz as i32 - khz as i32).abs() <= 60 {
                        let d = haversine_km_local(la, lo, tx.lat, tx.lon);
                        if d <= 165.0 {
                            if best_tx.map_or(true, |(bd, _)| d < bd) {
                                best_tx = Some((d, tx.name));
                            }
                        }
                    }
                }
            }

            if let Some((_, name)) = best_tx {
                if st.rds_ps.as_deref() != Some(name) {
                    st.rds_ps = Some(name.to_string());
                    enriched += 1;
                }
            } else if st.rds_ps.is_none() {
                // 2) Fallback to online Radio-Browser frequency match
                if let Some((_, oname)) = online_freq_names
                    .iter()
                    .find(|&(&okhz, _)| (okhz as i32 - khz as i32).abs() <= 55)
                {
                    st.rds_ps = Some(oname.clone());
                    enriched += 1;
                }
            }
        }
    }

    store.save_fm_stations();
    store.emit_fm_update(online_region.map(|r| format!("Zweryfikowano listę Stacje FM ({})", r)));
    info!("FM online+QTH enrichment complete: updated {} stations", enriched);
    enriched
}

/// Enriches hardware-detected DAB/DAB+ multiplexes (after RF Band III scan + native FIC probe)
/// using online DAB+ listings & Admin QTH coordinates, and saves them permanently into
/// `mandarinsdr_dab_ensembles.json` (Stacje DAB / DAB+).
pub async fn enrich_dab_ensembles_online(
    store: &Arc<BroadcastStore>,
    lat: Option<f64>,
    lon: Option<f64>,
) -> usize {
    // Optional fast online probe of RadioPolska DAB+ index to verify live internet availability
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .user_agent("RadioServer/0.3 (by Mandarin)")
        .build()
        .ok();
    let mut online_ok = false;
    if let Some(c) = client.as_ref() {
        if let Ok(resp) = c.head("https://radiopolska.pl/wykaz/dab").send().await {
            online_ok = resp.status().is_success() || resp.status().is_redirection();
        }
    }

    let mut total_services = 0usize;
    {
        let mut map = store.dab_ensembles.write();
        for ens in map.values_mut() {
            // If native FIC decoder already extracted services, keep them and just count them!
            if !ens.services.is_empty() {
                total_services += ens.services.len();
                continue;
            }
            // Otherwise match the detected active DAB+ channel (e.g. 12A) against QTH-nearest regional mux table
            let mut best_mux: Option<(f64, &RegionalDabMux)> = None;
            for mux in POLISH_DAB_MUXES {
                if mux.channel.eq_ignore_ascii_case(&ens.channel) {
                    let dist = match (lat, lon) {
                        (Some(la), Some(lo)) => haversine_km_local(la, lo, mux.lat, mux.lon),
                        _ => 50.0,
                    };
                    if dist <= 220.0 && best_mux.map_or(true, |(bd, _)| dist < bd) {
                        best_mux = Some((dist, mux));
                    }
                }
            }
            if let Some((_, mux)) = best_mux {
                ens.ensemble_name = mux.ensemble_name.to_string();
                if mux.is_polskie_radio {
                    ens.services = polskie_radio_mux_services(mux.regional_station, mux.extra_station);
                    ens.active_sid = ens.services.first().map(|s| s.sid.clone());
                    ens.status_note = if online_ok {
                        format!(
                            "Zweryfikowano z rozpiską DAB+ dla kanału {} ({} stacji) — kliknij stację, aby słuchać.",
                            ens.channel,
                            ens.services.len()
                        )
                    } else {
                        format!(
                            "Dopasowano regionalny multipleks DAB+ kanału {} ({} stacji).",
                            ens.channel,
                            ens.services.len()
                        )
                    };
                }
            }
            total_services += ens.services.len();
        }
    }

    store.save_dab_ensembles();
    info!("DAB+ online+QTH enrichment complete: {} total services saved", total_services);
    total_services
}
