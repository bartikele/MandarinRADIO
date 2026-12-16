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

use rustfft::num_complex::Complex32;
use serde::Serialize;
use std::path::PathBuf;
use std::process::Stdio;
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
}

const KNOWN_TOOLS: &[(&str, &str, &str)] = &[
    ("freedv_rx", "FreeDV (700D/700E/1600/2020)", "Build codec2 (apt install codec2 / freedv)"),
    ("rade_rx", "RADE-L / RADE-U (FreeDV Radio Autoencoder)", "Install drowe67/radae (Python/C RADE v1)"),
    ("m17-demod", "M17 Digital Voice (Codec2 audio)", "Install m17-cxx-demod (github.com/mobilinkd/m17-cxx-demod)"),
    ("tetra-rx", "TETRA Trunked Radio Voice", "Install osmo-tetra / tetra-kit"),
    ("dsd-fme", "YSF / D-Star / P25 / NXDN", "Install lwvmobile/dsd-fme (Windows & Pi 4 builds)"),
    ("dream", "DRM (Digital Radio Mondiale)", "Install dream DRM receiver CLI"),
    ("nrsc5", "HDR / HD Radio (NRSC-5 IBOC)", "Install theori-io/nrsc5 (Windows & Pi 4)"),
    ("jt9", "FT8 / FT4 / JS8 / DIG", "Install WSJT-X (includes jt9 & wsprd)"),
    ("wsprd", "WSPR Weak-Signal", "Install WSJT-X (includes wsprd)"),
    ("dump1090", "ADS-B 1090 MHz Aircraft", "apt install dump1090-fa / readsb"),
];

pub fn find_binary(name: &str) -> Option<PathBuf> {
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{}.exe", name), name.to_string()]
    } else {
        vec![name.to_string()]
    };

    // 1. Check local ./decoders/ directory first
    for cand in &candidates {
        let local = PathBuf::from("decoders").join(cand);
        if local.is_file() {
            return Some(local);
        }
    }

    // 2. Check system PATH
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
    KNOWN_TOOLS
        .iter()
        .map(|&(tool, modes, hint)| {
            let found = find_binary(tool);
            DecoderStatus {
                tool,
                modes,
                available: found.is_some(),
                resolved_path: found.map(|p| p.to_string_lossy().to_string()),
                install_hint: hint,
            }
        })
        .collect()
}

pub struct ExternalDecoderBridge {
    in_tx: Option<mpsc::Sender<Vec<u8>>>,
    out_audio_rx: Option<mpsc::Receiver<Vec<i16>>>,
    out_msg_rx: Option<mpsc::Receiver<DigitalMessage>>,
    active_tool: Option<String>,
    expects_iq: bool,
}

impl ExternalDecoderBridge {
    pub fn new() -> Self {
        Self {
            in_tx: None,
            out_audio_rx: None,
            out_msg_rx: None,
            active_tool: None,
            expects_iq: false,
        }
    }

    pub fn stop(&mut self) {
        self.in_tx = None;
        self.out_audio_rx = None;
        self.out_msg_rx = None;
        self.active_tool = None;
    }

    pub fn try_start(&mut self, mode: DemodMode, tool: &str) -> bool {
        self.stop();
        let Some(bin_path) = find_binary(tool) else {
            return false;
        };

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
        msgs_out: &mut Vec<DigitalMessage>,
    ) -> Option<Vec<i16>> {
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
