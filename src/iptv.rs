//! Built-in Internet TV (IPTV) Public Legal Stream Discovery & HLS Anti-CORS Proxy.
//!
//! Fetches public, open, legal FTA playlists from `iptv-org` (Poland, News, Science, Weather,
//! Documentary, Music, Sports) or any user-supplied `.m3u` URL, and safely proxies HLS `.m3u8`
//! manifests (rewriting relative/absolute URIs) and media segments so browsers never hit CORS
//! or HTTPS mixed-content blocks.

use parking_lot::RwLock;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CACHE_TTL: Duration = Duration::from_secs(30 * 60);
#[cfg(not(test))]
const ADMIN_SOURCES_FILE: &str = "mandarinsdr_iptv_sources.json";
#[cfg(not(test))]
const MANAGED_CHANNELS_FILE: &str = "mandarinsdr_iptv_managed.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminIptvSource {
    pub id: String,
    /// "stream" (single .m3u8/.mp4/.ts channel) or "playlist" (.m3u/.m3u8 list of channels)
    pub kind: String,
    pub name: String,
    pub url: String,
    pub group: String,
    pub country: String,
    pub logo: Option<String>,
    pub created_at: u64,
}

static ADMIN_SOURCES: OnceLock<RwLock<Vec<AdminIptvSource>>> = OnceLock::new();

fn admin_sources_store() -> &'static RwLock<Vec<AdminIptvSource>> {
    ADMIN_SOURCES.get_or_init(|| {
        #[cfg(not(test))]
        {
            if let Ok(raw) = std::fs::read_to_string(ADMIN_SOURCES_FILE) {
                if let Ok(list) = serde_json::from_str::<Vec<AdminIptvSource>>(&raw) {
                    return RwLock::new(list);
                }
            }
        }
        RwLock::new(Vec::new())
    })
}

fn save_admin_sources(list: &[AdminIptvSource]) {
    #[cfg(not(test))]
    {
        if let Ok(json) = serde_json::to_string_pretty(list) {
            let _ = std::fs::write(ADMIN_SOURCES_FILE, json);
        }
    }
    #[cfg(test)]
    {
        let _ = list;
    }
}

pub fn list_admin_sources() -> Vec<AdminIptvSource> {
    admin_sources_store().read().clone()
}

pub fn clear_catalog_cache() {
    cache().write().clear();
}

pub fn add_admin_source(
    kind: &str,
    name: &str,
    url: &str,
    group: &str,
    country: &str,
    logo: Option<&str>,
) -> Result<AdminIptvSource, String> {
    let clean_url = validate_public_http_url(url)?.to_string();
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Podaj nazwę kanału lub playlisty IPTV.".to_string());
    }
    let clean_kind = match kind.trim().to_ascii_lowercase().as_str() {
        "playlist" | "m3u" => "playlist",
        _ => "stream",
    };
    let clean_group = if group.trim().is_empty() {
        if clean_kind == "playlist" {
            "Playlista Admina"
        } else {
            "Kanał Admina"
        }
    } else {
        group.trim()
    };
    let clean_country = if country.trim().is_empty() {
        "PL".to_string()
    } else {
        country.trim().to_ascii_uppercase()
    };
    let clean_logo = logo
        .map(|s| xml_unescape(s.trim()))
        .filter(|s| !s.is_empty() && (s.starts_with("/api/logos/") || validate_public_http_url(s).is_ok()));

    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let entry = AdminIptvSource {
        id: format!("iptv-{}", now_ms),
        kind: clean_kind.to_string(),
        name: clean_name.to_string(),
        url: clean_url.clone(),
        group: clean_group.to_string(),
        country: clean_country,
        logo: clean_logo,
        created_at: now_s,
    };

    {
        let mut guard = admin_sources_store().write();
        if guard.iter().any(|s| s.url == clean_url) {
            return Err("Ten adres URL źródła IPTV jest już dodany.".to_string());
        }
        guard.insert(0, entry.clone());
        save_admin_sources(&guard);
    }
    clear_catalog_cache();
    Ok(entry)
}

pub fn delete_admin_source(id: &str) -> bool {
    let removed = {
        let mut guard = admin_sources_store().write();
        let before = guard.len();
        guard.retain(|s| s.id != id);
        let changed = guard.len() != before;
        if changed {
            save_admin_sources(&guard);
        }
        changed
    };
    if removed {
        clear_catalog_cache();
    }
    removed
}

// ============================================================================
// Persistent Admin-Editable Managed IPTV Channel List & 30s Health Scanner
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedIptvChannel {
    pub id: String,
    pub name: String,
    pub url: String,
    pub group: String,
    pub country: String,
    #[serde(default = "default_managed_category")]
    pub category: String,
    #[serde(default)]
    pub logo: Option<String>,
    #[serde(default)]
    pub tvg_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub last_check_ok: Option<bool>,
    #[serde(default)]
    pub last_check_ms: Option<u64>,
    #[serde(default)]
    pub last_check_err: Option<String>,
}

fn default_managed_category() -> String {
    "pl".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManagedIptvStore {
    pub initialized: bool,
    pub channels: Vec<ManagedIptvChannel>,
    #[serde(default)]
    pub blocked_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IptvHealthScanStatus {
    pub running: bool,
    pub total: usize,
    pub checked: usize,
    pub ok_count: usize,
    pub removed_count: usize,
    pub timeout_sec: u64,
    pub current_name: String,
    pub current_url: String,
    pub message: String,
    pub recent_log: Vec<String>,
}

impl Default for IptvHealthScanStatus {
    fn default() -> Self {
        Self {
            running: false,
            total: 0,
            checked: 0,
            ok_count: 0,
            removed_count: 0,
            timeout_sec: 30,
            current_name: String::new(),
            current_url: String::new(),
            message: "Gotowy do skanowania kanałów IPTV.".to_string(),
            recent_log: Vec::new(),
        }
    }
}

static MANAGED_STORE: OnceLock<RwLock<ManagedIptvStore>> = OnceLock::new();
static SCAN_STATUS: OnceLock<RwLock<IptvHealthScanStatus>> = OnceLock::new();
static SCAN_CANCEL: AtomicBool = AtomicBool::new(false);
static NEXT_CH_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn managed_store() -> &'static RwLock<ManagedIptvStore> {
    MANAGED_STORE.get_or_init(|| {
        #[cfg(not(test))]
        {
            if let Ok(raw) = std::fs::read_to_string(MANAGED_CHANNELS_FILE) {
                if let Ok(st) = serde_json::from_str::<ManagedIptvStore>(&raw) {
                    return RwLock::new(st);
                }
            }
        }
        RwLock::new(ManagedIptvStore::default())
    })
}

fn scan_status_store() -> &'static RwLock<IptvHealthScanStatus> {
    SCAN_STATUS.get_or_init(|| RwLock::new(IptvHealthScanStatus::default()))
}

fn save_managed_store(st: &ManagedIptvStore) {
    #[cfg(not(test))]
    {
        if let Ok(json) = serde_json::to_string_pretty(st) {
            let _ = std::fs::write(MANAGED_CHANNELS_FILE, json);
        }
    }
    #[cfg(test)]
    {
        let _ = st;
    }
}

fn gen_managed_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = NEXT_CH_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("ch-{}-{}", ms, seq)
}

fn normalize_category_key(cat: &str) -> String {
    match cat.trim().to_ascii_lowercase().as_str() {
        "pl" | "polska" => "pl".to_string(),
        "admin" | "custom" | "wlasne" => "admin".to_string(),
        "news" | "wiadomosci" => "news".to_string(),
        "science" | "nauka" => "science".to_string(),
        "weather" | "pogoda" => "weather".to_string(),
        "documentary" | "dokument" => "documentary".to_string(),
        "music" | "muzyka" => "music".to_string(),
        "sports" | "sport" => "sports".to_string(),
        _ => "pl".to_string(),
    }
}

pub fn get_managed_snapshot() -> ManagedIptvStore {
    managed_store().read().clone()
}

pub fn get_iptv_health_scan_status() -> IptvHealthScanStatus {
    scan_status_store().read().clone()
}

pub fn stop_iptv_health_scan() -> IptvHealthScanStatus {
    SCAN_CANCEL.store(true, Ordering::Release);
    let mut st = scan_status_store().write();
    if st.running {
        st.message = "Zatrzymywanie skanowania kanałów IPTV…".to_string();
    }
    st.clone()
}

pub fn add_managed_channel(
    name: &str,
    url: &str,
    group: &str,
    country: &str,
    category: &str,
    logo: Option<&str>,
    tvg_id: Option<&str>,
) -> Result<ManagedIptvChannel, String> {
    let clean_url = validate_public_http_url(url)?.to_string();
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Podaj nazwę kanału IPTV.".to_string());
    }
    let clean_cat = normalize_category_key(category);
    let clean_group = if group.trim().is_empty() {
        "Kanał IPTV".to_string()
    } else {
        group.trim().to_string()
    };
    let clean_country = if country.trim().is_empty() {
        if clean_cat == "pl" { "PL".to_string() } else { "INT".to_string() }
    } else {
        country.trim().to_ascii_uppercase()
    };
    let clean_logo = logo
        .map(|s| xml_unescape(s.trim()))
        .filter(|s| !s.is_empty() && (s.starts_with("/api/logos/") || validate_public_http_url(s).is_ok()));
    let clean_tvg = tvg_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let entry = ManagedIptvChannel {
        id: gen_managed_id(),
        name: clean_name.to_string(),
        url: clean_url.clone(),
        group: clean_group,
        country: clean_country,
        category: clean_cat,
        logo: clean_logo,
        tvg_id: clean_tvg,
        note: Some("Dodane przez Admina".to_string()),
        last_check_ok: None,
        last_check_ms: None,
        last_check_err: None,
    };

    {
        let mut guard = managed_store().write();
        if guard.channels.iter().any(|c| c.url == clean_url) {
            return Err("Kanał z tym adresem URL już istnieje na liście.".to_string());
        }
        // Unblock URL if Admin explicitly re-adds it
        guard.blocked_urls.retain(|u| u != &clean_url);
        guard.initialized = true;
        guard.channels.insert(0, entry.clone());
        save_managed_store(&guard);
    }
    clear_catalog_cache();
    Ok(entry)
}

