use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, Request, State,
    },
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use parking_lot::RwLock;
use rustfft::num_complex::Complex32;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicU16, AtomicU8, AtomicUsize, Ordering},
    Arc, OnceLock,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static SERVER_BOOT: OnceLock<(Instant, u64)> = OnceLock::new();

fn server_boot_info() -> (u64, u64) {
    let &(inst, boot_ms) = SERVER_BOOT.get_or_init(|| {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        (Instant::now(), ms)
    });
    (boot_ms, inst.elapsed().as_secs())
}
use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::{debug, info};

use crate::advanced::{
    catalog_payload, installer::CodecInstallerManager, ActiveAdvancedConfig, AdvancedEngine,
    CustomModeDef, CustomModeStore,
};
use crate::auth::{
    AuthManager, PermOverride, ScanList, ScanListChannel, UserChannel, UserRole,
    PERMISSION_CATALOG, SESSION_TTL_SECS,
};
use crate::config::{default_presets, AppConfig, DemodMode};
use crate::driver_win::{
    inspect_driver_status, install_winusb_driver_auto, WinDriverInstallResult, WinDriverStatus,
};
use crate::dsp::{
    ddc::DigitalDownConverter,
    demod::{ChannelParams, Demodulator},
    digital::{
        external::probe_all_decoders,
        ism433::Ism433Reading,
        sstv::{SstvDecodedImage, SstvOutput},
        voice_common::VoiceAudioParams,
        DigitalEngine, DigitalMessage,
    },
    tone::{CTCSS_TONES, DCS_CODES},
    scanner_bank::{BankScanAction, BankScanner},
    IQ_LUT,
};
use crate::feedback::{FeedbackKind, FeedbackStore};
use crate::logos::StationLogoManager;
use crate::map::MapStore;
use crate::presets::{PredefinedChannel, PresetStore};
use crate::recorder::{stitch_entry_mp3, RecorderManager};
use crate::scanner::{
    build_ensemble_from_dabradio, is_valid_dab_freq, lookup_dab_channel,
    probe_dab_ensemble_metadata, scan_dab_band, scan_fm_band, BroadcastStore, DAB_CHANNELS,
};
use crate::sdr::{
    rtlsdr_usb::list_rtlsdr_devices,
    rtltcp_server::{RtlTcpServerManager, RtlTcpTuning},
    DirectSamplingMode, HardwareCommand, HardwareState, IqBlock, UsbDeviceEntry,
};
use crate::sysmon::SystemMetrics;

mod web_assets {
    include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
}

pub const LOGO_PNG: &[u8] = include_bytes!("static/logo.png");

pub const AUDIO_FRAME_TAG: u8 = 0x02;

pub struct BackendSwitchRequest {
    pub config: AppConfig,
    pub reply: oneshot::Sender<Result<String, String>>,
}

/// Shared single-operator receiver state persisted in `rustsdr.json` and synced live to all open tabs/devices.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedReceiverState {
    pub tune_freq_hz: u64,
    pub center_freq_hz: u64,
    pub mode: DemodMode,
    pub low_cut_hz: f32,
    pub high_cut_hz: f32,
    pub squelch_db: f32,
    pub volume: f32,
    pub audio_gain_db: f32,
    pub voice_enhance: bool,
    pub audio_comp: bool,
    pub agc_enabled: bool,
    pub nr_enabled: bool,
    pub deemphasis_us: f32,
    pub fm_enhance: bool,
    pub fm_dehiss: bool,
    pub fm_bass_db: f32,
    pub fm_clarity_db: f32,
    pub dab_sid: Option<u32>,
    pub tone_mode: String,
    pub ctcss_hz: f32,
    pub dcs_code: u16,
    pub dcs_inverted: bool,
    #[serde(default)]
    pub nxdn_scrambler_key: u16,
    #[serde(default)]
    pub p25_trunking: bool,
    #[serde(default)]
    pub p25_tg_filter: u16,
}

impl SharedReceiverState {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let tune = if (crate::config::MIN_FREQ_HZ..=crate::config::MAX_FREQ_HZ)
            .contains(&cfg.last_tune_freq_hz)
        {
            cfg.last_tune_freq_hz
        } else {
            cfg.center_freq_hz
                .clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ)
        };
        Self {
            tune_freq_hz: tune,
            center_freq_hz: cfg.center_freq_hz,
            mode: cfg.last_mode,
            low_cut_hz: cfg.last_low_cut_hz,
            high_cut_hz: cfg.last_high_cut_hz,
            squelch_db: cfg.last_squelch_db,
            volume: cfg.last_volume,
            audio_gain_db: cfg.last_audio_gain_db.clamp(0.0, 24.0),
            voice_enhance: cfg.last_voice_enhance,
            audio_comp: cfg.last_audio_comp,
            agc_enabled: cfg.last_agc,
            nr_enabled: cfg.last_nr,
            deemphasis_us: cfg.last_deemphasis_us,
            fm_enhance: cfg.last_fm_enhance,
            fm_dehiss: cfg.last_fm_dehiss,
            fm_bass_db: cfg.last_fm_bass_db,
            fm_clarity_db: cfg.last_fm_clarity_db,
            dab_sid: cfg.last_dab_sid,
            tone_mode: if cfg.last_tone_mode.is_empty() {
                "off".to_string()
            } else {
                cfg.last_tone_mode.clone()
            },
            ctcss_hz: if cfg.last_ctcss_hz >= 60.0 {
                cfg.last_ctcss_hz
            } else {
                88.5
            },
            dcs_code: if cfg.last_dcs_code > 0 {
                cfg.last_dcs_code
            } else {
                23
            },
            dcs_inverted: cfg.last_dcs_inverted,
            nxdn_scrambler_key: cfg.last_nxdn_scrambler_key & 0x7FFF,
            p25_trunking: cfg.last_p25_trunking,
            p25_tg_filter: cfg.last_p25_tg_filter,
        }
    }

    pub fn to_channel_params(&self) -> ChannelParams {
        ChannelParams {
            tune_freq_hz: self.tune_freq_hz,
            mode: self.mode,
            low_cut_hz: self.low_cut_hz,
            high_cut_hz: self.high_cut_hz,
            squelch_db: self.squelch_db,
            deemphasis_us: self.deemphasis_us,
            agc_enabled: self.agc_enabled,
            volume: self.volume,
            audio_gain_db: self.audio_gain_db,
            voice_enhance: self.voice_enhance,
            audio_comp: self.audio_comp,
            nr_enabled: self.nr_enabled,
            fm_enhance: self.fm_enhance,
            fm_dehiss: self.fm_dehiss,
            fm_bass_db: self.fm_bass_db,
            fm_clarity_db: self.fm_clarity_db,
            tone_mode: self.tone_mode.clone(),
            ctcss_hz: self.ctcss_hz,
            dcs_code: self.dcs_code,
            dcs_inverted: self.dcs_inverted,
        }
    }

    pub fn apply_to_config(&self, cfg: &mut AppConfig) {
        cfg.center_freq_hz = self.center_freq_hz;
        cfg.last_tune_freq_hz = self.tune_freq_hz;
        cfg.last_mode = self.mode;
        cfg.last_low_cut_hz = self.low_cut_hz;
        cfg.last_high_cut_hz = self.high_cut_hz;
        cfg.last_squelch_db = self.squelch_db;
        cfg.last_volume = self.volume;
        cfg.last_audio_gain_db = self.audio_gain_db;
        cfg.last_voice_enhance = self.voice_enhance;
        cfg.last_audio_comp = self.audio_comp;
        cfg.last_agc = self.agc_enabled;
        cfg.last_nr = self.nr_enabled;
        cfg.last_deemphasis_us = self.deemphasis_us;
        cfg.last_fm_enhance = self.fm_enhance;
        cfg.last_fm_dehiss = self.fm_dehiss;
        cfg.last_fm_bass_db = self.fm_bass_db;
        cfg.last_fm_clarity_db = self.fm_clarity_db;
        cfg.last_dab_sid = self.dab_sid;
        cfg.last_tone_mode = self.tone_mode.clone();
        cfg.last_ctcss_hz = self.ctcss_hz;
        cfg.last_dcs_code = self.dcs_code;
        cfg.last_dcs_inverted = self.dcs_inverted;
        cfg.last_nxdn_scrambler_key = self.nxdn_scrambler_key & 0x7FFF;
        cfg.last_p25_trunking = self.p25_trunking;
        cfg.last_p25_tg_filter = self.p25_tg_filter;
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProvisionState {
    pub running: bool,
    pub done: bool,
    pub error: Option<String>,
    pub progress_pct: u8,
    pub stage: String,
    pub message: String,
    pub fm_count: usize,
    pub dab_channels: usize,
    pub dab_services: usize,
}

impl Default for ProvisionState {
    fn default() -> Self {
        Self {
            running: false,
            done: false,
            error: None,
            progress_pct: 0,
            stage: "idle".to_string(),
            message: String::new(),
            fm_count: 0,
            dab_channels: 0,
            dab_services: 0,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub app_cfg: Arc<RwLock<AppConfig>>,
    pub hw_state: Arc<RwLock<HardwareState>>,
    pub sys_metrics: Arc<RwLock<SystemMetrics>>,
    pub auth: Arc<AuthManager>,
    pub broadcast_store: Arc<BroadcastStore>,
    pub logos: Arc<StationLogoManager>,
    pub map_store: Arc<MapStore>,
    pub preset_store: Arc<PresetStore>,
    pub feedback_store: Arc<FeedbackStore>,
    pub recorder: Arc<RecorderManager>,
    pub sstv_gallery: Arc<RwLock<Vec<SstvDecodedImage>>>,
    pub sstv_clear_gen: Arc<std::sync::atomic::AtomicU64>,
    pub ism433_sensors: Arc<RwLock<Vec<Ism433Reading>>>,
    pub codec_installer: CodecInstallerManager,
    pub custom_modes: Arc<CustomModeStore>,
    pub provision_state: Arc<RwLock<ProvisionState>>,
    pub receiver_state: Arc<RwLock<SharedReceiverState>>,
    pub receiver_dirty: Arc<std::sync::atomic::AtomicBool>,
    pub next_client_id: Arc<std::sync::atomic::AtomicU64>,
    pub hw_cmd_tx: Arc<RwLock<mpsc::Sender<HardwareCommand>>>,
    pub rtltcp_server: Arc<RtlTcpServerManager>,
    pub switch_tx: mpsc::Sender<BackendSwitchRequest>,
    pub iq_tx: broadcast::Sender<IqBlock>,
    pub wf_tx: broadcast::Sender<Bytes>,
    pub client_count: Arc<AtomicUsize>,
}

impl AppState {
    pub async fn send_hw_cmd(&self, cmd: HardwareCommand) {
        let tx = self.hw_cmd_tx.read().clone();
        let _ = tx.send(cmd).await;
    }

    pub fn notify_receiver_changed(&self, source_id: u64) {
        self.receiver_dirty.store(true, Ordering::Release);
        let snap = self.receiver_state.read().clone();
        let _ = self.broadcast_store.events_tx.send(serde_json::json!({
            "type": "receiver_sync",
            "source_id": source_id,
            "receiver": snap,
        }));
    }
}

pub fn build_router(state: AppState) -> Router {
    let _ = server_boot_info();
    let protected = Router::new()
        .route("/api/status", get(api_status))
        .route("/api/config", get(api_get_config).post(api_post_config))
        .route("/api/setup/complete", post(api_setup_complete))
        .route("/api/devices", get(api_devices))
        .route("/api/sysmon", get(api_sysmon))
        .route("/api/driver/status", get(api_driver_status))
        .route("/api/driver/install", post(api_driver_install))
        .route("/api/decoders", get(api_decoders))
        .route("/api/admin/decoders/install", post(api_admin_install_decoder))
        .route("/api/presets", get(api_presets))
        .route("/api/auth/logout", post(api_auth_logout))
        .route("/api/auth/password", post(api_auth_password))
        .route("/api/auth/username", post(api_auth_username))
        .route("/api/admin/permissions/catalog", get(api_admin_permissions_catalog))
        .route("/api/admin/users", get(api_admin_list_users).post(api_admin_create_user))
        .route("/api/admin/users/{username}", delete(api_admin_delete_user))
        .route("/api/admin/users/{username}/role", post(api_admin_set_user_role).put(api_admin_set_user_role))
        .route("/api/admin/users/{username}/permissions", post(api_admin_set_user_permissions).put(api_admin_set_user_permissions))
        .route("/api/admin/reconfigure", post(api_admin_reconfigure))
        // User Bug Reports & Feature Suggestions (submit by any user; list/delete by Admin)
        .route("/api/feedback", post(api_submit_feedback))
        .route("/api/admin/feedback", get(api_admin_list_feedback))
        .route("/api/admin/feedback/{id}", delete(api_admin_delete_feedback))
        // Admin Predefined Channel Catalog & User Channel Groups / Favorites
        .route("/api/presets/catalog", get(api_presets_catalog))
        .route("/api/admin/presets", post(api_admin_upsert_preset))
        .route("/api/admin/presets/{id}", delete(api_admin_delete_preset))
        .route("/api/user/groups", get(api_user_list_groups).post(api_user_create_group))
        .route("/api/user/groups/{id}", delete(api_user_delete_group))
        .route("/api/user/groups/{id}/channels", post(api_user_add_group_channel))
        .route("/api/user/groups/{id}/reorder", post(api_user_reorder_group_channels))
        .route("/api/user/groups/{gid}/channels/{cid}", delete(api_user_delete_group_channel))
        .route("/api/user/channels/{cid}/favorite", post(api_user_toggle_channel_fav))
        .route("/api/user/favorite-bands", get(api_user_get_favorite_bands).post(api_user_toggle_favorite_band))
        .route("/api/user/scan-lists", get(api_user_list_scan_lists).post(api_user_upsert_scan_list))
        .route("/api/user/scan-lists/{id}", delete(api_user_delete_scan_list))
        // Admin DMR Virtual Hotspot (BrandMeister / DMR+ / TGIF)
        .route("/api/dmr-hotspot/status", get(api_dmr_hotspot_status))
        .route("/api/admin/dmr-hotspot", post(api_admin_dmr_hotspot))
        .route("/api/dmr-hotspot/lastheard", get(api_dmr_hotspot_lastheard))
        // Scheduled Background Recorder & Replay (max 3 ch, 24h window, 30h quota, 7d retention)
        .route("/api/recordings", get(api_recordings_overview))
        .route("/api/recordings/schedules", post(api_recordings_add_schedule))
        .route("/api/recordings/schedules/{id}", delete(api_recordings_del_schedule))
        .route("/api/recordings/segments/{id}", delete(api_recordings_del_segment))
        .route("/api/replay/audio/{id}", get(api_replay_audio))
        .route("/api/replay/download/{id}", get(api_replay_download))
        .route("/api/admin/recording/toggle", post(api_admin_recording_toggle))
        // Software Update Checker, Global Progress Status (all logged-in users) & Pi 4B APT Upgrader
        .route("/api/update/status", get(api_update_status))
        .route("/api/admin/update/check", get(api_admin_update_check))
        .route("/api/admin/update/apply", post(api_admin_update_apply))
        .route("/api/admin/update/status", get(api_admin_update_status))
        .route("/api/bookmarks", get(api_list_bookmarks).post(api_add_bookmark))
        .route("/api/bookmarks/{id}", delete(api_delete_bookmark))
        .route("/api/user/whats-new-seen", post(api_user_whats_new_seen))
        // FM & DAB+ Scanners, Ensembles & Real Station Logos
        .route("/api/scan/fm", post(api_scan_fm).get(api_get_fm_stations))
        .route("/api/scan/dab", post(api_scan_dab).get(api_get_dab_state))
        .route("/api/dab/probe", post(api_dab_probe))
        .route("/api/dab/icon/{sid}", get(api_dab_icon))
        .route("/api/station/logo", get(api_station_logo))
        .route(
            "/api/logos/upload",
            post(api_upload_logo).layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        // RF & Amateur Radio Map (APRS 2m, FT8/FT4, RTTY, Maidenhead QTH, Distance/Bearing)
        .route("/api/map/stations", get(api_map_stations).delete(api_map_clear))
        .route("/api/map/stations/verify", post(api_map_verify_station))
        .route("/api/map/stations/recheck", post(api_map_recheck_station))
        .route("/api/map/stations/delete", post(api_map_delete_station))
        .route("/api/map/qth", post(api_map_set_qth))
        // SSTV Decoded Image Gallery
        .route("/api/sstv/images", get(api_sstv_list).delete(api_sstv_clear))
        .route("/api/sstv/clear", post(api_sstv_clear))
        // ISM 433 / LPD433 Wireless Weather & Telemetry Sensors
        .route("/api/ism433/sensors", get(api_ism433_list).delete(api_ism433_clear))
        // PC Advanced Mode: Full 36-Category Catalog, Plug & Play Codec Installer & Custom Mode Builder
        .route("/api/advanced/catalog", get(api_advanced_catalog))
        .route("/api/advanced/codecs", get(api_advanced_codecs))
        .route("/api/advanced/codecs/install", post(api_advanced_install_codec))
        // Internet TV (IPTV) Public Legal Catalog, Persistent Admin Sources, Managed Channel List, Live EPG & HLS Proxy
        .route("/api/iptv/catalog", get(api_iptv_catalog))
        .route("/api/iptv/epg", get(api_iptv_epg))
        .route("/api/iptv/proxy", get(api_iptv_proxy))
        .route("/api/iptv/sources", get(api_iptv_list_sources))
        .route("/api/admin/iptv/sources", post(api_admin_iptv_add_source))
        .route("/api/admin/iptv/sources/{id}", delete(api_admin_iptv_delete_source))
        .route(
            "/api/admin/iptv/channels",
            get(api_admin_iptv_list_channels).post(api_admin_iptv_add_channel),
        )
        .route(
            "/api/admin/iptv/channels/{id}",
            put(api_admin_iptv_update_channel).delete(api_admin_iptv_delete_channel),
        )
        .route("/api/admin/iptv/channels/{id}/move", post(api_admin_iptv_move_channel))
        .route("/api/admin/iptv/channels/sync", post(api_admin_iptv_sync_channels))
        .route("/api/admin/iptv/channels/clear-blocked", post(api_admin_iptv_clear_blocked))
        .route("/api/admin/iptv/scan/start", post(api_admin_iptv_scan_start))
        .route("/api/admin/iptv/scan/stop", post(api_admin_iptv_scan_stop))
        .route("/api/admin/iptv/scan/status", get(api_admin_iptv_scan_status))
        .route(
            "/api/advanced/custom-modes",
            get(api_advanced_list_custom).post(api_advanced_save_custom),
        )
        .route(
            "/api/advanced/custom-modes/{id}",
            delete(api_advanced_delete_custom),
        )
        // NTP Clock Synchronization (pool.ntp.org) for Digital Modes
        .route("/api/ntp/status", get(api_ntp_status))
        .route("/api/ntp/sync", post(api_ntp_sync))
        // Built-in rtl_tcp Relay Server (Share local RTL-SDR to other PCs over LAN)
        .route("/api/rtltcp/status", get(api_rtltcp_status))
        .route("/api/rtltcp/config", post(api_rtltcp_config))
        .route("/ws", get(ws_handler))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_auth_middleware,
        ));

    Router::new()
        // Public shell assets & login endpoints only — ZERO SDR access without valid session!
        .route("/", get(serve_index))
        .route("/style.css", get(serve_css))
        .route("/app.js", get(serve_js))
        .route("/audio-worklet.js", get(serve_worklet))
        .route("/manifest.json", get(serve_manifest))
        .route("/logo.svg", get(serve_logo_svg))
        .route("/logo.png", get(serve_logo_png))
        .route("/logo.jxl", get(serve_logo_jxl))
        .route("/logo.avif", get(serve_logo_avif))
        .route("/logo.webp", get(serve_logo_webp))
        .route("/icon.png", get(serve_icon_png))
        .route("/api/logos/{id}", get(api_serve_uploaded_logo))
        .route("/api/iptv/logo", get(api_iptv_logo))
        .route("/api/auth/login", post(api_auth_login))
        .route("/api/auth/me", get(api_auth_me))
        .route("/api/version", get(api_version))
        // First-Boot Setup Wizard (OOBE) endpoints — strictly guarded by !setup_completed
        .route("/api/oobe/devices", get(api_oobe_devices))
        .route("/api/oobe/start", post(api_oobe_start))
        .route("/api/oobe/provision-status", get(api_oobe_provision_status))
        .merge(protected)
        .with_state(state)
}

async fn require_auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let mut token = extract_token(req.headers());
    if token.is_none() {
        if let Some(q) = req.uri().query() {
            for pair in q.split('&') {
                if let Some(val) = pair.strip_prefix("token=") {
                    let clean = val.trim();
                    if !clean.is_empty() {
                        token = Some(clean.to_string());
                        break;
                    }
                }
            }
        }
    }
    let authed = token
        .as_deref()
        .and_then(|t| state.auth.session_user(t))
        .is_some();
    if !authed {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "ok": false,
                "auth_required": true,
                "message": "Wymagane zalogowanie, aby korzystać z RadioServer."
            })),
        )
            .into_response();
    }
    next.run(req).await
}

