mod advanced;
mod auth;
mod config;
mod driver_win;
mod dsp;
mod feedback;
mod iptv;
mod logos;
mod map;
mod ntp;
mod presets;
mod recorder;
mod scanner;
mod sdr;
mod sysmon;
mod web;

use anyhow::Result;
use axum::body::Bytes;
use clap::Parser;
use parking_lot::RwLock;
use std::net::SocketAddr;
use std::sync::{atomic::AtomicUsize, Arc};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::auth::AuthManager;
use crate::config::{AppConfig, BackendMode, HardwareModel};
use crate::driver_win::{inspect_driver_status, install_winusb_driver_auto};
use crate::dsp::waterfall::run_waterfall_engine;
use crate::feedback::FeedbackStore;
use crate::logos::StationLogoManager;
use crate::map::MapStore;
use crate::presets::PresetStore;
use crate::recorder::{run_background_recorder, RecorderManager};
use crate::scanner::{run_background_fm_rds_harvester, BroadcastStore};
use crate::sdr::{
    rtl_tcp::RtlTcpBackend,
    rtlsdr_usb::{list_rtlsdr_devices, RtlSdrUsb},
    rtltcp_server::{RtlTcpServerManager, RtlTcpTuning},
    HardwareCommand, HardwareState, IqBlock,
};
use crate::sysmon::{run_system_monitor, SystemMetrics};
use crate::web::{build_router, AppState, BackendSwitchRequest, SharedReceiverState};

#[derive(Parser, Debug)]
#[command(
    name = "mandarinsdr",
    version,
    about = "MandarinSDR — Turbo-optimized Rust WebSDR server for RTL-SDR Blog V3 & V4 (Windows & Raspberry Pi 4)"
)]
struct Cli {
    /// HTTP/WebSocket listen address (default: 0.0.0.0:8073 like OpenWebRX)
    #[arg(short, long, default_value = "0.0.0.0:8073")]
    bind: SocketAddr,

    /// Override initial hardware center frequency in Hz
    #[arg(short, long)]
    freq: Option<u64>,

    /// Override initial RTL-SDR sample rate in SPS
    #[arg(short, long)]
    rate: Option<u32>,

    /// RTL-SDR USB device index
    #[arg(short, long)]
    device: Option<usize>,

    /// Connect to an rtl_tcp server instead of local USB (e.g. 127.0.0.1:1234)
    #[arg(long)]
    rtl_tcp: Option<String>,

    /// Enable built-in rtl_tcp relay server on this TCP port (e.g. 1234) so other PCs can connect
    #[arg(long)]
    rtltcp_server_port: Option<u16>,

    /// Hardware model override: auto, v3, v4
    #[arg(long)]
    model: Option<String>,

    /// Waterfall FFT size (1024, 2048, 4096, 8192, 16384)
    #[arg(long)]
    fft_size: Option<usize>,

    /// Waterfall target FPS (5..60)
    #[arg(long)]
    fps: Option<u32>,

    /// List detected RTL-SDR USB devices and exit
    #[arg(long)]
    list_devices: bool,

    /// Automatically install Windows WinUSB driver for RTL-SDR V3/V4 and exit
    #[arg(long)]
    install_driver: bool,

    /// Internal: write driver installer logs to this file path
    #[arg(long, hide = true)]
    install_log: Option<String>,

    /// Disable automatic Windows WinUSB driver installation prompt on startup
    #[arg(long)]
    no_auto_driver: bool,

    /// Directory for config, users, sessions, station cache, and logos (e.g. /var/lib/mandarinsdr)
    #[arg(long)]
    data_dir: Option<std::path::PathBuf>,
}

