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

    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with("#EXTINF:") {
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
                });
                if channels.len() >= 250 {
                    break;
                }
            } else {
                cur_name = None;
                cur_logo = None;
                cur_group = None;
                cur_note = None;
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
}
