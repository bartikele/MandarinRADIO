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
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CACHE_TTL: Duration = Duration::from_secs(30 * 60);
#[cfg(not(test))]
const ADMIN_SOURCES_FILE: &str = "mandarinsdr_iptv_sources.json";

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
        .map(str::trim)
        .filter(|s| !s.is_empty() && validate_public_http_url(s).is_ok())
        .map(|s| s.to_string());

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
            cur_logo = extract_m3u_attr(l, "tvg-logo").filter(|s| s.starts_with("http"));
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
// Live XMLTV EPG Engine (Polish epg.ovh + dekode app schedule fallback!)
// ============================================================================

const EPG_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const DEFAULT_PL_XMLTV_URL: &str = "https://epg.ovh/pl.xml";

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
    pub source: String,
    pub channel: String,
    pub now_ts: i64,
    pub programs: Vec<EpgProgram>,
}

struct CachedXmltv {
    fetched_at: Instant,
    /// Normalized channel key -> sorted programs within [-2h, +18h]
    by_key: HashMap<String, Vec<EpgProgram>>,
    /// display-name normalized -> channel id normalized
    alias_to_id: HashMap<String, String>,
}

static XMLTV_CACHE: OnceLock<RwLock<Option<CachedXmltv>>> = OnceLock::new();

fn xmltv_cache() -> &'static RwLock<Option<CachedXmltv>> {
    XMLTV_CACHE.get_or_init(|| RwLock::new(None))
}