pub fn update_managed_channel(
    id: &str,
    name: &str,
    url: &str,
    group: &str,
    country: &str,
    category: &str,
    logo: Option<&str>,
    tvg_id: Option<&str>,
) -> Result<ManagedIptvChannel, String> {
    let clean_url = validate_public_http_url(url)?.to_string();
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Nazwa kanału nie może być pusta.".to_string());
    }
    let clean_cat = normalize_category_key(category);
    let clean_group = if group.trim().is_empty() {
        "Kanał IPTV".to_string()
    } else {
        group.trim().to_string()
    };
    let clean_country = if country.trim().is_empty() {
        "PL".to_string()
    } else {
        country.trim().to_ascii_uppercase()
    };
    let clean_logo = logo
        .map(|s| xml_unescape(s.trim()))
        .filter(|s| !s.is_empty() && (s.starts_with("/api/logos/") || validate_public_http_url(s).is_ok()));
    let clean_tvg = tvg_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let updated = {
        let mut guard = managed_store().write();
        if guard.channels.iter().any(|c| c.id != id && c.url == clean_url) {
            return Err("Inny kanał ma już ten sam adres URL.".to_string());
        }
        let Some(ch) = guard.channels.iter_mut().find(|c| c.id == id) else {
            return Err("Nie znaleziono kanału o podanym ID.".to_string());
        };
        let url_changed = ch.url != clean_url;
        ch.name = clean_name.to_string();
        ch.url = clean_url.clone();
        ch.group = clean_group;
        ch.country = clean_country;
        ch.category = clean_cat;
        ch.logo = clean_logo;
        ch.tvg_id = clean_tvg;
        if url_changed {
            ch.last_check_ok = None;
            ch.last_check_ms = None;
            ch.last_check_err = None;
        }
        let cloned = ch.clone();
        guard.blocked_urls.retain(|u| u != &clean_url);
        save_managed_store(&guard);
        cloned
    };
    clear_catalog_cache();
    Ok(updated)
}

pub fn delete_managed_channel(id: &str) -> bool {
    let removed = {
        let mut guard = managed_store().write();
        if let Some(pos) = guard.channels.iter().position(|c| c.id == id) {
            let ch = guard.channels.remove(pos);
            if !guard.blocked_urls.iter().any(|u| u == &ch.url) {
                guard.blocked_urls.push(ch.url);
            }
            save_managed_store(&guard);
            true
        } else {
            false
        }
    };
    if removed {
        clear_catalog_cache();
    }
    removed
}