async fn try_open_and_configure_usb(
    cfg: &AppConfig,
    iq_tx: broadcast::Sender<IqBlock>,
    hw_state: Arc<RwLock<HardwareState>>,
    cmd_rx: mpsc::Receiver<HardwareCommand>,
) -> std::result::Result<(JoinHandle<()>, String), anyhow::Error> {
    let mut usb = RtlSdrUsb::open(cfg.usb_device_index, cfg.hardware_model).await?;
    let _ = usb.set_sample_rate(cfg.sample_rate).await;
    let _ = usb.set_ppm(cfg.ppm).await;
    let _ = usb.set_direct_sampling(cfg.direct_sampling).await;
    let _ = usb.set_v4_notch_filter(cfg.v4_notch_filter).await;
    let _ = usb.set_center_freq(cfg.center_freq_hz).await;
    if cfg.gain_auto {
        let _ = usb.set_gain_auto(true).await;
    } else {
        let _ = usb.set_gain_tenths_db(cfg.gain_tenths_db).await;
    }
    let _ = usb.set_rtl_agc(cfg.rtl_agc).await;
    let _ = usb.set_bias_tee(cfg.bias_tee).await;

    let msg = format!("Otwarto USB RTL-SDR: {}", usb.device_name());
    info!("{}", msg);
    let handle = tokio::spawn(async move {
        usb.run_loop(cmd_rx, iq_tx, hw_state).await;
    });
    Ok((handle, msg))
}

fn spawn_disconnected_state(
    cfg: &AppConfig,
    hw_state: Arc<RwLock<HardwareState>>,
    reason: String,
) -> (mpsc::Sender<HardwareCommand>, JoinHandle<()>, Result<String, String>) {
    error!("BRAK ODBIORNIKA RTL-SDR: {}", reason);
    *hw_state.write() = HardwareState::disconnected(cfg.center_freq_hz, cfg.sample_rate, reason.clone());
    let (tx, mut rx) = mpsc::channel::<HardwareCommand>(8);
    let handle = tokio::spawn(async move {
        while rx.recv().await.is_some() {}
    });
    (tx, handle, Err(reason))
}

