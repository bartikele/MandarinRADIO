//! Station Logo Manager for DAB+ and FM Broadcast Stations.
//!
//! Priority order:
//! 1. Over-the-air DAB+ MOT Slideshow image (JPEG/PNG) cached in memory & `./logo_cache/`
//! 2. Local disk & memory cache (`./logo_cache/<slug>.<ext>`) — instant 0 ms & works offline on Pi 4
//! 3. Real station logo fetched from open Radio-Browser API (`favicon` + `homepage` icon fallback)
//! 4. Fallback SVG monogram only when completely offline or no real logo exists anywhere

use parking_lot::RwLock;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, info};

const LOGO_CACHE_DIR: &str = "logo_cache";
const RADIO_BROWSER_HOSTS: &[&str] = &[
    "https://de1.api.radio-browser.info",
    "https://fi1.api.radio-browser.info",
    "https://at1.api.radio-browser.info",
];

#[derive(Clone)]
struct CachedLogo {
    content_type: String,
    bytes: Vec<u8>,
}

#[derive(Deserialize)]
struct RbStation {
    #[serde(default)]
    name: String,
    #[serde(default)]
    favicon: String,
    #[serde(default)]
    homepage: String,
    #[serde(default)]
    countrycode: String,
}

pub struct StationLogoManager {
    client: reqwest::Client,
    cache_dir: PathBuf,
    mem_cache: RwLock<HashMap<String, CachedLogo>>,
    neg_cache: RwLock<HashMap<String, Instant>>,
    fetch_lock: Mutex<()>,
}

