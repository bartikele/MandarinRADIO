//! Built-in Multi-Client `rtl_tcp` Relay Server (Osmocom `rtl_tcp` compatible)
//! with Wi-Fi Jitter-Buffer, Kernel `SO_SNDBUF` Tuning, and Zero-Copy Vectored Coalescing.
//!
//! Designed for smooth, stutter-free I/Q streaming over Wi-Fi and LAN to SDR#, SDR++,
//! GQRX, CubicSDR, OpenWebRX, `rtl_fm`, or another MandarinSDR instance.

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::IoSlice;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{broadcast, mpsc, Notify};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::sdr::{
    DirectSamplingMode, HardwareCommand, HardwareState, IqBlock, R820T_GAINS_TENTHS_DB,
};

/// Standard Osmocom `rtl_tcp` tuner ID (5 = R820T/R820T2, identical 29-step gain table as R828D
/// and universally accepted by ALL versions of SDR#, SDR++, GQRX, CubicSDR, and OpenWebRX;
/// Blog V4 R828D HF upconverter & notch filter are handled transparently server-side!).
const RTLSDR_TUNER_R820T: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RtlTcpTuning {
    pub profile: String,     // "wifi" | "wifi_weak" | "lan" | "custom"
    pub buffer_mb: u32,      // 2..=32 MB per-client user-space jitter ring buffer
    pub sndbuf_kb: u32,      // 128..=4096 KB kernel TCP SO_SNDBUF
    pub coalesce_kb: u32,    // 64..=512 KB vectored write batching
    pub nodelay: bool,       // false = smooth Wi-Fi A-MPDU aggregation, true = min latency LAN
}

impl Default for RtlTcpTuning {
    fn default() -> Self {
        Self::from_profile("wifi")
    }
}

impl RtlTcpTuning {
    pub fn from_profile(profile: &str) -> Self {
        match profile.to_ascii_lowercase().as_str() {
            "lan" => Self {
                profile: "lan".to_string(),
                buffer_mb: 2,
                sndbuf_kb: 1024,
                coalesce_kb: 64,
                nodelay: true,
            },
            "wifi_weak" => Self {
                profile: "wifi_weak".to_string(),
                buffer_mb: 16,
                sndbuf_kb: 4096,
                coalesce_kb: 512,
                nodelay: false,
            },
            _ => Self {
                profile: "wifi".to_string(),
                buffer_mb: 8,
                sndbuf_kb: 2048,
                coalesce_kb: 256,
                nodelay: false,
            },
        }
    }

