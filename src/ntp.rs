//! High-precision RFC 4330 / RFC 5905 SNTPv4 clock synchronizer against `pool.ntp.org`.
//!
//! - Uses 4-timestamp exchange (`T1`, `T2`, `T3`, `T4`) with monotonic `Instant` flight-time
//!   measurement so local clock steps never corrupt RTT.
//! - Queries up to 4 samples from `pool.ntp.org` (with fallbacks `0..2.pool.ntp.org`) and
//!   applies the NTP minimum-RTT clock filter (smallest round-trip delay = highest accuracy).
//! - Exposes a lock-free `synced_unix_ms()` / `synced_unix_us()` clock for FT8 (15.000 s),
//!   FT4 (7.500 s), WSPR, and all digital decoders.

use parking_lot::RwLock;
use serde::Serialize;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{lookup_host, UdpSocket};
use tokio::sync::broadcast;
use tracing::{info, warn};

/// Seconds between NTP epoch (1900-01-01) and Unix epoch (1970-01-01).
const NTP_UNIX_EPOCH_DELTA_SECS: u64 = 2_208_988_800;

const NTP_POOLS: &[&str] = &[
    "pool.ntp.org:123",
    "0.pool.ntp.org:123",
    "1.pool.ntp.org:123",
    "2.pool.ntp.org:123",
];

const SAMPLES_PER_SYNC: usize = 4;
const PACKET_TIMEOUT: Duration = Duration::from_millis(1200);
const INTER_SAMPLE_DELAY: Duration = Duration::from_millis(90);

static NTP_OFFSET_US: AtomicI64 = AtomicI64::new(0);
static NTP_SYNC_SEQ: AtomicU64 = AtomicU64::new(0);
static NTP_SYNCING: AtomicBool = AtomicBool::new(false);
static NTP_STATUS: OnceLock<RwLock<NtpStatus>> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
pub struct NtpStatus {
    pub synced: bool,
    pub syncing: bool,
    pub server: String,
    pub offset_ms: f64,
    pub rtt_ms: f64,
    pub stratum: u8,
    pub samples_ok: u8,
    pub synced_at: u64,
    pub server_unix_ms: u64,
    pub error: Option<String>,
}

impl Default for NtpStatus {
    fn default() -> Self {
        Self {
            synced: false,
            syncing: false,
            server: "pool.ntp.org".to_string(),
            offset_ms: 0.0,
            rtt_ms: 0.0,
            stratum: 0,
            samples_ok: 0,
            synced_at: 0,
            server_unix_ms: local_unix_us() / 1000,
            error: None,
        }
    }
}

fn status_lock() -> &'static RwLock<NtpStatus> {
    NTP_STATUS.get_or_init(|| RwLock::new(NtpStatus::default()))
}

#[inline]
pub fn local_unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Lock-free NTP-synchronized Unix timestamp in microseconds.
#[inline]
pub fn synced_unix_us() -> u64 {
    let local = local_unix_us() as i128;
    let offset = NTP_OFFSET_US.load(Ordering::Relaxed) as i128;
    (local + offset).max(0) as u64
}

/// Lock-free NTP-synchronized Unix timestamp in milliseconds (used by FT8/FT4 slot timing).
#[inline]
pub fn synced_unix_ms() -> u64 {
    synced_unix_us() / 1000
}

/// Current NTP clock offset in microseconds (`server_time - local_time`).
#[inline]
pub fn current_offset_us() -> i64 {
    NTP_OFFSET_US.load(Ordering::Relaxed)
}

/// Monotonically increasing counter incremented on every successful NTP sync.
#[inline]
pub fn sync_sequence() -> u64 {
    NTP_SYNC_SEQ.load(Ordering::Relaxed)
}

pub fn current_status() -> NtpStatus {
    let mut st = status_lock().read().clone();
    st.syncing = NTP_SYNCING.load(Ordering::Relaxed);
    st.server_unix_ms = synced_unix_ms();
    st
}

#[derive(Debug, Clone, Copy)]
struct NtpSample {
    addr: SocketAddr,
    offset_us: i64,
    rtt_us: i64,
    stratum: u8,
}

/// Encode Unix microseconds into 64-bit NTP fixed-point timestamp (seconds since 1900 + 2^-32 frac).
fn unix_us_to_ntp_bytes(unix_us: u64) -> [u8; 8] {
    let secs = (unix_us / 1_000_000).saturating_add(NTP_UNIX_EPOCH_DELTA_SECS) as u32;
    let rem_us = unix_us % 1_000_000;
    let frac = (((rem_us as u128) << 32) / 1_000_000) as u32;
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&secs.to_be_bytes());
    out[4..8].copy_from_slice(&frac.to_be_bytes());
    out
}