impl StationLogoManager {
    pub fn new() -> Self {
        let cache_dir = PathBuf::from(LOGO_CACHE_DIR);
        let _ = std::fs::create_dir_all(&cache_dir);

        let client = reqwest::Client::builder()
            .user_agent("MandarinSDR/0.2 (https://github.com/mandarinsdr)")
            .timeout(Duration::from_secs(6))
            .connect_timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            client,
            cache_dir,
            mem_cache: RwLock::new(HashMap::new()),
            neg_cache: RwLock::new(HashMap::new()),
            fetch_lock: Mutex::new(()),
        }
    }

    /// Saves a real over-the-air DAB+ MOT Slideshow image to disk & memory cache.
    pub fn store_mot_logo(&self, sid: &str, content_type: &str, bytes: &[u8]) {
        let key = format!("mot_{}", slugify(sid));
        self.save_to_cache(&key, content_type, bytes);
    }

    /// Returns a real cached or fetched station logo `(content_type, bytes)` for an FM or DAB+ station.
    /// Returns `None` only if offline/unavailable (caller can then render fallback SVG).
    pub async fn get_or_fetch_logo(
        &self,
        sid_or_key: Option<&str>,
        name_hint: &str,
    ) -> Option<(String, Vec<u8>)> {
        // 1. Check persisted MOT image by SID first (highest priority for DAB+)
        if let Some(sid) = sid_or_key {
            let mot_key = format!("mot_{}", slugify(sid));
            if let Some(c) = self.load_from_cache(&mot_key) {
                return Some((c.content_type, c.bytes));
            }
        }

        let clean_name = name_hint.trim();
        if clean_name.len() < 2 {
            return None;
        }
        let slug = slugify(clean_name);
        if slug.is_empty() {
            return None;
        }

        // 2. Check memory & local disk cache (`./logo_cache/`)
        if let Some(c) = self.load_from_cache(&slug) {
            return Some((c.content_type, c.bytes));
        }

        // 3. Respect short negative cache (5 min) so missing logos don't hammer the network
        if let Some(ts) = self.neg_cache.read().get(&slug).copied() {
            if ts.elapsed() < Duration::from_secs(300) {
                return None;
            }
        }

        // Serialize concurrent fetches for the same startup burst so browser loading 12 icons stays polite
        let _guard = self.fetch_lock.lock().await;
        if let Some(c) = self.load_from_cache(&slug) {
            return Some((c.content_type, c.bytes));
        }
        if let Some(ts) = self.neg_cache.read().get(&slug).copied() {
            if ts.elapsed() < Duration::from_secs(300) {
                return None;
            }
        }

        // 4. Query Radio-Browser API + station homepage fallback
        if let Some((ct, bytes)) = self.fetch_real_logo_online(clean_name).await {
            info!(
                "Fetched real station logo for '{}' ({}, {} bytes) -> cached in {}/",
                clean_name,
                ct,
                bytes.len(),
                LOGO_CACHE_DIR
            );
            self.save_to_cache(&slug, &ct, &bytes);
            return Some((ct, bytes));
        }

        self.neg_cache.write().insert(slug, Instant::now());
        None
    }

    fn load_from_cache(&self, slug: &str) -> Option<CachedLogo> {
        if let Some(hit) = self.mem_cache.read().get(slug) {
            return Some(hit.clone());
        }
        for (ext, ct) in [
            ("png", "image/png"),
            ("jpg", "image/jpeg"),
            ("webp", "image/webp"),
            ("svg", "image/svg+xml"),
            ("ico", "image/x-icon"),
            ("gif", "image/gif"),
        ] {
            let p = self.cache_dir.join(format!("{}.{}", slug, ext));
            if let Ok(bytes) = std::fs::read(&p) {
                if bytes.len() >= 64 {
                    let item = CachedLogo {
                        content_type: ct.to_string(),
                        bytes,
                    };
                    self.mem_cache.write().insert(slug.to_string(), item.clone());
                    return Some(item);
                }
            }
        }
        None
    }

    fn save_to_cache(&self, slug: &str, content_type: &str, bytes: &[u8]) {
        let ext = ext_for_content_type(content_type);
        let p = self.cache_dir.join(format!("{}.{}", slug, ext));
        let _ = std::fs::write(&p, bytes);
        self.mem_cache.write().insert(
            slug.to_string(),
            CachedLogo {
                content_type: content_type.to_string(),
                bytes: bytes.to_vec(),
            },
        );
    }

    async fn fetch_real_logo_online(&self, station_name: &str) -> Option<(String, Vec<u8>)> {
        let (queries, official_sites) = build_search_plan(station_name);
        let mut candidate_urls: Vec<String> = Vec::new();
        let mut homepage_origins: Vec<String> = Vec::new();

        for q in &queries {
            if let Some(stations) = self.query_radio_browser(q, true).await {
                collect_candidates(&stations, &mut candidate_urls, &mut homepage_origins);
                if candidate_urls.len() >= 4 {
                    break;
                }
            }
        }

        // If Polish-filtered search yielded nothing (e.g. foreign station or English name), try global search
        if candidate_urls.is_empty() {
            if let Some(stations) = self.query_radio_browser(station_name, false).await {
                collect_candidates(&stations, &mut candidate_urls, &mut homepage_origins);
            }
        }

        // Try direct favicon URLs from Radio-Browser first
        for url in &candidate_urls {
            if let Some(img) = self.download_validated_image(url).await {
                return Some(img);
            }
        }

        // Fallback: try apple-touch-icon / favicon on discovered homepage or known official Polish broadcaster domain
        for site in official_sites {
            if !homepage_origins.iter().any(|h| h == site) {
                homepage_origins.push(site.to_string());
            }
        }
        for origin in homepage_origins.iter().take(4) {
            let base = origin.trim_end_matches('/');
            for path in [
                "/apple-touch-icon.png",
                "/apple-touch-icon-120x120.png",
                "/favicon-96x96.png",
                "/favicon.png",
                "/favicon.ico",
            ] {
                let url = format!("{}{}", base, path);
                if let Some(img) = self.download_validated_image(&url).await {
                    return Some(img);
                }
            }
        }

        None
    }

    async fn query_radio_browser(&self, query: &str, polish_only: bool) -> Option<Vec<RbStation>> {
        let mut params = vec![
            ("name", query),
            ("limit", "15"),
            ("order", "clickcount"),
            ("reverse", "true"),
            ("hidebroken", "true"),
        ];
        if polish_only {
            params.push(("countrycode", "PL"));
        }

        for host in RADIO_BROWSER_HOSTS {
            let url = format!("{}/json/stations/search", host);
            match self.client.get(&url).query(&params).send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(list) = resp.json::<Vec<RbStation>>().await {
                        if !list.is_empty() {
                            return Some(list);
                        }
                        return None;
                    }
                }
                Ok(_) => continue,
                Err(e) => {
                    debug!("Radio-Browser host {} error: {}", host, e);
                    continue;
                }
            }
        }
        None
    }

    async fn download_validated_image(&self, url: &str) -> Option<(String, Vec<u8>)> {
        // Skip generic avatar generators — we only want real station logos!
        let low = url.to_ascii_lowercase();
        if low.contains("ui-avatars.com") || low.contains("gravatar.com") {
            return None;
        }
        let resp = self.client.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let header_ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let bytes = resp.bytes().await.ok()?;
        if bytes.len() < 100 || bytes.len() > 2 * 1024 * 1024 {
            return None;
        }

        let detected_ct = detect_image_mime(&bytes, &header_ct)?;
        Some((detected_ct.to_string(), bytes.to_vec()))
    }
}