fn extract_token(headers: &HeaderMap) -> Option<String> {
    if let Some(val) = headers.get("x-auth-token").and_then(|v| v.to_str().ok()) {
        if !val.trim().is_empty() {
            return Some(val.trim().to_string());
        }
    }
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(tok) = auth.strip_prefix("Bearer ") {
            if !tok.trim().is_empty() {
                return Some(tok.trim().to_string());
            }
        }
    }
    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix("mandarinsdr_session=") {
                if !val.trim().is_empty() {
                    return Some(val.trim().to_string());
                }
            }
        }
    }
    None
}

fn accepts_encoding(headers: &HeaderMap, enc: &str) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',').any(|part| {
                let mut segs = part.trim().split(';');
                let name = segs.next().unwrap_or("").trim();
                if !name.eq_ignore_ascii_case(enc) {
                    return false;
                }
                for param in segs {
                    let p = param.trim().to_ascii_lowercase();
                    if let Some(q) = p.strip_prefix("q=") {
                        if q.trim().parse::<f32>().unwrap_or(1.0) <= 0.0 {
                            return false;
                        }
                    }
                }
                true
            })
        })
        .unwrap_or(false)
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    accepts_encoding(headers, "gzip")
}

fn accepts_brotli(headers: &HeaderMap) -> bool {
    accepts_encoding(headers, "br")
}

fn header_accept(headers: &HeaderMap) -> &str {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("*/*")
}

fn gzip_dynamic_bytes(data: &[u8]) -> Option<Vec<u8>> {
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    let mut enc = GzEncoder::new(Vec::with_capacity(data.len() / 2), Compression::fast());
    enc.write_all(data).ok()?;
    enc.finish().ok()
}

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .any(|part| part.trim() == etag || part.trim() == "*")
        })
        .unwrap_or(false)
}

fn serve_precompressed_asset(
    headers: &HeaderMap,
    raw: &'static [u8],
    gz: &'static [u8],
    br: &'static [u8],
    content_type: &'static str,
    etag: &'static str,
    cache_control: &'static str,
    preload_link: Option<&'static str>,
) -> Response {
    if etag_matches(headers, etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        resp.headers_mut()
            .insert(header::ETAG, HeaderValue::from_static(etag));
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
        resp.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        return resp;
    }

    let (body, encoding): (&'static [u8], Option<&'static str>) = if accepts_brotli(headers) {
        (br, Some("br"))
    } else if accepts_gzip(headers) {
        (gz, Some("gzip"))
    } else {
        (raw, None)
    };
    let mut resp = (StatusCode::OK, body).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::ETAG, HeaderValue::from_static(etag));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if let Some(enc) = encoding {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(enc));
    }
    if let Some(link) = preload_link {
        h.insert(header::LINK, HeaderValue::from_static(link));
    }
    resp
}

async fn serve_index(headers: HeaderMap) -> Response {
    serve_precompressed_asset(
        &headers,
        web_assets::INDEX_HTML_RAW,
        web_assets::INDEX_HTML_GZ,
        web_assets::INDEX_HTML_BR,
        "text/html; charset=utf-8",
        web_assets::INDEX_HTML_ETAG,
        "no-store, no-cache, must-revalidate",
        Some(web_assets::INDEX_PRELOAD_LINK),
    )
}

async fn serve_css(headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let cc = if q.contains_key("v") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache, must-revalidate"
    };
    serve_precompressed_asset(
        &headers,
        web_assets::STYLE_CSS_RAW,
        web_assets::STYLE_CSS_GZ,
        web_assets::STYLE_CSS_BR,
        "text/css; charset=utf-8",
        web_assets::STYLE_CSS_ETAG,
        cc,
        None,
    )
}

async fn serve_js(headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let cc = if q.contains_key("v") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache, must-revalidate"
    };
    serve_precompressed_asset(
        &headers,
        web_assets::APP_JS_RAW,
        web_assets::APP_JS_GZ,
        web_assets::APP_JS_BR,
        "application/javascript; charset=utf-8",
        web_assets::APP_JS_ETAG,
        cc,
        None,
    )
}

async fn serve_worklet(headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let cc = if q.contains_key("v") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache, must-revalidate"
    };
    serve_precompressed_asset(
        &headers,
        web_assets::WORKLET_JS_RAW,
        web_assets::WORKLET_JS_GZ,
        web_assets::WORKLET_JS_BR,
        "application/javascript; charset=utf-8",
        web_assets::WORKLET_JS_ETAG,
        cc,
        None,
    )
}

async fn serve_manifest(headers: HeaderMap) -> Response {
    serve_precompressed_asset(
        &headers,
        web_assets::MANIFEST_JSON_RAW,
        web_assets::MANIFEST_JSON_GZ,
        web_assets::MANIFEST_JSON_BR,
        "application/manifest+json; charset=utf-8",
        web_assets::MANIFEST_JSON_ETAG,
        "public, max-age=86400",
        None,
    )
}

async fn serve_logo_svg(headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let cc = if q.contains_key("v") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=604800"
    };
    serve_precompressed_asset(
        &headers,
        web_assets::LOGO_SVG_RAW,
        web_assets::LOGO_SVG_GZ,
        web_assets::LOGO_SVG_BR,
        "image/svg+xml; charset=utf-8",
        web_assets::LOGO_SVG_ETAG,
        cc,
        None,
    )
}

fn build_negotiated_image_response(
    headers: &HeaderMap,
    content_type: String,
    bytes: Vec<u8>,
    etag: String,
    cache_control: &'static str,
    is_svg: bool,
    vary_accept: bool,
) -> Response {
    let vary_val = if is_svg {
        "Accept-Encoding"
    } else if vary_accept {
        "Accept"
    } else {
        "Accept-Encoding"
    };
    if etag_matches(headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(hv) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, hv);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
        resp.headers_mut()
            .insert(header::VARY, HeaderValue::from_static(vary_val));
        return resp;
    }

    let (body, gz_used) = if is_svg && accepts_gzip(headers) {
        if let Some(gz) = gzip_dynamic_bytes(&bytes) {
            if gz.len() < bytes.len() {
                (gz, true)
            } else {
                (bytes, false)
            }
        } else {
            (bytes, false)
        }
    } else {
        (bytes, false)
    };

    let mut resp = (StatusCode::OK, body).into_response();
    let h = resp.headers_mut();
    if let Ok(hv) = HeaderValue::from_str(&content_type) {
        h.insert(header::CONTENT_TYPE, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, hv);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    h.insert(header::VARY, HeaderValue::from_static(vary_val));
    if gz_used {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    resp
}

async fn serve_logo_png(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let cc = if q.contains_key("v") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=604800"
    };
    let (ct, bytes, etag) = state
        .logos
        .serve_app_logo_raster(LOGO_PNG, header_accept(&headers), None);
    build_negotiated_image_response(&headers, ct, bytes, etag, cc, false, true)
}

async fn serve_logo_jxl(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (ct, bytes, etag) = state
        .logos
        .serve_app_logo_raster(LOGO_PNG, "image/jxl", Some("jxl"));
    build_negotiated_image_response(&headers, ct, bytes, etag, "public, max-age=604800", false, false)
}

async fn serve_logo_avif(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (ct, bytes, etag) = state
        .logos
        .serve_app_logo_raster(LOGO_PNG, "image/avif", Some("avif"));
    build_negotiated_image_response(&headers, ct, bytes, etag, "public, max-age=604800", false, false)
}

async fn serve_logo_webp(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (ct, bytes, etag) = state
        .logos
        .serve_app_logo_raster(LOGO_PNG, "image/webp", Some("webp"));
    build_negotiated_image_response(&headers, ct, bytes, etag, "public, max-age=604800", false, false)
}

/// Always serves optimized PNG (required for iOS `apple-touch-icon` and PWA manifest fallback).
async fn serve_icon_png(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let cc = if q.contains_key("v") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=604800"
    };
    let (ct, bytes, etag) = state
        .logos
        .serve_app_logo_raster(LOGO_PNG, "image/png", Some("png"));
    build_negotiated_image_response(&headers, ct, bytes, etag, cc, false, false)
}

#[derive(Deserialize)]
struct UploadLogoJsonReq {
    data_url: String,
}

async fn api_upload_logo(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(_user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    let ct_hdr = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let (raw_bytes, mime_hint): (Vec<u8>, Option<String>) = if ct_hdr.contains("application/json") {
        match serde_json::from_slice::<UploadLogoJsonReq>(&body) {
            Ok(req) => match crate::logos::decode_data_image_url(req.data_url.trim()) {
                Some((m, b)) => (b, Some(m)),
                None => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "ok": false, "message": "Nieprawidłowe dane obrazu (data:image/...)." })),
                    )
                        .into_response();
                }
            },
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "ok": false, "message": "Nieprawidłowe żądanie JSON." })),
                )
                    .into_response();
            }
        }
    } else {
        (body.to_vec(), if ct_hdr.is_empty() { None } else { Some(ct_hdr) })
    };

    let logos = state.logos.clone();
    let res = tokio::task::spawn_blocking(move || {
        logos.store_uploaded_logo(&raw_bytes, mime_hint.as_deref())
    })
    .await;

    match res {
        Ok(Ok(info)) => Json(serde_json::json!({
            "ok": true,
            "id": info.id,
            "url": info.url,
            "is_svg": info.is_svg,
            "original_bytes": info.original_bytes,
            "smallest_bytes": info.smallest_bytes,
            "variants": info.variants,
        }))
        .into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "message": format!("Błąd przetwarzania logo: {}", e) })),
        )
            .into_response(),
    }
}

async fn api_serve_uploaded_logo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let accept = header_accept(&headers);
    if let Some((ct, bytes, etag, is_svg)) = state.logos.serve_uploaded_logo(&id, accept) {
        let vary_accept = !is_svg && !id.contains('.');
        return build_negotiated_image_response(
            &headers,
            ct,
            bytes,
            etag,
            "public, max-age=31536000, immutable",
            is_svg,
            vary_accept,
        );
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn api_iptv_logo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(url) = q.get("url").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let accept = header_accept(&headers);
    if let Some((ct, bytes, etag, is_svg)) = state.logos.get_or_fetch_iptv_logo(url, accept).await {
        return build_negotiated_image_response(
            &headers,
            ct,
            bytes,
            etag,
            "public, max-age=604800",
            is_svg,
            !is_svg,
        );
    }
    StatusCode::NOT_FOUND.into_response()
}

#[derive(Serialize)]
struct StatusResponse {
    hardware: HardwareState,
    config: AppConfig,
    sysmon: SystemMetrics,
    client_count: usize,
    modes: Vec<crate::config::ModeSpec>,
}

async fn api_status(State(state): State<AppState>) -> Json<StatusResponse> {
    Json(StatusResponse {
        hardware: state.hw_state.read().clone(),
        config: state.app_cfg.read().clone(),
        sysmon: state.sys_metrics.read().clone(),
        client_count: state.client_count.load(Ordering::Relaxed),
        modes: DemodMode::all_specs(),
    })
}

async fn api_get_config(State(state): State<AppState>) -> Json<AppConfig> {
    Json(state.app_cfg.read().clone())
}

async fn api_setup_complete(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false }))).into_response();
    };
    if state.auth.require_admin(&tok).is_err() {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false }))).into_response();
    }
    {
        let mut cfg = state.app_cfg.write();
        cfg.setup_completed = true;
        cfg.show_startup_wizard = false;
        let _ = cfg.save();
    }
    Json(serde_json::json!({ "ok": true })).into_response()
}

#[derive(Serialize)]
struct ConfigApplyResponse {
    ok: bool,
    message: String,
    config: AppConfig,
    hardware: HardwareState,
}

async fn api_post_config(
    State(state): State<AppState>,
    Json(mut new_cfg): Json<AppConfig>,
) -> Json<ConfigApplyResponse> {
    new_cfg.center_freq_hz = new_cfg
        .center_freq_hz
        .clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ);
    new_cfg.sample_rate = new_cfg.sample_rate.clamp(225_001, 3_200_000);
    new_cfg.fft_size = new_cfg.fft_size.next_power_of_two().clamp(1024, 16384);
    new_cfg.waterfall_fps = new_cfg.waterfall_fps.clamp(5, 60);
    new_cfg.waterfall_smoothing = new_cfg.waterfall_smoothing.clamp(0.05, 0.95);
    new_cfg.ppm = new_cfg.ppm.clamp(-500, 500);

    let prev_cfg = state.app_cfg.read().clone();
    let currently_disconnected = !state.hw_state.read().connected;
    let need_backend_restart = currently_disconnected
        || prev_cfg.backend_mode != new_cfg.backend_mode
        || prev_cfg.usb_device_index != new_cfg.usb_device_index
        || prev_cfg.rtl_tcp_addr != new_cfg.rtl_tcp_addr
        || prev_cfg.hardware_model != new_cfg.hardware_model;

    let need_rtltcp_reconf = prev_cfg.rtltcp_server_enabled != new_cfg.rtltcp_server_enabled
        || prev_cfg.rtltcp_server_bind != new_cfg.rtltcp_server_bind
        || prev_cfg.rtltcp_server_port != new_cfg.rtltcp_server_port
        || prev_cfg.rtltcp_server_allow_control != new_cfg.rtltcp_server_allow_control
        || prev_cfg.rtltcp_profile != new_cfg.rtltcp_profile
        || prev_cfg.rtltcp_buffer_mb != new_cfg.rtltcp_buffer_mb
        || prev_cfg.rtltcp_sndbuf_kb != new_cfg.rtltcp_sndbuf_kb
        || prev_cfg.rtltcp_coalesce_kb != new_cfg.rtltcp_coalesce_kb
        || prev_cfg.rtltcp_nodelay != new_cfg.rtltcp_nodelay;

    *state.app_cfg.write() = new_cfg.clone();
    let save_note = match new_cfg.save() {
        Ok(()) => "Zapisano do rustsdr.json.",
        Err(_) => "Uwaga: nie udało się zapisać rustsdr.json.",
    };

    if need_rtltcp_reconf {
        let tuning = RtlTcpTuning {
            profile: new_cfg.rtltcp_profile.clone(),
            buffer_mb: new_cfg.rtltcp_buffer_mb,
            sndbuf_kb: new_cfg.rtltcp_sndbuf_kb,
            coalesce_kb: new_cfg.rtltcp_coalesce_kb,
            nodelay: new_cfg.rtltcp_nodelay,
        };
        let rt_st = state
            .rtltcp_server
            .reconfigure(
                new_cfg.rtltcp_server_enabled,
                &new_cfg.rtltcp_server_bind,
                new_cfg.rtltcp_server_port,
                true,
                tuning,
            )
            .await;
        let _ = state.broadcast_store.events_tx.send(serde_json::json!({
            "type": "rtltcp_state",
            "rtltcp_server": rt_st,
        }));
    }

    if need_backend_restart {
        let (tx, rx) = oneshot::channel();
        if state
            .switch_tx
            .send(BackendSwitchRequest {
                config: new_cfg.clone(),
                reply: tx,
            })
            .await
            .is_ok()
        {
            match rx.await {
                Ok(Ok(msg)) => {
                    return Json(ConfigApplyResponse {
                        ok: true,
                        message: format!("{} {}", msg, save_note),
                        config: state.app_cfg.read().clone(),
                        hardware: state.hw_state.read().clone(),
                    });
                }
                Ok(Err(err)) => {
                    return Json(ConfigApplyResponse {
                        ok: false,
                        message: format!("{} {}", err, save_note),
                        config: state.app_cfg.read().clone(),
                        hardware: state.hw_state.read().clone(),
                    });
                }
                Err(_) => {}
            }
        }
    } else {
        state.send_hw_cmd(HardwareCommand::SetSampleRate(new_cfg.sample_rate)).await;
        state.send_hw_cmd(HardwareCommand::SetCenterFreq(new_cfg.center_freq_hz)).await;
        state.send_hw_cmd(HardwareCommand::SetPpm(new_cfg.ppm)).await;
        state.send_hw_cmd(HardwareCommand::SetDirectSampling(new_cfg.direct_sampling)).await;
        state.send_hw_cmd(HardwareCommand::SetV4NotchFilter(new_cfg.v4_notch_filter)).await;
        state.send_hw_cmd(HardwareCommand::SetBiasTee(new_cfg.bias_tee)).await;
        state.send_hw_cmd(HardwareCommand::SetRtlAgc(new_cfg.rtl_agc)).await;
        if new_cfg.gain_auto {
            state.send_hw_cmd(HardwareCommand::SetGainAuto(true)).await;
        } else {
            state.send_hw_cmd(HardwareCommand::SetGainTenthsDb(new_cfg.gain_tenths_db)).await;
        }
    }

    Json(ConfigApplyResponse {
        ok: true,
        message: format!("Ustawienia zastosowane na żywo. {}", save_note),
        config: state.app_cfg.read().clone(),
        hardware: state.hw_state.read().clone(),
    })
}

async fn api_devices() -> Json<Vec<UsbDeviceEntry>> {
    Json(list_rtlsdr_devices())
}

async fn api_sysmon(State(state): State<AppState>) -> Json<SystemMetrics> {
    Json(state.sys_metrics.read().clone())
}

async fn api_driver_status() -> Json<WinDriverStatus> {
    Json(inspect_driver_status().await)
}

async fn api_driver_install() -> Json<WinDriverInstallResult> {
    Json(install_winusb_driver_auto().await)
}

async fn api_decoders() -> Json<Vec<crate::dsp::digital::external::DecoderStatus>> {
    Json(probe_all_decoders())
}

#[derive(Deserialize)]
struct InstallDecoderReq {
    tool: String,
}

async fn api_admin_install_decoder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<InstallDecoderReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_manage") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    let tool = req.tool.trim().to_string();
    if !crate::dsp::digital::external::is_known_decoder_tool(&tool) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": format!("Nieznany dekoder: {}", tool) })),
        )
            .into_response();
    }
    let tool_bg = tool.clone();
    tokio::spawn(async move {
        let _ = crate::dsp::digital::external::install_external_decoder(&tool_bg).await;
    });
    Json(serde_json::json!({
        "ok": true,
        "started": true,
        "tool": tool,
        "decoders": probe_all_decoders(),
    }))
    .into_response()
}

async fn api_ntp_status() -> Json<crate::ntp::NtpStatus> {
    Json(crate::ntp::current_status())
}

async fn api_ntp_sync(State(state): State<AppState>) -> Json<crate::ntp::NtpStatus> {
    let st = crate::ntp::sync_now("manual").await;
    let _ = state.broadcast_store.events_tx.send(serde_json::json!({
        "type": "ntp_status",
        "ntp": st,
        "reason": "manual",
    }));
    Json(st)
}

async fn api_presets() -> Json<Vec<crate::config::BandPreset>> {
    Json(default_presets())
}

// ---- Auth, Admin User Registration & Saved Channels API ----

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
}