/// Decode 64-bit NTP fixed-point timestamp into signed Unix microseconds.
fn ntp_bytes_to_unix_us(bytes: &[u8]) -> Option<i128> {
    if bytes.len() < 8 {
        return None;
    }
    let secs = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64;
    let frac = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as u128;
    if secs < NTP_UNIX_EPOCH_DELTA_SECS {
        return None;
    }
    let unix_secs = (secs - NTP_UNIX_EPOCH_DELTA_SECS) as i128;
    let us = ((frac * 1_000_000) + (1u128 << 31)) >> 32; // round-to-nearest microsecond
    Some(unix_secs * 1_000_000 + us as i128)
}

/// Compute RFC 5905 `(offset_us, rtt_us)` from 4 timestamps in Unix microseconds.
fn compute_offset_and_rtt(t1_us: i128, t2_us: i128, t3_us: i128, t4_us: i128) -> Option<(i64, i64)> {
    let rtt_us = (t4_us - t1_us) - (t3_us - t2_us);
    // Reject negative or implausibly large RTT (> 2 seconds)
    if rtt_us < 0 || rtt_us > 2_000_000 {
        return None;
    }
    let offset_us = ((t2_us - t1_us) + (t3_us - t4_us)) / 2;
    Some((offset_us as i64, rtt_us as i64))
}

async fn query_single_ntp(addr: SocketAddr) -> Option<NtpSample> {
    let bind_addr = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let sock = UdpSocket::bind(bind_addr).await.ok()?;
    sock.connect(addr).await.ok()?;

    let mut req = [0u8; 48];
    // LI=0 (no warning), VN=4 (NTPv4), Mode=3 (Client)
    req[0] = 0x23;

    let t1_us = local_unix_us() as i128;
    let t1_bytes = unix_us_to_ntp_bytes(t1_us as u64);
    req[40..48].copy_from_slice(&t1_bytes);

    let send_mono = Instant::now();
    sock.send(&req).await.ok()?;

    let mut resp = [0u8; 64];
    let n = tokio::time::timeout(PACKET_TIMEOUT, sock.recv(&mut resp))
        .await
        .ok()?
        .ok()?;
    let elapsed_us = send_mono.elapsed().as_micros() as i128;
    let t4_us = t1_us + elapsed_us;

    if n < 48 {
        return None;
    }
    let li = (resp[0] >> 6) & 0x03;
    let mode = resp[0] & 0x07;
    let stratum = resp[1];
    // Reject unsynchronized (LI==3), non-server (mode!=4), or Kiss-o'-Death / invalid stratum
    if li == 3 || mode != 4 || stratum == 0 || stratum > 15 {
        return None;
    }
    // Verify Originate Timestamp matches our T1 (RFC 4330 anti-spoofing check)
    if resp[24..32] != t1_bytes {
        return None;
    }

    let t2_us = ntp_bytes_to_unix_us(&resp[32..40])?;
    let t3_us = ntp_bytes_to_unix_us(&resp[40..48])?;
    let (offset_us, rtt_us) = compute_offset_and_rtt(t1_us, t2_us, t3_us, t4_us)?;

    Some(NtpSample {
        addr,
        offset_us,
        rtt_us,
        stratum,
    })
}

async fn resolve_pool_addrs() -> Vec<SocketAddr> {
    let mut addrs = Vec::new();
    for host in NTP_POOLS {
        if let Ok(Ok(iter)) = tokio::time::timeout(Duration::from_millis(1200), lookup_host(*host)).await {
            for a in iter {
                if !addrs.contains(&a) {
                    addrs.push(a);
                }
            }
        }
        if addrs.len() >= SAMPLES_PER_SYNC {
            break;
        }
    }
    // Prefer IPv4 first on LAN/Pi setups where IPv6 routes may blackhole UDP/123
    addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });
    addrs
}