fn collect_candidates(
    stations: &[RbStation],
    urls: &mut Vec<String>,
    origins: &mut Vec<String>,
) {
    for st in stations {
        let fav = st.favicon.trim();
        if (fav.starts_with("https://") || fav.starts_with("http://"))
            && !fav.to_ascii_lowercase().contains("ui-avatars.com")
            && !urls.iter().any(|u| u == fav)
        {
            urls.push(fav.to_string());
        }
        let hp = st.homepage.trim();
        if let Some(orig) = extract_origin(hp) {
            if !origins.iter().any(|o| o == &orig) {
                origins.push(orig);
            }
        }
        let _ = (&st.name, &st.countrycode);
    }
}

fn extract_origin(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .map(|r| ("https://", r))
        .or_else(|| url.strip_prefix("http://").map(|r| ("http://", r)))?;
    let host = rest.1.split('/').next()?.trim();
    if host.is_empty() || !host.contains('.') {
        return None;
    }
    Some(format!("{}{}", rest.0, host))
}

fn detect_image_mime(bytes: &[u8], header_ct: &str) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some("image/x-icon");
    }
    let head = std::str::from_utf8(&bytes[..bytes.len().min(256)]).unwrap_or("");
    let trimmed = head.trim_start();
    if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && head.contains("<svg")) {
        return Some("image/svg+xml");
    }
    if header_ct.starts_with("image/png") {
        return Some("image/png");
    }
    if header_ct.starts_with("image/jpeg") {
        return Some("image/jpeg");
    }
    if header_ct.starts_with("image/webp") {
        return Some("image/webp");
    }
    None
}

fn ext_for_content_type(ct: &str) -> &'static str {
    if ct.contains("png") {
        "png"
    } else if ct.contains("jpeg") || ct.contains("jpg") {
        "jpg"
    } else if ct.contains("webp") {
        "webp"
    } else if ct.contains("svg") {
        "svg"
    } else if ct.contains("gif") {
        "gif"
    } else {
        "ico"
    }
}