pub fn move_managed_channel(id: &str, direction: &str) -> bool {
    let moved = {
        let mut guard = managed_store().write();
        if let Some(pos) = guard.channels.iter().position(|c| c.id == id) {
            let target = match direction {
                "up" if pos > 0 => Some(pos - 1),
                "down" if pos + 1 < guard.channels.len() => Some(pos + 1),
                "top" if pos > 0 => Some(0),
                _ => None,
            };
            if let Some(t) = target {
                if direction == "top" {
                    let ch = guard.channels.remove(pos);
                    guard.channels.insert(0, ch);
                } else {
                    guard.channels.swap(pos, t);
                }
                save_managed_store(&guard);
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if moved {
        clear_catalog_cache();
    }
    moved
}

pub fn clear_blocked_urls() -> usize {
    let cleared = {
        let mut guard = managed_store().write();
        let n = guard.blocked_urls.len();
        guard.blocked_urls.clear();
        save_managed_store(&guard);
        n
    };
    clear_catalog_cache();
    cleared
}

/// Synchronizes public FTA playlists + Admin sources (or a custom M3U URL) into the editable
/// ManagedIptvStore without re-adding blocked/removed URLs.
pub async fn sync_managed_channels(
    categories: Option<Vec<String>>,
    custom_m3u: Option<&str>,
    custom_category: Option<&str>,
) -> Result<(usize, ManagedIptvStore), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("RadioServer-IPTV/0.3 (Mozilla/5.0)")
        .build()
        .map_err(|e| format!("Błąd klienta HTTP: {}", e))?;

    let mut incoming: Vec<(String, IptvChannel)> = Vec::new();

    if let Some(m3u_url) = custom_m3u.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = validate_public_http_url(m3u_url)?;
        let resp = client
            .get(parsed)
            .send()
            .await
            .map_err(|e| format!("Błąd pobierania playlisty M3U: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("Serwer M3U zwrócił HTTP {}", resp.status()));
        }
        let body = resp.text().await.unwrap_or_default();
        let cat = normalize_category_key(custom_category.unwrap_or("pl"));
        let cc = if cat == "pl" { "PL" } else { "INT" };
        for ch in parse_m3u_playlist(&body, cc) {
            incoming.push((cat.clone(), ch));
        }
    } else {
        // 1. Expand persistent Admin sources
        for ch in expand_admin_sources(&client, None).await {
            let cat = if ch.country.eq_ignore_ascii_case("PL") || ch.country.eq_ignore_ascii_case("ALL") {
                "pl".to_string()
            } else {
                "admin".to_string()
            };
            incoming.push((cat, ch));
        }

        // 2. Fetch requested public categories (default: pl + main FTA categories)
        let cats: Vec<String> = categories.unwrap_or_else(|| {
            vec![
                "pl".to_string(),
                "news".to_string(),
                "science".to_string(),
                "weather".to_string(),
                "documentary".to_string(),
                "music".to_string(),
                "sports".to_string(),
            ]
        });

        for cat_raw in cats {
            let cat = normalize_category_key(&cat_raw);
            let (urls, _, cc) = category_sources(&cat);
            let mut got_any = false;
            for url in &urls {
                if let Ok(resp) = client.get(*url).send().await {
                    if resp.status().is_success() {
                        if let Ok(text) = resp.text().await {
                            got_any = true;
                            for ch in parse_m3u_playlist(&text, cc) {
                                incoming.push((cat.clone(), ch));
                            }
                        }
                    }
                }
            }
            if !got_any || cat != "pl" {
                for ch in curated_public_channels(&cat) {
                    incoming.push((cat.clone(), ch));
                }
            }
        }
    }

    let (added, snap) = {
        let mut guard = managed_store().write();
        let blocked: HashSet<String> = guard.blocked_urls.iter().cloned().collect();
        let mut existing: HashSet<String> = guard.channels.iter().map(|c| c.url.clone()).collect();
        let mut added_count = 0usize;

        for (cat, ch) in incoming {
            if blocked.contains(&ch.url) || !existing.insert(ch.url.clone()) {
                continue;
            }
            guard.channels.push(ManagedIptvChannel {
                id: gen_managed_id(),
                name: ch.name,
                url: ch.url,
                group: ch.group,
                country: ch.country,
                category: cat,
                logo: ch.logo,
                tvg_id: ch.tvg_id,
                note: ch.note,
                last_check_ok: None,
                last_check_ms: None,
                last_check_err: None,
            });
            added_count += 1;
            if guard.channels.len() >= 1200 {
                break;
            }
        }
        guard.initialized = true;
        save_managed_store(&guard);
        (added_count, guard.clone())
    };
    clear_catalog_cache();
    Ok((added, snap))
}

/// Tests whether a single IPTV stream actually connects and delivers valid playlist/media bytes
/// within the caller's deadline (typically 30 seconds).
async fn probe_single_iptv_stream(client: &reqwest::Client, raw_url: &str) -> Result<u64, String> {
    let started = Instant::now();
    let parsed = validate_public_http_url(raw_url)?;
    let mut resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| format!("Błąd połączenia: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let final_url = resp.url().clone();
    validate_public_http_url(final_url.as_str())?;

    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let path_lo = final_url.path().to_ascii_lowercase();
    let looks_hls = path_lo.ends_with(".m3u8")
        || path_lo.ends_with(".m3u")
        || ct.contains("mpegurl")
        || ct.contains("x-mpegurl");

    if looks_hls {
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Błąd odczytu manifestu: {}", e))?;
        if !text.trim_start().starts_with("#EXTM3U") {
            return Err("Nieprawidłowy manifest HLS (brak #EXTM3U)".to_string());
        }
        let first_uri = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .ok_or_else(|| "Pusta playlista HLS (brak strumieni)".to_string())?;
        let next_url = final_url
            .join(first_uri)
            .map_err(|_| "Nieprawidłowy link wewnątrz manifestu HLS".to_string())?;
        validate_public_http_url(next_url.as_str())?;

        // If master playlist, follow first variant and verify first media segment delivers bytes!
        if text.contains("#EXT-X-STREAM-INF") {
            let var_resp = client
                .get(next_url.clone())
                .send()
                .await
                .map_err(|e| format!("Błąd wariantu HLS: {}", e))?;
            if !var_resp.status().is_success() {
                return Err(format!("Wariant HLS zwrócił HTTP {}", var_resp.status().as_u16()));
            }
            let var_final = var_resp.url().clone();
            validate_public_http_url(var_final.as_str())?;
            let var_text = var_resp
                .text()
                .await
                .map_err(|e| format!("Błąd odczytu wariantu HLS: {}", e))?;
            if !var_text.trim_start().starts_with("#EXTM3U") {
                return Err("Nieprawidłowy wariant HLS".to_string());
            }
            let seg_uri = var_text
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .ok_or_else(|| "Brak segmentów wideo w wariancie HLS".to_string())?;
            let seg_url = var_final
                .join(seg_uri)
                .map_err(|_| "Nieprawidłowy URL segmentu HLS".to_string())?;
            validate_public_http_url(seg_url.as_str())?;
            let mut seg_resp = client
                .get(seg_url)
                .send()
                .await
                .map_err(|e| format!("Błąd segmentu wideo: {}", e))?;
            if !seg_resp.status().is_success() {
                return Err(format!("Segment wideo zwrócił HTTP {}", seg_resp.status().as_u16()));
            }
            let chunk = seg_resp
                .chunk()
                .await
                .map_err(|e| format!("Błąd odbioru danych wideo: {}", e))?;
            if chunk.as_ref().map(|b| b.is_empty()).unwrap_or(true) {
                return Err("Pusty segment wideo".to_string());
            }
        } else {
            // Media playlist directly: verify first segment responds with bytes
            let mut seg_resp = client
                .get(next_url)
                .send()
                .await
                .map_err(|e| format!("Błąd segmentu HLS: {}", e))?;
            if !seg_resp.status().is_success() {
                return Err(format!("Segment HLS zwrócił HTTP {}", seg_resp.status().as_u16()));
            }
            let chunk = seg_resp
                .chunk()
                .await
                .map_err(|e| format!("Błąd odbioru segmentu: {}", e))?;
            if chunk.as_ref().map(|b| b.is_empty()).unwrap_or(true) {
                return Err("Pusty segment HLS".to_string());
            }
        }
        return Ok(started.elapsed().as_millis() as u64);
    }

    // Direct stream (.mp4, .ts, etc.): confirm first media chunk arrives
    let chunk = resp
        .chunk()
        .await
        .map_err(|e| format!("Błąd odczytu strumienia: {}", e))?;
    if chunk.as_ref().map(|b| b.is_empty()).unwrap_or(true) {
        return Err("Strumień nie wysyła danych".to_string());
    }
    Ok(started.elapsed().as_millis() as u64)
}

/// Starts a background sequential IPTV health scanner that checks channels one by one
/// with a strict `timeout_sec` (default 30s) limit and automatically removes dead streams.
pub fn start_iptv_health_scan(
    category_filter: Option<String>,
    timeout_sec: u64,
    events_tx: tokio::sync::broadcast::Sender<serde_json::Value>,
) -> Result<IptvHealthScanStatus, String> {
    let timeout_sec = timeout_sec.clamp(5, 60);
    {
        let st = scan_status_store().read();
        if st.running {
            return Err("Skanowanie kanałów IPTV jest już w toku.".to_string());
        }
    }

    let targets: Vec<ManagedIptvChannel> = {
        let guard = managed_store().read();
        let cat_f = category_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
        guard
            .channels
            .iter()
            .filter(|c| match cat_f {
                None => true,
                Some("pl") => {
                    c.category.eq_ignore_ascii_case("pl")
                        || c.country.eq_ignore_ascii_case("PL")
                        || c.country.eq_ignore_ascii_case("ALL")
                }
                Some(k) => c.category.eq_ignore_ascii_case(k),
            })
            .cloned()
            .collect()
    };

    if targets.is_empty() {
        return Err("Brak kanałów do przeskanowania (najpierw załaduj lub dodaj kanały IPTV).".to_string());
    }

    SCAN_CANCEL.store(false, Ordering::Release);
    let init = IptvHealthScanStatus {
        running: true,
        total: targets.len(),
        checked: 0,
        ok_count: 0,
        removed_count: 0,
        timeout_sec,
        current_name: targets[0].name.clone(),
        current_url: targets[0].url.clone(),
        message: format!(
            "Rozpoczęto sekwencyjne skanowanie {} kanałów (limit {} s na kanał)…",
            targets.len(),
            timeout_sec
        ),
        recent_log: Vec::new(),
    };
    *scan_status_store().write() = init.clone();
    let _ = events_tx.send(serde_json::json!({
        "type": "iptv_scan_status",
        "scan": init,
    }));

    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(timeout_sec.min(15)))
            .timeout(Duration::from_secs(timeout_sec))
            .redirect(reqwest::redirect::Policy::limited(6))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/126.0 Safari/537.36")
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                let mut st = scan_status_store().write();
                st.running = false;
                st.message = format!("Błąd klienta HTTP: {}", e);
                let snap = st.clone();
                drop(st);
                let _ = events_tx.send(serde_json::json!({
                    "type": "iptv_scan_status",
                    "scan": snap,
                }));
                return;
            }
        };

        for ch in targets {
            if SCAN_CANCEL.load(Ordering::Acquire) {
                break;
            }

            {
                let mut st = scan_status_store().write();
                st.current_name = ch.name.clone();
                st.current_url = ch.url.clone();
                st.message = format!(
                    "Sprawdzanie ({}/{}): {} (limit {} s)…",
                    st.checked + 1,
                    st.total,
                    ch.name,
                    timeout_sec
                );
                let snap = st.clone();
                drop(st);
                let _ = events_tx.send(serde_json::json!({
                    "type": "iptv_scan_status",
                    "scan": snap,
                }));
            }

            let probe_res = tokio::time::timeout(
                Duration::from_secs(timeout_sec),
                probe_single_iptv_stream(&client, &ch.url),
            )
            .await;

            if SCAN_CANCEL.load(Ordering::Acquire) {
                break;
            }

            let (ok_ms, err_msg) = match probe_res {
                Ok(Ok(ms)) => (Some(ms), None),
                Ok(Err(e)) => (None, Some(e)),
                Err(_) => (None, Some(format!("Timeout > {} s (brak połączenia)", timeout_sec))),
            };

            if let Some(ms) = ok_ms {
                {
                    let mut guard = managed_store().write();
                    if let Some(item) = guard.channels.iter_mut().find(|c| c.id == ch.id) {
                        item.last_check_ok = Some(true);
                        item.last_check_ms = Some(ms);
                        item.last_check_err = None;
                    }
                    save_managed_store(&guard);
                }
                let mut st = scan_status_store().write();
                st.checked += 1;
                st.ok_count += 1;
                st.recent_log.insert(0, format!("✓ OK ({} ms) — {}", ms, ch.name));
                if st.recent_log.len() > 60 {
                    st.recent_log.truncate(60);
                }
                let snap = st.clone();
                drop(st);
                let _ = events_tx.send(serde_json::json!({
                    "type": "iptv_scan_status",
                    "scan": snap,
                }));
            } else {
                let reason = err_msg.unwrap_or_else(|| "Brak połączenia".to_string());
                {
                    let mut guard = managed_store().write();
                    guard.channels.retain(|c| c.id != ch.id);
                    if !guard.blocked_urls.iter().any(|u| u == &ch.url) {
                        guard.blocked_urls.push(ch.url.clone());
                    }
                    save_managed_store(&guard);
                }
                clear_catalog_cache();
                let mut st = scan_status_store().write();
                st.checked += 1;
                st.removed_count += 1;
                st.recent_log.insert(0, format!("✕ USUNIĘTO — {} ({})", ch.name, reason));
                if st.recent_log.len() > 60 {
                    st.recent_log.truncate(60);
                }
                let snap = st.clone();
                drop(st);
                let _ = events_tx.send(serde_json::json!({
                    "type": "iptv_scan_status",
                    "scan": snap,
                }));
            }
        }

        let cancelled = SCAN_CANCEL.load(Ordering::Acquire);
        let snap = {
            let mut st = scan_status_store().write();
            st.running = false;
            st.current_name.clear();
            st.current_url.clear();
            st.message = if cancelled {
                format!(
                    "Przerwano skanowanie ({}/{}). Działające: {}, usunięte: {}.",
                    st.checked, st.total, st.ok_count, st.removed_count
                )
            } else {
                format!(
                    "Zakończono skanowanie ({}/{}). Pozostawiono: {}, usunięto niedziałające: {}.",
                    st.checked, st.total, st.ok_count, st.removed_count
                )
            };
            st.clone()
        };
        let _ = events_tx.send(serde_json::json!({
            "type": "iptv_scan_status",
            "scan": snap,
        }));
    });

    Ok(init)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IptvChannel {
    pub name: String,
    pub url: String,
    pub logo: Option<String>,
    pub group: String,
    pub country: String,
    pub note: Option<String>,
    #[serde(default)]
    pub tvg_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IptvCatalogResponse {
    pub ok: bool,
    pub category: String,
    pub source_label: String,
    pub count: usize,
    pub channels: Vec<IptvChannel>,
    pub notice: Option<String>,
}

struct CachedPlaylist {
    fetched_at: Instant,
    channels: Vec<IptvChannel>,
    source_label: String,
}

static CATALOG_CACHE: OnceLock<RwLock<HashMap<String, CachedPlaylist>>> = OnceLock::new();

fn cache() -> &'static RwLock<HashMap<String, CachedPlaylist>> {
    CATALOG_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn category_sources(cat: &str) -> (Vec<&'static str>, &'static str, &'static str) {
    match cat {
        "admin" => (vec![], "Źródła administratora (zapisane .m3u8 / .m3u)", "PL"),
        "pl" => (
            vec![
                "https://raw.githubusercontent.com/Free-TV/IPTV/master/playlists/playlist_poland.m3u8",
                "https://iptv-org.github.io/iptv/countries/pl.m3u",
                "https://iptv-org.github.io/iptv/languages/pol.m3u",
            ],
            "Polska — Free-TV + iptv-org (PL + język polski) + źródła Admina",
            "PL",
        ),
        "news" => (
            vec!["https://iptv-org.github.io/iptv/categories/news.m3u"],
            "Wiadomości (iptv-org publiczne FTA)",
            "INT",
        ),
        "science" => (
            vec!["https://iptv-org.github.io/iptv/categories/science.m3u"],
            "Nauka i Kosmos (iptv-org publiczne FTA)",
            "INT",
        ),
        "weather" => (
            vec!["https://iptv-org.github.io/iptv/categories/weather.m3u"],
            "Pogoda (iptv-org publiczne FTA)",
            "INT",
        ),
        "documentary" => (
            vec!["https://iptv-org.github.io/iptv/categories/documentary.m3u"],
            "Dokumentalne (iptv-org publiczne FTA)",
            "INT",
        ),
        "music" => (
            vec!["https://iptv-org.github.io/iptv/categories/music.m3u"],
            "Muzyka (iptv-org publiczne FTA)",
            "INT",
        ),
        "sports" => (
            vec!["https://iptv-org.github.io/iptv/categories/sports.m3u"],
            "Sport (iptv-org publiczne FTA)",
            "INT",
        ),
        _ => (
            vec![
                "https://raw.githubusercontent.com/Free-TV/IPTV/master/playlists/playlist_poland.m3u8",
                "https://iptv-org.github.io/iptv/countries/pl.m3u",
                "https://iptv-org.github.io/iptv/languages/pol.m3u",
            ],
            "Polska — Free-TV + iptv-org (PL + język polski) + źródła Admina",
            "PL",
        ),
    }
}

async fn expand_admin_sources(client: &reqwest::Client, only_country: Option<&str>) -> Vec<IptvChannel> {
    let sources = list_admin_sources();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for src in sources {
        if let Some(cc) = only_country {
            if !src.country.is_empty()
                && !src.country.eq_ignore_ascii_case("ALL")
                && !src.country.eq_ignore_ascii_case(cc)
            {
                continue;
            }
        }
        if src.kind == "playlist" {
            if let Ok(parsed_url) = validate_public_http_url(&src.url) {
                if let Ok(resp) = client.get(parsed_url).send().await {
                    if resp.status().is_success() {
                        if let Ok(body) = resp.text().await {
                            for mut ch in parse_m3u_playlist(&body, &src.country) {
                                if ch.group == "Publiczne IPTV" {
                                    ch.group = src.group.clone();
                                }
                                if ch.note.is_none() {
                                    ch.note = Some(format!("Lista: {}", src.name));
                                }
                                if seen.insert(ch.url.clone()) {
                                    out.push(ch);
                                }
                            }
                        }
                    }
                }
            }
        } else if seen.insert(src.url.clone()) {
            out.push(IptvChannel {
                name: src.name,
                url: src.url,
                logo: src.logo,
                group: src.group,
                country: src.country,
                note: Some("Dodane przez Admina".to_string()),
                tvg_id: None,
            });
        }
    }
    out
}

/// Curated legal, open public FTA streams included immediately as fallback / quick-start pins.
fn curated_public_channels(cat: &str) -> Vec<IptvChannel> {
    let mut out = Vec::new();
    let add = |v: &mut Vec<IptvChannel>, name: &str, url: &str, group: &str, country: &str| {
        v.push(IptvChannel {
            name: name.to_string(),
            url: url.to_string(),
            logo: None,
            group: group.to_string(),
            country: country.to_string(),
            note: Some("Oficjalny strumień FTA".to_string()),
            tvg_id: None,
        });
    };
    if cat == "news" || cat == "pl" {
        add(
            &mut out,
            "DW English (Deutsche Welle HD)",
            "https://dwamdstream102.akamaized.net/hls/live/2015525/dwstream102/index.m3u8",
            "Wiadomości",
            "DE/EN",
        );
        add(
            &mut out,
            "France 24 English HD",
            "https://live.france24.com/hls/live/2037218-b/F24_EN_HI_HLS/master_5000.m3u8",
            "Wiadomości",
            "FR/EN",
        );
        add(
            &mut out,
            "Al Jazeera English HD",
            "https://live-hls-web-aje.getaj.net/AJE/index.m3u8",
            "Wiadomości",
            "INT",
        );
        add(
            &mut out,
            "Euronews English",
            "https://rakuten-euronews-1-gb.samsung.wurl.tv/playlist.m3u8",
            "Wiadomości",
            "EU",
        );
    }
    if cat == "science" || cat == "weather" {
        add(
            &mut out,
            "NASA+ / NASA TV Public HD",
            "https://ntv1.akamaized.net/hls/live/2014075/NASA-NTV1-HLS/master.m3u8",
            "Nauka i Kosmos",
            "US",
        );
        add(
            &mut out,
            "NASA TV Media HD",
            "https://ntv2.akamaized.net/hls/live/2013923/NASA-NTV2-HLS/master.m3u8",
            "Nauka i Kosmos",
            "US",
        );
    }
    out
}

/// Validates that a remote URL is public HTTP/HTTPS (strictly blocks private LAN / loopback SSRF).
pub fn validate_public_http_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err("Nieprawidłowy adres URL strumienia.".to_string());
    }
    let url = Url::parse(trimmed).map_err(|_| "Niepoprawna składnia URL.".to_string())?;
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err("Obsługiwane są wyłącznie protokoły http:// i https://.".to_string()),
    }
    let host = url
        .host_str()
        .ok_or_else(|| "Brak nazwy hosta w URL.".to_string())?
        .to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".localhost")
        || host.ends_with(".internal")
    {
        return Err("Zablokowano adres lokalny (ochrona SSRF).".to_string());
    }
    if let Ok(ip) = host.trim_matches(|c| c == '[' || c == ']').parse::<IpAddr>() {
        let forbidden = match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_broadcast()
                    || v4.is_unspecified()
                    || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 64)
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xFE00) == 0xFC00
                    || (v6.segments()[0] & 0xFFC0) == 0xFE80
            }
        };
        if forbidden {
            return Err("Zablokowano prywatny/lokalny adres IP (ochrona SSRF).".to_string());
        }
    }
    Ok(url)
}