async fn api_auth_login(State(state): State<AppState>, Json(req): Json<LoginReq>) -> Response {
    match state.auth.login(&req.username, &req.password) {
        Ok((token, user)) => {
            let cookie = format!(
                "mandarinsdr_session={}; Path=/; Max-Age={}; SameSite=Lax",
                token, SESSION_TTL_SECS
            );
            let mut resp = Json(serde_json::json!({
                "ok": true,
                "token": token,
                "user": user,
                "session_days": SESSION_TTL_SECS / 86400,
            }))
            .into_response();
            if let Ok(hv) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(e) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_auth_logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(tok) = extract_token(&headers) {
        state.auth.logout(&tok);
    }
    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(hv) = HeaderValue::from_str("mandarinsdr_session=; Path=/; Max-Age=0; SameSite=Lax") {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

async fn api_auth_me(State(state): State<AppState>, headers: HeaderMap) -> Json<serde_json::Value> {
    let user = extract_token(&headers).and_then(|t| state.auth.session_user(&t));
    let setup_completed = state.app_cfg.read().setup_completed;
    let provisioning = state.provision_state.read().clone();
    Json(serde_json::json!({
        "user": user,
        "version": env!("CARGO_PKG_VERSION"),
        "app_name": "RadioServer",
        "setup_completed": setup_completed,
        "provisioning": provisioning,
    }))
}

#[derive(Deserialize)]
struct WhatsNewSeenReq {
    #[serde(default)]
    version: Option<String>,
}

async fn api_user_whats_new_seen(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WhatsNewSeenReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false }))).into_response();
    };
    let ver = req
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    match state.auth.set_last_seen_version(&user.username, ver) {
        Ok(saved) => Json(serde_json::json!({ "ok": true, "last_seen_version": saved })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

// ---- First-Boot Setup Wizard (OOBE) & Server Provisioning Pipeline ----

async fn api_oobe_devices(State(state): State<AppState>) -> Response {
    if state.app_cfg.read().setup_completed && !state.provision_state.read().running {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": "Serwer jest już skonfigurowany." })),
        )
            .into_response();
    }
    let devices = list_rtlsdr_devices();
    let hw = state.hw_state.read().clone();
    let detected = hw.connected || !devices.is_empty();
    Json(serde_json::json!({
        "ok": true,
        "detected": detected,
        "hw_connected": hw.connected,
        "hw_name": hw.device_name,
        "hw_error": hw.error_message,
        "devices": devices,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct OobeStartReq {
    admin_username: String,
    admin_password: String,
    #[serde(default)]
    first_user_username: String,
    #[serde(default)]
    first_user_password: String,
    #[serde(default)]
    first_user_role: Option<UserRole>,
    qth_lat: f64,
    qth_lon: f64,
    #[serde(default)]
    qth_name: String,
    #[serde(default)]
    usb_device_index: usize,
}

async fn api_oobe_start(
    State(state): State<AppState>,
    Json(req): Json<OobeStartReq>,
) -> Response {
    if state.app_cfg.read().setup_completed {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": "Serwer jest już skonfigurowany." })),
        )
            .into_response();
    }
    if state.provision_state.read().running {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "ok": false, "message": "Konfiguracja serwera już trwa." })),
        )
            .into_response();
    }
    if !(-90.0..=90.0).contains(&req.qth_lat) || !(-180.0..=180.0).contains(&req.qth_lon) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": "Wybierz prawidłową lokalizację radioodbiornika na mapie." })),
        )
            .into_response();
    }

    let (token, user) = match state
        .auth
        .setup_initial_admin(&req.admin_username, &req.admin_password)
    {
        Ok(res) => res,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
            )
                .into_response();
        }
    };

    // Optional Step 3: create the first additional user if provided
    let first_u = req.first_user_username.trim();
    if !first_u.is_empty() {
        let role = req.first_user_role.unwrap_or(UserRole::User);
        if let Err(e) = state.auth.create_user(first_u, &req.first_user_password, role) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "message": format!("Błąd konta użytkownika: {}", e) })),
            )
                .into_response();
        }
    }

    let qth_name = if req.qth_name.trim().is_empty() {
        "RadioServer QTH".to_string()
    } else {
        req.qth_name.trim().to_string()
    };

    {
        let mut cfg = state.app_cfg.write();
        cfg.backend_mode = crate::config::BackendMode::Usb;
        cfg.usb_device_index = req.usb_device_index;
        cfg.sample_rate = 2_048_000;
        cfg.fft_size = 4096;
        cfg.waterfall_fps = 30;
        cfg.v4_notch_filter = true;
        cfg.direct_sampling = DirectSamplingMode::AutoHf;
        cfg.gain_auto = true;
        cfg.server_lat = Some(req.qth_lat);
        cfg.server_lon = Some(req.qth_lon);
        cfg.server_qth_name = qth_name.clone();
        cfg.show_startup_wizard = false;
        let _ = cfg.save();
    }
    state.map_store.set_qth(
        Some(req.qth_lat),
        Some(req.qth_lon),
        qth_name,
        &state.broadcast_store.events_tx,
    );

    *state.provision_state.write() = ProvisionState {
        running: true,
        done: false,
        error: None,
        progress_pct: 12,
        stage: "saving".to_string(),
        message: "Zapisywanie kont i lokalizacji QTH...".to_string(),
        fm_count: 0,
        dab_channels: 0,
        dab_services: 0,
    };

    let bg_state = state.clone();
    tokio::spawn(async move {
        run_initial_server_provisioning(bg_state).await;
    });

    let cookie = format!(
        "mandarinsdr_session={}; Path=/; Max-Age={}; SameSite=Lax",
        token, SESSION_TTL_SECS
    );
    let mut resp = Json(serde_json::json!({
        "ok": true,
        "token": token,
        "user": user,
    }))
    .into_response();
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

async fn api_oobe_provision_status(State(state): State<AppState>) -> Json<ProvisionState> {
    Json(state.provision_state.read().clone())
}

async fn run_initial_server_provisioning(state: AppState) {
    // 1. Open / reconnect RTL-SDR USB dongle if needed
    {
        let mut p = state.provision_state.write();
        p.progress_pct = 26;
        p.stage = "hardware".to_string();
        p.message = "Testowanie urządzenia odbioru radiowego RTL-SDR...".to_string();
    }
    if !state.hw_state.read().connected && !list_rtlsdr_devices().is_empty() {
        let cfg_snap = state.app_cfg.read().clone();
        let (tx, rx) = oneshot::channel();
        if state
            .switch_tx
            .send(BackendSwitchRequest {
                config: cfg_snap,
                reply: tx,
            })
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_secs(6), rx).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(450)).await;

    // 2. Set sample rate to 2.400 MSPS and apply optimal RF/DSP defaults
    {
        let mut p = state.provision_state.write();
        p.progress_pct = 55;
        p.stage = "optimize_rate".to_string();
        p.message = "Ustawianie próbkowania 2.048 MSPS i kalibracja toru RF...".to_string();
    }
    state.send_hw_cmd(HardwareCommand::SetSampleRate(2_048_000)).await;
    state.send_hw_cmd(HardwareCommand::SetDirectSampling(DirectSamplingMode::AutoHf)).await;
    state.send_hw_cmd(HardwareCommand::SetV4NotchFilter(true)).await;
    state.send_hw_cmd(HardwareCommand::SetGainAuto(true)).await;

    // Verify live IQ stream arrives cleanly (fast 900ms health check)
    let mut iq_rx = state.iq_tx.subscribe();
    let mut iq_blocks = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(950);
    while iq_blocks < 4 && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(blk)) = tokio::time::timeout(Duration::from_millis(250), iq_rx.recv()).await {
            if !blk.samples.is_empty() {
                iq_blocks += 1;
            }
        }
    }

    // 3. On Linux/Raspberry Pi fresh OOBE initialization, automatically install external SDR decoders
    #[cfg(not(windows))]
    {
        {
            let mut p = state.provision_state.write();
            p.progress_pct = 70;
            p.stage = "install_decoders".to_string();
            p.message = "Instalowanie dekoderów SDR (FreeDV, M17, TETRA, DSD-FME, NRSC5, WSJT-X, ADS-B)...".to_string();
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(240),
            crate::dsp::digital::external::install_external_decoder("all"),
        )
        .await;
    }

    // 4. Finalize DSP & waterfall optimization
    {
        let mut p = state.provision_state.write();
        p.progress_pct = 88;
        p.stage = "optimize_dsp".to_string();
        p.message = if iq_blocks > 0 {
            "Test RTL-SDR OK (2.048 MSPS) — optymalizacja silnika FFT, Waterfall i Audio...".to_string()
        } else {
            "Optymalizacja silnika FFT (4096), Waterfall (30 FPS) i parametrów serwera...".to_string()
        };
    }
    tokio::time::sleep(Duration::from_millis(600)).await;

    // 4. Persist setup_completed = true permanently to rustsdr.json
    {
        let mut cfg = state.app_cfg.write();
        cfg.sample_rate = 2_048_000;
        cfg.setup_completed = true;
        cfg.show_startup_wizard = false;
        let _ = cfg.save();
    }

    *state.provision_state.write() = ProvisionState {
        running: false,
        done: true,
        error: None,
        progress_pct: 100,
        stage: "done".to_string(),
        message: "Serwer zoptymalizowany (2.400 MSPS) — gotowy do pracy!".to_string(),
        fm_count: 0,
        dab_channels: 0,
        dab_services: 0,
    };
    info!("RadioServer initial RTL-SDR test & 2.400 MSPS optimization completed (iq_blocks={})", iq_blocks);
}

/// Admin Danger Zone: permanently wipes ALL users, sessions, QTH location, FM/DAB+ lists,
/// SSTV gallery, and server configuration, returning RadioServer to First-Boot OOBE!
async fn api_admin_reconfigure(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_manage") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }

    info!("ADMIN DANGER ZONE: Full RadioServer factory reconfigure initiated!");
    // Stop rtl_tcp relay if active
    let _ = state
        .rtltcp_server
        .reconfigure(false, "0.0.0.0", 1234, true, RtlTcpTuning::default())
        .await;

    // Wipe users, sessions, bookmarks, FM stations, DAB+ ensembles, map QTH/stations, SSTV gallery, config
    state.auth.wipe_all();
    state.broadcast_store.clear_all();
    state.preset_store.clear_all();
    state.feedback_store.clear_all();
    state.recorder.clear_all();
    state.map_store.reset_all(&state.broadcast_store.events_tx);
    state.sstv_gallery.write().clear();
    *state.provision_state.write() = ProvisionState::default();

    let fresh_cfg = AppConfig::default();
    *state.app_cfg.write() = fresh_cfg.clone();
    *state.receiver_state.write() = SharedReceiverState::from_config(&fresh_cfg);
    state.receiver_dirty.store(false, Ordering::Release);
    let _ = std::fs::remove_file(AppConfig::FILE_NAME);

    let mut resp = Json(serde_json::json!({
        "ok": true,
        "message": "Wszystkie dane serwera zostały wyczyszczone. Uruchamianie kreatora konfiguracji...",
    }))
    .into_response();
    if let Ok(hv) = HeaderValue::from_str("mandarinsdr_session=; Path=/; Max-Age=0; SameSite=Lax") {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

#[derive(Deserialize)]
struct PasswordReq {
    new_password: String,
}

async fn api_auth_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PasswordReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    match state.auth.change_password(&user.username, &req.new_password) {
        Ok(()) => Json(serde_json::json!({ "ok": true, "message": "Hasło zmienione." })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response(),
    }
}

async fn api_admin_permissions_catalog(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_users") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    Json(serde_json::json!({ "ok": true, "permissions": PERMISSION_CATALOG })).into_response()
}

async fn api_admin_list_users(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_users") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    Json(serde_json::json!({
        "ok": true,
        "users": state.auth.list_users(),
        "catalog": PERMISSION_CATALOG,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct CreateUserReq {
    username: String,
    password: String,
    role: UserRole,
}

async fn api_admin_create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateUserReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_users") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    match state.auth.create_user(&req.username, &req.password, req.role) {
        Ok(u) => Json(serde_json::json!({ "ok": true, "user": u, "message": format!("Utworzono konto '{}'.", u.username) })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response(),
    }
}

async fn api_admin_delete_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_users") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    match state.auth.delete_user(&username) {
        Ok(()) => Json(serde_json::json!({ "ok": true, "message": format!("Usunięto użytkownika '{}'.", username) })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response(),
    }
}

#[derive(Deserialize)]
struct SetUserRoleReq {
    role: UserRole,
}

async fn api_admin_set_user_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(req): Json<SetUserRoleReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_users") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    match state.auth.set_user_role(&username, req.role) {
        Ok(u) => {
            let role_pl = if u.role == UserRole::Admin {
                "Administrator"
            } else {
                "Użytkownik"
            };
            Json(serde_json::json!({
                "ok": true,
                "user": u,
                "message": format!("Zmieniono rolę konta '{}' na {}.", u.username, role_pl),
            }))
            .into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response(),
    }
}

#[derive(Deserialize)]
struct SetUserPermissionsReq {
    permissions: std::collections::HashMap<String, Option<PermOverride>>,
}

async fn api_admin_set_user_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(req): Json<SetUserPermissionsReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_users") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    match state.auth.set_user_permissions(&username, req.permissions) {
        Ok(u) => Json(serde_json::json!({
            "ok": true,
            "user": u,
            "message": format!("Zapisano uprawnienia konta '{}'.", u.username),
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response(),
    }
}

// ---- User Feedback (Bug Reports & Change Suggestions) ----

#[derive(Deserialize)]
struct SubmitFeedbackReq {
    kind: FeedbackKind,
    #[serde(default)]
    title: String,
    message: String,
    #[serde(default)]
    device: String,
}

async fn api_submit_feedback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SubmitFeedbackReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    let Some(user) = state.auth.session_user(&tok) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "feat_feedback") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    match state
        .feedback_store
        .submit(&user.username, req.kind, req.title, req.message, req.device)
    {
        Ok(item) => {
            info!(
                "Nowe zgłoszenie ({:?}) od użytkownika '{}' (id={})",
                item.kind, item.username, item.id
            );
            Json(serde_json::json!({
                "ok": true,
                "message": "Dziękujemy! Twoje zgłoszenie zostało zapisane.",
                "item": item,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_admin_list_feedback(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_feedback") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    Json(serde_json::json!({
        "ok": true,
        "items": state.feedback_store.list(),
    }))
    .into_response()
}

async fn api_admin_delete_feedback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_feedback") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    match state.feedback_store.delete(&id) {
        Ok(()) => Json(serde_json::json!({
            "ok": true,
            "message": "Zgłoszenie zostało usunięte.",
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_list_bookmarks(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Zaloguj się, aby zobaczyć zapisane kanały." }))).into_response();
    };
    Json(serde_json::json!({ "ok": true, "bookmarks": user.bookmarks })).into_response()
}

#[derive(Deserialize)]
struct AddBookmarkReq {
    name: String,
    freq_hz: u64,
    mode: DemodMode,
    low_cut_hz: f32,
    high_cut_hz: f32,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    station_tag: Option<String>,
}

async fn api_add_bookmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AddBookmarkReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Zaloguj się, aby zapisać kanał." }))).into_response();
    };
    match state.auth.add_bookmark(
        &user.username,
        req.name,
        req.freq_hz,
        req.mode,
        req.low_cut_hz,
        req.high_cut_hz,
        req.notes,
        req.station_tag,
    ) {
        Ok(b) => Json(serde_json::json!({ "ok": true, "bookmark": b })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response(),
    }
}

async fn api_delete_bookmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    match state.auth.delete_bookmark(&user.username, &id) {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response(),
    }
}

// ---- FM & DAB+ Scanners & Station Icon Endpoints ----

async fn api_scan_fm(State(state): State<AppState>) -> Json<crate::scanner::ScanResultFm> {
    if state.rtltcp_server.is_active() {
        return Json(crate::scanner::ScanResultFm {
            ok: false,
            message: "Serwer działa w trybie wyłącznego serwera rtl_tcp — przełącz tryb w Ustawieniach na WebSDR.".to_string(),
            stations: state.broadcast_store.fm_stations.read().clone(),
        });
    }
    Json(
        scan_fm_band(
            state.hw_state.clone(),
            state.hw_cmd_tx.clone(),
            state.iq_tx.clone(),
            state.broadcast_store.clone(),
        )
        .await,
    )
}

async fn api_get_fm_stations(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "stations": state.broadcast_store.fm_stations.read().clone(),
    }))
}

async fn api_scan_dab(State(state): State<AppState>) -> Json<crate::scanner::ScanResultDab> {
    if state.rtltcp_server.is_active() {
        return Json(crate::scanner::ScanResultDab {
            ok: false,
            message: "Serwer działa w trybie wyłącznego serwera rtl_tcp — przełącz tryb w Ustawieniach na WebSDR.".to_string(),
            ensembles: state
                .broadcast_store
                .dab_ensembles
                .read()
                .values()
                .cloned()
                .collect(),
            all_channels: DAB_CHANNELS.iter().map(|&(ch, f)| (ch.to_string(), f)).collect(),
            welle_cli_available: true,
        });
    }
    Json(
        scan_dab_band(
            state.hw_state.clone(),
            state.hw_cmd_tx.clone(),
            state.iq_tx.clone(),
            state.broadcast_store.clone(),
        )
        .await,
    )
}

async fn api_get_dab_state(State(state): State<AppState>) -> Json<serde_json::Value> {
    let all_channels: Vec<(String, u64)> = DAB_CHANNELS
        .iter()
        .map(|&(ch, f)| (ch.to_string(), f))
        .collect();
    let ensembles: Vec<_> = state
        .broadcast_store
        .dab_ensembles
        .read()
        .values()
        .cloned()
        .collect();
    Json(serde_json::json!({
        "ensembles": ensembles,
        "all_channels": all_channels,
        "active_channel": state.broadcast_store.active_dab_channel.read().clone(),
        "active_sid": state.broadcast_store.active_dab_sid.read().clone(),
        "welle_cli_available": true,
        "native_dab": true,
    }))
}

#[derive(Deserialize)]
struct DabProbeReq {
    freq_hz: u64,
    channel: Option<String>,
}

async fn api_dab_probe(
    State(state): State<AppState>,
    Json(req): Json<DabProbeReq>,
) -> Json<crate::scanner::DabEnsemble> {
    let (ch, freq) = if let Some(c) = req.channel {
        let f = DAB_CHANNELS
            .iter()
            .find(|&&(name, _)| name.eq_ignore_ascii_case(&c))
            .map(|&(_, f)| f)
            .unwrap_or(req.freq_hz);
        (c, f)
    } else if let Some((name, f)) = lookup_dab_channel(req.freq_hz) {
        (name.to_string(), f)
    } else {
        (format!("{:.3}M", req.freq_hz as f64 / 1e6), req.freq_hz)
    };

    if !is_valid_dab_freq(freq) {
        return Json(crate::scanner::DabEnsemble {
            channel: ch,
            freq_hz: freq,
            snr_db: 0.0,
            power_db: -120.0,
            ensemble_name: format!("Poza pasmem DAB+ ({:.3} MHz)", freq as f64 / 1e6),
            welle_cli_available: true,
            services: vec![],
            active_sid: None,
            status_note: "Częstotliwość poza pasmem DAB+ (174–240 MHz / 1452–1492 MHz).".to_string(),
        });
    }

    // Tune RTL-SDR to 2.048 MSPS and exact DAB+ channel frequency first
    state.send_hw_cmd(HardwareCommand::SetSampleRate(2_048_000)).await;
    state.send_hw_cmd(HardwareCommand::SetCenterFreq(freq)).await;
    tokio::time::sleep(Duration::from_millis(120)).await;

    let ens = probe_dab_ensemble_metadata(&ch, freq, state.iq_tx.clone(), state.broadcast_store.clone()).await;
    Json(ens)
}

async fn api_dab_icon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(sid): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let name_hint = params.get("name").map(|s| s.as_str()).unwrap_or(&sid);
    let accept = header_accept(&headers);
    // 1. Live in-memory over-the-air DAB+ MOT Slideshow image (highest priority!)
    if let Some((ct, bytes)) = state.broadcast_store.dab_icons.read().get(&sid).cloned() {
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, ct),
                (header::CACHE_CONTROL, "public, max-age=300".to_string()),
            ],
            bytes,
        )
            .into_response();
    }
    // 2. Real station logo from local ./logo_cache/ or open Radio-Browser API (smallest supported format!)
    if let Some((ct, bytes, etag)) = state
        .logos
        .get_or_fetch_logo_negotiated(Some(&sid), name_hint, accept)
        .await
    {
        let is_svg = ct.contains("svg");
        return build_negotiated_image_response(
            &headers,
            ct,
            bytes,
            etag,
            "public, max-age=86400",
            is_svg,
            !is_svg,
        );
    }
    // 3. Offline fallback SVG monogram
    let (ct, bytes) = state.broadcast_store.get_icon_or_svg(&sid, name_hint);
    (StatusCode::OK, [(header::CONTENT_TYPE, ct)], bytes).into_response()
}

async fn api_station_logo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let raw_name = params.get("name").map(|s| s.as_str()).unwrap_or("");
    let pi = params.get("pi").map(|s| s.as_str()).unwrap_or("");
    let accept = header_accept(&headers);
    let canonical = if !pi.is_empty() {
        crate::dsp::digital::native::lookup_polish_rds_pi(pi)
    } else {
        None
    };
    let effective_name = canonical.unwrap_or(raw_name);

    if let Some((ct, bytes, etag)) = state
        .logos
        .get_or_fetch_logo_negotiated(None, effective_name, accept)
        .await
    {
        let is_svg = ct.contains("svg");
        return build_negotiated_image_response(
            &headers,
            ct,
            bytes,
            etag,
            "public, max-age=86400",
            is_svg,
            !is_svg,
        );
    }
    let key = if !effective_name.is_empty() { effective_name } else { "FM" };
    let (ct, bytes) = state.broadcast_store.get_icon_or_svg(key, effective_name);
    (StatusCode::OK, [(header::CONTENT_TYPE, ct)], bytes).into_response()
}

// ---- RF & Amateur Radio Map API (APRS 2m, Maidenhead QTH, Distance & Bearing) ----

async fn api_map_stations(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "qth": state.map_store.get_qth(),
        "stations": state.map_store.list_stations(),
    }))
}

#[derive(Deserialize)]
struct SetQthReq {
    lat: f64,
    lon: f64,
    #[serde(default)]
    name: String,
}

async fn api_map_set_qth(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SetQthReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "feat_map_admin") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    if !(-90.0..=90.0).contains(&req.lat) || !(-180.0..=180.0).contains(&req.lon) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "Nieprawidłowe współrzędne geograficzne." }))).into_response();
    }
    let clean_name = if req.name.trim().is_empty() {
        "MandarinSDR QTH".to_string()
    } else {
        req.name.trim().to_string()
    };

    {
        let mut cfg = state.app_cfg.write();
        cfg.server_lat = Some(req.lat);
        cfg.server_lon = Some(req.lon);
        cfg.server_qth_name = clean_name.clone();
        let _ = cfg.save();
    }

    let qth = state.map_store.set_qth(
        Some(req.lat),
        Some(req.lon),
        clean_name,
        &state.broadcast_store.events_tx,
    );
    Json(serde_json::json!({
        "ok": true,
        "message": format!("Zapisano lokalizację QTH serwera ({:.4}, {:.4} • {}).", req.lat, req.lon, qth.grid.as_deref().unwrap_or("")),
        "qth": qth,
        "stations": state.map_store.list_stations(),
    }))
    .into_response()
}