/// Maps DAB+ / RDS short station labels to optimal Radio-Browser search queries + official homepage fallbacks.
fn build_search_plan(name: &str) -> (Vec<String>, Vec<&'static str>) {
    let low = name.trim().to_lowercase();
    let ascii = strip_polish_diacritics(&low);

    if ascii.contains("jedynka") || ascii == "pr1" || ascii == "pr 1" {
        return (
            vec!["Jedynka".into(), "Polskie Radio 1".into()],
            vec!["https://jedynka.polskieradio.pl", "https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("dwojka") || ascii == "pr2" || ascii == "pr 2" {
        return (
            vec!["Dwójka".into(), "Polskie Radio 2".into(), "Dwojka".into()],
            vec!["https://dwojka.polskieradio.pl", "https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("trojka") || ascii == "pr3" || ascii == "pr 3" {
        return (
            vec!["Polskie Radio Trójka".into(), "Trojka".into()],
            vec!["https://trojka.polskieradio.pl", "https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("czworka") || ascii == "pr4" || ascii == "pr 4" {
        return (
            vec!["Czwórka".into(), "Polskie Radio Czwórka".into(), "Czworka".into()],
            vec!["https://czworka.polskieradio.pl", "https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("polskie radio 24") || ascii == "pr24" || ascii == "pr 24" {
        return (
            vec!["PolskieRadio24".into(), "Polskie Radio 24".into()],
            vec!["https://polskieradio24.pl", "https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("chopin") {
        return (
            vec!["Chopin".into(), "Polskie Radio Chopin".into()],
            vec!["https://chopin.polskieradio.pl", "https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("dzieciom") {
        return (
            vec!["Polskie Radio Dzieciom".into(), "Dzieciom".into()],
            vec!["https://polskieradio.pl"],
        );
    }
    if ascii.contains("kierowc") {
        return (
            vec!["Kierowców".into(), "Kierowc".into()],
            vec!["https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("ukrain") {
        return (
            vec!["Polskie Radio dla Ukrainy".into(), "Polskie Radio".into()],
            vec!["https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("radio poland") {
        return (
            vec!["Radio Poland".into(), "Polskie Radio".into()],
            vec!["https://www.polskieradio.pl"],
        );
    }
    if ascii.contains("poznan") {
        return (
            vec!["Polskie Radio Poznań".into(), "Radio Poznań".into()],
            vec!["https://radiopoznan.fm"],
        );
    }
    if ascii.contains("mc radio") || ascii == "mcradio" {
        return (
            vec!["MC Radio".into(), "MCRadio".into()],
            vec!["https://mcradio.pl", "https://radiopoznan.fm"],
        );
    }
    if ascii.contains("rmf max") {
        return (vec!["RMF MAXX".into(), "RMF MAX".into()], vec!["https://www.rmfmaxxx.pl"]);
    }
    if ascii.contains("rmf classic") {
        return (vec!["RMF Classic".into()], vec!["https://www.rmfclassic.pl"]);
    }
    if ascii.contains("rmf") {
        return (vec!["RMF FM".into()], vec!["https://www.rmf.fm"]);
    }
    if ascii.contains("radio zet") || ascii == "zet" {
        return (vec!["Radio ZET".into()], vec!["https://www.radiozet.pl"]);
    }
    if ascii.contains("maryja") {
        return (vec!["Radio Maryja".into()], vec!["https://www.radiomaryja.pl"]);
    }
    if ascii.contains("eska") {
        return (vec![name.trim().into(), "Radio ESKA".into()], vec!["https://www.eska.pl"]);
    }
    if ascii.contains("tok fm") {
        return (vec!["TOK FM".into()], vec!["https://www.tokfm.pl"]);
    }
    if ascii.contains("antyradio") {
        return (vec!["Antyradio".into()], vec!["https://www.antyradio.pl"]);
    }
    if ascii.contains("zlote przeboje") {
        return (vec!["Złote Przeboje".into()], vec!["https://zloteprzeboje.pl"]);
    }
    if ascii.contains("vox fm") {
        return (vec!["VOX FM".into()], vec!["https://www.voxfm.pl"]);
    }

    let mut q = vec![name.trim().to_string()];
    if ascii != low {
        q.push(ascii);
    }
    (q, vec![])
}

fn strip_polish_diacritics(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ą' => 'a',
            'ć' => 'c',
            'ę' => 'e',
            'ł' => 'l',
            'ń' => 'n',
            'ó' => 'o',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            other => other,
        })
        .collect()
}

pub fn slugify(s: &str) -> String {
    let low = strip_polish_diacritics(&s.trim().to_lowercase());
    let mut out = String::with_capacity(low.len());
    let mut prev_sep = false;
    for ch in low.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    out.trim_end_matches('_').chars().take(48).collect()
}