pub fn parse_m3u_playlist(raw: &str, default_country: &str) -> Vec<IptvChannel> {
    let mut channels = Vec::new();
    let mut seen_urls = HashSet::new();
    let mut cur_name: Option<String> = None;
    let mut cur_logo: Option<String> = None;
    let mut cur_group: Option<String> = None;
    let mut cur_note: Option<String> = None;
    let mut cur_tvg_id: Option<String> = None;

    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with("#EXTINF:") {
            cur_tvg_id = extract_m3u_attr(l, "tvg-id").filter(|s| !s.is_empty());
            cur_logo = extract_m3u_attr(l, "tvg-logo")
                .map(|s| xml_unescape(s.trim()))
                .filter(|s| s.starts_with("http"));
            cur_group = extract_m3u_attr(l, "group-title").filter(|s| !s.is_empty());
            let title = l
                .rsplit_once(',')
                .map(|(_, t)| t.trim().to_string())
                .unwrap_or_default();
            let mut note = None;
            if title.contains("[Geo-blocked]") {
                note = Some("Może wymagać IP kraju nadawcy".to_string());
            } else if title.contains("[Not 24/7]") {
                note = Some("Emisja okresowa".to_string());
            }
            cur_note = note;
            let clean_title = title
                .replace("[Geo-blocked]", "")
                .replace("[Not 24/7]", "")
                .trim()
                .to_string();
            cur_name = if clean_title.is_empty() {
                None
            } else {
                Some(clean_title)
            };
        } else if !l.starts_with('#') {
            if validate_public_http_url(l).is_ok() && seen_urls.insert(l.to_string()) {
                let name = cur_name
                    .take()
                    .unwrap_or_else(|| format!("Kanał IPTV #{}", channels.len() + 1));
                channels.push(IptvChannel {
                    name,
                    url: l.to_string(),
                    logo: cur_logo.take(),
                    group: cur_group
                        .take()
                        .unwrap_or_else(|| "Publiczne IPTV".to_string()),
                    country: default_country.to_string(),
                    note: cur_note.take(),
                    tvg_id: cur_tvg_id.take(),
                });
                if channels.len() >= 250 {
                    break;
                }
            } else {
                cur_name = None;
                cur_logo = None;
                cur_group = None;
                cur_note = None;
                cur_tvg_id = None;
            }
        }
    }
    channels
}

fn extract_m3u_attr(line: &str, key: &str) -> Option<String> {
    let needle = format!("{}=\"", key);
    let idx = line.find(&needle)?;
    let rest = &line[idx + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].trim().to_string())
}