fn normalize_epg_key(raw: &str) -> String {
    let mut s = raw.to_ascii_lowercase();
    for strip in [
        "(1080p)", "(720p)", "(576p)", "(480p)", "(4k)", "(uhd)", "(hd)", "(sd)",
        "[geo-blocked]", "[not 24/7]", ".pl", " hd", " pl", " tv",
    ] {
        s = s.replace(strip, "");
    }
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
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
    let mut days = days_from_civil(y, mo, d);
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
    let _ = &mut days;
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

/// Fast streaming-friendly XMLTV parser keeping only programmes in `[now - 2h, now + 18h]`.
pub fn parse_xmltv_window(
    xml: &str,
    now_ts: i64,
) -> (HashMap<String, Vec<EpgProgram>>, HashMap<String, String>) {
    let mut by_key: HashMap<String, Vec<EpgProgram>> = HashMap::new();
    let mut alias_to_id: HashMap<String, String> = HashMap::new();
    let win_start = now_ts - 2 * 3600;
    let win_end = now_ts + 18 * 3600;

    // 1. Parse <channel id="..."> ... <display-name>...</display-name> </channel>
    let mut cursor = 0usize;
    while let Some(rel) = xml[cursor..].find("<channel ") {
        let start = cursor + rel;
        let Some(end_rel) = xml[start..].find("</channel>") else { break };
        let block = &xml[start..start + end_rel + 10];
        if let Some(gt) = block.find('>') {
            let head = &block[..gt];
            if let Some(cid) = extract_xml_attr(head, "id") {
                let norm_id = normalize_epg_key(&cid);
                if !norm_id.is_empty() {
                    alias_to_id.insert(norm_id.clone(), norm_id.clone());
                    if let Some(dn) = extract_xml_tag_text(block, "display-name") {
                        let norm_dn = normalize_epg_key(&dn);
                        if !norm_dn.is_empty() {
                            alias_to_id.insert(norm_dn, norm_id);
                        }
                    }
                }
            }
        }
        cursor = start + end_rel + 10;
    }

    // 2. Parse <programme start="..." stop="..." channel="...">
    cursor = 0;
    while let Some(rel) = xml[cursor..].find("<programme ") {
        let start = cursor + rel;
        let Some(end_rel) = xml[start..].find("</programme>") else { break };
        let block = &xml[start..start + end_rel + 12];
        if let Some(gt) = block.find('>') {
            let head = &block[..gt];
            if let (Some(st_s), Some(sp_s), Some(ch_s)) = (
                extract_xml_attr(head, "start"),
                extract_xml_attr(head, "stop"),
                extract_xml_attr(head, "channel"),
            ) {
                if let (Some(start_ts), Some(stop_ts)) =
                    (parse_xmltv_timestamp(&st_s), parse_xmltv_timestamp(&sp_s))
                {
                    if stop_ts >= win_start && start_ts <= win_end && stop_ts > start_ts {
                        let key = normalize_epg_key(&ch_s);
                        if !key.is_empty() {
                            let title = extract_xml_tag_text(block, "title")
                                .unwrap_or_else(|| "Program na żywo".to_string());
                            let category = extract_xml_tag_text(block, "category")
                                .unwrap_or_else(|| "TV".to_string());
                            let desc = extract_xml_tag_text(block, "desc")
                                .unwrap_or_default();
                            let vec = by_key.entry(key).or_default();
                            if vec.len() < 24 {
                                vec.push(EpgProgram {
                                    title,
                                    category,
                                    desc,
                                    start_ts,
                                    stop_ts,
                                });
                            }
                        }
                    }
                }
            }
        }
        cursor = start + end_rel + 12;
    }

    for list in by_key.values_mut() {
        list.sort_by_key(|p| p.start_ts);
    }
    (by_key, alias_to_id)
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

    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("RadioServer-EPG/0.3")
        .build()
    else {
        return;
    };

    if let Ok(resp) = client.get(DEFAULT_PL_XMLTV_URL).send().await {
        if resp.status().is_success() {
            if let Ok(bytes) = resp.bytes().await {
                if bytes.len() <= 24 * 1024 * 1024 {
                    let xml = String::from_utf8_lossy(&bytes);
                    let (by_key, alias_to_id) = parse_xmltv_window(&xml, now_ts);
                    if !by_key.is_empty() {
                        *xmltv_cache().write() = Some(CachedXmltv {
                            fetched_at: Instant::now(),
                            by_key,
                            alias_to_id,
                        });
                        return;
                    }
                }
            }
        }
    }
    // Cache empty sentinel for 5 min on failure so we don't hammer offline server on every zap
    *xmltv_cache().write() = Some(CachedXmltv {
        fetched_at: Instant::now() - (EPG_CACHE_TTL - Duration::from_secs(300)),
        by_key: HashMap::new(),
        alias_to_id: HashMap::new(),
    });
}

/// Built-in curated EPG schedule (ported from `dekode app/static/epg.json` + smart group schedules)
/// used whenever a channel isn't present in Polish XMLTV.
fn fallback_epg_programs(channel_name: &str, group: &str, now_ts: i64) -> Vec<EpgProgram> {
    let low = channel_name.to_ascii_lowercase();
    let grp_low = group.to_ascii_lowercase();

    let templates: &[(&str, &str, i64)] = if low.contains("nasa") {
        &[
            ("ISS Tour & Live Earth View", "Dokument", 60),
            ("Space Walk Chronicles", "Popularnonaukowy", 45),
            ("NASA Science Live", "Edukacja", 30),
            ("Artemis Mission Briefing", "Wiadomości", 90),
        ]
    } else if low.contains("france 24") {
        &[
            ("World News Live", "Informacyjny", 30),
            ("The Debate", "Publicystyka", 60),
            ("Focus on Europe", "Magazyn", 45),
            ("Business Daily", "Biznes", 30),
        ]
    } else if low.contains("deutsche welle") || low.starts_with("dw ") {
        &[
            ("DW News Live", "Informacyjny", 30),
            ("Conflict Zone", "Wywiad", 45),
            ("Tomorrow Today", "Popularnonaukowy", 30),
            ("DocFilm: European Stories", "Dokument", 60),
        ]
    } else if low.contains("nhk") {
        &[
            ("NHK Newsline", "Informacyjny", 30),
            ("Japanology Plus", "Kultura", 60),
            ("Cycle Around Japan", "Podróże", 90),
            ("J-Melo: Music Show", "Muzyka", 45),
        ]
    } else if low.contains("al jazeera") {
        &[
            ("Al Jazeera News Live", "Informacyjny", 30),
            ("Inside Story", "Debata", 45),
            ("Listening Post", "Media", 30),
            ("Fault Lines: Investigative", "Dokument", 60),
        ]
    } else if low.contains("euronews") {
        &[
            ("Euronews Live", "Informacyjny", 30),
            ("No Comment", "Reportaż", 15),
            ("European Parliament Debate", "Polityka", 60),
            ("Sci-Tech Spotlight", "Technologia", 30),
        ]
    } else if low.contains("bloomberg") {
        &[
            ("Bloomberg Surveillance", "Biznes", 60),
            ("Bloomberg Technology", "Technologia", 45),
            ("Balance of Power", "Polityka", 30),
            ("Bloomberg Markets", "Biznes", 120),
        ]
    } else if low.contains("music") || low.contains("4fun") || low.contains("stars") || low.contains("eska") || grp_low.contains("music") || grp_low.contains("muzyka") {
        &[
            ("Największe Hity na Żywo", "Muzyka", 60),
            ("Top Lista Przebojów", "Muzyka", 60),
            ("Klasyki Muzyczne Non-Stop", "Muzyka", 60),
            ("Wieczorne Klipy HD", "Muzyka", 60),
        ]
    } else if low.contains("news") || low.contains("info") || low.contains("republika") || low.contains("polsat") || low.contains("tvp") || grp_low.contains("news") || grp_low.contains("wiadomo") {
        &[
            ("Serwis Informacyjny na Żywo", "Informacyjny", 30),
            ("Przegląd Wydarzeń i Komentarze", "Publicystyka", 45),
            ("Wiadomości ze Świata i Kraju", "Informacyjny", 30),
            ("Debata Dnia", "Publicystyka", 60),
        ]
    } else if grp_low.contains("sport") || low.contains("sport") {
        &[
            ("Transmisja Sportowa na Żywo", "Sport", 90),
            ("Magazyn Skrótów i Analiz", "Sport", 45),
            ("Wiadomości Sportowe", "Sport", 30),
        ]
    } else if grp_low.contains("weather") || grp_low.contains("pogoda") {
        &[
            ("Prognoza Pogody i Radar Opadów", "Pogoda", 30),
            ("Mapa Synoptyczna Europy", "Pogoda", 30),
            ("Ostrzeżenia Meteorologiczne", "Pogoda", 30),
        ]
    } else if grp_low.contains("doc") || grp_low.contains("science") || grp_low.contains("nauka") {
        &[
            ("Film Dokumentalny HD", "Dokument", 60),
            ("Świat Nauki i Technologii", "Popularnonaukowy", 45),
            ("Reportaż Specjalny", "Dokument", 60),
        ]
    } else {
        &[
            ("Program na żywo", "Ogólny", 60),
            ("Pasmo Telewizyjne HD", "Rozrywka", 60),
            ("Magazyn Specjalny", "Ogólny", 60),
        ]
    };

    // Build deterministic continuous schedule starting on the current hour boundary
    let hour_start = (now_ts / 3600) * 3600;
    let base_idx = ((now_ts / 3600) as usize) % templates.len();
    let mut cur_t = hour_start;
    let mut out = Vec::with_capacity(6);
    for i in 0..6 {
        let (title, cat, dur_m) = templates[(base_idx + i) % templates.len()];
        let dur_s = dur_m * 60;
        out.push(EpgProgram {
            title: title.to_string(),
            category: cat.to_string(),
            desc: format!("Emisja na żywo kanału {} (harmonogram przewodnika EPG).", channel_name),
            start_ts: cur_t,
            stop_ts: cur_t + dur_s,
        });
        cur_t += dur_s;
    }
    out
}

pub async fn fetch_channel_epg(
    channel_name: &str,
    tvg_id: Option<&str>,
    group: &str,
) -> EpgChannelResponse {
    let now_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    ensure_xmltv_loaded(now_ts).await;

    let mut matched: Option<Vec<EpgProgram>> = None;
    {
        let guard = xmltv_cache().read();
        if let Some(ref c) = *guard {
            let mut candidates = Vec::new();
            if let Some(id) = tvg_id {
                let k = normalize_epg_key(id);
                if !k.is_empty() {
                    candidates.push(k);
                }
            }
            let nk = normalize_epg_key(channel_name);
            if !nk.is_empty() {
                candidates.push(nk);
            }
            for cand in candidates {
                let resolved = c.alias_to_id.get(&cand).cloned().unwrap_or(cand);
                if let Some(progs) = c.by_key.get(&resolved) {
                    let active: Vec<EpgProgram> = progs
                        .iter()
                        .filter(|p| p.stop_ts > now_ts)
                        .take(10)
                        .cloned()
                        .collect();
                    if !active.is_empty() {
                        matched = Some(active);
                        break;
                    }
                }
            }
        }
    }

    if let Some(programs) = matched {
        EpgChannelResponse {
            ok: true,
            source: "XMLTV (epg.ovh)".to_string(),
            channel: channel_name.to_string(),
            now_ts,
            programs,
        }
    } else {
        EpgChannelResponse {
            ok: true,
            source: "Wbudowany EPG".to_string(),
            channel: channel_name.to_string(),
            now_ts,
            programs: fallback_epg_programs(channel_name, group, now_ts),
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
    }
}
