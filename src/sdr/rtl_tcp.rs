//! Async `rtl_tcp` network backend (compatible with Osmocom `rtl_tcp` on Windows & Linux/Pi).

use anyhow::{Context, Result};
use parking_lot::RwLock;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

use crate::config::HardwareModel;
use crate::sdr::{
    DirectSamplingMode, HardwareCommand, HardwareState, IqBlock, RfBandPath, TunerChip,
    R820T_GAINS_TENTHS_DB,
};

pub struct RtlTcpBackend {
    addr: String,
    stream: TcpStream,
    device_name: String,
    tuner_chip: TunerChip,
    is_blog_v4: bool,
    v4_notch_filter: bool,
    center_freq_hz: u64,
    sample_rate: u32,
    gain_auto: bool,
    gain_tenths_db: i32,
    ppm: i32,
    direct_sampling: DirectSamplingMode,
    direct_sampling_active: bool,
    bias_tee: bool,
    rtl_agc: bool,
}

impl RtlTcpBackend {
    pub async fn connect(addr: &str, init_freq: u64, init_rate: u32) -> Result<Self> {
        let mut stream = TcpStream::connect(addr)
            .await
            .with_context(|| format!("Failed to connect to rtl_tcp at {}", addr))?;
        let _ = stream.set_nodelay(true);

        // Read 12-byte dongle info header ("RTL0" + tuner_type u32 + gain_count u32)
        let mut hdr = [0u8; 12];
        stream
            .read_exact(&mut hdr)
            .await
            .context("Failed to read rtl_tcp 12-byte header")?;

        let tuner_type = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let (tuner_name, tuner_chip, is_blog_v4) = match tuner_type {
            1 => ("E4000", TunerChip::R820T2, false),
            2 => ("FC0012", TunerChip::R820T2, false),
            3 => ("FC0013", TunerChip::R820T2, false),
            4 => ("FC2580", TunerChip::R820T2, false),
            5 => ("R820T/R820T2 (V3)", TunerChip::R820T2, false),
            6 => ("R828D (Blog V4)", TunerChip::R828D, true),
            _ => ("Unknown", TunerChip::R820T2, false),
        };
        let device_name = format!("rtl_tcp @ {} (Tuner: {})", addr, tuner_name);
        info!("Connected to {}", device_name);

        let mut backend = Self {
            addr: addr.to_string(),
            stream,
            device_name,
            tuner_chip,
            is_blog_v4,
            v4_notch_filter: true,
            center_freq_hz: init_freq,
            sample_rate: init_rate,
            gain_auto: true,
            gain_tenths_db: 297,
            ppm: 0,
            direct_sampling: DirectSamplingMode::AutoHf,
            direct_sampling_active: false,
            bias_tee: false,
            rtl_agc: false,
        };

        let clamped_init = init_freq.clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ);
        backend.center_freq_hz = clamped_init;
        backend.send_cmd(0x02, init_rate).await?;
        backend
            .send_cmd(0x01, clamped_init.min(u32::MAX as u64) as u32)
            .await?;
        backend.send_cmd(0x03, 0).await?; // Auto gain
        Ok(backend)
    }

    async fn send_cmd(&mut self, cmd: u8, param: u32) -> Result<()> {
        let mut buf = [0u8; 5];
        buf[0] = cmd;
        buf[1..5].copy_from_slice(&param.to_be_bytes());
        self.stream.write_all(&buf).await?;
        Ok(())
    }

    async fn apply_command(&mut self, cmd: HardwareCommand) -> Result<()> {
        match cmd {
            HardwareCommand::SetCenterFreq(f) => {
                self.center_freq_hz =
                    f.clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ);
                if self.direct_sampling == DirectSamplingMode::AutoHf {
                    let want_q = self.center_freq_hz < 24_000_000;
                    if want_q != self.direct_sampling_active {
                        self.direct_sampling_active = want_q;
                        self.send_cmd(0x09, if want_q { 2 } else { 0 }).await?;
                    }
                }
                self.send_cmd(0x01, self.center_freq_hz.min(u32::MAX as u64) as u32)
                    .await?;
            }
            HardwareCommand::SetSampleRate(r) => {
                self.sample_rate = r.clamp(225_001, 3_200_000);
                self.send_cmd(0x02, self.sample_rate).await?;
            }
            HardwareCommand::SetGainAuto(auto) => {
                self.gain_auto = auto;
                self.send_cmd(0x03, if auto { 0 } else { 1 }).await?;
                if !auto {
                    self.send_cmd(0x04, self.gain_tenths_db as u32).await?;
                }
            }
            HardwareCommand::SetGainTenthsDb(g) => {
                self.gain_auto = false;
                self.gain_tenths_db = g;
                self.send_cmd(0x03, 1).await?;
                self.send_cmd(0x04, g as u32).await?;
            }
            HardwareCommand::SetPpm(p) => {
                self.ppm = p.clamp(-500, 500);
                self.send_cmd(0x05, self.ppm as i32 as u32).await?;
            }
            HardwareCommand::SetDirectSampling(m) => {
                self.direct_sampling = m;
                let code = match m {
                    DirectSamplingMode::Off => 0,
                    DirectSamplingMode::IBranch => 1,
                    DirectSamplingMode::QBranch => 2,
                    DirectSamplingMode::AutoHf => {
                        if self.center_freq_hz < 24_000_000 { 2 } else { 0 }
                    }
                };
                self.direct_sampling_active = code > 0;
                self.send_cmd(0x09, code).await?;
            }
            HardwareCommand::SetBiasTee(on) => {
                self.bias_tee = on;
                self.send_cmd(0x0e, if on { 1 } else { 0 }).await?;
            }
            HardwareCommand::SetRtlAgc(on) => {
                self.rtl_agc = on;
                self.send_cmd(0x08, if on { 1 } else { 0 }).await?;
            }
            HardwareCommand::SetV4NotchFilter(on) => {
                self.v4_notch_filter = on;
            }
        }
        Ok(())
    }

    fn snapshot_state(&self, dropped_blocks: u64, blocks_per_sec: f32) -> HardwareState {
        let upconv = self.is_blog_v4 && self.center_freq_hz < 28_800_000;
        let path = if self.is_blog_v4 {
            if upconv {
                RfBandPath::V4HfUpconverter
            } else if self.center_freq_hz < 250_000_000 {
                RfBandPath::V4VhfCable1
            } else {
                RfBandPath::V4UhfAir
            }
        } else if self.direct_sampling_active {
            RfBandPath::V3DirectSamplingQ
        } else {
            RfBandPath::QuadratureR820T2
        };
        HardwareState {
            connected: true,
            error_message: None,
            backend: format!("rtl_tcp ({})", self.addr),
            device_name: self.device_name.clone(),
            detected_model: if self.is_blog_v4 {
                HardwareModel::BlogV4
            } else {
                HardwareModel::BlogV3
            },
            tuner_chip: self.tuner_chip,
            rf_band_path: path,
            is_blog_v4: self.is_blog_v4,
            v4_upconverter_active: upconv,
            v4_notch_filter: self.v4_notch_filter,
            center_freq_hz: self.center_freq_hz,
            sample_rate: self.sample_rate,
            gain_auto: self.gain_auto,
            gain_tenths_db: self.gain_tenths_db,
            ppm: self.ppm,
            direct_sampling: self.direct_sampling,
            direct_sampling_active: self.direct_sampling_active,
            bias_tee: self.bias_tee,
            rtl_agc: self.rtl_agc,
            available_gains_tenths_db: R820T_GAINS_TENTHS_DB.to_vec(),
            dropped_blocks,
            blocks_per_sec,
        }
    }

    pub async fn run_loop(
        mut self,
        mut cmd_rx: mpsc::Receiver<HardwareCommand>,
        iq_tx: broadcast::Sender<IqBlock>,
        shared_state: Arc<RwLock<HardwareState>>,
    ) {
        const BLOCK_BYTES: usize = 65_536;
        let mut seq: u64 = 0;
        let mut stat_blocks: u32 = 0;
        let mut stat_start = Instant::now();
        let mut buf = vec![0u8; BLOCK_BYTES];

        *shared_state.write() = self.snapshot_state(0, 0.0);

        loop {
            tokio::select! {
                biased;
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(cmd) => {
                            if let Err(e) = self.apply_command(cmd).await {
                                warn!("rtl_tcp command failed: {}", e);
                            }
                            let bps = shared_state.read().blocks_per_sec;
                            *shared_state.write() = self.snapshot_state(0, bps);
                        }
                        None => break,
                    }
                }
                res = self.stream.read_exact(&mut buf) => {
                    match res {
                        Ok(_) => {
                            seq += 1;
                            stat_blocks += 1;
                            let block = IqBlock {
                                samples: Arc::new(buf.clone()),
                                center_freq_hz: self.center_freq_hz,
                                sample_rate: self.sample_rate,
                                seq,
                            };
                            let _ = iq_tx.send(block);
                            let elapsed = stat_start.elapsed().as_secs_f32();
                            if elapsed >= 1.0 {
                                let bps = stat_blocks as f32 / elapsed;
                                stat_blocks = 0;
                                stat_start = Instant::now();
                                *shared_state.write() = self.snapshot_state(0, bps);
                            }
                        }
                        Err(e) => {
                            warn!("rtl_tcp stream disconnected: {}", e);
                            break;
                        }
                    }
                }
            }
        }
    }
}