pub async fn fetch_iptv_catalog(
    category: &str,
    custom_m3u: Option<&str>,
    query: Option<&str>,
    force_refresh: bool,
) -> IptvCatalogResponse {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("RadioServer-IPTV/0.3 (Mozilla/5.0)")
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return IptvCatalogResponse {
                ok: false,
                category: category.to_string(),
                source_label: "Błąd klienta HTTP".to_string(),
                count: 0,
                channels: Vec::new(),
                notice: Some(e.to_string()),
            };
        }
    };

    // Custom user M3U playlist URL
    if let Some(m3u_url) = custom_m3u.map(str::trim).filter(|s| !s.is_empty()) {
        match validate_public_http_url(m3u_url) {
            Err(e) => {
                return IptvCatalogResponse {
                    ok: false,
                    category: "custom".to_string(),
                    source_label: "Własna playlista M3U".to_string(),
                    count: 0,
                    channels: Vec::new(),
                    notice: Some(e),
                };
            }
            Ok(parsed_url) => {
                match client.get(parsed_url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let body = resp.text().await.unwrap_or_default();
                        let mut list = parse_m3u_playlist(&body, "M3U");
                        filter_channels(&mut list, query);
                        return IptvCatalogResponse {
                            ok: true,
                            category: "custom".to_string(),
                            source_label: format!("Własna playlista M3U ({})", m3u_url),
                            count: list.len(),
                            channels: list,
                            notice: None,
                        };
                    }
                    Ok(resp) => {
                        return IptvCatalogResponse {
                            ok: false,
                            category: "custom".to_string(),
                            source_label: "Własna playlista M3U".to_string(),
                            count: 0,
                            channels: Vec::new(),
                            notice: Some(format!("Serwer zwrócił HTTP {}", resp.status())),
                        };
                    }
                    Err(e) => {
                        return IptvCatalogResponse {
                            ok: false,
                            category: "custom".to_string(),
                            source_label: "Własna playlista M3U".to_string(),
                            count: 0,
                            channels: Vec::new(),
                            notice: Some(format!("Błąd pobierania playlisty: {}", e)),
                        };
                    }
                }
            }
        }
    }

    let cat_key = if category.trim().is_empty() {
        "pl"
    } else {
        category.trim()
    };

    // If Admin has initialized/edited/scanned the Managed IPTV Channel List, serve directly from it!
    {
        let managed = managed_store().read();
        if managed.initialized {
            let mut list: Vec<IptvChannel> = managed
                .channels
                .iter()
                .filter(|c| match cat_key {
                    "pl" => {
                        c.category.eq_ignore_ascii_case("pl")
                            || c.country.eq_ignore_ascii_case("PL")
                            || c.country.eq_ignore_ascii_case("ALL")
                    }
                    "admin" => {
                        c.category.eq_ignore_ascii_case("admin")
                            || c.note
                                .as_deref()
                                .map(|n| n.contains("Admin"))
                                .unwrap_or(false)
                    }
                    other => c.category.eq_ignore_ascii_case(other),
                })
                .map(|c| IptvChannel {
                    name: c.name.clone(),
                    url: c.url.clone(),
                    logo: c.logo.clone(),
                    group: c.group.clone(),
                    country: c.country.clone(),
                    note: c.note.clone(),
                    tvg_id: c.tvg_id.clone(),
                })
                .collect();
            filter_channels(&mut list, query);
            return IptvCatalogResponse {
                ok: true,
                category: cat_key.to_string(),
                source_label: "Lista kanałów IPTV zarządzana przez Administratora".to_string(),
                count: list.len(),
                channels: list,
                notice: None,
            };
        }
    }

    let (playlist_urls, source_label, country_code) = category_sources(cat_key);

    // Check 30-min in-memory cache first
    if !force_refresh {
        let guard = cache().read();
        if let Some(entry) = guard.get(cat_key) {
            if entry.fetched_at.elapsed() < CACHE_TTL {
                let mut list = entry.channels.clone();
                filter_channels(&mut list, query);
                return IptvCatalogResponse {
                    ok: true,
                    category: cat_key.to_string(),
                    source_label: entry.source_label.clone(),
                    count: list.len(),
                    channels: list,
                    notice: None,
                };
            }
        }
    }

    let mut notice = None;
    let mut merged = Vec::new();
    let mut seen = HashSet::new();

    // 1. Prepend Admin-configured persistent IPTV streams & playlists!
    if cat_key == "admin" {
        for ch in expand_admin_sources(&client, None).await {
            if seen.insert(ch.url.clone()) {
                merged.push(ch);
            }
        }
    } else if cat_key == "pl" {
        for ch in expand_admin_sources(&client, Some("PL")).await {
            if seen.insert(ch.url.clone()) {
                merged.push(ch);
            }
        }
    }

    // 2. Fetch all public playlist sources for this category (e.g. all 3 Polish FTA repositories!)
    let mut fetched_any = false;
    for url in &playlist_urls {
        if let Ok(resp) = client.get(*url).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    fetched_any = true;
                    for ch in parse_m3u_playlist(&text, country_code) {
                        if seen.insert(ch.url.clone()) {
                            merged.push(ch);
                            if merged.len() >= 350 {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    if !playlist_urls.is_empty() && !fetched_any {
        notice = Some(
            "Brak dostępu do zewnętrznych list FTA — załadowano wbudowane kanały publiczne i źródła Admina."
                .to_string(),
        );
    }

    // 3. Merge curated verified FTA streams (always for non-PL or when public lists had few items)
    if cat_key != "admin" && (cat_key != "pl" || merged.is_empty()) {
        for c in curated_public_channels(cat_key) {
            if seen.insert(c.url.clone()) {
                merged.push(c);
            }
        }
    }
    if merged.is_empty() && cat_key != "admin" {
        merged = curated_public_channels("news");
    }

    // Filter out any URLs removed by Admin or deleted by the health scanner
    {
        let blocked: HashSet<String> = managed_store().read().blocked_urls.iter().cloned().collect();
        if !blocked.is_empty() {
            merged.retain(|c| !blocked.contains(&c.url));
        }
    }

    cache().write().insert(
        cat_key.to_string(),
        CachedPlaylist {
            fetched_at: Instant::now(),
            channels: merged.clone(),
            source_label: source_label.to_string(),
        },
    );

    filter_channels(&mut merged, query);
    IptvCatalogResponse {
        ok: true,
        category: cat_key.to_string(),
        source_label: source_label.to_string(),
        count: merged.len(),
        channels: merged,
        notice,
    }
}

fn filter_channels(list: &mut Vec<IptvChannel>, query: Option<&str>) {
    if let Some(q) = query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        list.retain(|c| {
            c.name.to_ascii_lowercase().contains(&q)
                || c.group.to_ascii_lowercase().contains(&q)
                || c.country.to_ascii_lowercase().contains(&q)
        });
    }
}

/// Percent-encodes a URL string for safe query-parameter embedding inside rewritten `.m3u8` lines.
pub fn percent_encode_uri(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 24);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

/// Rewrites every segment URI, variant playlist URI, and `URI="..."` attribute inside an HLS `.m3u8`
/// manifest so all sub-requests flow through `/api/iptv/proxy?url=...` (zero CORS & zero mixed-content!).
pub fn rewrite_hls_manifest(manifest: &str, base_url: &Url, token: Option<&str>) -> String {
    let tok_suffix = token
        .filter(|t| !t.is_empty())
        .map(|t| format!("&token={}", percent_encode_uri(t)))
        .unwrap_or_default();

    let make_proxy_url = |raw_ref: &str| -> String {
        let resolved = base_url
            .join(raw_ref.trim())
            .map(|u| u.to_string())
            .unwrap_or_else(|_| raw_ref.trim().to_string());
        format!(
            "/api/iptv/proxy?url={}{}",
            percent_encode_uri(&resolved),
            tok_suffix
        )
    };

    let mut out = String::with_capacity(manifest.len() + 512);
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }
        if trimmed.starts_with('#') {
            // Rewrite URI="..." inside #EXT-X-KEY, #EXT-X-MAP, #EXT-X-MEDIA, #EXT-X-I-FRAME-STREAM-INF
            if let Some(pos) = trimmed.find("URI=\"") {
                let before = &trimmed[..pos + 5];
                let rest = &trimmed[pos + 5..];
                if let Some(end) = rest.find('"') {
                    let uri_val = &rest[..end];
                    let after = &rest[end..];
                    out.push_str(before);
                    out.push_str(&make_proxy_url(uri_val));
                    out.push_str(after);
                    out.push('\n');
                    continue;
                }
            }
            out.push_str(trimmed);
            out.push('\n');
        } else {
            out.push_str(&make_proxy_url(trimmed));
            out.push('\n');
        }
    }
    out
}

pub enum ProxyPayload {
    Manifest(String),
    Binary { content_type: String, bytes: Vec<u8> },
}

pub async fn proxy_iptv_request(raw_url: &str, token: Option<&str>) -> Result<ProxyPayload, (u16, String)> {
    let parsed = validate_public_http_url(raw_url).map_err(|e| (400, e))?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::limited(6))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/126.0 Safari/537.36")
        .build()
        .map_err(|e| (500, format!("HTTP client error: {}", e)))?;

    let resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| (502, format!("Nie udało się połączyć ze źródłem IPTV: {}", e)))?;

    let status = resp.status();
    if !status.is_success() {
        return Err((status.as_u16(), format!("Źródło IPTV zwróciło HTTP {}", status)));
    }

    let final_url = resp.url().clone();
    // Re-validate final redirect target against SSRF!
    validate_public_http_url(final_url.as_str()).map_err(|e| (403, e))?;

    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let ct_lo = ct.to_ascii_lowercase();
    let path_lo = final_url.path().to_ascii_lowercase();

    let is_hls_manifest = path_lo.ends_with(".m3u8")
        || path_lo.ends_with(".m3u")
        || ct_lo.contains("mpegurl")
        || ct_lo.contains("x-mpegurl");

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| (502, format!("Błąd odczytu strumienia: {}", e)))?;

    if bytes.len() > 24 * 1024 * 1024 {
        return Err((413, "Segment wideo przekracza limit 24 MB.".to_string()));
    }

    if is_hls_manifest || bytes.starts_with(b"#EXTM3U") {
        let text = String::from_utf8_lossy(&bytes);
        let rewritten = rewrite_hls_manifest(&text, &final_url, token);
        Ok(ProxyPayload::Manifest(rewritten))
    } else {
        Ok(ProxyPayload::Binary {
            content_type: ct,
            bytes: bytes.to_vec(),
        })
    }
}