async fn api_map_clear(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "feat_map_admin") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    state.map_store.clear(&state.broadcast_store.events_tx);
    Json(serde_json::json!({ "ok": true, "message": "Wyczyszczono historię stacji na mapie." })).into_response()
}

#[derive(Deserialize)]
struct MapVerifyReq {
    callsign: String,
    #[serde(default)]
    verified: Option<bool>,
}

async fn api_map_verify_station(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MapVerifyReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "feat_map_admin") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    match state.map_store.set_manual_verification(&req.callsign, req.verified, &state.broadcast_store.events_tx) {
        Some(fix) => Json(serde_json::json!({ "ok": true, "fix": fix })).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "ok": false, "message": "Nie znaleziono stacji na mapie." }))).into_response(),
    }
}

#[derive(Deserialize)]
struct MapCallsignReq {
    callsign: String,
}

async fn api_map_recheck_station(
    State(state): State<AppState>,
    Json(req): Json<MapCallsignReq>,
) -> Response {
    if state.map_store.trigger_recheck(&req.callsign, &state.broadcast_store.events_tx) {
        Json(serde_json::json!({ "ok": true, "message": "Uruchomiono ponowną weryfikację w bazach radiowych." })).into_response()
    } else {
        (StatusCode::NOT_FOUND, Json(serde_json::json!({ "ok": false, "message": "Nie znaleziono stacji na mapie." }))).into_response()
    }
}

async fn api_map_delete_station(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MapCallsignReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." }))).into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "feat_map_admin") {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "ok": false, "message": e.to_string() }))).into_response();
    }
    if state.map_store.delete_station(&req.callsign, &state.broadcast_store.events_tx) {
        Json(serde_json::json!({ "ok": true })).into_response()
    } else {
        (StatusCode::NOT_FOUND, Json(serde_json::json!({ "ok": false, "message": "Nie znaleziono stacji na mapie." }))).into_response()
    }
}

async fn api_sstv_list(State(state): State<AppState>) -> Json<serde_json::Value> {
    let images = state.sstv_gallery.read().clone();
    Json(serde_json::json!({ "images": images }))
}

async fn api_sstv_clear(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(tok) = extract_token(&headers) {
        if let Err(e) = state.auth.require_permission(&tok, "feat_sstv_clear") {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
            )
                .into_response();
        }
    }
    state.sstv_gallery.write().clear();
    state.sstv_clear_gen.fetch_add(1, Ordering::Release);
    let _ = state.broadcast_store.events_tx.send(serde_json::json!({
        "type": "sstv_cleared",
    }));
    Json(serde_json::json!({ "ok": true })).into_response()
}

async fn api_ism433_list(State(state): State<AppState>) -> Json<serde_json::Value> {
    let sensors = state.ism433_sensors.read().clone();
    Json(serde_json::json!({ "sensors": sensors }))
}

async fn api_ism433_clear(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(tok) = extract_token(&headers) {
        if let Err(e) = state.auth.require_permission(&tok, "feat_sstv_clear") {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
            )
                .into_response();
        }
    }
    state.ism433_sensors.write().clear();
    let _ = state.broadcast_store.events_tx.send(serde_json::json!({
        "type": "ism433_cleared",
    }));
    Json(serde_json::json!({ "ok": true })).into_response()
}

async fn api_advanced_catalog(State(state): State<AppState>) -> Json<serde_json::Value> {
    let custom = state.custom_modes.list();
    Json(catalog_payload(&custom))
}

async fn api_iptv_catalog(Query(params): Query<HashMap<String, String>>) -> Json<crate::iptv::IptvCatalogResponse> {
    let cat = params.get("cat").map(|s| s.as_str()).unwrap_or("pl");
    let q = params.get("q").map(|s| s.as_str());
    let custom_m3u = params.get("m3u").map(|s| s.as_str());
    let refresh = params.get("refresh").map(|s| s == "1" || s == "true").unwrap_or(false);
    Json(crate::iptv::fetch_iptv_catalog(cat, custom_m3u, q, refresh).await)
}

async fn api_iptv_epg(Query(params): Query<HashMap<String, String>>) -> Json<crate::iptv::EpgChannelResponse> {
    let name = params.get("name").map(|s| s.as_str()).unwrap_or("IPTV");
    let tvg_id = params.get("tvg_id").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let group = params.get("group").map(|s| s.as_str()).unwrap_or("");
    Json(crate::iptv::fetch_channel_epg(name, tvg_id, group).await)
}

async fn api_iptv_list_sources() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "sources": crate::iptv::list_admin_sources(),
    }))
}

#[derive(Deserialize)]
struct AdminIptvSourceReq {
    #[serde(default)]
    kind: String,
    name: String,
    url: String,
    #[serde(default)]
    group: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    logo: Option<String>,
}

async fn api_admin_iptv_add_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AdminIptvSourceReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_iptv_admin") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    match crate::iptv::add_admin_source(
        &req.kind,
        &req.name,
        &req.url,
        &req.group,
        &req.country,
        req.logo.as_deref(),
    ) {
        Ok(entry) => Json(serde_json::json!({
            "ok": true,
            "source": entry,
            "sources": crate::iptv::list_admin_sources(),
            "message": "Dodano źródło IPTV do stałej listy kanałów!",
        }))
        .into_response(),
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": msg })),
        )
            .into_response(),
    }
}

async fn api_admin_iptv_delete_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_iptv_admin") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    let deleted = crate::iptv::delete_admin_source(&id);
    Json(serde_json::json!({
        "ok": deleted,
        "sources": crate::iptv::list_admin_sources(),
        "message": if deleted { "Usunięto źródło IPTV." } else { "Nie znaleziono źródła." },
    }))
    .into_response()
}

fn require_admin_resp(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let Some(tok) = extract_token(headers) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response());
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_iptv_admin") {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response());
    }
    Ok(())
}

async fn api_admin_iptv_list_channels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    let auto_init = params.get("init").map(|s| s == "1" || s == "true").unwrap_or(false);
    let mut snap = crate::iptv::get_managed_snapshot();
    if auto_init && !snap.initialized {
        if let Ok((_, synced)) = crate::iptv::sync_managed_channels(None, None, None).await {
            snap = synced;
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "initialized": snap.initialized,
        "channels": snap.channels,
        "blocked_count": snap.blocked_urls.len(),
        "scan": crate::iptv::get_iptv_health_scan_status(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct AdminIptvChannelReq {
    name: String,
    url: String,
    #[serde(default)]
    group: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    logo: Option<String>,
    #[serde(default)]
    tvg_id: Option<String>,
}

async fn api_admin_iptv_add_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AdminIptvChannelReq>,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    match crate::iptv::add_managed_channel(
        &req.name,
        &req.url,
        &req.group,
        &req.country,
        &req.category,
        req.logo.as_deref(),
        req.tvg_id.as_deref(),
    ) {
        Ok(ch) => {
            let snap = crate::iptv::get_managed_snapshot();
            Json(serde_json::json!({
                "ok": true,
                "channel": ch,
                "channels": snap.channels,
                "blocked_count": snap.blocked_urls.len(),
                "message": "Dodano kanał IPTV do listy.",
            }))
            .into_response()
        }
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": msg })),
        )
            .into_response(),
    }
}

async fn api_admin_iptv_update_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<AdminIptvChannelReq>,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    match crate::iptv::update_managed_channel(
        &id,
        &req.name,
        &req.url,
        &req.group,
        &req.country,
        &req.category,
        req.logo.as_deref(),
        req.tvg_id.as_deref(),
    ) {
        Ok(ch) => {
            let snap = crate::iptv::get_managed_snapshot();
            Json(serde_json::json!({
                "ok": true,
                "channel": ch,
                "channels": snap.channels,
                "blocked_count": snap.blocked_urls.len(),
                "message": "Zapisano zmiany kanału IPTV.",
            }))
            .into_response()
        }
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": msg })),
        )
            .into_response(),
    }
}

async fn api_admin_iptv_delete_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    let deleted = crate::iptv::delete_managed_channel(&id);
    let snap = crate::iptv::get_managed_snapshot();
    Json(serde_json::json!({
        "ok": deleted,
        "channels": snap.channels,
        "blocked_count": snap.blocked_urls.len(),
        "message": if deleted { "Usunięto kanał z listy IPTV." } else { "Nie znaleziono kanału." },
    }))
    .into_response()
}

#[derive(Deserialize)]
struct MoveChannelReq {
    direction: String,
}

async fn api_admin_iptv_move_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<MoveChannelReq>,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    let moved = crate::iptv::move_managed_channel(&id, &req.direction);
    let snap = crate::iptv::get_managed_snapshot();
    Json(serde_json::json!({
        "ok": moved,
        "channels": snap.channels,
        "blocked_count": snap.blocked_urls.len(),
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
struct SyncIptvReq {
    #[serde(default)]
    categories: Option<Vec<String>>,
    #[serde(default)]
    custom_m3u: Option<String>,
    #[serde(default)]
    custom_category: Option<String>,
}

async fn api_admin_iptv_sync_channels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SyncIptvReq>,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    match crate::iptv::sync_managed_channels(
        req.categories,
        req.custom_m3u.as_deref(),
        req.custom_category.as_deref(),
    )
    .await
    {
        Ok((added, snap)) => Json(serde_json::json!({
            "ok": true,
            "added": added,
            "channels": snap.channels,
            "blocked_count": snap.blocked_urls.len(),
            "message": format!("Zsynchronizowano listę IPTV — dodano {} nowych kanałów (łącznie {}).", added, snap.channels.len()),
        }))
        .into_response(),
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": msg })),
        )
            .into_response(),
    }
}

async fn api_admin_iptv_clear_blocked(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    let cleared = crate::iptv::clear_blocked_urls();
    Json(serde_json::json!({
        "ok": true,
        "cleared": cleared,
        "blocked_count": 0,
        "message": format!("Wyczyszczono {} zablokowanych adresów URL.", cleared),
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
struct StartIptvScanReq {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    timeout_sec: Option<u64>,
}

async fn api_admin_iptv_scan_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StartIptvScanReq>,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    // Auto-initialize list from public catalogs if Admin hasn't synced yet
    if !crate::iptv::get_managed_snapshot().initialized {
        let _ = crate::iptv::sync_managed_channels(None, None, None).await;
    }
    let timeout_sec = req.timeout_sec.unwrap_or(30);
    match crate::iptv::start_iptv_health_scan(
        req.category,
        timeout_sec,
        state.broadcast_store.events_tx.clone(),
    ) {
        Ok(scan) => Json(serde_json::json!({ "ok": true, "scan": scan })).into_response(),
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": msg })),
        )
            .into_response(),
    }
}

async fn api_admin_iptv_scan_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    let scan = crate::iptv::stop_iptv_health_scan();
    Json(serde_json::json!({ "ok": true, "scan": scan })).into_response()
}

async fn api_admin_iptv_scan_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_resp(&state, &headers) {
        return resp;
    }
    Json(serde_json::json!({
        "ok": true,
        "scan": crate::iptv::get_iptv_health_scan_status(),
    }))
    .into_response()
}

async fn api_iptv_proxy(
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(raw_url) = params.get("url").map(|s| s.as_str()) else {
        return (StatusCode::BAD_REQUEST, "Brak parametru ?url=...").into_response();
    };
    let token = extract_token(&headers).or_else(|| params.get("token").cloned());
    match crate::iptv::proxy_iptv_request(raw_url, token.as_deref()).await {
        Ok(crate::iptv::ProxyPayload::Manifest(m3u8)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/vnd.apple.mpegurl; charset=utf-8".to_string()),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
            m3u8,
        )
            .into_response(),
        Ok(crate::iptv::ProxyPayload::Binary { content_type, bytes }) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "public, max-age=30".to_string()),
            ],
            bytes,
        )
            .into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
            msg,
        )
            .into_response(),
    }
}

async fn api_advanced_codecs(State(state): State<AppState>) -> Json<serde_json::Value> {
    let codecs = state.codec_installer.list_status();
    Json(serde_json::json!({ "codecs": codecs }))
}

#[derive(Deserialize)]
struct InstallCodecReq {
    codec_id: String,
}

async fn api_advanced_install_codec(
    State(state): State<AppState>,
    Json(req): Json<InstallCodecReq>,
) -> Json<serde_json::Value> {
    match state.codec_installer.install_codec(req.codec_id.trim()).await {
        Ok(msg) => Json(serde_json::json!({
            "ok": true,
            "message": msg,
            "codecs": state.codec_installer.list_status(),
        })),
        Err(e) => Json(serde_json::json!({
            "ok": false,
            "error": e,
            "codecs": state.codec_installer.list_status(),
        })),
    }
}

async fn api_advanced_list_custom(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "custom_modes": state.custom_modes.list() }))
}

async fn api_advanced_save_custom(
    State(state): State<AppState>,
    Json(def): Json<CustomModeDef>,
) -> Json<serde_json::Value> {
    match state.custom_modes.upsert(def) {
        Ok(saved) => Json(serde_json::json!({
            "ok": true,
            "mode": saved,
            "custom_modes": state.custom_modes.list(),
        })),
        Err(e) => Json(serde_json::json!({
            "ok": false,
            "error": e.to_string(),
        })),
    }
}

async fn api_advanced_delete_custom(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<serde_json::Value> {
    match state.custom_modes.delete(&id) {
        Ok(()) => Json(serde_json::json!({
            "ok": true,
            "custom_modes": state.custom_modes.list(),
        })),
        Err(e) => Json(serde_json::json!({
            "ok": false,
            "error": e.to_string(),
        })),
    }
}

// ---- Built-in rtl_tcp Relay Server API ----

async fn api_rtltcp_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "status": state.rtltcp_server.status(),
    }))
}

#[derive(Deserialize)]
struct RtlTcpConfigReq {
    enabled: bool,
    #[serde(default)]
    bind_ip: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    allow_control: Option<bool>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    buffer_mb: Option<u32>,
    #[serde(default)]
    sndbuf_kb: Option<u32>,
    #[serde(default)]
    coalesce_kb: Option<u32>,
    #[serde(default)]
    nodelay: Option<bool>,
}

async fn api_rtltcp_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RtlTcpConfigReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_opmode") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }

    let (bind_ip, port, _allow_control, tuning, self_loop) = {
        let cfg = state.app_cfg.read();
        let ip = req
            .bind_ip
            .unwrap_or_else(|| cfg.rtltcp_server_bind.clone());
        let clean_ip = if ip.trim().is_empty() {
            "0.0.0.0".to_string()
        } else {
            ip.trim().to_string()
        };
        let p = req.port.unwrap_or(cfg.rtltcp_server_port);
        let ctrl = req
            .allow_control
            .unwrap_or(cfg.rtltcp_server_allow_control);
        let prof = req
            .profile
            .unwrap_or_else(|| cfg.rtltcp_profile.clone());
        let base = if matches!(prof.as_str(), "lan" | "wifi" | "wifi_weak")
            && req.buffer_mb.is_none()
            && req.sndbuf_kb.is_none()
            && req.coalesce_kb.is_none()
            && req.nodelay.is_none()
        {
            RtlTcpTuning::from_profile(&prof)
        } else {
            RtlTcpTuning {
                profile: prof,
                buffer_mb: req.buffer_mb.unwrap_or(cfg.rtltcp_buffer_mb),
                sndbuf_kb: req.sndbuf_kb.unwrap_or(cfg.rtltcp_sndbuf_kb),
                coalesce_kb: req.coalesce_kb.unwrap_or(cfg.rtltcp_coalesce_kb),
                nodelay: req.nodelay.unwrap_or(cfg.rtltcp_nodelay),
            }
        }
        .sanitized();
        let is_loop = req.enabled
            && cfg.backend_mode == crate::config::BackendMode::RtlTcp
            && (cfg.rtl_tcp_addr == format!("127.0.0.1:{}", p)
                || cfg.rtl_tcp_addr.eq_ignore_ascii_case(&format!("localhost:{}", p)));
        (clean_ip, p, ctrl, base, is_loop)
    };

    if req.enabled && port < 1024 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": "Użyj portu z zakresu 1024–65535 (np. 1234)." })),
        )
            .into_response();
    }
    if self_loop {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": "Konflikt pętli: źródło rtl_tcp wskazuje na ten sam lokalny port. Wybierz inny port serwera (np. 1235)." })),
        )
            .into_response();
    }

    let status = state
        .rtltcp_server
        .reconfigure(req.enabled, &bind_ip, port, true, tuning.clone())
        .await;

    {
        let mut cfg = state.app_cfg.write();
        cfg.rtltcp_server_enabled = req.enabled && status.running;
        cfg.rtltcp_server_bind = bind_ip;
        cfg.rtltcp_server_port = status.port;
        cfg.rtltcp_server_allow_control = true;
        cfg.rtltcp_profile = status.tuning.profile.clone();
        cfg.rtltcp_buffer_mb = status.tuning.buffer_mb;
        cfg.rtltcp_sndbuf_kb = status.tuning.sndbuf_kb;
        cfg.rtltcp_coalesce_kb = status.tuning.coalesce_kb;
        cfg.rtltcp_nodelay = status.tuning.nodelay;
        let _ = cfg.save();
    }

    let _ = state.broadcast_store.events_tx.send(serde_json::json!({
        "type": "rtltcp_state",
        "rtltcp_server": status,
    }));

    let ok = !req.enabled || status.running;
    let message = if let Some(ref err) = status.last_error {
        err.clone()
    } else if status.running {
        format!(
            "Przełączono na tryb wyłącznego serwera rtl_tcp (WebSDR wstrzymany) — adres: {}",
            status.connect_hint
        )
    } else {
        "Przełączono na tryb WebSDR (serwer rtl_tcp zatrzymany).".to_string()
    };

    Json(serde_json::json!({
        "ok": ok,
        "message": message,
        "status": status,
        "config": state.app_cfg.read().clone(),
    }))
    .into_response()
}

// ---- WebSocket Handler ----

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMsg {
    Tune {
        tune_freq_hz: Option<u64>,
        center_freq_hz: Option<u64>,
    },
    Mode {
        mode: DemodMode,
        low_cut_hz: Option<f32>,
        high_cut_hz: Option<f32>,
    },
    Filter {
        low_cut_hz: f32,
        high_cut_hz: f32,
    },
    Audio {
        squelch_db: Option<f32>,
        volume: Option<f32>,
        audio_gain_db: Option<f32>,
        voice_enhance: Option<bool>,
        audio_comp: Option<bool>,
        agc: Option<bool>,
        nr: Option<bool>,
        deemphasis_us: Option<f32>,
        muted: Option<bool>,
        fm_enhance: Option<bool>,
        fm_dehiss: Option<bool>,
        fm_bass_db: Option<f32>,
        fm_clarity_db: Option<f32>,
        tone_mode: Option<String>,
        ctcss_hz: Option<f32>,
        dcs_code: Option<u16>,
        dcs_inverted: Option<bool>,
        nxdn_scrambler_key: Option<u16>,
        p25_trunking: Option<bool>,
        p25_tg_filter: Option<u16>,
        #[serde(default)]
        adpcm: Option<bool>,
    },
    Hw {
        sample_rate: Option<u32>,
        gain_auto: Option<bool>,
        gain_tenths_db: Option<i32>,
        ppm: Option<i32>,
        direct_sampling: Option<DirectSamplingMode>,
        v4_notch_filter: Option<bool>,
        bias_tee: Option<bool>,
        rtl_agc: Option<bool>,
    },
    DabSelect {
        sid: u32,
    },
    /// Client-driven adaptive streaming quality tier ("high" | "medium" | "low")
    NetQuality {
        tier: String,
    },
    /// Lightweight RTT latency probe for adaptive bandwidth controller
    Ping {
        t: u64,
    },
    /// Browser waterfall viewport width (in CSS pixels * zoom hint) so server sends exact needed FFT bins
    Viewport {
        width: u16,
        #[serde(default)]
        adpcm: Option<bool>,
    },
    /// PC Advanced Mode live feature activation & per-function configuration
    Advanced {
        feature_id: Option<String>,
        #[serde(default)]
        params: HashMap<String, serde_json::Value>,
    },
    /// Normal-Mode Channel Bank Scanner (loop through saved Scan List, pause on real RF transmission!)
    BankScan {
        action: String, // "start" | "stop" | "skip" | "hold" | "resume" | "update_params"
        #[serde(default)]
        list_name: Option<String>,
        #[serde(default)]
        channels: Option<Vec<ScanListChannel>>,
        #[serde(default)]
        snr_threshold_db: Option<f32>,
        #[serde(default)]
        hold_sec: Option<f32>,
        #[serde(default)]
        dwell_ms: Option<u32>,
    },
}