/// Synchronizes internal clock offset against `pool.ntp.org` using multi-sample minimum-RTT
/// filtering for maximum precision (smallest error).
pub async fn sync_now(reason: &str) -> NtpStatus {
    if NTP_SYNCING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return current_status();
    }

    let addrs = resolve_pool_addrs().await;
    let mut samples: Vec<NtpSample> = Vec::with_capacity(SAMPLES_PER_SYNC);

    if !addrs.is_empty() {
        for i in 0..SAMPLES_PER_SYNC {
            let target = addrs[i % addrs.len()];
            if let Some(s) = query_single_ntp(target).await {
                samples.push(s);
            }
            if i + 1 < SAMPLES_PER_SYNC {
                tokio::time::sleep(INTER_SAMPLE_DELAY).await;
            }
        }
    }

    let new_status = if let Some(best) = samples.iter().min_by_key(|s| s.rtt_us).copied() {
        NTP_OFFSET_US.store(best.offset_us, Ordering::Relaxed);
        NTP_SYNC_SEQ.fetch_add(1, Ordering::Relaxed);

        let offset_ms = (best.offset_us as f64) / 1000.0;
        let rtt_ms = (best.rtt_us as f64) / 1000.0;
        let synced_at = synced_unix_ms() / 1000;
        let server_label = format!("pool.ntp.org ({})", best.addr.ip());

        info!(
            "NTP sync OK [{}]: {} | offset={:+.2} ms | min RTT={:.2} ms | stratum={} ({}/{} próbek)",
            reason,
            server_label,
            offset_ms,
            rtt_ms,
            best.stratum,
            samples.len(),
            SAMPLES_PER_SYNC
        );

        let st = NtpStatus {
            synced: true,
            syncing: false,
            server: server_label,
            offset_ms: (offset_ms * 100.0).round() / 100.0,
            rtt_ms: (rtt_ms * 100.0).round() / 100.0,
            stratum: best.stratum,
            samples_ok: samples.len() as u8,
            synced_at,
            server_unix_ms: synced_unix_ms(),
            error: None,
        };
        *status_lock().write() = st.clone();
        st
    } else {
        warn!(
            "NTP sync failed [{}]: nie udało się połączyć z pool.ntp.org:123 (UDP)",
            reason
        );
        let mut st = status_lock().read().clone();
        st.syncing = false;
        st.server_unix_ms = synced_unix_ms();
        st.error = Some("Brak odpowiedzi z pool.ntp.org (UDP/123)".to_string());
        *status_lock().write() = st.clone();
        st
    };

    NTP_SYNCING.store(false, Ordering::Release);
    new_status
}

/// Spawns a non-blocking NTP sync against `pool.ntp.org` and broadcasts status updates
/// to all connected WebSocket clients.
pub fn spawn_sync_and_broadcast(events_tx: broadcast::Sender<serde_json::Value>, reason: String) {
    if NTP_SYNCING.load(Ordering::Acquire) {
        return;
    }
    tokio::spawn(async move {
        let mut pre = current_status();
        pre.syncing = true;
        let _ = events_tx.send(serde_json::json!({
            "type": "ntp_status",
            "ntp": pre,
            "reason": reason,
        }));

        let final_st = sync_now(&reason).await;
        let _ = events_tx.send(serde_json::json!({
            "type": "ntp_status",
            "ntp": final_st,
            "reason": reason,
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ntp_timestamp_roundtrip_microsecond_precision() {
        let samples = [
            1_700_000_000_000_000u64,
            1_766_312_345_678_901u64,
            1_797_631_594_999_999u64,
            1_735_689_600_000_001u64,
        ];
        for us in samples {
            let bytes = unix_us_to_ntp_bytes(us);
            let decoded = ntp_bytes_to_unix_us(&bytes).expect("decode ntp");
            let err = (decoded - us as i128).abs();
            assert!(
                err <= 1,
                "expected <= 1 us roundtrip error for {}, got {} (err={})",
                us,
                decoded,
                err
            );
        }
    }

    #[test]
    fn test_ntp_offset_and_rtt_calculation() {
        // Local clock is 250 ms BEHIND server (offset = +250_000 us), RTT = 20 ms
        let t1 = 1_700_000_000_000_000i128;
        let t2 = t1 + 250_000 + 10_000; // +250ms offset + 10ms one-way
        let t3 = t2 + 2_000;            // 2ms server processing
        let t4 = t1 + 10_000 + 2_000 + 10_000; // 22ms total elapsed
        let (off, rtt) = compute_offset_and_rtt(t1, t2, t3, t4).unwrap();
        assert_eq!(off, 250_000);
        assert_eq!(rtt, 20_000);

        // Local clock is 125.5 ms AHEAD of server (offset = -125_500 us), RTT = 14 ms
        let t1 = 1_700_000_000_000_000i128;
        let t2 = t1 - 125_500 + 7_000;
        let t3 = t2 + 1_000;
        let t4 = t1 + 15_000;
        let (off2, rtt2) = compute_offset_and_rtt(t1, t2, t3, t4).unwrap();
        assert_eq!(off2, -125_500);
        assert_eq!(rtt2, 14_000);
    }
}