// ============================================================================
// Live Polish EPG Engine (epg.ovh pl.gz streaming XMLTV + polsat.pl/program-tv)
// Real schedules ONLY — zero fabricated fallback!
// ============================================================================

const EPG_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const DEFAULT_PL_XMLTV_GZ_URLS: &[&str] = &[
    "https://epg.ovh/pl.gz",
    "https://epg.ovh/pltv.gz",
];
const POLSAT_HTML_URLS: &[&str] = &[
    "https://www.polsat.pl/tv-html/module/page1/",
    "https://www.polsat.pl/tv-html/module/page2/",
];
const POLSAT_MORE_URLS: &[&str] = &[
    "https://www.polsat.pl/tv-more/module/page1/",
    "https://www.polsat.pl/tv-more/module/page2/",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpgProgram {
    pub title: String,
    pub category: String,
    pub desc: String,
    pub start_ts: i64,
    pub stop_ts: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EpgChannelResponse {
    pub ok: bool,
    pub has_epg: bool,
    pub source: String,
    pub channel: String,
    pub now_ts: i64,
    pub programs: Vec<EpgProgram>,
}

struct CachedXmltv {
    fetched_at: Instant,
    /// Normalized channel key -> sorted programs within [-2h, +24h]
    by_key: HashMap<String, Vec<EpgProgram>>,
    /// Normalized channel key -> source label ("EPG (epg.ovh)" or "Program TV (polsat.pl)")
    source_by_key: HashMap<String, String>,
    /// display-name normalized -> channel id normalized
    alias_to_id: HashMap<String, String>,
}

static XMLTV_CACHE: OnceLock<RwLock<Option<CachedXmltv>>> = OnceLock::new();
static XMLTV_FETCH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn xmltv_cache() -> &'static RwLock<Option<CachedXmltv>> {
    XMLTV_CACHE.get_or_init(|| RwLock::new(None))
}

fn xmltv_fetch_lock() -> &'static tokio::sync::Mutex<()> {
    XMLTV_FETCH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Collects all unique remote logo URLs from built-in, admin-managed, and source IPTV channels
/// so startup backfill can pre-optimize them into JXL/AVIF/WebP/PNG/SVG in the background.
pub fn collect_all_iptv_logo_urls() -> Vec<String> {
    let mut urls = Vec::new();
    for ch in curated_public_channels("all") {
        if let Some(l) = ch.logo {
            urls.push(l);
        }
    }
    for ch in get_managed_snapshot().channels {
        if let Some(l) = ch.logo {
            urls.push(l);
        }
    }
    for src in list_admin_sources() {
        if let Some(l) = src.logo {
            urls.push(l);
        }
    }
    urls
}

fn normalize_epg_key(raw: &str) -> String {
    let mut s = raw
        .to_lowercase()
        .replace('ą', "a")
        .replace('ć', "c")
        .replace('ę', "e")
        .replace('ł', "l")
        .replace('ń', "n")
        .replace('ó', "o")
        .replace('ś', "s")
        .replace('ź', "z")
        .replace('ż', "z");
    for strip in [
        "(1080p)", "(720p)", "(576p)", "(480p)", "(4k)", "(uhd)", "(hd)", "(sd)",
        "[geo-blocked]", "[not 24/7]", ".pl", " hd", " pl", " tv",
    ] {
        s = s.replace(strip, "");
    }
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

fn epg_key_variants(raw: &str) -> Vec<String> {
    let base = normalize_epg_key(raw);
    let mut out = Vec::new();
    if base.is_empty() {
        return out;
    }
    out.push(base.clone());
    for suffix in ["hdpl", "fhdpl", "uhdpl", "4kpl", "fhd", "uhd", "hd", "sd", "4k", "pl"] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            if stripped.len() >= 3 && !out.iter().any(|x| x == stripped) {
                out.push(stripped.to_string());
            }
        }
    }
    out
}

/// Parses XMLTV timestamp `YYYYMMDDHHMMSS +0100` (or `YYYYMMDDHHMMSS`) into Unix epoch seconds.
pub fn parse_xmltv_timestamp(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 14 {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let mo: i64 = s[4..6].parse().ok()?;
    let d: i64 = s[6..8].parse().ok()?;
    let hh: i64 = s[8..10].parse().ok()?;
    let mm: i64 = s[10..12].parse().ok()?;
    let ss: i64 = s[12..14].parse().ok()?;
    let days = days_from_civil(y, mo, d);
    let mut secs = days * 86_400 + hh * 3600 + mm * 60 + ss;
    // Apply timezone offset (+0100 / +0200 / -0500)
    if let Some(tz_pos) = s[14..].find(|c| c == '+' || c == '-') {
        let tz = &s[14 + tz_pos..];
        if tz.len() >= 5 {
            let sign: i64 = if tz.starts_with('-') { -1 } else { 1 };
            let tzh: i64 = tz[1..3].parse().unwrap_or(0);
            let tzm: i64 = tz[3..5].parse().unwrap_or(0);
            secs -= sign * (tzh * 3600 + tzm * 60);
        }
    }
    Some(secs)
}

/// Howard Hinnant civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .trim()
        .to_string()
}