fn apply_bank_scan_actions(
    actions: Vec<BankScanAction>,
    rx_state: &Arc<RwLock<SharedReceiverState>>,
    dirty: &Arc<std::sync::atomic::AtomicBool>,
    hw_cmd_tx: &Arc<RwLock<mpsc::Sender<HardwareCommand>>>,
    events_tx: &broadcast::Sender<serde_json::Value>,
    out_tx: &mpsc::Sender<Message>,
    sample_rate: u32,
) {
    for act in actions {
        match act {
            BankScanAction::TuneChannel(ch) => {
                let spec = ch.mode.spec();
                let mut need_center_hw = false;
                let snap = {
                    let mut rx = rx_state.write();
                    rx.tune_freq_hz = ch.freq_hz;
                    rx.mode = ch.mode;
                    rx.low_cut_hz = ch.low_cut_hz.unwrap_or(spec.default_low_cut);
                    rx.high_cut_hz = ch.high_cut_hz.unwrap_or(spec.default_high_cut);
                    if let Some(sq) = ch.squelch_db {
                        rx.squelch_db = sq;
                    }
                    if let Some(ref tm) = ch.tone_mode {
                        rx.tone_mode = tm.clone();
                    } else {
                        rx.tone_mode = "off".to_string();
                    }
                    if let Some(ct) = ch.ctcss_hz {
                        rx.ctcss_hz = ct;
                    }
                    if let Some(dc) = ch.dcs_code {
                        rx.dcs_code = dc;
                    }
                    if let Some(inv) = ch.dcs_inverted {
                        rx.dcs_inverted = inv;
                    }
                    let half = (sample_rate as i64) * 42 / 100;
                    if (ch.freq_hz as i64 - rx.center_freq_hz as i64).abs() > half {
                        rx.center_freq_hz = ch.freq_hz;
                        need_center_hw = true;
                    }
                    rx.clone()
                };
                if need_center_hw {
                    let tx = hw_cmd_tx.read().clone();
                    let _ = tx.try_send(HardwareCommand::SetCenterFreq(ch.freq_hz));
                }
                dirty.store(true, Ordering::Release);
                let _ = events_tx.send(serde_json::json!({
                    "type": "receiver_sync",
                    "source_id": 0u64,
                    "receiver": snap,
                }));
            }
            BankScanAction::EmitState(snap) => {
                let payload = serde_json::json!({
                    "type": "bank_scan_state",
                    "scan": snap,
                });
                let _ = out_tx.try_send(Message::Text(payload.to_string().into()));
            }
        }
    }
}