    pub fn sanitized(mut self) -> Self {
        self.buffer_mb = self.buffer_mb.clamp(2, 32);
        self.sndbuf_kb = self.sndbuf_kb.clamp(128, 4096);
        self.coalesce_kb = self.coalesce_kb.clamp(64, 512);
        if self.profile.is_empty() {
            self.profile = "wifi".to_string();
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RtlTcpClientStat {
    pub addr: String,
    pub throughput_mbps: f32,
    pub buffer_fill_pct: u8,
    pub dropped_blocks: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RtlTcpServerStatus {
    pub enabled: bool,
    pub running: bool,
    pub bind_ip: String,
    pub port: u16,
    pub allow_control: bool,
    pub lan_ip: String,
    pub connect_hint: String,
    pub connected_clients: usize,
    pub clients: Vec<String>,
    pub client_stats: Vec<RtlTcpClientStat>,
    pub tuning: RtlTcpTuning,
    pub current_sample_rate: u32,
    pub expected_mbps: f32,
    pub last_error: Option<String>,
}

impl Default for RtlTcpServerStatus {
    fn default() -> Self {
        let lan_ip = detect_lan_ip();
        Self {
            enabled: false,
            running: false,
            bind_ip: "0.0.0.0".to_string(),
            port: 1234,
            allow_control: true,
            connect_hint: format!("{}:1234", lan_ip),
            lan_ip,
            connected_clients: 0,
            clients: Vec::new(),
            client_stats: Vec::new(),
            tuning: RtlTcpTuning::default(),
            current_sample_rate: 2_048_000,
            expected_mbps: 32.77,
            last_error: None,
        }
    }
}

/// Queries the OS routing table (without transmitting any packets) to discover the
/// primary LAN IPv4 address so users get a ready-to-copy `<IP>:<port>` address.
pub fn detect_lan_ip() -> String {
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("1.1.1.1:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip().to_string();
                if !ip.starts_with("0.") {
                    return ip;
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

pub type RemoteTuneCallback = Arc<dyn Fn(u64) + Send + Sync>;

/// Hot-reloadable `rtl_tcp` TCP server manager with Wi-Fi optimization.
pub struct RtlTcpServerManager {
    iq_tx: broadcast::Sender<IqBlock>,
    hw_state: Arc<RwLock<HardwareState>>,
    hw_cmd_tx: Arc<RwLock<mpsc::Sender<HardwareCommand>>>,
    on_remote_tune: Option<RemoteTuneCallback>,
    status: Arc<RwLock<RtlTcpServerStatus>>,
    active_flag: Arc<AtomicBool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
    client_tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl RtlTcpServerManager {
    pub fn new(
        iq_tx: broadcast::Sender<IqBlock>,
        hw_state: Arc<RwLock<HardwareState>>,
        hw_cmd_tx: Arc<RwLock<mpsc::Sender<HardwareCommand>>>,
        on_remote_tune: Option<RemoteTuneCallback>,
    ) -> Self {
        Self {
            iq_tx,
            hw_state,
            hw_cmd_tx,
            on_remote_tune,
            status: Arc::new(RwLock::new(RtlTcpServerStatus::default())),
            active_flag: Arc::new(AtomicBool::new(false)),
            accept_task: Mutex::new(None),
            client_tasks: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn status(&self) -> RtlTcpServerStatus {
        let sr = self.hw_state.read().sample_rate;
        let mut st = self.status.read().clone();
        st.current_sample_rate = sr;
        // Raw 8-bit I/Q = 2 bytes/sample = 16 bits/sample
        st.expected_mbps = (sr as f32 * 16.0) / 1_000_000.0;
        st
    }

    pub fn active_flag(&self) -> Arc<AtomicBool> {
        self.active_flag.clone()
    }

    pub fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::Relaxed)
    }

    pub fn stop_tasks(&self) {
        if let Some(h) = self.accept_task.lock().take() {
            h.abort();
        }
        let mut clients = self.client_tasks.lock();
        for h in clients.drain(..) {
            h.abort();
        }
    }

    /// Starts, stops, or rebinds the `rtl_tcp` TCP server live with updated Wi-Fi / TCP tuning.
    pub async fn reconfigure(
        &self,
        enabled: bool,
        bind_ip: &str,
        port: u16,
        allow_control: bool,
        tuning: RtlTcpTuning,
    ) -> RtlTcpServerStatus {
        let tuning = tuning.sanitized();
        let was_running = self.status.read().running;
        self.stop_tasks();
        if was_running {
            tokio::time::sleep(Duration::from_millis(45)).await;
        }

        let clean_ip = if bind_ip.trim().is_empty() {
            "0.0.0.0".to_string()
        } else {
            bind_ip.trim().to_string()
        };
        let lan_ip = detect_lan_ip();
        let display_ip = if clean_ip == "0.0.0.0" || clean_ip == "::" {
            lan_ip.clone()
        } else {
            clean_ip.clone()
        };

        if !enabled {
            self.active_flag.store(false, Ordering::Release);
            {
                let mut st = self.status.write();
                st.enabled = false;
                st.running = false;
                st.bind_ip = clean_ip;
                st.port = port;
                st.allow_control = allow_control;
                st.lan_ip = lan_ip;
                st.connect_hint = format!("{}:{}", display_ip, port);
                st.connected_clients = 0;
                st.clients.clear();
                st.client_stats.clear();
                st.tuning = tuning;
                st.last_error = None;
            }
            info!("Serwer rtl_tcp zatrzymany (tryb WebSDR aktywny).");
            return self.status();
        }

        let bind_str = format!("{}:{}", clean_ip, port);
        match bind_tuned_listener(&bind_str, tuning.sndbuf_kb * 1024).await {
            Ok(listener) => {
                let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
                self.active_flag.store(true, Ordering::Release);
                {
                    let mut st = self.status.write();
                    st.enabled = true;
                    st.running = true;
                    st.bind_ip = clean_ip.clone();
                    st.port = actual_port;
                    st.allow_control = allow_control;
                    st.lan_ip = lan_ip;
                    st.connect_hint = format!("{}:{}", display_ip, actual_port);
                    st.connected_clients = 0;
                    st.clients.clear();
                    st.client_stats.clear();
                    st.tuning = tuning.clone();
                    st.last_error = None;
                }

                info!(
                    "Serwer rtl_tcp uruchomiony na {} (LAN: {}, profil: {}, bufor: {} MB, SO_SNDBUF: {} KB, coalescing: {} KB, nodelay: {})",
                    bind_str,
                    format!("{}:{}", display_ip, actual_port),
                    tuning.profile,
                    tuning.buffer_mb,
                    tuning.sndbuf_kb,
                    tuning.coalesce_kb,
                    tuning.nodelay
                );

                let iq_tx = self.iq_tx.clone();
                let hw_state = self.hw_state.clone();
                let hw_cmd_tx = self.hw_cmd_tx.clone();
                let on_remote_tune = self.on_remote_tune.clone();
                let status = self.status.clone();
                let client_tasks = self.client_tasks.clone();
                let client_tuning = tuning.clone();

                let handle = tokio::spawn(async move {
                    loop {
                        match listener.accept().await {
                            Ok((stream, peer_addr)) => {
                                let peer_str = peer_addr.to_string();
                                info!("rtl_tcp: połączono zdalnego klienta {}", peer_str);
                                let iq_rx = iq_tx.subscribe();
                                let hw_st = hw_state.clone();
                                let cmd_tx = hw_cmd_tx.clone();
                                let tune_cb = on_remote_tune.clone();
                                let st_ref = status.clone();
                                let t_clone = client_tuning.clone();

                                let c_handle = tokio::spawn(async move {
                                    handle_rtltcp_client(
                                        stream,
                                        peer_str,
                                        iq_rx,
                                        hw_st,
                                        cmd_tx,
                                        tune_cb,
                                        st_ref,
                                        allow_control,
                                        t_clone,
                                    )
                                    .await;
                                });

                                let mut list = client_tasks.lock();
                                list.retain(|h| !h.is_finished());
                                list.push(c_handle);
                            }
                            Err(e) => {
                                warn!("rtl_tcp accept error: {}", e);
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                });
                *self.accept_task.lock() = Some(handle);
                self.status()
            }
            Err(e) => {
                self.active_flag.store(false, Ordering::Release);
                let err_msg = format!("Nie można uruchomić serwera rtl_tcp na {}: {}", bind_str, e);
                warn!("{}", err_msg);
                {
                    let mut st = self.status.write();
                    st.enabled = true;
                    st.running = false;
                    st.bind_ip = clean_ip;
                    st.port = port;
                    st.allow_control = allow_control;
                    st.lan_ip = lan_ip;
                    st.connect_hint = format!("{}:{}", display_ip, port);
                    st.connected_clients = 0;
                    st.clients.clear();
                    st.client_stats.clear();
                    st.tuning = tuning;
                    st.last_error = Some(err_msg);
                }
                self.status()
            }
        }
    }
}

/// Binds a `TcpListener` with an enlarged kernel `SO_SNDBUF` (2–4 MB) BEFORE `listen()`
/// so every accepted Wi-Fi client inherits a deep TCP congestion window on Windows & Linux.
async fn bind_tuned_listener(bind_str: &str, send_buf_bytes: u32) -> std::io::Result<TcpListener> {
    if let Ok(addr) = bind_str.parse::<SocketAddr>() {
        let sock = if addr.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        let _ = sock.set_reuseaddr(true);
        if let Err(e) = sock.set_send_buffer_size(send_buf_bytes) {
            debug!("SO_SNDBUF={} fallback to OS default: {}", send_buf_bytes, e);
        }
        let _ = sock.set_recv_buffer_size(64 * 1024);
        sock.bind(addr)?;
        sock.listen(16)
    } else {
        TcpListener::bind(bind_str).await
    }
}

/// Builds the standard 12-byte Osmocom `rtl_tcp` dongle info header:
/// `[ 'R', 'T', 'L', '0', tuner_type(u32 BE), gain_count(u32 BE) ]`
pub fn build_dongle_header(hw: &HardwareState) -> [u8; 12] {
    let tuner_type = RTLSDR_TUNER_R820T;
    let gain_count = if !hw.available_gains_tenths_db.is_empty() {
        hw.available_gains_tenths_db.len() as u32
    } else {
        R820T_GAINS_TENTHS_DB.len() as u32
    };
    let mut hdr = [0u8; 12];
    hdr[0..4].copy_from_slice(b"RTL0");
    hdr[4..8].copy_from_slice(&tuner_type.to_be_bytes());
    hdr[8..12].copy_from_slice(&gain_count.to_be_bytes());
    hdr
}

struct ClientRing {
    queue: VecDeque<Arc<Vec<u8>>>,
    queued_bytes: usize,
    dropped_blocks: u64,
    closed: bool,
}

/// Writes a batch of zero-copy IQ blocks using OS vectored I/O (`write_vectored`)
/// so the kernel & Wi-Fi driver pack full 1460-byte MSS A-MPDU frames with minimal syscalls.
async fn write_batch_vectored(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    blocks: &[Arc<Vec<u8>>],
) -> std::io::Result<usize> {
    let mut block_idx = 0usize;
    let mut byte_off = 0usize;
    let mut total_written = 0usize;

    while block_idx < blocks.len() {
        let mut slices: [IoSlice<'_>; 8] = [IoSlice::new(&[]); 8];
        let mut cnt = 0usize;
        for (i, blk) in blocks[block_idx..].iter().take(8).enumerate() {
            let slice = if i == 0 { &blk[byte_off..] } else { &blk[..] };
            if !slice.is_empty() {
                slices[cnt] = IoSlice::new(slice);
                cnt += 1;
            }
        }
        if cnt == 0 {
            break;
        }
        let n = writer.write_vectored(&slices[..cnt]).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "rtl_tcp client closed write half",
            ));
        }
        total_written += n;
        let mut rem = n;
        while rem > 0 && block_idx < blocks.len() {
            let avail = blocks[block_idx].len() - byte_off;
            if rem >= avail {
                rem -= avail;
                block_idx += 1;
                byte_off = 0;
            } else {
                byte_off += rem;
                rem = 0;
            }
        }
    }
    Ok(total_written)
}

#[allow(clippy::too_many_arguments)]
async fn handle_rtltcp_client(
    mut stream: TcpStream,
    peer_str: String,
    mut iq_rx: broadcast::Receiver<IqBlock>,
    hw_state: Arc<RwLock<HardwareState>>,
    hw_cmd_tx: Arc<RwLock<mpsc::Sender<HardwareCommand>>>,
    on_remote_tune: Option<RemoteTuneCallback>,
    status: Arc<RwLock<RtlTcpServerStatus>>,
    allow_control: bool,
    tuning: RtlTcpTuning,
) {
    // Send 12-byte RTL0 header immediately with nodelay so handshake completes in <1 ms
    let _ = stream.set_nodelay(true);
    let hdr = build_dongle_header(&hw_state.read());
    if stream.write_all(&hdr).await.is_err() {
        return;
    }
    // Apply configured Nagle setting for bulk IQ streaming (false = smoother Wi-Fi A-MPDU!)
    let _ = stream.set_nodelay(tuning.nodelay);

    {
        let mut st = status.write();
        st.clients.push(peer_str.clone());
        st.client_stats.push(RtlTcpClientStat {
            addr: peer_str.clone(),
            throughput_mbps: 0.0,
            buffer_fill_pct: 0,
            dropped_blocks: 0,
        });
        st.connected_clients = st.clients.len();
    }

    let (mut reader, mut writer) = stream.into_split();

    let max_bytes = (tuning.buffer_mb as usize) * 1024 * 1024;
    let coalesce_bytes = (tuning.coalesce_kb as usize) * 1024;

    let ring = Arc::new(Mutex::new(ClientRing {
        queue: VecDeque::with_capacity(256),
        queued_bytes: 0,
        dropped_blocks: 0,
        closed: false,
    }));
    let notify = Arc::new(Notify::new());

    // 1. Feeder task: drains broadcast iq_rx without EVER blocking on Wi-Fi TCP writes
    let ring_feed = ring.clone();
    let notify_feed = notify.clone();
    let feeder_handle = tokio::spawn(async move {
        loop {
            match iq_rx.recv().await {
                Ok(block) => {
                    let mut should_wake = false;
                    {
                        let mut r = ring_feed.lock();
                        if r.closed {
                            break;
                        }
                        let len = block.samples.len();
                        r.queue.push_back(block.samples);
                        r.queued_bytes += len;

                        // Smart overflow recovery: if client truly exceeds jitter buffer (e.g. >8-16 MB),
                        // trim oldest whole IQ blocks cleanly down to 50% (keeps 2-byte I/Q alignment!)
                        if r.queued_bytes > max_bytes {
                            let target = max_bytes / 2;
                            while r.queued_bytes > target {
                                if let Some(old) = r.queue.pop_front() {
                                    r.queued_bytes = r.queued_bytes.saturating_sub(old.len());
                                    r.dropped_blocks += 1;
                                } else {
                                    break;
                                }
                            }
                        }
                        if r.queued_bytes >= coalesce_bytes || r.queue.len() == 1 {
                            should_wake = true;
                        }
                    }
                    if should_wake {
                        notify_feed.notify_one();
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    let mut r = ring_feed.lock();
                    r.dropped_blocks += skipped;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        ring_feed.lock().closed = true;
        notify_feed.notify_one();
    });

    // 2. Coalescing Vectored Writer task: batches IQ blocks into optimal Wi-Fi bursts & updates stats
    let ring_write = ring.clone();
    let notify_write = notify.clone();
    let status_write = status.clone();
    let peer_write = peer_str.clone();
    let writer_handle = tokio::spawn(async move {
        let mut batch: Vec<Arc<Vec<u8>>> = Vec::with_capacity(8);
        let mut stat_start = Instant::now();
        let mut stat_bytes: u64 = 0;

        loop {
            batch.clear();
            let (closed, q_bytes, drops) = {
                let mut r = ring_write.lock();
                // Wait up to 15 ms to coalesce blocks into full Wi-Fi frames (skipped if already >= coalesce_bytes)
                if r.queued_bytes >= coalesce_bytes || r.closed {
                    let mut taken = 0usize;
                    while batch.len() < 8 && (taken < coalesce_bytes || batch.is_empty()) {
                        if let Some(blk) = r.queue.pop_front() {
                            taken += blk.len();
                            r.queued_bytes = r.queued_bytes.saturating_sub(blk.len());
                            batch.push(blk);
                        } else {
                            break;
                        }
                    }
                }
                (r.closed, r.queued_bytes, r.dropped_blocks)
            };

            if batch.is_empty() {
                if closed {
                    break;
                }
                // Short 15 ms coalescing window so low rates (250 kSPS) stay responsive
                let _ = tokio::time::timeout(Duration::from_millis(15), notify_write.notified()).await;
                let mut r = ring_write.lock();
                let mut taken = 0usize;
                while batch.len() < 8 && (taken < coalesce_bytes || batch.is_empty()) {
                    if let Some(blk) = r.queue.pop_front() {
                        taken += blk.len();
                        r.queued_bytes = r.queued_bytes.saturating_sub(blk.len());
                        batch.push(blk);
                    } else {
                        break;
                    }
                }
                if batch.is_empty() {
                    if r.closed {
                        break;
                    }
                    continue;
                }
            }

            // Generous 10 s timeout so a brief Wi-Fi roam/retransmit does NOT drop the connection
            match tokio::time::timeout(
                Duration::from_secs(10),
                write_batch_vectored(&mut writer, &batch),
            )
            .await
            {
                Ok(Ok(written)) => {
                    stat_bytes += written as u64;
                }
                _ => break,
            }

            let elapsed = stat_start.elapsed().as_secs_f32();
            if elapsed >= 1.0 {
                let mbps = (stat_bytes as f32 * 8.0) / (elapsed * 1_000_000.0);
                let fill_pct = ((q_bytes as f64 / max_bytes.max(1) as f64) * 100.0)
                    .clamp(0.0, 100.0)
                    .round() as u8;
                stat_bytes = 0;
                stat_start = Instant::now();
                let mut st = status_write.write();
                if let Some(cs) = st.client_stats.iter_mut().find(|c| c.addr == peer_write) {
                    cs.throughput_mbps = (mbps * 10.0).round() / 10.0;
                    cs.buffer_fill_pct = fill_pct;
                    cs.dropped_blocks = drops;
                }
            }
        }
        ring_write.lock().closed = true;
    });

    // 3. Reader loop: receives 5-byte Osmocom rtl_tcp commands from remote client
    let mut cmd_buf = [0u8; 5];
    loop {
        match reader.read_exact(&mut cmd_buf).await {
            Ok(_) => {
                if !allow_control {
                    continue;
                }
                let cmd_id = cmd_buf[0];
                let param = u32::from_be_bytes([cmd_buf[1], cmd_buf[2], cmd_buf[3], cmd_buf[4]]);
                let hw_cmd = match cmd_id {
                    0x01 => {
                        let f = (param as u64)
                            .clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ);
                        if let Some(ref cb) = on_remote_tune {
                            cb(f);
                        }
                        Some(HardwareCommand::SetCenterFreq(f))
                    }
                    0x02 => Some(HardwareCommand::SetSampleRate(
                        param.clamp(225_001, 3_200_000),
                    )),
                    0x03 => Some(HardwareCommand::SetGainAuto(param == 0)),
                    0x04 => Some(HardwareCommand::SetGainTenthsDb(param as i32)),
                    0x05 => Some(HardwareCommand::SetPpm((param as i32).clamp(-500, 500))),
                    0x08 => Some(HardwareCommand::SetRtlAgc(param != 0)),
                    0x09 => {
                        let ds = match param {
                            1 => DirectSamplingMode::IBranch,
                            2 => DirectSamplingMode::QBranch,
                            _ => DirectSamplingMode::Off,
                        };
                        Some(HardwareCommand::SetDirectSampling(ds))
                    }
                    0x0d => {
                        let idx = (param as usize).min(R820T_GAINS_TENTHS_DB.len() - 1);
                        Some(HardwareCommand::SetGainTenthsDb(R820T_GAINS_TENTHS_DB[idx]))
                    }
                    0x0e => Some(HardwareCommand::SetBiasTee(param != 0)),
                    _ => {
                        debug!(
                            "rtl_tcp [{}]: pominięto opcjonalną komendę 0x{:02x} ({})",
                            peer_str, cmd_id, param
                        );
                        None
                    }
                };

                if let Some(cmd) = hw_cmd {
                    let tx = hw_cmd_tx.read().clone();
                    let _ = tx.send(cmd).await;
                }
            }
            Err(_) => break,
        }
    }

    ring.lock().closed = true;
    notify.notify_one();
    feeder_handle.abort();
    writer_handle.abort();

    {
        let mut st = status.write();
        st.clients.retain(|c| c != &peer_str);
        st.client_stats.retain(|c| c.addr != peer_str);
        st.connected_clients = st.clients.len();
    }
    info!("rtl_tcp: rozłączono klienta {}", peer_str);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdr::TunerChip;

    #[tokio::test]
    async fn test_rtltcp_server_header_stream_and_remote_tune() {
        let (iq_tx, _) = broadcast::channel::<IqBlock>(32);
        let mut init_hw = HardwareState::disconnected(100_000_000, 2_048_000, "test");
        init_hw.connected = true;
        init_hw.is_blog_v4 = true;
        init_hw.tuner_chip = TunerChip::R828D;
        let hw_state = Arc::new(RwLock::new(init_hw));
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<HardwareCommand>(16);
        let hw_cmd_tx = Arc::new(RwLock::new(cmd_tx));

        let mgr = RtlTcpServerManager::new(iq_tx.clone(), hw_state, hw_cmd_tx, None);
        let st = mgr
            .reconfigure(true, "127.0.0.1", 0, true, RtlTcpTuning::from_profile("wifi"))
            .await;
        assert!(st.running);
        assert!(st.port > 0);
        assert_eq!(st.tuning.buffer_mb, 8);

        let mut client = TcpStream::connect(format!("127.0.0.1:{}", st.port))
            .await
            .expect("connect to rtl_tcp server");

        // 1. Verify 12-byte Osmocom RTL0 header (R820T = 5 for universal SDR#/SDR++ compat, 29 gain steps)
        let mut hdr = [0u8; 12];
        client.read_exact(&mut hdr).await.expect("read RTL0 header");
        assert_eq!(&hdr[0..4], b"RTL0");
        assert_eq!(u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]), RTLSDR_TUNER_R820T);
        assert_eq!(u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]), 29);

        // 2. Verify remote 0x01 tune command reaches HardwareCommand channel
        let mut tune_pkt = [0u8; 5];
        tune_pkt[0] = 0x01;
        tune_pkt[1..5].copy_from_slice(&144_800_000u32.to_be_bytes());
        client.write_all(&tune_pkt).await.expect("send tune cmd");

        let recv_cmd = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .expect("cmd timeout")
            .expect("cmd some");
        match recv_cmd {
            HardwareCommand::SetCenterFreq(f) => assert_eq!(f, 144_800_000),
            other => panic!("unexpected command: {:?}", other),
        }

        // 3. Verify vectored coalescing raw IQ streaming preserves exact byte order across multiple blocks
        let b1 = vec![0x11u8, 0x22, 0x33, 0x44];
        let b2 = vec![0x55u8, 0x66, 0x77, 0x88];
        let _ = iq_tx.send(IqBlock {
            samples: Arc::new(b1.clone()),
            center_freq_hz: 144_800_000,
            sample_rate: 2_048_000,
            seq: 1,
        });
        let _ = iq_tx.send(IqBlock {
            samples: Arc::new(b2.clone()),
            center_freq_hz: 144_800_000,
            sample_rate: 2_048_000,
            seq: 2,
        });
        let mut recv_iq = vec![0u8; 8];
        tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut recv_iq))
            .await
            .expect("iq timeout")
            .expect("iq read");
        assert_eq!(recv_iq, vec![0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);

        // 4. Clean shutdown
        let stopped = mgr
            .reconfigure(false, "127.0.0.1", st.port, true, RtlTcpTuning::default())
            .await;
        assert!(!stopped.running);
    }

    #[tokio::test]
    async fn test_rtltcp_wifi_jitter_buffer_absorbs_burst_zero_drops() {
        let (iq_tx, _) = broadcast::channel::<IqBlock>(128);
        let mut init_hw = HardwareState::disconnected(100_000_000, 2_048_000, "test");
        init_hw.connected = true;
        let hw_state = Arc::new(RwLock::new(init_hw));
        let (cmd_tx, _cmd_rx) = mpsc::channel::<HardwareCommand>(16);
        let hw_cmd_tx = Arc::new(RwLock::new(cmd_tx));

        let mgr = RtlTcpServerManager::new(iq_tx.clone(), hw_state, hw_cmd_tx, None);
        let st = mgr
            .reconfigure(true, "127.0.0.1", 0, true, RtlTcpTuning::from_profile("wifi"))
            .await;
        assert!(st.running);

        let mut client = TcpStream::connect(format!("127.0.0.1:{}", st.port))
            .await
            .expect("connect");
        let mut hdr = [0u8; 12];
        client.read_exact(&mut hdr).await.expect("hdr");

        // Push 64 blocks x 65,536 bytes = 4.19 MB (~1.0s @ 2.048 MSPS) BEFORE client reads a single byte
        let block_count = 64usize;
        let block_len = 65_536usize;
        for i in 0..block_count {
            let payload = vec![(i & 0xFF) as u8; block_len];
            let _ = iq_tx.send(IqBlock {
                samples: Arc::new(payload),
                center_freq_hz: 100_000_000,
                sample_rate: 2_048_000,
                seq: i as u64,
            });
        }

        // Now drain all 4.19 MB and verify 100% intact order with ZERO dropped blocks!
        let mut buf = vec![0u8; block_len];
        for i in 0..block_count {
            tokio::time::timeout(Duration::from_secs(4), client.read_exact(&mut buf))
                .await
                .expect("read timeout")
                .expect("read exact");
            assert_eq!(buf[0], (i & 0xFF) as u8);
            assert_eq!(buf[block_len - 1], (i & 0xFF) as u8);
        }

        let _ = mgr
            .reconfigure(false, "127.0.0.1", st.port, true, RtlTcpTuning::default())
            .await;
    }
}