fn extract_xml_attr(tag: &str, key: &str) -> Option<String> {
    let needle = format!("{}=\"", key);
    let idx = tag.find(&needle)?;
    let rest = &tag[idx + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_xml_tag_text(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{}", tag);
    let idx = block.find(&open)?;
    let after_open = &block[idx + open.len()..];
    let gt = after_open.find('>')?;
    let body = &after_open[gt + 1..];
    let close = format!("</{}>", tag);
    let end = body.find(&close)?;
    Some(xml_unescape(&body[..end]))
}

/// Streaming low-RAM XMLTV parser (handles 74 MB uncompressed `epg.ovh/pl.gz` in < 2 MB RAM!).
/// Keeps only programmes in `[now - 2h, now + 24h]`.
pub fn parse_xmltv_reader<R: std::io::BufRead>(
    mut reader: R,
    now_ts: i64,
) -> (HashMap<String, Vec<EpgProgram>>, HashMap<String, String>) {
    let mut by_key: HashMap<String, Vec<EpgProgram>> = HashMap::new();
    let mut alias_to_id: HashMap<String, String> = HashMap::new();
    let win_start = now_ts - 2 * 3600;
    let win_end = now_ts + 24 * 3600;

    let mut line = String::with_capacity(512);
    let mut block = String::with_capacity(2048);
    let mut in_channel = false;
    let mut in_programme = false;

    loop {
        line.clear();
        let n = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if !in_channel && !in_programme {
            if let Some(pos) = trimmed.find("<channel ") {
                block.clear();
                block.push_str(&trimmed[pos..]);
                if block.contains("</channel>") {
                    process_xmltv_channel_block(&block, &mut alias_to_id);
                    block.clear();
                } else {
                    in_channel = true;
                }
            } else if let Some(pos) = trimmed.find("<programme ") {
                block.clear();
                block.push_str(&trimmed[pos..]);
                if block.contains("</programme>") {
                    process_xmltv_programme_block(&block, win_start, win_end, &mut by_key);
                    block.clear();
                } else {
                    in_programme = true;
                }
            }
        } else if in_channel {
            block.push(' ');
            block.push_str(trimmed);
            if block.contains("</channel>") || block.len() > 8192 {
                process_xmltv_channel_block(&block, &mut alias_to_id);
                block.clear();
                in_channel = false;
            }
        } else if in_programme {
            block.push(' ');
            block.push_str(trimmed);
            if block.contains("</programme>") || block.len() > 16384 {
                process_xmltv_programme_block(&block, win_start, win_end, &mut by_key);
                block.clear();
                in_programme = false;
            }
        }
    }

    for list in by_key.values_mut() {
        list.sort_by_key(|p| p.start_ts);
    }
    (by_key, alias_to_id)
}

fn process_xmltv_channel_block(block: &str, alias_to_id: &mut HashMap<String, String>) {
    let Some(gt) = block.find('>') else { return };
    let head = &block[..gt];
    let Some(cid) = extract_xml_attr(head, "id") else { return };
    let norm_id = normalize_epg_key(&cid);
    if norm_id.is_empty() {
        return;
    }
    for v in epg_key_variants(&cid) {
        alias_to_id.entry(v).or_insert_with(|| norm_id.clone());
    }
    let mut cur = gt + 1;
    while let Some(rel) = block[cur..].find("<display-name") {
        let start = cur + rel;
        let Some(tag_gt) = block[start..].find('>') else { break };
        let body = &block[start + tag_gt + 1..];
        let Some(end) = body.find("</display-name>") else { break };
        let dn = xml_unescape(&body[..end]);
        for v in epg_key_variants(&dn) {
            alias_to_id.entry(v).or_insert_with(|| norm_id.clone());
        }
        cur = start + tag_gt + 1 + end + 15;
    }
}

fn process_xmltv_programme_block(
    block: &str,
    win_start: i64,
    win_end: i64,
    by_key: &mut HashMap<String, Vec<EpgProgram>>,
) {
    let Some(gt) = block.find('>') else { return };
    let head = &block[..gt];
    let (Some(st_s), Some(sp_s), Some(ch_s)) = (
        extract_xml_attr(head, "start"),
        extract_xml_attr(head, "stop"),
        extract_xml_attr(head, "channel"),
    ) else {
        return;
    };
    let (Some(start_ts), Some(stop_ts)) = (
        parse_xmltv_timestamp(&st_s),
        parse_xmltv_timestamp(&sp_s),
    ) else {
        return;
    };
    if stop_ts < win_start || start_ts > win_end || stop_ts <= start_ts {
        return;
    }
    let key = normalize_epg_key(&ch_s);
    if key.is_empty() {
        return;
    }
    let title = extract_xml_tag_text(block, "title")
        .unwrap_or_else(|| "Program na żywo".to_string());
    let category = extract_xml_tag_text(block, "category")
        .unwrap_or_else(|| "TV".to_string());
    let desc = extract_xml_tag_text(block, "desc").unwrap_or_default();
    let vec = by_key.entry(key).or_default();
    if vec.len() < 32 {
        vec.push(EpgProgram {
            title,
            category,
            desc,
            start_ts,
            stop_ts,
        });
    }
}

/// Fast streaming-friendly XMLTV parser keeping only programmes in `[now - 2h, now + 24h]`.
#[cfg(test)]
pub fn parse_xmltv_window(
    xml: &str,
    now_ts: i64,
) -> (HashMap<String, Vec<EpgProgram>>, HashMap<String, String>) {
    parse_xmltv_reader(std::io::Cursor::new(xml.as_bytes()), now_ts)
}

fn strip_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    xml_unescape(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn polsat_category_label(cat: &str) -> &'static str {
    match cat {
        "1" => "Film",
        "2" => "Serial",
        "3" => "Rozrywka",
        "4" => "Sport",
        "5" => "Informacje",
        "6" => "Dokument",
        "7" => "Dla dzieci",
        _ => "Program TV",
    }
}

/// Parses official Polsat.pl schedule HTML (`https://www.polsat.pl/tv-html/module/page1/`)
/// combined with optional descriptions JSON (`https://www.polsat.pl/tv-more/module/page1/`).
pub fn parse_polsat_tv_html(
    html: &str,
    descriptions: &HashMap<String, String>,
    now_ts: i64,
) -> HashMap<String, Vec<EpgProgram>> {
    let mut by_key: HashMap<String, Vec<EpgProgram>> = HashMap::new();
    let win_start = now_ts - 2 * 3600;
    let win_end = now_ts + 24 * 3600;

    let marker = "data-channel=\"";
    let mut row_pos = 0usize;
    while let Some(rel) = html[row_pos..].find(marker) {
        let start = row_pos + rel + marker.len();
        let Some(end_q) = html[start..].find('"') else { break };
        let ch_name = xml_unescape(&html[start..start + end_q]);
        let next_row = html[start + end_q..]
            .find(marker)
            .map(|r| start + end_q + r)
            .unwrap_or(html.len());
        let row_slice = &html[start + end_q..next_row];
        let key = normalize_epg_key(&ch_name);

        if !key.is_empty() {
            let mut cpos = 0usize;
            while let Some(crel) = row_slice[cpos..].find("data-start=\"") {
                let cstart = cpos + crel;
                let end_chunk = row_slice[cstart..]
                    .find("</div></div></li>")
                    .map(|r| cstart + r)
                    .unwrap_or_else(|| (cstart + 700).min(row_slice.len()));
                let chunk = &row_slice[cstart..end_chunk];
                let st_ms = extract_xml_attr(chunk, "data-start").and_then(|s| s.parse::<i64>().ok());
                let en_ms = extract_xml_attr(chunk, "data-end").and_then(|s| s.parse::<i64>().ok());
                let cat = extract_xml_attr(chunk, "data-category").unwrap_or_default();
                if let (Some(sm), Some(em)) = (st_ms, en_ms) {
                    let start_ts = sm / 1000;
                    let stop_ts = em / 1000;
                    if stop_ts >= win_start && start_ts <= win_end && stop_ts > start_ts {
                        let title = if let Some(tpos) = chunk.find("class=\"tvcast__title\"") {
                            let tsub = &chunk[tpos..];
                            extract_xml_attr(tsub, "title").or_else(|| {
                                let gt = tsub.find('>')?;
                                let after = &tsub[gt + 1..];
                                let end = after.find("</span>")?;
                                Some(xml_unescape(&after[..end]))
                            })
                        } else {
                            None
                        };
                        let prog_id = if let Some(tpos) = chunk.find("class=\"tvcast__title\"") {
                            extract_xml_attr(&chunk[tpos..], "data-id")
                        } else {
                            None
                        };
                        if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
                            let desc = prog_id
                                .as_deref()
                                .and_then(|id| descriptions.get(id))
                                .cloned()
                                .unwrap_or_default();
                            let vec = by_key.entry(key.clone()).or_default();
                            if !vec.iter().any(|p| p.start_ts == start_ts && p.title == title) {
                                vec.push(EpgProgram {
                                    title,
                                    category: polsat_category_label(&cat).to_string(),
                                    desc,
                                    start_ts,
                                    stop_ts,
                                });
                            }
                        }
                    }
                }
                cpos = cstart + 12;
            }
        }
        row_pos = next_row;
    }

    for list in by_key.values_mut() {
        list.sort_by_key(|p| p.start_ts);
    }
    by_key
}

fn parse_polsat_more_json(body: &str, out: &mut HashMap<String, String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return;
    };
    let Some(obj) = val.as_object() else { return };
    for (id, arr) in obj {
        if let Some(first) = arr.as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
            let clean = strip_html_tags(first);
            if !clean.is_empty() {
                out.insert(id.clone(), clean);
            }
        }
    }
}