/// Backward-compatible raw 16-bit PCM fallback for older cached browser tabs that have not yet negotiated IMA-ADPCM.
fn append_adaptive_pcm_i16(frame: &mut Vec<u8>, pcm: &[i16], tier: u8) {
    match tier {
        1 => {
            for chunk in pcm.chunks_exact(2) {
                let avg = ((chunk[0] as i32 + chunk[1] as i32) >> 1) as i16;
                frame.extend_from_slice(&avg.to_le_bytes());
            }
        }
        2 => {
            for chunk in pcm.chunks_exact(3) {
                let avg = ((chunk[0] as i32 + chunk[1] as i32 + chunk[2] as i32) / 3) as i16;
                frame.extend_from_slice(&avg.to_le_bytes());
            }
        }
        _ => {
            for &s in pcm {
                frame.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
}

const IMA_INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Zero-latency 4:1 IMA-ADPCM encoder (16-bit PCM -> 4-bit nibbles, 768 kbps -> 192 kbps @ 48 kHz!).
/// Each frame carries its exact initial sample + step index so dropped packets NEVER cause drift.
fn append_adaptive_adpcm_i16(frame: &mut Vec<u8>, pcm: &[i16], tier: u8, step_index: &mut i32) {
    let step_decim = match tier {
        1 => 2usize, // 24 kHz -> 96 kbps ADPCM
        2 => 3usize, // 16 kHz -> 64 kbps ADPCM
        _ => 1usize, // 48 kHz -> 192 kbps ADPCM
    };
    let mut samples: Vec<i16> = if step_decim == 1 {
        pcm.to_vec()
    } else {
        pcm.chunks_exact(step_decim)
            .map(|c| (c.iter().map(|&v| v as i32).sum::<i32>() / step_decim as i32) as i16)
            .collect()
    };
    if samples.is_empty() {
        return;
    }
    if samples.len() > u16::MAX as usize {
        samples.truncate(u16::MAX as usize);
    }

    let mut pred = samples[0] as i32;
    let mut idx = (*step_index).clamp(0, 88);
    // Self-contained 5-byte ADPCM sub-header: [pred:i16][idx:u8][count:u16]
    frame.extend_from_slice(&(pred as i16).to_le_bytes());
    frame.push(idx as u8);
    frame.extend_from_slice(&(samples.len() as u16).to_le_bytes());

    let mut packed = 0u8;
    let mut has_low = false;
    for &s in &samples[1..] {
        let step = IMA_STEP_TABLE[idx as usize];
        let mut diff = (s as i32) - pred;
        let mut code = 0i32;
        if diff < 0 {
            code = 8;
            diff = -diff;
        }
        let mut delta = step >> 3;
        if diff >= step {
            code |= 4;
            diff -= step;
            delta += step;
        }
        if diff >= (step >> 1) {
            code |= 2;
            diff -= step >> 1;
            delta += step >> 1;
        }
        if diff >= (step >> 2) {
            code |= 1;
            delta += step >> 2;
        }
        if (code & 8) != 0 {
            pred -= delta;
        } else {
            pred += delta;
        }
        pred = pred.clamp(-32768, 32767);
        idx = (idx + IMA_INDEX_TABLE[code as usize] as i32).clamp(0, 88);

        let nib = (code & 0x0F) as u8;
        if !has_low {
            packed = nib;
            has_low = true;
        } else {
            frame.push(packed | (nib << 4));
            has_low = false;
        }
    }
    if has_low {
        frame.push(packed);
    }
    *step_index = idx;
}

/// Waterfall binary header length in `src/dsp/waterfall.rs`:
/// `[0]=tag(1), [1..9]=center_freq_hz(u64), [9..13]=sample_rate(u32), [13..15]=fft_size(u16),
///  [15..19]=min_db(f32), [19..23]=max_db(f32)` => 23 bytes total, followed by `fft_size` u8 bins.
const WATERFALL_HDR_LEN: usize = 23;

/// Peak-hold downsamples a binary waterfall frame (23-byte header + N u8 bins) by `factor` (2, 4, 8...).
/// Preserves narrow carriers/signals cleanly while slashing bandwidth 2x-8x on weak/Cloudflare links!
fn downsample_waterfall_frame(frame: &Bytes, factor: usize) -> Bytes {
    if factor <= 1 || frame.len() <= WATERFALL_HDR_LEN {
        return frame.clone();
    }
    let bins = &frame[WATERFALL_HDR_LEN..];
    let out_bins = bins.len() / factor;
    if out_bins < 64 || out_bins > u16::MAX as usize {
        return frame.clone();
    }
    let mut out = Vec::with_capacity(WATERFALL_HDR_LEN + out_bins);
    out.extend_from_slice(&frame[..WATERFALL_HDR_LEN]);
    // Update u16 fft_size at bytes 13..15 ONLY (do NOT clobber f32 min_db at 15..19!)
    out[13..15].copy_from_slice(&(out_bins as u16).to_le_bytes());
    for chunk in bins.chunks_exact(factor) {
        let mut mx = 0u8;
        for &v in chunk {
            if v > mx {
                mx = v;
            }
        }
        out.push(mx);
    }
    Bytes::from(out)
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let client_id = state.next_client_id.fetch_add(1, Ordering::Relaxed);
    let clients = state.client_count.fetch_add(1, Ordering::SeqCst) + 1;
    info!("WebSDR client #{} connected (active: {})", client_id, clients);

    let (mut ws_tx, mut ws_rx) = socket.split();
    // 3-tier prioritized WebSocket egress queues (prevents waterfall from EVER stalling audio or ping/control over Cloudflare Tunnel!):
    // 1. ctrl_tx (highest priority): JSON control, pong, RDS, digital text, hw_state
    // 2. audio_tx (second priority, tight bound = 8): live PCM audio frames
    // 3. wf_out_tx (lowest priority, tight bound = 2): waterfall frames (stale frames dropped immediately on backpressure!)
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<Message>(32);
    let (audio_tx, mut audio_rx) = mpsc::channel::<Message>(8);
    let (wf_out_tx, mut wf_out_rx) = mpsc::channel::<Message>(2);

    {
        let init_payload = serde_json::json!({
            "type": "init",
            "client_id": client_id,
            "receiver": state.receiver_state.read().clone(),
            "hardware": state.hw_state.read().clone(),
            "config": state.app_cfg.read().clone(),
            "sysmon": state.sys_metrics.read().clone(),
            "modes": DemodMode::all_specs(),
            "presets": default_presets(),
            "decoders": probe_all_decoders(),
            "ctcss_tones": CTCSS_TONES,
            "dcs_codes": DCS_CODES,
            "dab_channels": DAB_CHANNELS.iter().map(|&(c, f)| (c, f)).collect::<Vec<_>>(),
            "fm_stations": state.broadcast_store.fm_stations.read().clone(),
            "map_qth": state.map_store.get_qth(),
            "map_stations": state.map_store.list_stations(),
            "rtltcp_server": state.rtltcp_server.status(),
            "active_recording": state.recorder.active_channel(),
            "ntp": crate::ntp::current_status(),
            "ism433_sensors": state.ism433_sensors.read().clone(),
            "client_count": clients,
        });
        let _ = ctrl_tx.send(Message::Text(init_payload.to_string().into())).await;
        // If a system update is currently in progress, immediately show the update screen to this user too!
        let upd_snap = read_update_status_json(false);
        if matches!(upd_snap["state"].as_str(), Some("running") | Some("restarting")) {
            let ev = serde_json::json!({
                "type": "system_update",
                "update": upd_snap,
            });
            let _ = ctrl_tx.send(Message::Text(ev.to_string().into())).await;
        }
        if state.receiver_state.read().mode.spec().is_digital {
            crate::ntp::spawn_sync_and_broadcast(
                state.broadcast_store.events_tx.clone(),
                format!("connect:{}", state.receiver_state.read().mode.spec().label),
            );
        }
    }

    let writer_handle = tokio::spawn(async move {
        loop {
            let next_msg = tokio::select! {
                biased;
                m = ctrl_rx.recv() => m,
                m = audio_rx.recv() => m,
                m = wf_out_rx.recv() => m,
            };
            let Some(msg) = next_msg else {
                break;
            };
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let init_rx = state.receiver_state.read().clone();
    let init_mode = init_rx.mode;
    let init_low = init_rx.low_cut_hz;
    let init_high = init_rx.high_cut_hz;
    let audio_muted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Enabled once client announces ADPCM capability (Viewport / Audio adpcm:true) so stale cached tabs NEVER hear static!
    let adpcm_enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Per-client adaptive bandwidth tier: 0 = high (full power), 1 = medium (2x), 2 = low (4x WF / 3x audio)
    let net_tier = Arc::new(AtomicU8::new(0));
    // Client waterfall viewport width hint (in pixels * zoom) so server never sends wasted invisible FFT bins
    let client_wf_width = Arc::new(AtomicU16::new(2048));

    // Task 1: Adaptive viewport-matched FFT waterfall streamer with peak-hold decimation, FPS cap & strict cap-2 backpressure drop!
    let mut wf_rx = state.wf_tx.subscribe();
    let wf_tier = net_tier.clone();
    let wf_width = client_wf_width.clone();
    let wf_task = tokio::spawn(async move {
        let mut last_sent = Instant::now() - Duration::from_secs(1);
        loop {
            match wf_rx.recv().await {
                Ok(frame) => {
                    // Strict cap-2 queue: if even 1-2 waterfall frames are still queued in TCP/Cloudflare tunnel,
                    // drop this frame immediately so latency stays rock-low and browser NEVER freezes!
                    if wf_out_tx.capacity() == 0 {
                        continue;
                    }
                    let tier = wf_tier.load(Ordering::Relaxed);
                    let min_gap = match tier {
                        1 => Duration::from_millis(75),  // ~13 FPS on medium link
                        2 => Duration::from_millis(150), // ~6.6 FPS on weak link
                        _ => Duration::ZERO,             // Full configured FPS on good link
                    };
                    if !min_gap.is_zero() && last_sent.elapsed() < min_gap {
                        continue;
                    }
                    last_sent = Instant::now();
                    // Compute exact power-of-two factor matching client viewport width AND network tier
                    let src_bins = frame.len().saturating_sub(WATERFALL_HDR_LEN);
                    let vp = (wf_width.load(Ordering::Relaxed) as usize).clamp(320, 8192);
                    let base_target = vp.next_power_of_two().clamp(512, 4096);
                    let tier_target = match tier {
                        1 => (base_target / 2).max(512),
                        2 => (base_target / 4).max(256),
                        _ => base_target,
                    };
                    let mut factor = 1usize;
                    while src_bins / (factor * 2) >= tier_target && src_bins / (factor * 2) >= 256 {
                        factor *= 2;
                    }
                    let payload = if factor > 1 {
                        downsample_waterfall_frame(&frame, factor)
                    } else {
                        frame
                    };
                    let _ = wf_out_tx.try_send(Message::Binary(payload));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // Task 2: Periodic hardware & system resource telemetry (1 Hz) + live BroadcastStore events (FM scan / background RDS)
    let hw_state_ref = state.hw_state.clone();
    let sys_metrics_ref = state.sys_metrics.clone();
    let rtltcp_ref = state.rtltcp_server.clone();
    let rec_ref = state.recorder.clone();
    let count_ref = state.client_count.clone();
    let mut events_rx = state.broadcast_store.events_tx.subscribe();
    let hw_out_tx = ctrl_tx.clone();
    let hw_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let payload = serde_json::json!({
                        "type": "hw_state",
                        "hardware": hw_state_ref.read().clone(),
                        "sysmon": sys_metrics_ref.read().clone(),
                        "rtltcp_server": rtltcp_ref.status(),
                        "active_recording": rec_ref.active_channel(),
                        "client_count": count_ref.load(Ordering::Relaxed),
                    });
                    if hw_out_tx
                        .try_send(Message::Text(payload.to_string().into()))
                        .is_err()
                        && hw_out_tx.is_closed()
                    {
                        break;
                    }
                }
                ev = events_rx.recv() => {
                    match ev {
                        Ok(val) => {
                            let _ = hw_out_tx.try_send(Message::Text(val.to_string().into()));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    // Task 3: Shared-operator synced DDC + Demodulator + Digital / RDS + Built-in Native DAB/DAB+ Engine
    let mut iq_rx = state.iq_tx.subscribe();
    let dsp_rx_state = state.receiver_state.clone();
    let dsp_dirty = state.receiver_dirty.clone();
    let dsp_muted = audio_muted.clone();
    let dsp_adpcm = adpcm_enabled.clone();
    let dsp_tier = net_tier.clone();
    let dsp_store = state.broadcast_store.clone();
    let dsp_logos = state.logos.clone();
    let dsp_map = state.map_store.clone();
    let dsp_sstv = state.sstv_gallery.clone();
    let dsp_sstv_clear_gen = state.sstv_clear_gen.clone();
    let dsp_ism433 = state.ism433_sensors.clone();
    let dsp_hw_cmd_tx = state.hw_cmd_tx.clone();
    let dsp_rtltcp_flag = state.rtltcp_server.active_flag();
    let adv_cfg = Arc::new(RwLock::new(ActiveAdvancedConfig::default()));
    let dsp_adv_cfg = adv_cfg.clone();
    let bank_scanner = Arc::new(RwLock::new(BankScanner::new()));
    let dsp_scanner = bank_scanner.clone();
    let dsp_out_tx = ctrl_tx.clone();
    let dsp_audio_tx = audio_tx.clone();
    let dsp_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dsp_stop_bg = dsp_stop.clone();
    // Run heavy DSP on a dedicated OS thread via spawn_blocking so Tokio async I/O
    // (WebSocket ping/pong, tuning commands, HTTP API, waterfall) NEVER stalls or freezes!
    let dsp_task = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Handle::current();
        let mut ddc = DigitalDownConverter::new(
            Demodulator::required_ddc_rate(init_mode),
            init_low,
            init_high,
        );
        let mut demod = Demodulator::new();
        let mut digital = DigitalEngine::new();
        let mut adv_engine = AdvancedEngine::new();
        let mut baseband_buf: Vec<Complex32> = Vec::with_capacity(8192);
        let mut dab_rx: Option<(u64, u64, u32, String, dabradio::DabReceiver)> = None;
        let mut dab_iq_buf: Vec<Complex32> = Vec::new();
        let mut dab_meter_div: u32 = 0;
        let mut dab_search_started: Option<Instant> = None;
        let mut dab_cooldown_until: Option<Instant> = None;
        let mut dab_slow_blocks: u32 = 0;
        let mut dab_last_key: Option<(u64, u64, u32)> = None;
        let mut adpcm_idx: i32 = 24;
        let mut last_sstv_clear_gen = dsp_sstv_clear_gen.load(Ordering::Acquire);

        let fast_block_dbfs = |raw: &[u8]| -> f32 {
            let lut = &*IQ_LUT;
            let pairs = raw.len() / 2;
            if pairs == 0 {
                return -120.0;
            }
            let step = (pairs / 512).max(1);
            let mut sum_sq = 0.0f32;
            let mut cnt = 0usize;
            let mut i = 0usize;
            while i < pairs {
                let re = lut[raw[i * 2] as usize];
                let im = lut[raw[i * 2 + 1] as usize];
                sum_sq += re * re + im * im;
                cnt += 1;
                i += step;
            }
            let pwr = (sum_sq / cnt.max(1) as f32).max(1e-12);
            (10.0 * pwr.log10()).clamp(-120.0, 0.0)
        };

        loop {
            if dsp_stop_bg.load(Ordering::Relaxed) || dsp_out_tx.is_closed() {
                break;
            }
            let mut block = match rt.block_on(tokio::time::timeout(
                Duration::from_millis(150),
                iq_rx.recv(),
            )) {
                Ok(Ok(b)) => b,
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
                Err(_) => continue,
            };
            if dsp_stop_bg.load(Ordering::Relaxed) {
                break;
            }

            // In exclusive rtl_tcp server mode, suspend all local WebSDR DSP (zero CPU & zero conflicts)
            if dsp_rtltcp_flag.load(Ordering::Relaxed) {
                if dab_rx.is_some() {
                    dab_rx = None;
                    dab_iq_buf.clear();
                    dab_iq_buf.shrink_to_fit();
                }
                continue;
            }

            let shared_snap = dsp_rx_state.read().clone();
            let params = shared_snap.to_channel_params();

            // Stale-IQ drop valve: NEVER fall behind real-time!
            // Keep locked DAB contiguous unless severely backlogged (>10 blocks);
            // for all other modes (and unlocked DAB), always jump to freshest IQ!
            let dab_locked = dab_rx.as_ref().map(|(_, _, _, _, d)| d.has_sync()).unwrap_or(false);
            let max_q = if params.mode == DemodMode::Dab && dab_locked { 10 } else { 2 };
            while iq_rx.len() > max_q {
                match iq_rx.try_recv() {
                    Ok(newer) => block = newer,
                    Err(_) => break,
                }
            }

            // ---- Native Built-In DAB / DAB+ Receiver (HE-AAC + MP2 + FIC + DLS + MOT Slideshow) ----
            if params.mode == DemodMode::Dab {
                let emit_dab_idle_meter = |dbfs: f32, div: &mut u32| {
                    *div = div.wrapping_add(1);
                    if *div % 6 == 0 {
                        let tier = dsp_tier.load(Ordering::Relaxed).min(2);
                        let use_adpcm = dsp_adpcm.load(Ordering::Relaxed);
                        let mut frame = Vec::with_capacity(6);
                        frame.push(AUDIO_FRAME_TAG);
                        frame.extend_from_slice(&dbfs.to_le_bytes());
                        let flags = ((tier & 0x03) << 3) | if use_adpcm { 1 << 5 } else { 0 };
                        frame.push(flags);
                        let _ = dsp_audio_tx.try_send(Message::Binary(frame.into()));
                    }
                };

                // Out-of-band / too-narrow sample rate guard: never spin dabradio on FM/UHF/non-DAB frequencies!
                if block.sample_rate < 1_540_000 || !is_valid_dab_freq(params.tune_freq_hz) {
                    if dab_rx.is_some() {
                        dab_rx = None;
                        dab_iq_buf.clear();
                    }
                    dab_search_started = None;
                    dab_cooldown_until = None;
                    dab_slow_blocks = 0;
                    dab_last_key = None;
                    emit_dab_idle_meter(fast_block_dbfs(&block.samples), &mut dab_meter_div);
                    continue;
                }

                let (ch_label, raw_ch_freq) = lookup_dab_channel(params.tune_freq_hz)
                    .map(|(c, f)| (c.to_string(), f))
                    .unwrap_or_else(|| {
                        (
                            format!("{:.3}M", block.center_freq_hz as f64 / 1e6),
                            block.center_freq_hz,
                        )
                    });
                let ch_freq = if (raw_ch_freq as i64 - block.center_freq_hz as i64).abs() + 768_000
                    <= (block.sample_rate as i64) / 2
                {
                    raw_ch_freq
                } else {
                    block.center_freq_hz
                };

                let cur_key = (block.center_freq_hz, ch_freq, block.sample_rate);
                if dab_last_key != Some(cur_key) {
                    // Frequency or sample rate changed: immediately cancel any cooldown and acquire fresh!
                    dab_last_key = Some(cur_key);
                    dab_cooldown_until = None;
                    dab_search_started = Some(Instant::now());
                    dab_slow_blocks = 0;
                    if dab_rx.as_ref().map(|(_, ch, _, _, _)| *ch) != Some(ch_freq) {
                        dsp_rx_state.write().dab_sid = None;
                    }
                    dab_rx = None;
                }

                // Duty-cycled cooldown watchdog when unlocked on an empty/wrong channel (caps CPU < 25%)
                if let Some(until) = dab_cooldown_until {
                    if Instant::now() < until {
                        emit_dab_idle_meter(fast_block_dbfs(&block.samples), &mut dab_meter_div);
                        continue;
                    }
                    dab_cooldown_until = None;
                    dab_search_started = Some(Instant::now());
                    dab_slow_blocks = 0;
                }

                let need_new = match &dab_rx {
                    Some((cf, ch, sr, _, _)) => {
                        *cf != block.center_freq_hz || *ch != ch_freq || *sr != block.sample_rate
                    }
                    None => true,
                };
                if need_new {
                    match dabradio::DabReceiver::new(
                        block.sample_rate,
                        block.center_freq_hz as f64,
                        ch_freq as f64,
                    ) {
                        Ok(mut r) => {
                            if let Some(sid) = dsp_rx_state.read().dab_sid {
                                r.select_service(Some(sid));
                            }
                            *dsp_store.active_dab_channel.write() = Some(ch_label.clone());
                            dab_search_started.get_or_insert_with(Instant::now);
                            dab_rx = Some((
                                block.center_freq_hz,
                                ch_freq,
                                block.sample_rate,
                                ch_label.clone(),
                                r,
                            ));
                        }
                        Err(e) => {
                            debug!("DABReceiver init error: {}", e);
                            dab_rx = None;
                            emit_dab_idle_meter(fast_block_dbfs(&block.samples), &mut dab_meter_div);
                            continue;
                        }
                    }
                }

                let mut trigger_cooldown = false;
                if let Some((_, ch_hz, _, ref ch_name, ref mut dab)) = dab_rx {
                    let wanted_sid = dsp_rx_state.read().dab_sid;
                    if wanted_sid.is_some() && wanted_sid != dab.selected_service() {
                        dab.select_service(wanted_sid);
                    }

                    let lut = &*IQ_LUT;
                    dab_iq_buf.clear();
                    dab_iq_buf.reserve(block.samples.len() / 2);
                    for pair in block.samples.chunks_exact(2) {
                        dab_iq_buf.push(Complex32::new(
                            lut[pair[0] as usize],
                            lut[pair[1] as usize],
                        ));
                    }

                    let t_dab = Instant::now();
                    let dab_out = dab.process(&dab_iq_buf);
                    let dab_elapsed = t_dab.elapsed();

                    if dab.has_sync() {
                        dab_search_started = None;
                        dab_slow_blocks = 0;
                    } else {
                        if dab_elapsed > Duration::from_millis(55) {
                            dab_slow_blocks += 1;
                        }
                        let search_expired = dab_search_started
                            .map(|t| t.elapsed() > Duration::from_millis(1600))
                            .unwrap_or(false);
                        if dab_slow_blocks >= 4 || search_expired {
                            trigger_cooldown = true;
                        }
                    }

                    if dab_out.ensemble_changed {
                        if dab.selected_service().is_none() {
                            let first_sid = dab
                                .ensemble()
                                .services
                                .iter()
                                .find(|s| s.coding.is_some())
                                .map(|s| s.sid);
                            if let Some(sid) = first_sid {
                                dab.select_service(Some(sid));
                                dsp_rx_state.write().dab_sid = Some(sid);
                                dsp_dirty.store(true, Ordering::Release);
                                *dsp_store.active_dab_sid.write() =
                                    Some(format!("0x{:04X}", sid));
                            }
                        }
                        let ens = build_ensemble_from_dabradio(ch_name, ch_hz, dab, &dsp_store);
                        dsp_store
                            .dab_ensembles
                            .write()
                            .insert(ch_name.clone(), ens.clone());
                        let payload = serde_json::json!({
                            "type": "dab_ensemble",
                            "ensemble": ens,
                        });
                        let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                    }

                    if let Some(dls) = dab_out.dls {
                        if let Some(sid) =
                            dab.playing_service().or_else(|| dab.selected_service())
                        {
                            let sid_str = format!("0x{:04X}", sid);
                            if let Some(ens) = dsp_store.dab_ensembles.write().get_mut(ch_name) {
                                if let Some(svc) =
                                    ens.services.iter_mut().find(|s| s.sid == sid_str)
                                {
                                    svc.dls = dls.clone();
                                }
                            }
                            let payload = serde_json::json!({
                                "type": "dab_dls",
                                "channel": ch_name,
                                "sid": sid_str,
                                "dls": dls,
                            });
                            let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                            let log_payload = serde_json::json!({
                                "type": "digital",
                                "message": DigitalMessage::decode("DAB+", format!("[{}] {}", ch_name, dls)),
                            });
                            let _ =
                                dsp_out_tx.try_send(Message::Text(log_payload.to_string().into()));
                        }
                    }

                    for slide in dab_out.slides {
                        if let Some(sid) =
                            dab.playing_service().or_else(|| dab.selected_service())
                        {
                            let sid_str = format!("0x{:04X}", sid);
                            dsp_logos.store_mot_logo(&sid_str, &slide.content_type, &slide.data);
                            dsp_store
                                .dab_icons
                                .write()
                                .insert(sid_str.clone(), (slide.content_type, slide.data));
                            if let Some(ens) = dsp_store.dab_ensembles.write().get_mut(ch_name) {
                                if let Some(svc) =
                                    ens.services.iter_mut().find(|s| s.sid == sid_str)
                                {
                                    svc.has_mot_icon = true;
                                }
                            }
                            let ts = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis();
                            let icon_url = format!("/api/dab/icon/{}?v={}", sid_str, ts);
                            let payload = serde_json::json!({
                                "type": "dab_slide",
                                "channel": ch_name,
                                "sid": sid_str,
                                "icon_url": icon_url,
                            });
                            let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                            let log_payload = serde_json::json!({
                                "type": "digital",
                                "message": DigitalMessage::decode(
                                    "DAB+ MOT",
                                    format!(
                                        "Odebrano ikonę MOT Slideshow dla {} ({})",
                                        sid_str,
                                        slide.name.as_deref().unwrap_or("image")
                                    ),
                                ),
                            });
                            let _ =
                                dsp_out_tx.try_send(Message::Text(log_payload.to_string().into()));
                        }
                    }

                    let send_pcm = !dsp_muted.load(Ordering::Relaxed);
                    let tier = dsp_tier.load(Ordering::Relaxed).min(2);
                    dab_meter_div = dab_meter_div.wrapping_add(1);
                    if !dab_out.audio.is_empty() || dab_meter_div % 6 == 0 {
                        let mono_samples = dab_out.audio.len() / 2;
                        let step = match tier { 1 => 2, 2 => 3, _ => 1 };
                        let use_adpcm = dsp_adpcm.load(Ordering::Relaxed);
                        let byte_len = if send_pcm && mono_samples > 0 {
                            if use_adpcm {
                                11 + (mono_samples / step) / 2 + 2
                            } else {
                                6 + (mono_samples / step) * 2
                            }
                        } else {
                            6
                        };
                        let mut frame = Vec::with_capacity(byte_len);
                        frame.push(AUDIO_FRAME_TAG);
                        frame.extend_from_slice(&dab_out.level_dbfs.to_le_bytes());
                        let mut flags = ((tier & 0x03) << 3) | if use_adpcm { 1 << 5 } else { 0 };
                        if dab.has_sync() {
                            flags |= (1 << 0) | (1 << 2); // SQL open + OFDM/FIC LOCK
                        }
                        if !dab_out.audio.is_empty() {
                            flags |= 1 << 1; // HE-AAC / Stereo audio active
                        }
                        frame.push(flags);
                        if send_pcm && mono_samples > 0 {
                            let gain = params.volume * 32767.0;
                            let mono: Vec<i16> = dab_out
                                .audio
                                .chunks_exact(2)
                                .map(|lr| ((lr[0] + lr[1]) * 0.5 * gain).clamp(-32768.0, 32767.0) as i16)
                                .collect();
                            if use_adpcm {
                                append_adaptive_adpcm_i16(&mut frame, &mono, tier, &mut adpcm_idx);
                            } else {
                                append_adaptive_pcm_i16(&mut frame, &mono, tier);
                            }
                        }
                        let _ = dsp_audio_tx.try_send(Message::Binary(frame.into()));
                    }
                }
                if trigger_cooldown {
                    // Reset dabradio internal buffer & rest briefly so empty/wrong frequencies NEVER spin CPU!
                    dab_rx = None;
                    dab_iq_buf.clear();
                    dab_search_started = None;
                    dab_slow_blocks = 0;
                    dab_cooldown_until = Some(Instant::now() + Duration::from_millis(700));
                }
                continue;
            } else if dab_rx.is_some() || dab_last_key.is_some() {
                dab_rx = None;
                dab_iq_buf.clear();
                dab_iq_buf.shrink_to_fit();
                dab_search_started = None;
                dab_cooldown_until = None;
                dab_slow_blocks = 0;
                dab_last_key = None;
            }
            let req_rate = Demodulator::required_ddc_rate(params.mode);
            ddc.set_target_rate(req_rate, params.low_cut_hz, params.high_cut_hz);
            digital.notify_tune_freq(params.tune_freq_hz);

            let offset_hz = params.tune_freq_hz as f64 - block.center_freq_hz as f64;
            let half_bw = block.sample_rate as f64 * 0.49;
            let clamped_offset = offset_hz.clamp(-half_bw, half_bw);

            baseband_buf.clear();
            ddc.process_block(&block.samples, block.sample_rate, clamped_offset, &mut baseband_buf);

            let out = demod.demodulate(&baseband_buf, &params);
            if let Some(tone) = demod.take_tone_update() {
                let payload = serde_json::json!({
                    "type": "tone_detect",
                    "ctcss_hz": tone.ctcss_hz,
                    "dcs_code": tone.dcs_code,
                    "dcs_inverted": tone.dcs_inverted,
                    "dcs_label": tone.dcs_label,
                });
                let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                if let Some(hz) = tone.ctcss_hz {
                    let log_payload = serde_json::json!({
                        "type": "digital",
                        "message": DigitalMessage::decode(
                            "CTCSS",
                            format!("Wykryto ton subakustyczny {:.1} Hz ({:.4} MHz)", hz, params.tune_freq_hz as f64 / 1e6),
                        ),
                    });
                    let _ = dsp_out_tx.try_send(Message::Text(log_payload.to_string().into()));
                } else if let Some(ref lbl) = tone.dcs_label {
                    let log_payload = serde_json::json!({
                        "type": "digital",
                        "message": DigitalMessage::decode(
                            "DCS",
                            format!("Wykryto kod cyfrowy DCS {} ({:.4} MHz)", lbl, params.tune_freq_hz as f64 / 1e6),
                        ),
                    });
                    let _ = dsp_out_tx.try_send(Message::Text(log_payload.to_string().into()));
                }
            }
            let voice_audio = VoiceAudioParams {
                volume: params.volume,
                audio_gain_db: params.audio_gain_db,
                voice_enhance: params.voice_enhance,
                audio_comp: params.audio_comp,
            };
            {
                let clear_gen = dsp_sstv_clear_gen.load(Ordering::Acquire);
                if clear_gen != last_sstv_clear_gen {
                    last_sstv_clear_gen = clear_gen;
                    digital.reset_image_decoders();
                }
                let rx_cur = dsp_rx_state.read();
                digital.set_nxdn_scrambler_key(rx_cur.nxdn_scrambler_key);
                digital.set_p25_trunking(rx_cur.p25_trunking, rx_cur.p25_tg_filter, params.tune_freq_hz);
            }
            let (dig_msgs, ext_pcm) = digital.process(
                params.mode,
                &out,
                &baseband_buf,
                &block.samples,
                block.center_freq_hz,
                block.sample_rate,
                voice_audio,
            );

            // Execute automatic P25 Trunking frequency hop (Control Channel <-> Voice Grant)
            if params.mode == DemodMode::P25 {
                if let Some(action) = digital.take_p25_trunk_action() {
                    let target_hz = match action {
                        crate::dsp::digital::p25::P25TrunkAction::TuneVoice { freq_hz, .. } => freq_hz,
                        crate::dsp::digital::p25::P25TrunkAction::ReturnToControl { freq_hz } => freq_hz,
                    };
                    let mut need_center_hw = false;
                    let snap = {
                        let mut rx = dsp_rx_state.write();
                        rx.tune_freq_hz = target_hz;
                        let half = (block.sample_rate as i64) * 42 / 100;
                        if (target_hz as i64 - rx.center_freq_hz as i64).abs() > half {
                            rx.center_freq_hz = target_hz;
                            need_center_hw = true;
                        }
                        rx.clone()
                    };
                    if need_center_hw {
                        let tx = dsp_hw_cmd_tx.read().clone();
                        let _ = tx.try_send(HardwareCommand::SetCenterFreq(target_hz));
                    }
                    dsp_dirty.store(true, Ordering::Release);
                    let _ = dsp_store.events_tx.send(serde_json::json!({
                        "type": "receiver_sync",
                        "source_id": 0u64,
                        "receiver": snap,
                    }));
                }
            }

            for msg in dig_msgs {
                // Automatically extract geographic coordinates (APRS / FT8 / FT4 / RTTY / Maidenhead QTH) and plot on map!
                dsp_map.ingest_digital_message(&msg, params.tune_freq_hz, &dsp_store.events_tx);
                let payload = serde_json::json!({
                    "type": "digital",
                    "message": msg,
                });
                let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
            }

            // Stream live ISM 433 / LPD433 wireless weather & telemetry sensor readings
            // Deduplicates same physical sensor (e.g. 2E CH1) in place and preserves existing metrics!
            for reading in digital.take_ism433_updates() {
                let updated = {
                    let mut list = dsp_ism433.write();
                    let pos_opt = list.iter().position(|s| {
                        s.key == reading.key
                            || (s.channel.is_some()
                                && s.channel == reading.channel
                                && s.sensor_id.eq_ignore_ascii_case(&reading.sensor_id))
                    });
                    if let Some(pos) = pos_opt {
                        let prev = list.remove(pos);
                        let mut merged = reading.clone();
                        merged.count = prev.count.saturating_add(1);
                        if merged.temperature_c.is_none() {
                            merged.temperature_c = prev.temperature_c;
                        }
                        if merged.humidity_pct.is_none() {
                            merged.humidity_pct = prev.humidity_pct;
                        }
                        if merged.pressure_hpa.is_none() {
                            merged.pressure_hpa = prev.pressure_hpa;
                        }
                        if merged.wind_ms.is_none() {
                            merged.wind_ms = prev.wind_ms;
                        }
                        if merged.rain_mm.is_none() {
                            merged.rain_mm = prev.rain_mm;
                        }
                        if merged.battery_ok.is_none() {
                            merged.battery_ok = prev.battery_ok;
                        }
                        list.insert(0, merged.clone());
                        merged
                    } else {
                        list.insert(0, reading.clone());
                        if list.len() > 48 {
                            list.truncate(48);
                        }
                        reading
                    }
                };
                let _ = dsp_store.events_tx.send(serde_json::json!({
                    "type": "ism433_sensor",
                    "sensor": updated,
                }));
            }

            // Stream live SSTV / NOAA APT / METEOR-M2 image status and decoded PNG images!
            if matches!(params.mode, DemodMode::Sstv | DemodMode::NoaaApt | DemodMode::Meteor) {
                for ev in digital.take_sstv_updates() {
                    match ev {
                        SstvOutput::Status(st) => {
                            let payload = serde_json::json!({
                                "type": "sstv_status",
                                "status": st,
                            });
                            let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                        }
                        SstvOutput::Image(img) => {
                            let is_live_update = img.id.starts_with("noaa-live-") || img.id.starts_with("meteor-live-");
                            {
                                let mut g = dsp_sstv.write();
                                if let Some(pos) = g.iter().position(|x| x.id == img.id) {
                                    g.remove(pos);
                                }
                                g.insert(0, img.clone());
                                if g.len() > 16 {
                                    g.truncate(16);
                                }
                            }
                            let _ = dsp_store.events_tx.send(serde_json::json!({
                                "type": "sstv_image",
                                "image": img,
                            }));
                            if !is_live_update {
                                let proto_lbl = match params.mode {
                                    DemodMode::NoaaApt => "NOAA-APT",
                                    DemodMode::Meteor => "METEOR-M2",
                                    _ => "SSTV",
                                };
                                let log_payload = serde_json::json!({
                                    "type": "digital",
                                    "message": DigitalMessage::with_meta(
                                        proto_lbl,
                                        Some(img.mode_name.clone()),
                                        None,
                                        format!(
                                            "Odebrano obraz {} ({}×{}, sync {}%) @ {:.3} MHz",
                                            img.mode_name,
                                            img.width,
                                            img.height,
                                            img.quality_pct,
                                            img.freq_hz as f64 / 1e6
                                        ),
                                        None,
                                    ),
                                });
                                let _ = dsp_out_tx.try_send(Message::Text(log_payload.to_string().into()));
                            }
                        }
                    }
                }
            }

            // Push live structured RDS card updates whenever RDS changes
            if params.mode == DemodMode::Wfm {
                if let Some(rds) = digital.take_rds_update(out.stereo_pilot) {
                    if rds.ps.trim().len() >= 2 || rds.pi.is_some() {
                        dsp_store.update_fm_station_rds(
                            params.tune_freq_hz,
                            &rds.ps,
                            rds.pi.as_deref(),
                            Some(&rds.pty_name),
                        );
                    }
                    let payload = serde_json::json!({
                        "type": "rds",
                        "rds": rds,
                    });
                    let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                }
            }

            // Push live structured Color Code / NAC & Time Slot telemetry for DMR, TETRA, and P25
            if matches!(params.mode, DemodMode::Dmr | DemodMode::Tetra | DemodMode::P25) {
                if let Some(meta) = digital.take_voice_meta_update(params.mode) {
                    let payload = serde_json::json!({
                        "type": "voice_meta",
                        "meta": meta,
                    });
                    let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                }
            }

            // Run PC Advanced Mode DSP engine only when user explicitly enabled a feature (zero overhead otherwise!)
            let mut adv_pcm: Option<Vec<i16>> = None;
            {
                let cfg_cur = dsp_adv_cfg.read().clone();
                adv_engine.configure(cfg_cur.active_feature_id, cfg_cur.params);
            }
            if adv_engine.is_active() {
                let (adv_tel, maybe_pcm) = adv_engine.process(
                    &baseband_buf,
                    req_rate as f32,
                    &out.audio_f32,
                    &block.samples,
                    block.center_freq_hz,
                    block.sample_rate,
                    params.tune_freq_hz,
                    out.s_meter_db,
                );
                if let Some(p) = maybe_pcm {
                    adv_pcm = Some(p);
                }
                if let Some(tel) = adv_tel {
                    let payload = serde_json::json!({
                        "type": "advanced_telemetry",
                        "telemetry": tel,
                    });
                    let _ = dsp_out_tx.try_send(Message::Text(payload.to_string().into()));
                }
            }

            // Smart Normal-Mode Channel Bank Scanner (true spectral SNR + FM quieting carrier detector)
            let scan_muted = {
                let mut sc = dsp_scanner.write();
                if sc.is_active() {
                    let acts = sc.process_block(
                        Instant::now(),
                        &block.samples,
                        block.center_freq_hz,
                        block.sample_rate,
                        out.s_meter_db,
                        out.fm_oob_noise,
                        out.tone_matched,
                        digital.is_voice_synced(params.mode),
                    );
                    let m = sc.should_mute_audio();
                    drop(sc);
                    if !acts.is_empty() {
                        apply_bank_scan_actions(
                            acts,
                            &dsp_rx_state,
                            &dsp_dirty,
                            &dsp_hw_cmd_tx,
                            &dsp_store.events_tx,
                            &dsp_out_tx,
                            block.sample_rate,
                        );
                    }
                    m
                } else {
                    false
                }
            };

            let pcm_slice = adv_pcm
                .as_deref()
                .or(ext_pcm.as_deref())
                .unwrap_or(&out.audio_pcm);
            if !pcm_slice.is_empty() {
                let send_pcm = !dsp_muted.load(Ordering::Relaxed) && !scan_muted;
                let use_adpcm = dsp_adpcm.load(Ordering::Relaxed);
                let tier = dsp_tier.load(Ordering::Relaxed).min(2);
                let step = match tier { 1 => 2, 2 => 3, _ => 1 };
                let byte_len = if send_pcm {
                    if use_adpcm {
                        11 + (pcm_slice.len() / step) / 2 + 2
                    } else {
                        6 + (pcm_slice.len() / step) * 2
                    }
                } else {
                    6
                };
                let mut frame = Vec::with_capacity(byte_len);
                frame.push(AUDIO_FRAME_TAG);
                frame.extend_from_slice(&out.s_meter_db.to_le_bytes());
                let mut flags = ((tier & 0x03) << 3) | if use_adpcm { 1 << 5 } else { 0 };
                if out.squelch_open {
                    flags |= 1 << 0;
                }
                if out.stereo_pilot {
                    flags |= 1 << 1;
                }
                if out.pll_locked || digital.is_voice_synced(params.mode) {
                    flags |= 1 << 2;
                }
                frame.push(flags);
                if send_pcm {
                    if use_adpcm {
                        append_adaptive_adpcm_i16(&mut frame, pcm_slice, tier, &mut adpcm_idx);
                    } else {
                        append_adaptive_pcm_i16(&mut frame, pcm_slice, tier);
                    }
                }
                let _ = dsp_audio_tx.try_send(Message::Binary(frame.into()));
            }
        }
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        if let Message::Text(txt) = msg {
            match serde_json::from_str::<ClientMsg>(&txt) {
                Ok(ClientMsg::Tune {
                    tune_freq_hz,
                    center_freq_hz,
                }) => {
                    if state.rtltcp_server.is_active() {
                        continue;
                    }
                    // Manual tune stops active bank scan cleanly so manual control always wins
                    if bank_scanner.read().is_active() {
                        let snap = bank_scanner.write().stop();
                        let _ = ctrl_tx.try_send(Message::Text(
                            serde_json::json!({ "type": "bank_scan_state", "scan": snap }).to_string().into(),
                        ));
                    }
                    let tune_freq_hz = tune_freq_hz
                        .map(|f| f.clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ));
                    let mut new_cf = center_freq_hz
                        .map(|f| f.clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ));
                    if let Some(tf) = tune_freq_hz {
                        if new_cf.is_none() {
                            let hw = state.hw_state.read().clone();
                            let half = (hw.sample_rate as i64) * 45 / 100;
                            if (tf as i64 - hw.center_freq_hz as i64).abs() > half {
                                new_cf = Some(tf);
                            }
                        }
                    }
                    if let Some(cf) = new_cf {
                        state.send_hw_cmd(HardwareCommand::SetCenterFreq(cf)).await;
                        state.receiver_state.write().center_freq_hz = cf;
                    }
                    if let Some(tf) = tune_freq_hz {
                        state.receiver_state.write().tune_freq_hz = tf;
                    }
                    state.notify_receiver_changed(client_id);
                }
                Ok(ClientMsg::Mode {
                    mode,
                    low_cut_hz,
                    high_cut_hz,
                }) => {
                    let spec = mode.spec();
                    {
                        let mut p = state.receiver_state.write();
                        p.mode = mode;
                        let (def_lo, def_hi) = if mode == DemodMode::Sstv && p.tune_freq_hz >= 30_000_000 {
                            (-6_250.0, 6_250.0) // VHF/UHF ISS SSTV uses NFM!
                        } else {
                            (spec.default_low_cut, spec.default_high_cut)
                        };
                        p.low_cut_hz = low_cut_hz.unwrap_or(def_lo);
                        p.high_cut_hz = high_cut_hz.unwrap_or(def_hi);
                    }
                    state.notify_receiver_changed(client_id);
                    if spec.is_digital {
                        crate::ntp::spawn_sync_and_broadcast(
                            state.broadcast_store.events_tx.clone(),
                            format!("mode:{}", spec.label),
                        );
                    }
                }
                Ok(ClientMsg::Filter {
                    low_cut_hz,
                    high_cut_hz,
                }) => {
                    {
                        let mut p = state.receiver_state.write();
                        p.low_cut_hz = low_cut_hz;
                        p.high_cut_hz = high_cut_hz;
                    }
                    state.notify_receiver_changed(client_id);
                }
                Ok(ClientMsg::Audio {
                    squelch_db,
                    volume,
                    audio_gain_db,
                    voice_enhance,
                    audio_comp,
                    agc,
                    nr,
                    deemphasis_us,
                    muted,
                    fm_enhance,
                    fm_dehiss,
                    fm_bass_db,
                    fm_clarity_db,
                    tone_mode,
                    ctcss_hz,
                    dcs_code,
                    dcs_inverted,
                    nxdn_scrambler_key,
                    p25_trunking,
                    p25_tg_filter,
                    adpcm,
                }) => {
                    let mut shared_changed = false;
                    {
                        let mut p = state.receiver_state.write();
                        if let Some(sq) = squelch_db {
                            p.squelch_db = sq;
                            shared_changed = true;
                        }
                        if let Some(v) = volume {
                            p.volume = v;
                            shared_changed = true;
                        }
                        if let Some(g) = audio_gain_db {
                            p.audio_gain_db = g.clamp(0.0, 24.0);
                            shared_changed = true;
                        }
                        if let Some(ve) = voice_enhance {
                            p.voice_enhance = ve;
                            shared_changed = true;
                        }
                        if let Some(ac) = audio_comp {
                            p.audio_comp = ac;
                            shared_changed = true;
                        }
                        if let Some(a) = agc {
                            p.agc_enabled = a;
                            shared_changed = true;
                        }
                        if let Some(n) = nr {
                            p.nr_enabled = n;
                            shared_changed = true;
                        }
                        if let Some(d) = deemphasis_us {
                            p.deemphasis_us = d;
                            shared_changed = true;
                        }
                        if let Some(fe) = fm_enhance {
                            p.fm_enhance = fe;
                            shared_changed = true;
                        }
                        if let Some(fd) = fm_dehiss {
                            p.fm_dehiss = fd;
                            shared_changed = true;
                        }
                        if let Some(fb) = fm_bass_db {
                            p.fm_bass_db = fb;
                            shared_changed = true;
                        }
                        if let Some(fc) = fm_clarity_db {
                            p.fm_clarity_db = fc;
                            shared_changed = true;
                        }
                        if let Some(tm) = tone_mode {
                            let norm = match tm.to_ascii_lowercase().as_str() {
                                "ctcss" => "ctcss",
                                "dcs" => "dcs",
                                _ => "off",
                            };
                            p.tone_mode = norm.to_string();
                            shared_changed = true;
                        }
                        if let Some(hz) = ctcss_hz {
                            p.ctcss_hz = hz.clamp(67.0, 254.1);
                            shared_changed = true;
                        }
                        if let Some(code) = dcs_code {
                            p.dcs_code = code;
                            shared_changed = true;
                        }
                        if let Some(inv) = dcs_inverted {
                            p.dcs_inverted = inv;
                            shared_changed = true;
                        }
                        if let Some(key) = nxdn_scrambler_key {
                            p.nxdn_scrambler_key = key & 0x7FFF;
                            shared_changed = true;
                        }
                        if let Some(pt) = p25_trunking {
                            p.p25_trunking = pt;
                            shared_changed = true;
                        }
                        if let Some(tg) = p25_tg_filter {
                            p.p25_tg_filter = tg;
                            shared_changed = true;
                        }
                    }
                    if let Some(m) = muted {
                        audio_muted.store(m, Ordering::Relaxed);
                    }
                    if let Some(a) = adpcm {
                        adpcm_enabled.store(a, Ordering::Relaxed);
                    }
                    if shared_changed {
                        state.notify_receiver_changed(client_id);
                    }
                }
                Ok(ClientMsg::Hw {
                    sample_rate,
                    gain_auto,
                    gain_tenths_db,
                    ppm,
                    direct_sampling,
                    v4_notch_filter,
                    bias_tee,
                    rtl_agc,
                }) => {
                    if state.rtltcp_server.is_active() {
                        continue;
                    }
                    {
                        let mut cfg = state.app_cfg.write();
                        if let Some(sr) = sample_rate {
                            cfg.sample_rate = sr;
                        }
                        if let Some(ga) = gain_auto {
                            cfg.gain_auto = ga;
                        }
                        if let Some(g) = gain_tenths_db {
                            cfg.gain_tenths_db = g;
                        }
                        if let Some(p) = ppm {
                            cfg.ppm = p;
                        }
                        if let Some(ds) = direct_sampling {
                            cfg.direct_sampling = ds;
                        }
                        if let Some(nf) = v4_notch_filter {
                            cfg.v4_notch_filter = nf;
                        }
                        if let Some(bt) = bias_tee {
                            cfg.bias_tee = bt;
                        }
                        if let Some(agc) = rtl_agc {
                            cfg.rtl_agc = agc;
                        }
                    }
                    state.receiver_dirty.store(true, Ordering::Release);
                    if let Some(sr) = sample_rate {
                        state.send_hw_cmd(HardwareCommand::SetSampleRate(sr)).await;
                    }
                    if let Some(ga) = gain_auto {
                        state.send_hw_cmd(HardwareCommand::SetGainAuto(ga)).await;
                    }
                    if let Some(g) = gain_tenths_db {
                        state.send_hw_cmd(HardwareCommand::SetGainTenthsDb(g)).await;
                    }
                    if let Some(p) = ppm {
                        state.send_hw_cmd(HardwareCommand::SetPpm(p)).await;
                    }
                    if let Some(ds) = direct_sampling {
                        state.send_hw_cmd(HardwareCommand::SetDirectSampling(ds)).await;
                    }
                    if let Some(nf) = v4_notch_filter {
                        state.send_hw_cmd(HardwareCommand::SetV4NotchFilter(nf)).await;
                    }
                    if let Some(bt) = bias_tee {
                        state.send_hw_cmd(HardwareCommand::SetBiasTee(bt)).await;
                    }
                    if let Some(agc) = rtl_agc {
                        state.send_hw_cmd(HardwareCommand::SetRtlAgc(agc)).await;
                    }
                }
                Ok(ClientMsg::DabSelect { sid }) => {
                    state.receiver_state.write().dab_sid = Some(sid);
                    let sid_str = format!("0x{:04X}", sid);
                    *state.broadcast_store.active_dab_sid.write() = Some(sid_str.clone());
                    if let Some(ch) = state.broadcast_store.active_dab_channel.read().clone() {
                        if let Some(ens) = state.broadcast_store.dab_ensembles.write().get_mut(&ch) {
                            ens.active_sid = Some(sid_str);
                        }
                    }
                    state.notify_receiver_changed(client_id);
                }
                Ok(ClientMsg::NetQuality { tier }) => {
                    let code = match tier.to_ascii_lowercase().as_str() {
                        "low" => 2u8,
                        "medium" | "eco" => 1u8,
                        _ => 0u8,
                    };
                    net_tier.store(code, Ordering::Relaxed);
                }
                Ok(ClientMsg::Ping { t }) => {
                    let pong = serde_json::json!({ "type": "pong", "t": t });
                    let _ = ctrl_tx.try_send(Message::Text(pong.to_string().into()));
                }
                Ok(ClientMsg::Viewport { width, adpcm }) => {
                    client_wf_width.store(width.clamp(320, 8192), Ordering::Relaxed);
                    // Only v0.3.0-beta.8+ clients send Viewport, and all of them support 4:1 IMA-ADPCM
                    adpcm_enabled.store(adpcm.unwrap_or(true), Ordering::Relaxed);
                }
                Ok(ClientMsg::Advanced { feature_id, params }) => {
                    let mut g = adv_cfg.write();
                    g.active_feature_id = feature_id;
                    g.params = params;
                }
                Ok(ClientMsg::BankScan {
                    action,
                    list_name,
                    channels,
                    snr_threshold_db,
                    hold_sec,
                    dwell_ms,
                }) => {
                    if state.rtltcp_server.is_active() {
                        continue;
                    }
                    let hw = state.hw_state.read().clone();
                    let acts = match action.as_str() {
                        "start" => {
                            let chs = channels.unwrap_or_default();
                            bank_scanner.write().start(
                                list_name.unwrap_or_else(|| "Lista skanowania".to_string()),
                                chs,
                                snr_threshold_db.unwrap_or(8.0),
                                hold_sec.unwrap_or(2.5),
                                dwell_ms.unwrap_or(260),
                                hw.center_freq_hz,
                                hw.sample_rate,
                            )
                        }
                        "stop" => vec![BankScanAction::EmitState(bank_scanner.write().stop())],
                        "skip" => bank_scanner.write().skip_current(hw.center_freq_hz, hw.sample_rate),
                        "hold" => vec![BankScanAction::EmitState(bank_scanner.write().pause_on_current())],
                        "resume" => bank_scanner.write().resume(hw.center_freq_hz, hw.sample_rate),
                        "update_params" => vec![BankScanAction::EmitState(
                            bank_scanner
                                .write()
                                .update_params(snr_threshold_db, hold_sec, dwell_ms),
                        )],
                        _ => Vec::new(),
                    };
                    if !acts.is_empty() {
                        apply_bank_scan_actions(
                            acts,
                            &state.receiver_state,
                            &state.receiver_dirty,
                            &state.hw_cmd_tx,
                            &state.broadcast_store.events_tx,
                            &ctrl_tx,
                            hw.sample_rate,
                        );
                    }
                }
                Err(e) => {
                    debug!("Invalid WS JSON message: {} ({})", e, txt);
                }
            }
        }
    }

    dsp_stop.store(true, Ordering::Relaxed);
    wf_task.abort();
    hw_task.abort();
    dsp_task.abort();
    writer_handle.abort();

    let remaining = state.client_count.fetch_sub(1, Ordering::SeqCst) - 1;
    info!("WebSDR client disconnected (active: {})", remaining);
}


// ============================================================================
// User Account (Username Change), Admin Predefined Channel Catalog,
// User Channel Groups & Favorites, DMR Virtual Hotspot,
// Background Recording / Replay Engine, and Software Update Checker
// ============================================================================

#[derive(Deserialize)]
struct UsernameReq {
    new_username: String,
}

async fn api_auth_username(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UsernameReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    let old = user.username.clone();
    match state.auth.change_username(&old, &req.new_username) {
        Ok(new_u) => {
            state.recorder.rename_user(&old, &new_u);
            Json(serde_json::json!({
                "ok": true,
                "username": new_u,
                "message": format!("Zmieniono nazwę użytkownika na '{}'.", new_u),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

// ---- Admin Predefined Channel Catalog ----

async fn api_presets_catalog(State(state): State<AppState>) -> Json<serde_json::Value> {
    let qth = state.map_store.get_qth();
    let list = state.preset_store.list_annotated(qth.lat, qth.lon);
    Json(serde_json::json!({
        "ok": true,
        "qth": qth,
        "presets": list,
    }))
}

async fn api_admin_upsert_preset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut ch): Json<PredefinedChannel>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_presets") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    // Transparently optimize & transcode any inline data:image/... logos into /api/logos/<id>
    if ch.logo_url.trim().starts_with("data:image/")
        || ch.dab_stations.iter().any(|s| s.logo_url.trim().starts_with("data:image/"))
    {
        let logos = state.logos.clone();
        let mut ch_in = ch.clone();
        if let Ok(updated) = tokio::task::spawn_blocking(move || {
            if let Some(u) = logos.ingest_data_url(&ch_in.logo_url) {
                ch_in.logo_url = u;
            }
            for sub in ch_in.dab_stations.iter_mut() {
                if let Some(u) = logos.ingest_data_url(&sub.logo_url) {
                    sub.logo_url = u;
                }
            }
            ch_in
        })
        .await
        {
            ch = updated;
        }
    }
    match state.preset_store.upsert(ch) {
        Ok(saved) => Json(serde_json::json!({
            "ok": true,
            "preset": saved,
            "message": format!("Zapisano kanał '{}'.", saved.name),
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_admin_delete_preset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_presets") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    match state.preset_store.delete(&id) {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

// ---- User Channel Groups & Favorites ----

async fn api_user_list_groups(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    Json(serde_json::json!({
        "ok": true,
        "groups": state.auth.list_groups(&user.username),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct CreateGroupReq {
    name: String,
}

async fn api_user_create_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateGroupReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state.auth.create_group(&user.username, &req.name) {
        Ok(g) => Json(serde_json::json!({ "ok": true, "group": g })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_user_delete_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state.auth.delete_group(&user.username, &id) {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_user_add_group_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Json(mut ch): Json<UserChannel>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    // Auto-attach Admin logo matching this frequency if user didn't provide one,
    // or optimize inline data:image/... logo automatically into /api/logos/<id>
    if ch.logo_url.trim().is_empty() {
        if let Some(logo) = state.preset_store.find_logo_for_freq(ch.freq_hz) {
            ch.logo_url = logo;
        }
    } else if ch.logo_url.trim().starts_with("data:image/") {
        let logos = state.logos.clone();
        let raw_url = ch.logo_url.clone();
        if let Ok(Some(new_url)) = tokio::task::spawn_blocking(move || logos.ingest_data_url(&raw_url)).await {
            ch.logo_url = new_url;
        }
    }
    match state.auth.add_channel_to_group(&user.username, &group_id, ch) {
        Ok(saved) => Json(serde_json::json!({ "ok": true, "channel": saved })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_user_delete_group_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((group_id, channel_id)): Path<(String, String)>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state
        .auth
        .delete_channel_from_group(&user.username, &group_id, &channel_id)
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_user_toggle_channel_fav(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state.auth.toggle_channel_favorite(&user.username, &channel_id) {
        Ok(fav) => Json(serde_json::json!({ "ok": true, "favorite": fav })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ReorderChannelsReq {
    channel_ids: Vec<String>,
}

async fn api_user_reorder_group_channels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Json(req): Json<ReorderChannelsReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state
        .auth
        .reorder_group_channels(&user.username, &group_id, &req.channel_ids)
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ToggleFavoriteBandReq {
    band_id: String,
}

async fn api_user_get_favorite_bands(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    Json(serde_json::json!({
        "ok": true,
        "favorite_bands": state.auth.list_favorite_bands(&user.username),
    }))
    .into_response()
}

async fn api_user_toggle_favorite_band(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ToggleFavoriteBandReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state.auth.toggle_favorite_band(&user.username, &req.band_id) {
        Ok(favorite_bands) => Json(serde_json::json!({
            "ok": true,
            "favorite_bands": favorite_bands,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

// ---- User Saved Channel Scan Lists (Normal-Mode Bank Scanner) ----

async fn api_user_list_scan_lists(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    Json(serde_json::json!({
        "ok": true,
        "scan_lists": state.auth.list_scan_lists(&user.username),
    }))
    .into_response()
}

async fn api_user_upsert_scan_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(list): Json<ScanList>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state.auth.upsert_scan_list(&user.username, list) {
        Ok(saved) => Json(serde_json::json!({
            "ok": true,
            "scan_list": saved,
            "scan_lists": state.auth.list_scan_lists(&user.username),
            "message": "Zapisano listę skanowania!",
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_user_delete_scan_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state.auth.delete_scan_list(&user.username, &id) {
        Ok(()) => Json(serde_json::json!({
            "ok": true,
            "scan_lists": state.auth.list_scan_lists(&user.username),
            "message": "Usunięto listę skanowania.",
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

// ---- DMR Virtual Hotspot (BrandMeister / DMR+ / TGIF) ----

async fn api_dmr_hotspot_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let cfg = state.app_cfg.read().clone();
    let talkgroups: Vec<String> = cfg
        .dmr_hotspot_talkgroups
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    Json(serde_json::json!({
        "ok": true,
        "enabled": cfg.dmr_hotspot_enabled,
        "network": cfg.dmr_hotspot_network,
        "host": cfg.dmr_hotspot_host,
        "port": cfg.dmr_hotspot_port,
        "dmr_id": cfg.dmr_hotspot_dmr_id,
        "callsign": cfg.dmr_hotspot_callsign,
        "has_password": !cfg.dmr_hotspot_password.is_empty(),
        "talkgroups": talkgroups,
        "talkgroups_raw": cfg.dmr_hotspot_talkgroups,
    }))
}

#[derive(Deserialize)]
struct DmrHotspotReq {
    enabled: bool,
    network: String,
    host: String,
    port: u16,
    dmr_id: String,
    callsign: String,
    #[serde(default)]
    password: Option<String>,
    talkgroups: String,
}

async fn api_admin_dmr_hotspot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DmrHotspotReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_dmr_hotspot") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    {
        let mut cfg = state.app_cfg.write();
        cfg.dmr_hotspot_enabled = req.enabled;
        cfg.dmr_hotspot_network = req.network.trim().to_string();
        cfg.dmr_hotspot_host = req.host.trim().to_string();
        cfg.dmr_hotspot_port = req.port;
        cfg.dmr_hotspot_dmr_id = req.dmr_id.trim().to_string();
        cfg.dmr_hotspot_callsign = req.callsign.trim().to_uppercase();
        if let Some(pw) = req.password {
            if !pw.is_empty() {
                cfg.dmr_hotspot_password = pw;
            }
        }
        cfg.dmr_hotspot_talkgroups = req.talkgroups.trim().to_string();
        let _ = cfg.save();
    }
    Json(serde_json::json!({
        "ok": true,
        "message": if req.enabled {
            "Zapisano i włączono DMR Virtual Hotspot (BrandMeister / internetowe grupy TG)."
        } else {
            "DMR Virtual Hotspot wyłączony."
        }
    }))
    .into_response()
}

async fn api_dmr_hotspot_lastheard(State(state): State<AppState>) -> Json<serde_json::Value> {
    let cfg = state.app_cfg.read().clone();
    if !cfg.dmr_hotspot_enabled {
        return Json(serde_json::json!({
            "ok": false,
            "enabled": false,
            "items": [],
            "message": "DMR Virtual Hotspot jest wyłączony przez administratora."
        }));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .user_agent("RadioServer/0.3 (by Mandarin)")
        .build();
    let mut items: Vec<serde_json::Value> = Vec::new();
    if let Ok(c) = client {
        if let Ok(resp) = c
            .get("https://api.brandmeister.network/v2/lh?limit=25")
            .send()
            .await
        {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                items = arr.into_iter().take(20).collect();
            }
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "enabled": true,
        "network": cfg.dmr_hotspot_network,
        "talkgroups": cfg.dmr_hotspot_talkgroups,
        "items": items,
    }))
}

// ---- Background Recording & Replay API ----

async fn api_recordings_overview(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    let enabled = state.app_cfg.read().recording_enabled;
    Json(state.recorder.user_overview(&user.username, enabled)).into_response()
}

#[derive(Deserialize)]
struct AddScheduleReq {
    channel_name: String,
    freq_hz: u64,
    mode: DemodMode,
    start_ts: u64,
    end_ts: u64,
    #[serde(default)]
    squelch_db: Option<f32>,
    #[serde(default)]
    auto_squelch: Option<bool>,
    #[serde(default)]
    snr_threshold_db: Option<f32>,
    #[serde(default)]
    smart_autocut_beta: Option<bool>,
}

async fn api_recordings_add_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AddScheduleReq>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if !state.app_cfg.read().recording_enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": "Nagrywanie programu jest wyłączone przez administratora." })),
        )
            .into_response();
    }
    match state.recorder.add_schedule(
        &user.username,
        req.channel_name,
        req.freq_hz,
        req.mode,
        req.start_ts,
        req.end_ts,
        req.squelch_db,
        req.auto_squelch,
        req.snr_threshold_db,
        req.smart_autocut_beta,
    ) {
        Ok(sched) => Json(serde_json::json!({ "ok": true, "schedule": sched })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_recordings_del_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state
        .recorder
        .delete_schedule(&user.username, &id, user.role == UserRole::Admin)
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_recordings_del_segment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(user) = extract_token(&headers).and_then(|t| state.auth.session_user(&t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    match state
        .recorder
        .delete_recording(&user.username, &id, user.role == UserRole::Admin)
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ReplayAudioQuery {
    token: Option<String>,
}

async fn api_replay_audio(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<ReplayAudioQuery>,
) -> Response {
    let tok = extract_token(&headers).or(q.token);
    let Some(user) = tok.and_then(|t| state.auth.session_user(&t)) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(entry) =
        state
            .recorder
            .get_entry_for_user(&user.username, &id, user.role == UserRole::Admin)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(bytes) = stitch_entry_mp3(&entry, None, None) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let total = bytes.len();
    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = range_hdr.strip_prefix("bytes=") {
            let mut parts = spec.split('-');
            let start = parts
                .next()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let end = parts
                .next()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .map(|e| e.min(total.saturating_sub(1)))
                .unwrap_or_else(|| total.saturating_sub(1));
            if start <= end && start < total {
                let slice = bytes[start..=end].to_vec();
                let cr = format!("bytes {}-{}/{}", start, end, total);
                let mut resp = (
                    StatusCode::PARTIAL_CONTENT,
                    [
                        (header::CONTENT_TYPE, "audio/mpeg"),
                        (header::ACCEPT_RANGES, "bytes"),
                    ],
                    slice,
                )
                    .into_response();
                if let Ok(hv) = HeaderValue::from_str(&cr) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, hv);
                }
                return resp;
            }
        }
    }
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "audio/mpeg"),
            (header::ACCEPT_RANGES, "bytes"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
struct DownloadFragQuery {
    start_s: Option<f64>,
    end_s: Option<f64>,
    token: Option<String>,
}

async fn api_replay_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DownloadFragQuery>,
) -> Response {
    let tok = extract_token(&headers).or(q.token);
    let Some(user) = tok.and_then(|t| state.auth.session_user(&t)) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(entry) =
        state
            .recorder
            .get_entry_for_user(&user.username, &id, user.role == UserRole::Admin)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match stitch_entry_mp3(&entry, q.start_s, q.end_s) {
        Ok(mp3) => {
            let safe_name: String = entry
                .channel_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let disp = format!(
                "attachment; filename=\"radioserver_{}_{}.mp3\"",
                safe_name, entry.started_at
            );
            let mut resp = (StatusCode::OK, [(header::CONTENT_TYPE, "audio/mpeg")], mp3).into_response();
            if let Ok(hv) = HeaderValue::from_str(&disp) {
                resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
            }
            resp
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct RecToggleReq {
    enabled: bool,
}

async fn api_admin_recording_toggle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RecToggleReq>,
) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_manage") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    {
        let mut cfg = state.app_cfg.write();
        cfg.recording_enabled = req.enabled;
        let _ = cfg.save();
    }
    Json(serde_json::json!({
        "ok": true,
        "enabled": req.enabled,
        "message": if req.enabled { "Nagrywanie w tle i zakładka Replay włączone." } else { "Nagrywanie w tle wyłączone." }
    }))
    .into_response()
}

// ---- Admin Software Update Checker & Raspberry Pi APT Upgrader ----

fn update_status_paths() -> (std::path::PathBuf, std::path::PathBuf) {
    let var_dir = std::path::Path::new("/var/lib/mandarinsdr");
    if var_dir.is_dir() {
        (
            var_dir.join("update-status.json"),
            var_dir.join("update.log"),
        )
    } else {
        (
            std::env::temp_dir().join("mandarinsdr-update-status.json"),
            std::env::temp_dir().join("mandarinsdr-update.log"),
        )
    }
}

async fn api_version() -> Json<serde_json::Value> {
    let (boot_id, uptime_s) = server_boot_info();
    Json(serde_json::json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "boot_id": boot_id,
        "uptime_s": uptime_s,
    }))
}

fn read_update_status_json(include_log: bool) -> serde_json::Value {
    let (boot_id, uptime_s) = server_boot_info();
    let current = env!("CARGO_PKG_VERSION").to_string();
    let (status_path, log_path) = update_status_paths();

    let mut state_str = "idle".to_string();
    let mut percent: u8 = 0;
    let mut stage = "idle".to_string();
    let mut message = "Brak aktywnej aktualizacji.".to_string();
    let mut target_version = String::new();
    let mut updated_at: u64 = 0;

    if let Ok(raw) = std::fs::read_to_string(&status_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(s) = v.get("state").and_then(|x| x.as_str()) {
                state_str = s.to_string();
            }
            if let Some(p) = v.get("percent").and_then(|x| x.as_u64()) {
                percent = p.min(100) as u8;
            }
            if let Some(st) = v.get("stage").and_then(|x| x.as_str()) {
                stage = st.to_string();
            }
            if let Some(m) = v.get("message").and_then(|x| x.as_str()) {
                message = m.to_string();
            }
            if let Some(tv) = v.get("target_version").and_then(|x| x.as_str()) {
                target_version = tv.to_string();
            }
            if let Some(ts) = v.get("updated_at").and_then(|x| x.as_u64()) {
                updated_at = ts;
            }
        }
    }

    // Never treat a stale (> 180 s old) status file from an old crash as an active update
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if matches!(state_str.as_str(), "running" | "restarting")
        && updated_at > 0
        && now_s.saturating_sub(updated_at) > 180
    {
        state_str = "idle".to_string();
        stage = "idle".to_string();
        percent = 0;
    }

    let log_tail = if include_log {
        std::fs::read_to_string(&log_path)
            .map(|full| {
                let lines: Vec<&str> = full.lines().collect();
                let start = lines.len().saturating_sub(45);
                lines[start..].join("\n")
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    serde_json::json!({
        "ok": true,
        "state": state_str,
        "percent": percent,
        "stage": stage,
        "message": message,
        "target_version": target_version,
        "updated_at": updated_at,
        "current_version": current,
        "boot_id": boot_id,
        "uptime_s": uptime_s,
        "log": log_tail,
    })
}

/// Read-only live update status accessible to ALL logged-in users (so everyone sees the update overlay!)
async fn api_update_status() -> Json<serde_json::Value> {
    Json(read_update_status_json(false))
}

async fn api_admin_update_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_manage") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    Json(read_update_status_json(true)).into_response()
}

async fn api_admin_update_check(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_manage") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    let current = env!("CARGO_PKG_VERSION").to_string();
    let is_linux = cfg!(target_os = "linux");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent("RadioServer/0.3 (by Mandarin)")
        .build();
    if let Ok(c) = client {
        if let Ok(resp) = c
            .get("https://api.github.com/repos/bartikele/MandarinRADIO/releases?per_page=5")
            .send()
            .await
        {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                if let Some(latest) = arr.first() {
                    let tag = latest["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
                    let html_url = latest["html_url"].as_str().unwrap_or("https://github.com/bartikele/MandarinRADIO/releases").to_string();
                    let published_at = latest["published_at"].as_str().unwrap_or("").to_string();
                    let update_available = !tag.is_empty() && tag != current;
                    return Json(serde_json::json!({
                        "ok": true,
                        "current_version": current,
                        "latest_version": tag,
                        "update_available": update_available,
                        "release_url": html_url,
                        "published_at": published_at,
                        "can_auto_update": is_linux,
                    }))
                    .into_response();
                }
            }
        }
    }
    Json(serde_json::json!({
        "ok": false,
        "current_version": current,
        "can_auto_update": is_linux,
        "message": "Nie udało się połączyć z GitHub Releases (brak dostępu do internetu lub limit API)."
    }))
    .into_response()
}

async fn api_admin_update_apply(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(tok) = extract_token(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "message": "Wymagane logowanie." })),
        )
            .into_response();
    };
    if let Err(e) = state.auth.require_permission(&tok, "tab_manage") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "message": e.to_string() })),
        )
            .into_response();
    }
    #[cfg(target_os = "linux")]
    {
        let (boot_id, _) = server_boot_info();
        let (status_path, log_path) = update_status_paths();
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let init_json = serde_json::json!({
            "state": "running",
            "percent": 5,
            "stage": "init",
            "message": "Inicjalizacja aktualizacji APT (mandarinsdr-ctl)...",
            "target_version": "",
            "updated_at": now_s,
        });
        let _ = std::fs::write(&status_path, init_json.to_string());
        let _ = std::fs::write(&log_path, "==> [5%] Rozpoczynanie aktualizacji RadioServer...\n");
        // Immediately notify ALL currently logged-in users so everyone sees the update screen!
        let _ = state.broadcast_store.events_tx.send(serde_json::json!({
            "type": "system_update",
            "update": read_update_status_json(false),
        }));

        let out = tokio::process::Command::new("sh")
            .arg("-c")
            .arg("sudo -n /usr/bin/mandarinsdr-ctl update 2>&1")
            .output()
            .await;
        match out {
            Ok(o) => {
                let log = String::from_utf8_lossy(&o.stdout).to_string()
                    + &String::from_utf8_lossy(&o.stderr);
                let hint = if log.contains("no new privileges") {
                    "Uprawnienia usługi wymagają jednorazowej aktualizacji z terminala: sudo dpkg --configure -a && sudo apt update && sudo apt upgrade -y"
                } else {
                    "Błąd aktualizacji APT — sprawdź uprawnienia lub uruchom w terminalu: sudo dpkg --configure -a && sudo apt update && sudo apt upgrade -y"
                };
                if !o.status.success() {
                    let err_json = serde_json::json!({
                        "state": "error",
                        "percent": 5,
                        "stage": "error",
                        "message": hint,
                        "target_version": "",
                        "updated_at": now_s,
                    });
                    let _ = std::fs::write(&status_path, err_json.to_string());
                    let _ = std::fs::write(&log_path, &log);
                    let _ = state.broadcast_store.events_tx.send(serde_json::json!({
                        "type": "system_update",
                        "update": read_update_status_json(false),
                    }));
                } else {
                    // Broadcast live progress milestones to ALL connected logged-in users until restart/completion!
                    let ev_tx = state.broadcast_store.events_tx.clone();
                    tokio::spawn(async move {
                        let mut last_key = String::new();
                        for _ in 0..260 {
                            tokio::time::sleep(Duration::from_millis(650)).await;
                            let snap = read_update_status_json(false);
                            let st_s = snap["state"].as_str().unwrap_or("idle").to_string();
                            let pct_n = snap["percent"].as_u64().unwrap_or(0);
                            let key = format!("{}:{}", st_s, pct_n);
                            if key != last_key {
                                last_key = key;
                                let _ = ev_tx.send(serde_json::json!({
                                    "type": "system_update",
                                    "update": snap,
                                }));
                            }
                            if matches!(st_s.as_str(), "done" | "error" | "idle") {
                                break;
                            }
                        }
                    });
                }
                return Json(serde_json::json!({
                    "ok": o.status.success(),
                    "started": o.status.success(),
                    "current_version": env!("CARGO_PKG_VERSION"),
                    "boot_id": boot_id,
                    "message": if o.status.success() {
                        "Aktualizacja APT uruchomiona — postęp jest śledzony na żywo."
                    } else {
                        hint
                    },
                    "log": log,
                }))
                .into_response();
            }
            Err(e) => {
                let msg = format!("Nie udało się uruchomić APT: {}", e);
                let err_json = serde_json::json!({
                    "state": "error",
                    "percent": 5,
                    "stage": "error",
                    "message": &msg,
                    "target_version": "",
                    "updated_at": now_s,
                });
                let _ = std::fs::write(&status_path, err_json.to_string());
                return Json(serde_json::json!({
                    "ok": false,
                    "started": false,
                    "message": msg,
                }))
                .into_response();
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (boot_id, _) = server_boot_info();
        Json(serde_json::json!({
            "ok": false,
            "started": false,
            "current_version": env!("CARGO_PKG_VERSION"),
            "boot_id": boot_id,
            "message": "Automatyczna aktualizacja APT jest dostępna na Raspberry Pi (Linux). Na Windows pobierz nową wersję z GitHub Releases.",
        }))
        .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        append_adaptive_adpcm_i16, downsample_waterfall_frame, web_assets, IMA_INDEX_TABLE,
        IMA_STEP_TABLE, WATERFALL_HDR_LEN,
    };
    use axum::body::Bytes;

    #[test]
    fn test_ima_adpcm_roundtrip_snr() {
        let n = 1024usize;
        let orig: Vec<i16> = (0..n)
            .map(|i| {
                let ph = 2.0 * std::f32::consts::PI * 1000.0 * (i as f32) / 48_000.0;
                (ph.sin() * 18_000.0) as i16
            })
            .collect();
        let mut frame = Vec::new();
        let mut enc_idx = 0i32;
        append_adaptive_adpcm_i16(&mut frame, &orig, 0, &mut enc_idx);
        // 4:1 compression: 2048 bytes PCM -> ~517 bytes ADPCM!
        assert!(frame.len() < 530, "expected ~517 bytes, got {}", frame.len());

        // Decode with exact client algorithm
        let mut pred = i16::from_le_bytes([frame[0], frame[1]]) as i32;
        let mut idx = (frame[2] as i32).clamp(0, 88);
        let count = u16::from_le_bytes([frame[3], frame[4]]) as usize;
        assert_eq!(count, n);
        let mut decoded = Vec::with_capacity(count);
        decoded.push(pred as i16);
        let nibbles = &frame[5..];
        for i in 0..(count - 1) {
            let byte = nibbles[i >> 1];
            let code = if (i & 1) == 0 { byte & 0x0F } else { (byte >> 4) & 0x0F } as i32;
            let step = IMA_STEP_TABLE[idx as usize];
            let mut delta = step >> 3;
            if (code & 4) != 0 { delta += step; }
            if (code & 2) != 0 { delta += step >> 1; }
            if (code & 1) != 0 { delta += step >> 2; }
            pred = if (code & 8) != 0 { pred - delta } else { pred + delta }.clamp(-32768, 32767);
            idx = (idx + IMA_INDEX_TABLE[code as usize] as i32).clamp(0, 88);
            decoded.push(pred as i16);
        }

        let mut sig_pwr = 0.0f64;
        let mut err_pwr = 0.0f64;
        // Skip first 64 samples (1.3 ms cold-start IMA step-size ramp-up from idx=0)
        for (&a, &b) in orig[64..].iter().zip(decoded[64..].iter()) {
            let af = a as f64;
            let ef = (a as f64) - (b as f64);
            sig_pwr += af * af;
            err_pwr += ef * ef;
        }
        let snr_db = 10.0 * (sig_pwr / (err_pwr + 1.0)).log10();
        assert!(snr_db > 34.0, "IMA-ADPCM steady-state SNR too low: {:.1} dB", snr_db);
    }

    #[test]
    fn test_downsample_waterfall_frame_header_and_bins() {
        let fft_size: u16 = 4096;
        let center_hz: u64 = 100_000_000;
        let sr: u32 = 2_400_000;
        let min_db: f32 = -115.0;
        let max_db: f32 = -5.0;

        let mut raw = Vec::with_capacity(WATERFALL_HDR_LEN + fft_size as usize);
        raw.push(0x01);
        raw.extend_from_slice(&center_hz.to_le_bytes());
        raw.extend_from_slice(&sr.to_le_bytes());
        raw.extend_from_slice(&fft_size.to_le_bytes());
        raw.extend_from_slice(&min_db.to_le_bytes());
        raw.extend_from_slice(&max_db.to_le_bytes());
        for i in 0..fft_size as usize {
            raw.push((i % 251) as u8);
        }
        let orig = Bytes::from(raw);

        for factor in [2usize, 4usize] {
            let ds = downsample_waterfall_frame(&orig, factor);
            let expect_bins = (fft_size as usize) / factor;
            assert_eq!(ds.len(), WATERFALL_HDR_LEN + expect_bins);
            assert_eq!(ds[0], 0x01);
            assert_eq!(u64::from_le_bytes(ds[1..9].try_into().unwrap()), center_hz);
            assert_eq!(u32::from_le_bytes(ds[9..13].try_into().unwrap()), sr);
            assert_eq!(u16::from_le_bytes(ds[13..15].try_into().unwrap()) as usize, expect_bins);
            assert_eq!(f32::from_le_bytes(ds[15..19].try_into().unwrap()), min_db);
            assert_eq!(f32::from_le_bytes(ds[19..23].try_into().unwrap()), max_db);
        }
    }

    #[test]
    fn test_web_assets_minified_and_precompressed() {
        for (name, raw, gz, br, etag) in [
            ("index.html", web_assets::INDEX_HTML_RAW, web_assets::INDEX_HTML_GZ, web_assets::INDEX_HTML_BR, web_assets::INDEX_HTML_ETAG),
            ("style.css", web_assets::STYLE_CSS_RAW, web_assets::STYLE_CSS_GZ, web_assets::STYLE_CSS_BR, web_assets::STYLE_CSS_ETAG),
            ("app.js", web_assets::APP_JS_RAW, web_assets::APP_JS_GZ, web_assets::APP_JS_BR, web_assets::APP_JS_ETAG),
            ("audio-worklet.js", web_assets::WORKLET_JS_RAW, web_assets::WORKLET_JS_GZ, web_assets::WORKLET_JS_BR, web_assets::WORKLET_JS_ETAG),
            ("manifest.json", web_assets::MANIFEST_JSON_RAW, web_assets::MANIFEST_JSON_GZ, web_assets::MANIFEST_JSON_BR, web_assets::MANIFEST_JSON_ETAG),
            ("logo.svg", web_assets::LOGO_SVG_RAW, web_assets::LOGO_SVG_GZ, web_assets::LOGO_SVG_BR, web_assets::LOGO_SVG_ETAG),
        ] {
            assert!(!raw.is_empty(), "{name} raw must not be empty");
            assert!(gz.len() >= 18 && gz[0] == 0x1F && gz[1] == 0x8B, "{name} must have valid GZIP magic");
            assert!(!br.is_empty(), "{name} Brotli must not be empty");
            assert!(
                gz.len() < raw.len(),
                "{name} gzipped ({}) must be smaller than raw ({})",
                gz.len(),
                raw.len()
            );
            assert!(
                br.len() < raw.len(),
                "{name} brotli ({}) must be smaller than raw ({})",
                br.len(),
                raw.len()
            );
            assert!(etag.starts_with("\"rs-") && etag.ends_with('"'), "{name} invalid ETag: {etag}");
        }
        let html = std::str::from_utf8(web_assets::INDEX_HTML_RAW).unwrap();
        assert!(html.contains("/app.js?v="), "index.html must include versioned /app.js?v= for Cloudflare cache-busting");
        assert!(html.contains("/style.css?v="), "index.html must include versioned /style.css?v= for Cloudflare cache-busting");
        assert!(html.contains("/logo.svg?v="), "index.html must include versioned /logo.svg?v=");
        let js = std::str::from_utf8(web_assets::APP_JS_RAW).unwrap();
        assert!(js.contains("/audio-worklet.js?v="), "app.js must include versioned /audio-worklet.js?v=");
        let svg = std::str::from_utf8(web_assets::LOGO_SVG_RAW).unwrap();
        assert!(svg.starts_with("<svg") && !svg.contains("CorelDRAW"), "logo.svg must be optimized");
    }
}
