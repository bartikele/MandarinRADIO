//! Native Pure-Rust SSTV (Slow-Scan Television) Image Decoder.
//!
//! Powered by `slowrx` (pure-Rust port of OH2EIQ's `slowrx`), supporting ALL major amateur & ISS modes:
//! - **PD120 / PD180 / PD240** (ISS ARISS!)
//! - **Martin 1 / Martin 2** (20m/40m European HF standard)
//! - **Scottie 1 / Scottie 2 / Scottie DX** (HF worldwide)
//! - **Robot 36 / Robot 72 / Robot 24 / Robot B&W 8/12/24**
//! - **Wraase SC-2 120 / 180**
//!
//! Runs `SstvDecoder::new(48_000)` on a dedicated non-blocking background worker thread, encodes
//! completed RGB images to lossless PNG (`data:image/png;base64,...`), and streams live status &
//! decoded images to MandarinSDR's web viewer!

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use slowrx::{for_mode, SstvDecoder, SstvEvent, SstvImage, SstvMode};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SstvDecodedImage {
    pub id: String,
    pub mode_name: String,
    pub short_name: String,
    pub width: u32,
    pub height: u32,
    pub quality_pct: u8,
    pub freq_hz: u64,
    pub timestamp_ms: u64,
    pub png_data_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SstvStatusUpdate {
    pub state: String, // "idle" | "receiving" | "complete"
    pub mode_name: String,
    pub shift_hz: f32,
    pub progress_pct: u8,
    pub detail: String,
}

pub enum SstvOutput {
    Status(SstvStatusUpdate),
    Image(SstvDecodedImage),
}

enum WorkerCmd {
    Audio { samples: Vec<f32>, freq_hz: u64 },
    Reset,
}

pub struct SstvNativeDecoder {
    tx: Sender<WorkerCmd>,
    rx: Receiver<SstvOutput>,
    acc: Vec<f32>,
    receiving_active: bool,
}

impl SstvNativeDecoder {
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (out_tx, out_rx) = mpsc::channel::<SstvOutput>();

        std::thread::Builder::new()
            .name("mandarin-sstv-rx".to_string())
            .spawn(move || {
                let mut dec = match SstvDecoder::new(48_000) {
                    Ok(d) => d,
                    Err(_) => return,
                };
                let mut active_mode: Option<SstvMode> = None;
                let mut rx_samples: usize = 0;
                let mut target_samples: usize = 0;
                let mut last_pct: u8 = 0;
                let mut img_seq: u64 = 1;

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        WorkerCmd::Reset => {
                            dec.reset();
                            active_mode = None;
                            rx_samples = 0;
                            target_samples = 0;
                            last_pct = 0;
                        }
                        WorkerCmd::Audio { samples, freq_hz } => {
                            if active_mode.is_some() && target_samples > 0 {
                                rx_samples += samples.len();
                                let pct = ((rx_samples as f32 / target_samples as f32) * 98.0)
                                    .clamp(1.0, 98.0) as u8;
                                if pct >= last_pct.saturating_add(4) {
                                    last_pct = pct;
                                    let m = for_mode(active_mode.unwrap());
                                    let _ = out_tx.send(SstvOutput::Status(SstvStatusUpdate {
                                        state: "receiving".to_string(),
                                        mode_name: m.name.to_string(),
                                        shift_hz: 0.0,
                                        progress_pct: pct,
                                        detail: format!("Odbiór linii {} ({}%)...", m.name, pct),
                                    }));
                                }
                            }

                            let events = dec.process(&samples);
                            for ev in events {
                                match ev {
                                    SstvEvent::VisDetected {
                                        mode,
                                        hedr_shift_hz,
                                        ..
                                    }
                                    | SstvEvent::VisFallback {
                                        mode,
                                        hedr_shift_hz,
                                        ..
                                    } => {
                                        let spec = for_mode(mode);
                                        active_mode = Some(mode);
                                        rx_samples = 0;
                                        last_pct = 0;
                                        let est_sec = estimate_mode_duration_sec(mode);
                                        target_samples = (est_sec * 48_000.0) as usize;
                                        let _ = out_tx.send(SstvOutput::Status(SstvStatusUpdate {
                                            state: "receiving".to_string(),
                                            mode_name: spec.name.to_string(),
                                            shift_hz: hedr_shift_hz as f32,
                                            progress_pct: 2,
                                            detail: format!(
                                                "Wykryto nagłówek VIS: {} ({}×{}, shift {:+.0} Hz) — dekodowanie obrazu (~{:.0}s)...",
                                                spec.name,
                                                spec.line_pixels,
                                                spec.image_lines * spec.line_height,
                                                hedr_shift_hz,
                                                est_sec
                                            ),
                                        }));
                                    }
                                    SstvEvent::SyncStart { mode, .. } => {
                                        let spec = for_mode(mode);
                                        active_mode = Some(mode);
                                        rx_samples = 0;
                                        last_pct = 0;
                                        let est_sec = estimate_mode_duration_sec(mode);
                                        target_samples = (est_sec * 48_000.0) as usize;
                                        let _ = out_tx.send(SstvOutput::Status(SstvStatusUpdate {
                                            state: "receiving".to_string(),
                                            mode_name: spec.name.to_string(),
                                            shift_hz: 0.0,
                                            progress_pct: 5,
                                            detail: format!(
                                                "Synchronizacja linii {} — trwa odbiór obrazu...",
                                                spec.name
                                            ),
                                        }));
                                    }
                                    SstvEvent::ImageComplete {
                                        image,
                                        sync_quality,
                                        ..
                                    } => {
                                        active_mode = None;
                                        rx_samples = 0;
                                        target_samples = 0;
                                        last_pct = 0;

                                        let spec = for_mode(image.mode);
                                        let quality_pct =
                                            (sync_quality.value() * 100.0).round().clamp(0.0, 100.0)
                                                as u8;

                                        // Filter pure-noise false VIS triggers (< 12% sync quality)
                                        if sync_quality.value() < 0.12 {
                                            let _ = out_tx.send(SstvOutput::Status(
                                                SstvStatusUpdate {
                                                    state: "idle".to_string(),
                                                    mode_name: spec.name.to_string(),
                                                    shift_hz: 0.0,
                                                    progress_pct: 0,
                                                    detail: format!(
                                                        "Odrzucono zaszumiony obraz {} (sync {}%) — nasłuchiwanie VIS...",
                                                        spec.name, quality_pct
                                                    ),
                                                },
                                            ));
                                            continue;
                                        }

                                        if let Some((w, h, png_data_url)) =
                                            encode_sstv_image_to_png_data_url(&image)
                                        {
                                            let now_ms = SystemTime::now()
                                                .duration_since(UNIX_EPOCH)
                                                .map(|d| d.as_millis() as u64)
                                                .unwrap_or(0);
                                            let id = format!("sstv-{}-{}", now_ms, img_seq);
                                            img_seq += 1;
                                            let decoded_img = SstvDecodedImage {
                                                id,
                                                mode_name: spec.name.to_string(),
                                                short_name: spec.short_name.to_string(),
                                                width: w,
                                                height: h,
                                                quality_pct,
                                                freq_hz,
                                                timestamp_ms: now_ms,
                                                png_data_url,
                                            };
                                            let _ = out_tx.send(SstvOutput::Status(
                                                SstvStatusUpdate {
                                                    state: "complete".to_string(),
                                                    mode_name: spec.name.to_string(),
                                                    shift_hz: 0.0,
                                                    progress_pct: 100,
                                                    detail: format!(
                                                        "Odebrano obraz {} ({}×{}, jakość sync {}%)",
                                                        spec.name, w, h, quality_pct
                                                    ),
                                                },
                                            ));
                                            let _ = out_tx.send(SstvOutput::Image(decoded_img));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        Self {
            tx: cmd_tx,
            rx: out_rx,
            acc: Vec::with_capacity(4800),
            receiving_active: false,
        }
    }

    pub fn reset(&mut self) {
        self.acc.clear();
        self.receiving_active = false;
        let _ = self.tx.send(WorkerCmd::Reset);
        while self.rx.try_recv().is_ok() {}
    }

    pub fn is_receiving(&self) -> bool {
        self.receiving_active
    }

    /// Feeds 48 kSPS audio into the background `slowrx` worker in 100 ms chunks (4800 samples)
    /// and collects any completed status updates or decoded PNG images.
    pub fn process(&mut self, audio_48k: &[f32], freq_hz: u64) -> Vec<SstvOutput> {
        self.acc.extend_from_slice(audio_48k);
        if self.acc.len() >= 4_800 {
            let chunk = std::mem::replace(&mut self.acc, Vec::with_capacity(4_800));
            let _ = self.tx.send(WorkerCmd::Audio {
                samples: chunk,
                freq_hz,
            });
        }

        let mut updates = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            if let SstvOutput::Status(ref st) = ev {
                self.receiving_active = st.state == "receiving";
            }
            updates.push(ev);
        }
        updates
    }
}

fn estimate_mode_duration_sec(mode: SstvMode) -> f32 {
    match mode {
        SstvMode::Pd120 => 126.0,
        SstvMode::Pd180 => 187.0,
        SstvMode::Pd240 => 248.0,
        SstvMode::Robot24 => 24.0,
        SstvMode::Robot36 => 36.0,
        SstvMode::Robot72 => 72.0,
        SstvMode::Robot24Bw => 24.0,
        SstvMode::Robot12Bw => 12.0,
        SstvMode::Robot8Bw => 8.0,
        SstvMode::Scottie1 => 110.0,
        SstvMode::Scottie2 => 71.0,
        SstvMode::ScottieDx => 269.0,
        SstvMode::Martin1 => 114.0,
        SstvMode::Martin2 => 58.0,
        SstvMode::Wraase120 => 120.0,
        SstvMode::Wraase180 => 180.0,
        _ => 60.0,
    }
}

/// Encodes a decoded `slowrx::SstvImage` (applying `line_height` vertical stretch for Robot 8/12 B&W)
/// into a compact lossless PNG Data URL (`data:image/png;base64,...`).
pub fn encode_sstv_image_to_png_data_url(image: &SstvImage) -> Option<(u32, u32, String)> {
    let spec = for_mode(image.mode);
    let w = image.width;
    let lh = spec.line_height.max(1);
    let h = image.height * lh;
    if w == 0 || h == 0 || image.pixels.len() < (w * image.height) as usize {
        return None;
    }

    let mut raw_rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..image.height {
        let row_start = (y * w) as usize;
        let row_slice = &image.pixels[row_start..row_start + w as usize];
        for _dup in 0..lh {
            for px in row_slice {
                raw_rgb.push(px[0]);
                raw_rgb.push(px[1]);
                raw_rgb.push(px[2]);
            }
        }
    }

    let mut png_bytes = Vec::with_capacity(raw_rgb.len() / 2);
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, w, h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&raw_rgb).ok()?;
    }

    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    Some((w, h, format!("data:image/png;base64,{}", b64)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    /// Synthesizes a clean Robot 8 B/W SSTV transmission (VIS 0x02, ~8 s @ 48 kHz)
    /// and verifies end-to-end VIS detection + image decode + PNG Base64 serialization!
    #[test]
    fn test_sstv_robot8_end_to_end_vis_and_png_decode() {
        let sr = 48_000.0f64;
        let mut phase = 0.0f64;
        let mut audio = Vec::<f32>::with_capacity(48_000 * 11);

        let push_tone = |freq_hz: f64, dur_sec: f64, ph: &mut f64, buf: &mut Vec<f32>| {
            let n = (dur_sec * sr).round() as usize;
            let step = TAU * freq_hz / sr;
            for _ in 0..n {
                buf.push((ph.sin() * 0.65) as f32);
                *ph = (*ph + step) % TAU;
            }
        };

        // 0.3s lead-in silence
        push_tone(0.0, 0.3, &mut phase, &mut audio);

        // Standard SSTV VIS Header for Robot 8 B/W (VIS code = 0x02 = 0b0000010, even parity = 1)
        // Leader 1900 Hz (300ms) -> Break 1200 Hz (10ms) -> Leader 1900 Hz (300ms) -> Start bit 1200 Hz (30ms)
        push_tone(1900.0, 0.300, &mut phase, &mut audio);
        push_tone(1200.0, 0.010, &mut phase, &mut audio);
        push_tone(1900.0, 0.300, &mut phase, &mut audio);
        push_tone(1200.0, 0.030, &mut phase, &mut audio);
        // 7 VIS bits LSB-first + even parity bit (1100 Hz = '1', 1300 Hz = '0', 30 ms each)
        let vis_code: u8 = 0x02;
        let parity = (vis_code.count_ones() & 1) as u8;
        let vis8 = vis_code | (parity << 7);
        for b in 0..8 {
            let f = if ((vis8 >> b) & 1) != 0 { 1100.0 } else { 1300.0 };
            push_tone(f, 0.030, &mut phase, &mut audio);
        }
        // Stop bit 1200 Hz (30 ms)
        push_tone(1200.0, 0.030, &mut phase, &mut audio);

        // 120 scanlines of Robot 8 B/W: 10 ms sync (1200 Hz) + 56 ms video (1500..2300 Hz gradient)
        for line in 0..120 {
            push_tone(1200.0, 0.010, &mut phase, &mut audio);
            let n_vid = (0.056 * sr).round() as usize;
            for x in 0..n_vid {
                let frac = x as f64 / n_vid as f64;
                // Checkerboard / bar gradient
                let lum = if ((line / 15) + (x / (n_vid / 4))) % 2 == 0 {
                    0.85
                } else {
                    0.15 + 0.3 * frac
                };
                let f = 1500.0 + lum * 800.0;
                audio.push((phase.sin() * 0.65) as f32);
                phase = (phase + TAU * f / sr) % TAU;
            }
        }
        // Trailing silence so slowrx flushes the final frame
        push_tone(0.0, 0.5, &mut phase, &mut audio);

        let mut dec = SstvDecoder::new(48_000).expect("SstvDecoder init");
        let mut saw_vis = false;
        let mut decoded_img: Option<SstvImage> = None;

        for chunk in audio.chunks(4_800) {
            for ev in dec.process(chunk) {
                match ev {
                    SstvEvent::VisDetected { mode, .. } => {
                        assert_eq!(mode, SstvMode::Robot8Bw);
                        saw_vis = true;
                    }
                    SstvEvent::ImageComplete { image, sync_quality, .. } => {
                        assert!(
                            !sync_quality.looks_like_noise(),
                            "Expected clean sync quality, got {}",
                            sync_quality.value()
                        );
                        decoded_img = Some(image);
                    }
                    _ => {}
                }
            }
        }

        assert!(saw_vis, "SstvDecoder failed to detect Robot 8 B/W VIS header!");
        let img = decoded_img.expect("SstvDecoder failed to emit ImageComplete!");
        let (w, h, url) = encode_sstv_image_to_png_data_url(&img).expect("PNG encode failed");
        assert!(w >= 160 && h >= 120, "Unexpected PNG dimensions {}x{}", w, h);
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(url.len() > 500, "PNG data URL suspiciously small ({})", url.len());
    }
}