async fn ensure_xmltv_loaded(now_ts: i64) {
    {
        let guard = xmltv_cache().read();
        if let Some(ref c) = *guard {
            if c.fetched_at.elapsed() < EPG_CACHE_TTL {
                return;
            }
        }
    }

    let _lock = xmltv_fetch_lock().lock().await;
    {
        let guard = xmltv_cache().read();
        if let Some(ref c) = *guard {
            if c.fetched_at.elapsed() < EPG_CACHE_TTL {
                return;
            }
        }
    }

    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .user_agent("RadioServer-EPG/0.3")
        .build()
    else {
        return;
    };

    // Fetch epg.ovh/pl.gz (all Polish channels) AND official polsat.pl/program-tv IN PARALLEL!
    let (ovh_res, polsat_res) = tokio::join!(
        async {
            for &url in DEFAULT_PL_XMLTV_GZ_URLS {
                if let Ok(resp) = client.get(url).send().await {
                    if resp.status().is_success() {
                        if let Ok(bytes) = resp.bytes().await {
                            if bytes.len() >= 64 && bytes.len() <= 24 * 1024 * 1024 {
                                let raw = bytes.to_vec();
                                let parsed = tokio::task::spawn_blocking(move || {
                                    if raw.len() >= 2 && raw[0] == 0x1F && raw[1] == 0x8B {
                                        let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(&raw));
                                        parse_xmltv_reader(std::io::BufReader::new(gz), now_ts)
                                    } else {
                                        parse_xmltv_reader(std::io::Cursor::new(&raw), now_ts)
                                    }
                                })
                                .await
                                .ok();
                                if let Some((by_key, alias_to_id)) = parsed {
                                    if !by_key.is_empty() {
                                        tracing::info!("Loaded Polish XMLTV EPG from {} ({} channels)", url, by_key.len());
                                        return Some((by_key, alias_to_id));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            None
        },
        async {
            let mut descs: HashMap<String, String> = HashMap::new();
            for &u in POLSAT_MORE_URLS {
                if let Ok(resp) = client.get(u).send().await {
                    if resp.status().is_success() {
                        if let Ok(txt) = resp.text().await {
                            parse_polsat_more_json(&txt, &mut descs);
                        }
                    }
                }
            }
            let mut merged: HashMap<String, Vec<EpgProgram>> = HashMap::new();
            for &u in POLSAT_HTML_URLS {
                if let Ok(resp) = client.get(u).send().await {
                    if resp.status().is_success() {
                        if let Ok(html) = resp.text().await {
                            let part = parse_polsat_tv_html(&html, &descs, now_ts);
                            for (k, progs) in part {
                                let entry = merged.entry(k).or_default();
                                for p in progs {
                                    if !entry.iter().any(|e| e.start_ts == p.start_ts) {
                                        entry.push(p);
                                    }
                                }
                                entry.sort_by_key(|p| p.start_ts);
                            }
                        }
                    }
                }
            }
            if !merged.is_empty() {
                tracing::info!("Loaded official Polsat.pl Program TV EPG ({} channels)", merged.len());
            }
            merged
        }
    );

    let mut by_key: HashMap<String, Vec<EpgProgram>> = HashMap::new();
    let mut source_by_key: HashMap<String, String> = HashMap::new();
    let mut alias_to_id: HashMap<String, String> = HashMap::new();

    if let Some((ovh_map, ovh_aliases)) = ovh_res {
        for (k, v) in ovh_map {
            source_by_key.insert(k.clone(), "EPG (epg.ovh)".to_string());
            by_key.insert(k, v);
        }
        alias_to_id.extend(ovh_aliases);
    }

    for (pk, progs) in polsat_res {
        if progs.is_empty() {
            continue;
        }
        for v in epg_key_variants(&pk) {
            alias_to_id.entry(v).or_insert_with(|| pk.clone());
        }
        source_by_key.insert(pk.clone(), "Program TV (polsat.pl)".to_string());
        by_key.insert(pk, progs);
    }

    if !by_key.is_empty() {
        *xmltv_cache().write() = Some(CachedXmltv {
            fetched_at: Instant::now(),
            by_key,
            source_by_key,
            alias_to_id,
        });
        return;
    }

    *xmltv_cache().write() = Some(CachedXmltv {
        fetched_at: Instant::now() - (EPG_CACHE_TTL - Duration::from_secs(300)),
        by_key: HashMap::new(),
        source_by_key: HashMap::new(),
        alias_to_id: HashMap::new(),
    });
}

pub async fn fetch_channel_epg(
    channel_name: &str,
    tvg_id: Option<&str>,
    _group: &str,
) -> EpgChannelResponse {
    let now_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    ensure_xmltv_loaded(now_ts).await;

    let mut matched: Option<(Vec<EpgProgram>, String)> = None;
    {
        let guard = xmltv_cache().read();
        if let Some(ref c) = *guard {
            let mut candidates = Vec::new();
            if let Some(id) = tvg_id {
                candidates.extend(epg_key_variants(id));
            }
            candidates.extend(epg_key_variants(channel_name));
            for cand in candidates {
                let resolved = c.alias_to_id.get(&cand).cloned().unwrap_or(cand);
                if let Some(progs) = c.by_key.get(&resolved) {
                    let active: Vec<EpgProgram> = progs
                        .iter()
                        .filter(|p| p.stop_ts > now_ts)
                        .take(16)
                        .cloned()
                        .collect();
                    if !active.is_empty() {
                        let src = c
                            .source_by_key
                            .get(&resolved)
                            .cloned()
                            .unwrap_or_else(|| "EPG (epg.ovh)".to_string());
                        matched = Some((active, src));
                        break;
                    }
                }
            }
        }
    }

    if let Some((programs, source)) = matched {
        EpgChannelResponse {
            ok: true,
            has_epg: true,
            source,
            channel: channel_name.to_string(),
            now_ts,
            programs,
        }
    } else {
        // Never fabricate fake EPG schedules — clearly report absence of EPG!
        EpgChannelResponse {
            ok: true,
            has_epg: false,
            source: "Brak informacji EPG".to_string(),
            channel: channel_name.to_string(),
            now_ts,
            programs: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_m3u_playlist_parser_and_extinf_fields() {
        let sample = "\
#EXTM3U
#EXTINF:-1 tvg-id=\"TVPWorld.pl\" tvg-logo=\"https://example.com/tvp.png\" group-title=\"News\",TVP World (1080p)
https://stream.example.com/tvp/index.m3u8
#EXTINF:-1 group-title=\"Local\",Local Blocked
http://192.168.1.50/live.m3u8
#EXTINF:-1 group-title=\"Science\",NASA TV [Not 24/7]
https://ntv1.akamaized.net/hls/live/master.m3u8
";
        let list = parse_m3u_playlist(sample, "PL");
        assert_eq!(list.len(), 2, "private LAN URL must be filtered out: {:?}", list);
        assert_eq!(list[0].name, "TVP World (1080p)");
        assert_eq!(list[0].group, "News");
        assert_eq!(list[0].logo.as_deref(), Some("https://example.com/tvp.png"));
        assert_eq!(list[1].name, "NASA TV");
        assert_eq!(list[1].note.as_deref(), Some("Emisja okresowa"));
    }

    #[test]
    fn test_hls_manifest_url_rewriting_and_ssrf_guard() {
        assert!(validate_public_http_url("http://127.0.0.1:8073/api/status").is_err());
        assert!(validate_public_http_url("http://10.0.0.5/stream.m3u8").is_err());
        assert!(validate_public_http_url("http://localhost/test.m3u8").is_err());
        assert!(validate_public_http_url("file:///etc/passwd").is_err());
        assert!(validate_public_http_url("https://example.com/live/master.m3u8").is_ok());

        let base = Url::parse("https://cdn.example.com/hls/live/master.m3u8").unwrap();
        let manifest = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a1\",URI=\"audio/en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=2000000
720p/index.m3u8
";
        let rewritten = rewrite_hls_manifest(manifest, &base, Some("tok123"));
        assert!(rewritten.contains("URI=\"/api/iptv/proxy?url=https%3A%2F%2Fcdn.example.com%2Fhls%2Flive%2Faudio%2Fen.m3u8&token=tok123\""));
        assert!(rewritten.contains("/api/iptv/proxy?url=https%3A%2F%2Fcdn.example.com%2Fhls%2Flive%2F720p%2Findex.m3u8&token=tok123"));
    }

    #[test]
    fn test_admin_iptv_source_crud_and_validation() {
        // Reject private/local URLs
        assert!(add_admin_source("stream", "Local", "http://192.168.1.10/live.m3u8", "PL", "PL", None).is_err());

        let added = add_admin_source(
            "stream",
            "Mój Polski Kanał HD",
            "https://example.org/pl/channel1.m3u8",
            "Polska",
            "PL",
            Some("https://example.org/logo.png"),
        )
        .expect("should add valid public stream");
        assert_eq!(added.kind, "stream");
        assert_eq!(added.country, "PL");
        assert!(list_admin_sources().iter().any(|s| s.id == added.id));

        // Duplicate URL rejected
        assert!(add_admin_source("stream", "Dup", "https://example.org/pl/channel1.m3u8", "PL", "PL", None).is_err());

        // Delete removes cleanly
        assert!(delete_admin_source(&added.id));
        assert!(!list_admin_sources().iter().any(|s| s.id == added.id));
    }

    #[test]
    fn test_xmltv_epg_parser_and_channel_matching() {
        let xml = r#"
<tv>
  <channel id="TVPInfo.pl">
    <display-name>TVP Info HD</display-name>
  </channel>
  <programme start="20261221200000 +0100" stop="20261221210000 +0100" channel="TVPInfo.pl">
    <title lang="pl">Serwis Info Wieczór</title>
    <category lang="pl">Informacyjny</category>
    <desc lang="pl">Najważniejsze informacje z kraju i ze świata.</desc>
  </programme>
  <programme start="20261221210000 +0100" stop="20261221220000 +0100" channel="TVPInfo.pl">
    <title lang="pl">Minęła Dwudziesta</title>
    <category lang="pl">Publicystyka</category>
  </programme>
</tv>"#;
        let now_ts = parse_xmltv_timestamp("20261221203000 +0100").unwrap();
        let (by_key, aliases) = parse_xmltv_window(xml, now_ts);
        let key = aliases.get(&normalize_epg_key("TVP Info (1080p)")).expect("should alias TVP Info");
        let progs = by_key.get(key).expect("should find programs");
        assert_eq!(progs.len(), 2);
        assert_eq!(progs[0].title, "Serwis Info Wieczór");
        assert_eq!(progs[0].category, "Informacyjny");
        assert_eq!(progs[1].title, "Minęła Dwudziesta");

        // Test official Polsat.pl HTML + tv-more JSON schedule parser
        let mut descs = HashMap::new();
        parse_polsat_more_json(
            r#"{"88353900":["Prow.: Jan.<hr>Poranne pasmo informacyjne.",""]}"#,
            &mut descs,
        );
        let polsat_html = r#"<div class="tv__row" data-channel="Polsat"><ul class="tv__cells"><li class="tv__cell"><div class="tv__cellin"><div class="tvcast tvcast--more" data-start="1798779600000" data-end="1798786800000" data-category="5"><span class="tvcast__title" title="Nowy dzień z Polsat News" data-id="88353900">Nowy dzień z Polsat News</span></div></div></li></ul></div>"#;
        let polsat_map = parse_polsat_tv_html(polsat_html, &descs, 1_798_780_000);
        let p_progs = polsat_map.get("polsat").expect("Polsat schedule parsed");
        assert_eq!(p_progs.len(), 1);
        assert_eq!(p_progs[0].title, "Nowy dzień z Polsat News");
        assert_eq!(p_progs[0].category, "Informacje");
        assert!(p_progs[0].desc.contains("Poranne pasmo informacyjne"));
    }

    #[test]
    fn test_managed_iptv_channel_crud_reorder_and_blocklist() {
        let ch1 = add_managed_channel(
            "Kanał Testowy 1",
            "https://example.org/test-managed-1.m3u8",
            "Polska",
            "PL",
            "pl",
            None,
            Some("Test1.pl"),
        )
        .expect("add ch1");
        let ch2 = add_managed_channel(
            "Kanał Testowy 2",
            "https://example.org/test-managed-2.m3u8",
            "Informacje",
            "PL",
            "pl",
            None,
            None,
        )
        .expect("add ch2");

        // Edit ch1
        let edited = update_managed_channel(
            &ch1.id,
            "Kanał Testowy 1 HD",
            "https://example.org/test-managed-1-hd.m3u8",
            "Polska HD",
            "PL",
            "pl",
            Some("https://example.org/l1.png"),
            Some("Test1HD.pl"),
        )
        .expect("edit ch1");
        assert_eq!(edited.name, "Kanał Testowy 1 HD");
        assert_eq!(edited.tvg_id.as_deref(), Some("Test1HD.pl"));

        // Move ch1 up (it was inserted before ch2, so ch2 is at index 0, ch1 at index 1)
        assert!(move_managed_channel(&ch1.id, "up"));
        let snap = get_managed_snapshot();
        let idx1 = snap.channels.iter().position(|c| c.id == ch1.id).unwrap();
        let idx2 = snap.channels.iter().position(|c| c.id == ch2.id).unwrap();
        assert!(idx1 < idx2);

        // Delete adds URL to blocked_urls
        assert!(delete_managed_channel(&ch1.id));
        assert!(delete_managed_channel(&ch2.id));
        let snap2 = get_managed_snapshot();
        assert!(snap2.blocked_urls.iter().any(|u| u == "https://example.org/test-managed-1-hd.m3u8"));
        clear_blocked_urls();
    }
}