async fn spawn_backend(
    cfg: &AppConfig,
    iq_tx: broadcast::Sender<IqBlock>,
    hw_state: Arc<RwLock<HardwareState>>,
    allow_auto_driver: bool,
) -> (mpsc::Sender<HardwareCommand>, JoinHandle<()>, Result<String, String>) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<HardwareCommand>(64);

    match cfg.backend_mode {
        BackendMode::RtlTcp => {
            match RtlTcpBackend::connect(&cfg.rtl_tcp_addr, cfg.center_freq_hz, cfg.sample_rate).await {
                Ok(tcp) => {
                    let msg = format!("Połączono z serwerem rtl_tcp ({})", cfg.rtl_tcp_addr);
                    info!("{}", msg);
                    let handle = tokio::spawn(async move {
                        tcp.run_loop(cmd_rx, iq_tx, hw_state).await;
                    });
                    let _ = apply_initial_hw_settings(&cmd_tx, cfg).await;
                    (cmd_tx, handle, Ok(msg))
                }
                Err(e) => {
                    let err_msg = format!(
                        "Brak połączenia z rtl_tcp ({}): {}",
                        cfg.rtl_tcp_addr, e
                    );
                    spawn_disconnected_state(cfg, hw_state, err_msg)
                }
            }
        }
        BackendMode::Usb => {
            match try_open_and_configure_usb(cfg, iq_tx.clone(), hw_state.clone(), cmd_rx).await {
                Ok((handle, msg)) => (cmd_tx, handle, Ok(msg)),
                Err(first_err) => {
                    #[cfg(windows)]
                    if allow_auto_driver {
                        let drv = inspect_driver_status().await;
                        if drv.dongle_connected && !drv.winusb_ready {
                            warn!(
                                "Wykryto odbiornik RTL-SDR bez sterownika WinUSB ({}).",
                                first_err
                            );
                            info!("Automatycznie uruchamiam wbudowany instalator sterownika WinUSB (libwdi) — zatwierdź okno UAC Windows...");
                            let inst = install_winusb_driver_auto().await;
                            for line in &inst.logs {
                                info!("  [WinUSB] {}", line);
                            }
                            if inst.success {
                                info!("WinUSB zainstalowany! Ponawiam otwarcie odbiornika RTL-SDR USB...");
                                tokio::time::sleep(Duration::from_millis(1000)).await;
                                let (retry_tx, retry_rx) = mpsc::channel::<HardwareCommand>(64);
                                match try_open_and_configure_usb(
                                    cfg,
                                    iq_tx.clone(),
                                    hw_state.clone(),
                                    retry_rx,
                                )
                                .await
                                {
                                    Ok((handle, msg)) => return (retry_tx, handle, Ok(msg)),
                                    Err(retry_err) => {
                                        return spawn_disconnected_state(
                                            cfg,
                                            hw_state,
                                            format!(
                                                "Nie udało się otworzyć RTL-SDR po instalacji WinUSB: {}",
                                                retry_err
                                            ),
                                        );
                                    }
                                }
                            } else {
                                return spawn_disconnected_state(
                                    cfg,
                                    hw_state,
                                    format!(
                                        "Brak sterownika WinUSB dla RTL-SDR: {}",
                                        inst.message
                                    ),
                                );
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = allow_auto_driver;

                    let err_msg = format!(
                        "Nie wykryto lub nie udało się otworzyć odbiornika RTL-SDR USB: {}",
                        first_err
                    );
                    spawn_disconnected_state(cfg, hw_state, err_msg)
                }
            }
        }
    }
}

async fn apply_initial_hw_settings(tx: &mpsc::Sender<HardwareCommand>, cfg: &AppConfig) {
    let _ = tx.send(HardwareCommand::SetPpm(cfg.ppm)).await;
    let _ = tx.send(HardwareCommand::SetDirectSampling(cfg.direct_sampling)).await;
    let _ = tx.send(HardwareCommand::SetV4NotchFilter(cfg.v4_notch_filter)).await;
    let _ = tx.send(HardwareCommand::SetRtlAgc(cfg.rtl_agc)).await;
    let _ = tx.send(HardwareCommand::SetBiasTee(cfg.bias_tee)).await;
    if cfg.gain_auto {
        let _ = tx.send(HardwareCommand::SetGainAuto(true)).await;
    } else {
        let _ = tx.send(HardwareCommand::SetGainTenthsDb(cfg.gain_tenths_db)).await;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mandarinsdr=info,tower_http=info".into()),
        )
        .init();

    let cli = Cli::parse();

    if let Some(ref dir) = cli.data_dir {
        let _ = std::fs::create_dir_all(dir);
        if let Err(e) = std::env::set_current_dir(dir) {
            warn!("Nie udało się przełączyć katalogu danych {:?}: {}", dir, e);
        }
    }

    if cli.list_devices {
        let devs = list_rtlsdr_devices();
        if devs.is_empty() {
            println!("Brak wykrytych urządzeń RTL-SDR USB (WinUSB/usbfs).");
            let drv = inspect_driver_status().await;
            println!("Status sterownika: {}", drv.summary);
        } else {
            for d in devs {
                println!(
                    "[{}] {} {} (SN:{} VID={:04x} PID={:04x} Model={:?})",
                    d.index, d.manufacturer, d.name, d.serial, d.vid, d.pid, d.detected_model
                );
            }
        }
        return Ok(());
    }

    if cli.install_driver {
        println!("Running embedded Windows WinUSB driver installer (libwdi) for RTL-SDR Blog V3/V4...");
        let res = install_winusb_driver_auto().await;
        let mut combined = res.logs.join("\n");
        combined.push_str(&format!("\nResult (success={}): {}\n", res.success, res.message));
        if let Some(log_path) = cli.install_log {
            let _ = std::fs::write(&log_path, &combined);
        }
        println!("{}", combined);
        if !res.success {
            std::process::exit(1);
        }
        return Ok(());
    }

    let mut cfg = AppConfig::load_or_default();
    if let Some(f) = cli.freq {
        cfg.center_freq_hz = f;
    }
    if let Some(r) = cli.rate {
        cfg.sample_rate = r;
    }
    if let Some(d) = cli.device {
        cfg.usb_device_index = d;
    }
    if let Some(fft) = cli.fft_size {
        cfg.fft_size = fft;
    }
    if let Some(fps) = cli.fps {
        cfg.waterfall_fps = fps;
    }
    if let Some(m) = cli.model {
        cfg.hardware_model = match m.to_ascii_lowercase().as_str() {
            "v3" | "blogv3" => HardwareModel::BlogV3,
            "v4" | "blogv4" => HardwareModel::BlogV4,
            _ => HardwareModel::Auto,
        };
    }
    if let Some(addr) = cli.rtl_tcp {
        cfg.backend_mode = BackendMode::RtlTcp;
        cfg.rtl_tcp_addr = addr;
    }
    if let Some(port) = cli.rtltcp_server_port {
        cfg.rtltcp_server_enabled = true;
        cfg.rtltcp_server_port = port;
    }

    let app_cfg = Arc::new(RwLock::new(cfg.clone()));
    let (iq_tx, _) = broadcast::channel::<IqBlock>(128);
    let (wf_tx, _) = broadcast::channel::<Bytes>(16);
    let client_count = Arc::new(AtomicUsize::new(0));
    let auth = Arc::new(AuthManager::load_or_init());
    let broadcast_store = Arc::new(BroadcastStore::new());
    let logos = Arc::new(StationLogoManager::new());
    let preset_store = Arc::new(PresetStore::load_or_new());
    let feedback_store = Arc::new(FeedbackStore::load_or_new());
    let recorder_mgr = Arc::new(RecorderManager::load_or_new());
    let map_store = Arc::new(MapStore::load_or_new(
        cfg.server_lat,
        cfg.server_lon,
        cfg.server_qth_name.clone(),
    ));
    let receiver_state = Arc::new(RwLock::new(SharedReceiverState::from_config(&cfg)));
    let receiver_dirty = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let next_client_id = Arc::new(std::sync::atomic::AtomicU64::new(1));

    let init_state = HardwareState::disconnected(
        cfg.center_freq_hz,
        cfg.sample_rate,
        "Inicjalizacja odbiornika RTL-SDR...",
    );
    let hw_state = Arc::new(RwLock::new(init_state));
    let sys_metrics = Arc::new(RwLock::new(SystemMetrics::default()));

    let allow_auto_driver = !cli.no_auto_driver;
    let (init_cmd_tx, mut active_handle, _) =
        spawn_backend(&cfg, iq_tx.clone(), hw_state.clone(), allow_auto_driver).await;
    let hw_cmd_tx = Arc::new(RwLock::new(init_cmd_tx));

    let (switch_tx, mut switch_rx) = mpsc::channel::<BackendSwitchRequest>(8);
    {
        let hw_cmd_tx_sup = hw_cmd_tx.clone();
        let iq_tx_sup = iq_tx.clone();
        let hw_state_sup = hw_state.clone();
        tokio::spawn(async move {
            while let Some(req) = switch_rx.recv().await {
                let (dummy_tx, _) = mpsc::channel::<HardwareCommand>(1);
                *hw_cmd_tx_sup.write() = dummy_tx;
                let _ = tokio::time::timeout(Duration::from_millis(600), &mut active_handle).await;
                active_handle.abort();
                tokio::time::sleep(Duration::from_millis(120)).await;

                let (new_tx, new_handle, result) =
                    spawn_backend(&req.config, iq_tx_sup.clone(), hw_state_sup.clone(), allow_auto_driver).await;
                *hw_cmd_tx_sup.write() = new_tx;
                active_handle = new_handle;
                let _ = req.reply.send(result);
            }
        });
    }

    let rtltcp_server = {
        let rx_ref = receiver_state.clone();
        let dirty_ref = receiver_dirty.clone();
        let ev_tx = broadcast_store.events_tx.clone();
        let on_tune = Arc::new(move |new_cf: u64| {
            let snap = {
                let mut rx = rx_ref.write();
                rx.center_freq_hz = new_cf;
                rx.clone()
            };
            dirty_ref.store(true, std::sync::atomic::Ordering::Release);
            let _ = ev_tx.send(serde_json::json!({
                "type": "receiver_sync",
                "source_id": 0u64,
                "receiver": snap,
            }));
        });
        Arc::new(RtlTcpServerManager::new(
            iq_tx.clone(),
            hw_state.clone(),
            hw_cmd_tx.clone(),
            Some(on_tune),
        ))
    };
    let init_tuning = RtlTcpTuning {
        profile: cfg.rtltcp_profile.clone(),
        buffer_mb: cfg.rtltcp_buffer_mb,
        sndbuf_kb: cfg.rtltcp_sndbuf_kb,
        coalesce_kb: cfg.rtltcp_coalesce_kb,
        nodelay: cfg.rtltcp_nodelay,
    };
    let rtltcp_init = rtltcp_server
        .reconfigure(
            cfg.rtltcp_server_enabled,
            &cfg.rtltcp_server_bind,
            cfg.rtltcp_server_port,
            true,
            init_tuning,
        )
        .await;

    tokio::spawn(run_waterfall_engine(
        app_cfg.clone(),
        iq_tx.subscribe(),
        wf_tx.clone(),
        rtltcp_server.active_flag(),
    ));

    tokio::spawn(run_system_monitor(
        sys_metrics.clone(),
        hw_state.clone(),
        app_cfg.clone(),
        client_count.clone(),
    ));

    tokio::spawn(run_background_fm_rds_harvester(
        iq_tx.subscribe(),
        broadcast_store.clone(),
        rtltcp_server.active_flag(),
    ));

    tokio::spawn(run_background_recorder(
        recorder_mgr.clone(),
        app_cfg.clone(),
        iq_tx.subscribe(),
        rtltcp_server.active_flag(),
        broadcast_store.events_tx.clone(),
    ));

    // Initial background SNTPv4 clock sync against pool.ntp.org for digital modes (FT8/FT4/WSPR)
    {
        let ntp_ev = broadcast_store.events_tx.clone();
        crate::ntp::spawn_sync_and_broadcast(ntp_ev, "startup".to_string());
    }

    // Debounced background config persistence (saves live operator changes to rustsdr.json every ~1.5s if dirty)
    {
        let cfg_save = app_cfg.clone();
        let rx_save = receiver_state.clone();
        let dirty_save = receiver_dirty.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(1500));
            loop {
                interval.tick().await;
                if dirty_save.swap(false, std::sync::atomic::Ordering::AcqRel) {
                    let snap = rx_save.read().clone();
                    let mut c = cfg_save.write();
                    snap.apply_to_config(&mut c);
                    let _ = c.save();
                }
            }
        });
    }

    // Background logo optimizer & backfill:
    // 1) Generate multi-format raster fallbacks (JXL/AVIF/WebP/PNG) for app logo
    // 2) Migrate existing inline `data:image/...` logos in presets & user channels to `/api/logos/<id>`
    // 3) Generate missing sibling formats (.jxl/.avif/.webp/.png) for all existing logos in logo_cache/
    {
        let bf_logos = logos.clone();
        let bf_presets = preset_store.clone();
        let bf_auth = auth.clone();
        tokio::task::spawn_blocking(move || {
            bf_logos.ensure_app_logo_variants(web::LOGO_PNG);
            let mut migrated = 0usize;
            migrated += bf_presets.migrate_inline_logos(&bf_logos);
            migrated += bf_auth.migrate_inline_logos(&bf_logos);
            let rep = bf_logos.backfill_existing_disk_logos();
            if migrated > 0 || rep.generated_variants > 0 || rep.optimized_svgs > 0 {
                info!(
                    "Logo optimizer backfill complete: migrated {} inline logos, generated {} missing format variants (JXL/AVIF/WebP/PNG), optimized {} SVGs (scanned {} logos).",
                    migrated, rep.generated_variants, rep.optimized_svgs, rep.scanned_stems
                );
            }
        });
        let warm_logos = logos.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let urls = crate::iptv::collect_all_iptv_logo_urls();
            warm_logos.warm_iptv_logos(urls).await;
        });
    }

    let app_state = AppState {
        app_cfg,
        hw_state,
        sys_metrics,
        auth,
        broadcast_store,
        logos,
        map_store,
        preset_store,
        feedback_store,
        recorder: recorder_mgr,
        sstv_gallery: Arc::new(RwLock::new(Vec::new())),
        sstv_clear_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        ism433_sensors: Arc::new(RwLock::new(Vec::new())),
        codec_installer: crate::advanced::installer::CodecInstallerManager::new(),
        custom_modes: Arc::new(crate::advanced::CustomModeStore::load_or_default()),
        provision_state: Arc::new(RwLock::new(web::ProvisionState::default())),
        receiver_state,
        receiver_dirty,
        next_client_id,
        hw_cmd_tx,
        rtltcp_server: rtltcp_server.clone(),
        switch_tx,
        iq_tx,
        wf_tx,
        client_count,
    };
    let app = build_router(app_state);

    use axum::serve::ListenerExt;
    let listener = tokio::net::TcpListener::bind(cli.bind).await?.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    info!("==========================================================");
    info!("  MandarinSDR V3/V4 WebSDR running at http://{}", cli.bind);
    info!("  Open in browser: http://127.0.0.1:{}", cli.bind.port());
    if rtltcp_init.running {
        info!("  rtl_tcp relay active at {} (LAN: {})", format!("{}:{}", rtltcp_init.bind_ip, rtltcp_init.port), rtltcp_init.connect_hint);
    }
    info!("==========================================================");

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            info!("Shutting down MandarinSDR...");
        })
        .await?;

    Ok(())
}
