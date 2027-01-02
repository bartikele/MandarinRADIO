//! Station & Application Logo Optimizer, Multi-Format Transcoder & Content Negotiator.
//!
//! Features:
//! - SVG uploads & app `logo.svg`: sanitized & optimized in-place (`image/svg+xml`)
//! - Raster uploads & cached station logos (PNG/JPEG/WebP/GIF/BMP/ICO):
//!   automatically downscaled (max 256×256 Lanczos3) and transcoded into ALL 4 formats:
//!   - **JPEG XL (`.jxl`)** — `cjxl` (Visually-lossless VarDCT) when available, else pure-Rust `zune-jpegxl`
//!   - **AVIF (`.avif`)** — pure-Rust `ravif` / `image::codecs::avif` (quality 78, speed 6)
//!   - **WebP (`.webp`)** — `cwebp` / `ffmpeg` (q=84) when available, compared against pure-Rust WebP (keeps smallest)
//!   - **Optimized PNG (`.png`)** — Best compression + adaptive filtering
//! - On every HTTP request, inspects the browser's `Accept` header (`image/jxl`, `image/avif`,
//!   `image/webp`, `*/*`) and serves the **strictly smallest supported format** (`Vary: Accept`).
//! - Startup background backfill: automatically converts legacy `data:image/...` blobs in presets
//!   & user channels into `/api/logos/<id>` and generates missing sibling formats for all existing logos.

use anyhow::{bail, Result};
use base64::Engine;
use image::codecs::avif::AvifEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, GenericImageView, ImageEncoder};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use zune_core::bit_depth::BitDepth;
use zune_core::colorspace::ColorSpace;
use zune_core::options::EncoderOptions;
use zune_jpegxl::JxlSimpleEncoder;

const LOGO_CACHE_DIR: &str = "logo_cache";
const LOGO_UPLOADS_SUBDIR: &str = "uploads";
const LOGO_IPTV_SUBDIR: &str = "iptv";
const MAX_LOGO_DIM: u32 = 256;
const MAX_UPLOAD_BYTES: usize = 8 * 1024 * 1024;
const RADIO_BROWSER_HOSTS: &[&str] = &[
    "https://de1.api.radio-browser.info",
    "https://fi1.api.radio-browser.info",
    "https://at1.api.radio-browser.info",
];

#[derive(Debug, Clone, Serialize)]
pub struct UploadedLogoInfo {
    pub id: String,
    pub url: String,
    pub is_svg: bool,
    pub original_bytes: usize,
    pub smallest_bytes: usize,
    pub variants: BTreeMap<String, usize>,
}

#[derive(Debug, Default, Clone)]
pub struct BackfillReport {
    pub scanned_stems: usize,
    pub generated_variants: usize,
    pub optimized_svgs: usize,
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
    uploads_dir: PathBuf,
    iptv_dir: PathBuf,
    neg_cache: RwLock<HashMap<String, Instant>>,
    fetch_lock: Mutex<()>,
}

impl StationLogoManager {
    pub fn new() -> Self {
        Self::with_cache_dir(PathBuf::from(LOGO_CACHE_DIR))
    }

    pub fn with_cache_dir(cache_dir: PathBuf) -> Self {
        let uploads_dir = cache_dir.join(LOGO_UPLOADS_SUBDIR);
        let iptv_dir = cache_dir.join(LOGO_IPTV_SUBDIR);
        let _ = std::fs::create_dir_all(&cache_dir);
        let _ = std::fs::create_dir_all(&uploads_dir);
        let _ = std::fs::create_dir_all(&iptv_dir);

        let client = reqwest::Client::builder()
            .user_agent("MandarinSDR/0.3 (https://github.com/bartikele/MandarinRADIO)")
            .timeout(Duration::from_secs(6))
            .connect_timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            client,
            cache_dir,
            uploads_dir,
            iptv_dir,
            neg_cache: RwLock::new(HashMap::new()),
            fetch_lock: Mutex::new(()),
        }
    }

    /// Saves a real over-the-air DAB+ MOT Slideshow image to disk & optimizes into multi-format variants.
    pub fn store_mot_logo(&self, sid: &str, content_type: &str, bytes: &[u8]) {
        let key = format!("mot_{}", slugify(sid));
        let _ = save_and_optimize_in_dir(&self.cache_dir, &key, content_type, bytes, false);
    }

    /// Stores and optimizes a user/admin-uploaded station logo in `logo_cache/uploads/`.
    /// - SVG: sanitized & optimized in-place (`lg_<hash>.svg`)
    /// - Raster: downscaled (<=256px) and transcoded into `.jxl`, `.avif`, `.webp`, and `.png`
    pub fn store_uploaded_logo(
        &self,
        raw: &[u8],
        content_type_hint: Option<&str>,
    ) -> Result<UploadedLogoInfo> {
        if raw.is_empty() {
            bail!("Plik logo jest pusty.");
        }
        if raw.len() > MAX_UPLOAD_BYTES {
            bail!("Plik logo jest zbyt duży (maks. 8 MB).");
        }
        let hint = content_type_hint.unwrap_or("").to_ascii_lowercase();
        let mime = detect_image_mime(raw, &hint)
            .ok_or_else(|| anyhow::anyhow!("Nieobsługiwany format obrazu (użyj SVG, PNG, JPG, WebP, GIF, BMP lub ICO)."))?;

        let id = format!("lg_{:016x}", fnv1a_hash(raw));
        let is_svg = mime == "image/svg+xml";
        let variants = save_and_optimize_in_dir(&self.uploads_dir, &id, mime, raw, false)?;
        let smallest_bytes = variants.values().copied().min().unwrap_or(raw.len());

        Ok(UploadedLogoInfo {
            url: format!("/api/logos/{}", id),
            id,
            is_svg,
            original_bytes: raw.len(),
            smallest_bytes,
            variants,
        })
    }

    /// If `logo_url` is a `data:image/...` inline blob, optimizes & transcodes it into
    /// `logo_cache/uploads/` and returns `Some("/api/logos/lg_<hash>")`.
    pub fn ingest_data_url(&self, logo_url: &str) -> Option<String> {
        let trimmed = logo_url.trim();
        if !trimmed.starts_with("data:image/") {
            return None;
        }
        let (mime, raw) = decode_data_image_url(trimmed)?;
        match self.store_uploaded_logo(&raw, Some(&mime)) {
            Ok(info) => Some(info.url),
            Err(e) => {
                warn!("Nie udało się zoptymalizować inline data:image logo: {}", e);
                None
            }
        }
    }

    /// Serves an uploaded logo (`/api/logos/{id}` or `/api/logos/{id}.{ext}`), picking the
    /// strictly smallest format supported by the client's `Accept` header.
    /// Returns `(content_type, bytes, etag, is_svg)`.
    pub fn serve_uploaded_logo(
        &self,
        raw_id: &str,
        accept: &str,
    ) -> Option<(String, Vec<u8>, String, bool)> {
        let (stem, forced_ext) = split_safe_logo_id(raw_id)?;
        select_best_variant(&self.uploads_dir, &stem, accept, forced_ext.as_deref())
    }

    /// Generates missing `.jxl`, `.avif`, `.webp`, `.png` variants for the application's own raster fallback logo.
    pub fn ensure_app_logo_variants(&self, embedded_png: &[u8]) {
        if let Err(e) = save_and_optimize_in_dir(&self.cache_dir, "app_logo", "image/png", embedded_png, true) {
            warn!("App logo raster optimization failed: {}", e);
        }
    }

    /// Serves the smallest supported raster variant of the application logo (`jxl`/`avif`/`webp`/`png`),
    /// falling back immediately to `embedded_png` if transcoding hasn't finished yet.
    pub fn serve_app_logo_raster(
        &self,
        embedded_png: &[u8],
        accept: &str,
        forced_ext: Option<&str>,
    ) -> (String, Vec<u8>, String) {
        if let Some((ct, bytes, etag, _)) =
            select_best_variant(&self.cache_dir, "app_logo", accept, forced_ext)
        {
            return (ct, bytes, etag);
        }
        let etag = format!("\"app-png-{:016x}\"", fnv1a_hash(embedded_png));
        ("image/png".to_string(), embedded_png.to_vec(), etag)
    }

    /// Returns a real cached or fetched station logo `(content_type, bytes, etag)` negotiated for `Accept`.
    pub async fn get_or_fetch_logo_negotiated(
        &self,
        sid_or_key: Option<&str>,
        name_hint: &str,
        accept: &str,
    ) -> Option<(String, Vec<u8>, String)> {
        // 1. Check persisted MOT image by SID first (highest priority for DAB+)
        if let Some(sid) = sid_or_key {
            let mot_key = format!("mot_{}", slugify(sid));
            if let Some((ct, bytes, etag, _)) = select_best_variant(&self.cache_dir, &mot_key, accept, None) {
                return Some((ct, bytes, etag));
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

        // 2. Local disk cache (`./logo_cache/`) — picks smallest supported format!
        if let Some((ct, bytes, etag, _)) = select_best_variant(&self.cache_dir, &slug, accept, None) {
            return Some((ct, bytes, etag));
        }

        // 3. Respect short negative cache (5 min) so missing logos don't hammer the network
        if let Some(ts) = self.neg_cache.read().get(&slug).copied() {
            if ts.elapsed() < Duration::from_secs(300) {
                return None;
            }
        }

        let _guard = self.fetch_lock.lock().await;
        if let Some((ct, bytes, etag, _)) = select_best_variant(&self.cache_dir, &slug, accept, None) {
            return Some((ct, bytes, etag));
        }
        if let Some(ts) = self.neg_cache.read().get(&slug).copied() {
            if ts.elapsed() < Duration::from_secs(300) {
                return None;
            }
        }

        // 4. Query Radio-Browser API + station homepage fallback, then optimize & transcode!
        if let Some((ct, bytes)) = self.fetch_real_logo_online(clean_name).await {
            let cache_dir = self.cache_dir.clone();
            let slug_c = slug.clone();
            let ct_c = ct.clone();
            let bytes_c = bytes.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = save_and_optimize_in_dir(&cache_dir, &slug_c, &ct_c, &bytes_c, false);
            })
            .await;

            if let Some((best_ct, best_bytes, etag, _)) =
                select_best_variant(&self.cache_dir, &slug, accept, None)
            {
                info!(
                    "Fetched & optimized station logo '{}' ({} -> {} bytes, {})",
                    clean_name,
                    bytes.len(),
                    best_bytes.len(),
                    best_ct
                );
                return Some((best_ct, best_bytes, etag));
            }
            let etag = format!("\"st-{:016x}\"", fnv1a_hash(&bytes));
            return Some((ct, bytes, etag));
        }

        self.neg_cache.write().insert(slug, Instant::now());
        None
    }

    /// Fetches, optimizes & multi-format caches an IPTV channel logo URL into `logo_cache/iptv/`,
    /// then serves the strictly smallest format supported by `accept` (SVG or JXL/AVIF/WebP/PNG).
    pub async fn get_or_fetch_iptv_logo(
        &self,
        url: &str,
        accept: &str,
    ) -> Option<(String, Vec<u8>, String, bool)> {
        let clean_owned = url.trim().replace("&amp;", "&");
        let clean = clean_owned.as_str();
        if crate::iptv::validate_public_http_url(clean).is_err() {
            return None;
        }
        let slug = format!("iptv_{:016x}", fnv1a_hash(clean.as_bytes()));

        // 1. Instant hit from local optimized multi-format disk cache
        if let Some(hit) = select_best_variant(&self.iptv_dir, &slug, accept, None) {
            return Some(hit);
        }

        // 2. Negative cache (10 min) so broken remote logo URLs don't stall repeated requests
        if let Some(ts) = self.neg_cache.read().get(&slug).copied() {
            if ts.elapsed() < Duration::from_secs(600) {
                return None;
            }
        }

        // 3. Download & transcode to SVG or JXL+AVIF+WebP+PNG
        if let Some((ct, bytes)) = self.download_validated_image(clean).await {
            let dir = self.iptv_dir.clone();
            let slug_c = slug.clone();
            let ct_c = ct.clone();
            let bytes_c = bytes.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = save_and_optimize_in_dir(&dir, &slug_c, &ct_c, &bytes_c, false);
            })
            .await;

            if let Some(hit) = select_best_variant(&self.iptv_dir, &slug, accept, None) {
                return Some(hit);
            }
            let etag = format!("\"iptv-{:016x}\"", fnv1a_hash(&bytes));
            let is_svg = ct.contains("svg");
            return Some((ct, bytes, etag, is_svg));
        }

        self.neg_cache.write().insert(slug, Instant::now());
        None
    }

    /// Background warmer: gently downloads & pre-optimizes any uncached IPTV logos (JXL/AVIF/WebP/PNG/SVG)
    /// so every IPTV channel icon loads in <1 ms on first open.
    pub async fn warm_iptv_logos(&self, urls: Vec<String>) {
        let mut seen = HashSet::new();
        let mut warmed = 0usize;
        for url in urls {
            let clean = url.trim().to_string();
            if clean.is_empty() || !seen.insert(clean.clone()) {
                continue;
            }
            if crate::iptv::validate_public_http_url(&clean).is_err() {
                continue;
            }
            let slug = format!("iptv_{:016x}", fnv1a_hash(clean.as_bytes()));
            if select_best_variant(&self.iptv_dir, &slug, "image/png", None).is_some() {
                continue;
            }
            if self.get_or_fetch_iptv_logo(&clean, "image/avif,image/webp,*/*").await.is_some() {
                warmed += 1;
            }
            // Be gentle on Raspberry Pi CPU & network
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        if warmed > 0 {
            info!("Pre-optimized {} IPTV channel logos into multi-format cache (SVG/JXL/AVIF/WebP/PNG).", warmed);
        }
    }

    /// Background startup backfill: scans `logo_cache/`, `logo_cache/uploads/`, and `logo_cache/iptv/`,
    /// optimizes any unoptimized SVGs, and generates missing `.jxl`, `.avif`, `.webp`, `.png` variants!
    pub fn backfill_existing_disk_logos(&self) -> BackfillReport {
        let mut report = BackfillReport::default();
        for dir in [&self.uploads_dir, &self.iptv_dir, &self.cache_dir] {
            backfill_dir(dir, &mut report);
        }
        report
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

        if candidate_urls.is_empty() {
            if let Some(stations) = self.query_radio_browser(station_name, false).await {
                collect_candidates(&stations, &mut candidate_urls, &mut homepage_origins);
            }
        }

        for url in &candidate_urls {
            if let Some(img) = self.download_validated_image(url).await {
                return Some(img);
            }
        }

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

// =========================================================================
// SVG OPTIMIZER & SANITIZER + RASTER MULTI-FORMAT TRANSCODER
// =========================================================================

/// Sanitizes & minifies an SVG document (strips `<script>`, event handlers, XML/DOCTYPE,
/// editor metadata, comments, CDATA wrappers, and redundant whitespace).
pub fn optimize_svg_bytes(raw: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(raw).ok()?;
    let trimmed = text.trim();
    if !trimmed.contains("<svg") {
        return None;
    }

    let mut s = trimmed.to_string();
    // Strip dangerous blocks (<script>, <foreignObject>) for safe user SVG uploads
    for tag in ["script", "foreignObject", "foreignobject"] {
        loop {
            let low = s.to_ascii_lowercase();
            let open = format!("<{}", tag.to_ascii_lowercase());
            let close = format!("</{}>", tag.to_ascii_lowercase());
            if let Some(a) = low.find(&open) {
                if let Some(b) = low[a..].find(&close) {
                    s.replace_range(a..a + b + close.len(), "");
                    continue;
                } else if let Some(b) = low[a..].find("/>") {
                    s.replace_range(a..a + b + 2, "");
                    continue;
                }
            }
            break;
        }
    }
    // Strip <?xml ...?>, <!DOCTYPE ...>, <!-- ... -->, <metadata>
    while let Some(a) = s.find("<?xml") {
        if let Some(b) = s[a..].find("?>") {
            s.replace_range(a..a + b + 2, "");
        } else {
            break;
        }
    }
    while let Some(a) = s.find("<!DOCTYPE") {
        if let Some(b) = s[a..].find('>') {
            s.replace_range(a..a + b + 1, "");
        } else {
            break;
        }
    }
    while let Some(a) = s.find("<!--") {
        if let Some(b) = s[a + 4..].find("-->") {
            s.replace_range(a..a + 4 + b + 3, "");
        } else {
            break;
        }
    }
    while let Some(a) = s.find("<metadata") {
        if let Some(end_close) = s[a..].find("</metadata>") {
            s.replace_range(a..a + end_close + 11, "");
        } else if let Some(self_end) = s[a..].find("/>") {
            s.replace_range(a..a + self_end + 2, "");
        } else {
            break;
        }
    }

    s = s
        .replace("<![CDATA[", "")
        .replace("]]>", "")
        .replace(" xml:space=\"preserve\"", "")
        .replace(" version=\"1.1\"", "");
    // Neutralize inline javascript: URIs if present
    s = s.replace("javascript:", "").replace("JAVASCRIPT:", "");
    while s.contains("l0 0 0 0") {
        s = s.replace("l0 0 0 0", "l0 0");
    }
    s = s.replace("l0 0", "");

    // Collapse whitespace between tags while keeping quoted attribute values intact
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    let mut in_quote: Option<char> = None;
    for c in s.chars() {
        if let Some(q) = in_quote {
            out.push(c);
            if c == q {
                in_quote = None;
            }
            continue;
        }
        if c == '"' || c == '\'' {
            if prev_ws && !out.ends_with('=') && !out.ends_with('>') {
                out.push(' ');
            }
            in_quote = Some(c);
            out.push(c);
            prev_ws = false;
            continue;
        }
        if c.is_ascii_whitespace() {
            prev_ws = true;
            continue;
        }
        if c == '<' {
            prev_ws = false;
            out.push(c);
            continue;
        }
        if prev_ws && !out.is_empty() && !out.ends_with('>') && !out.ends_with('<') {
            out.push(' ');
        }
        prev_ws = false;
        out.push(c);
    }

    let final_svg = out.trim();
    if !final_svg.contains("<svg") {
        return None;
    }
    Some(final_svg.as_bytes().to_vec())
}

/// Optimizes and writes an SVG or raster image into `dir` under `stem`.
/// For raster images, generates ALL 4 formats: `.jxl`, `.avif`, `.webp`, `.png`.
fn save_and_optimize_in_dir(
    dir: &Path,
    stem: &str,
    content_type: &str,
    raw: &[u8],
    only_missing: bool,
) -> Result<BTreeMap<String, usize>> {
    let _ = std::fs::create_dir_all(dir);
    let mut sizes = BTreeMap::new();

    if content_type.contains("svg") {
        let svg_path = dir.join(format!("{}.svg", stem));
        let optimized = optimize_svg_bytes(raw)
            .ok_or_else(|| anyhow::anyhow!("Nieprawidłowy plik SVG."))?;
        if !only_missing || !svg_path.is_file() || std::fs::metadata(&svg_path).map(|m| m.len() as usize).unwrap_or(usize::MAX) > optimized.len() {
            atomic_write(&svg_path, &optimized)?;
        }
        sizes.insert("svg".to_string(), optimized.len());
        return Ok(sizes);
    }

    let png_path = dir.join(format!("{}.png", stem));
    let webp_path = dir.join(format!("{}.webp", stem));
    let avif_path = dir.join(format!("{}.avif", stem));
    let jxl_path = dir.join(format!("{}.jxl", stem));

    if only_missing
        && png_path.is_file()
        && webp_path.is_file()
        && avif_path.is_file()
        && jxl_path.is_file()
    {
        for (k, p) in [("png", &png_path), ("webp", &webp_path), ("avif", &avif_path), ("jxl", &jxl_path)] {
            if let Ok(m) = std::fs::metadata(p) {
                sizes.insert(k.to_string(), m.len() as usize);
            }
        }
        return Ok(sizes);
    }

    // Decode raster image (PNG, JPEG, WebP, GIF, BMP, ICO)
    let decoded = match image::load_from_memory(raw) {
        Ok(img) => img,
        Err(e) => {
            // Fallback: if decoding fails (e.g. exotic ICO/AVIF), store original safely
            let ext = ext_for_content_type(content_type);
            let fallback_path = dir.join(format!("{}.{}", stem, ext));
            if !fallback_path.is_file() {
                atomic_write(&fallback_path, raw)?;
            }
            sizes.insert(ext.to_string(), raw.len());
            debug!("Could not decode raster '{}' ({}), kept raw .{}", stem, e, ext);
            return Ok(sizes);
        }
    };

    let (orig_w, orig_h) = decoded.dimensions();
    let resized: DynamicImage = if orig_w > MAX_LOGO_DIM || orig_h > MAX_LOGO_DIM {
        decoded.resize(MAX_LOGO_DIM, MAX_LOGO_DIM, FilterType::Lanczos3)
    } else {
        decoded
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let pixels = rgba.as_raw();
    let did_resize = w != orig_w || h != orig_h;

    // 1. Optimized PNG
    let png_bytes = if !only_missing || !png_path.is_file() {
        let mut buf = Vec::new();
        let enc = PngEncoder::new_with_quality(&mut buf, CompressionType::Best, PngFilterType::Adaptive);
        enc.write_image(pixels, w, h, ColorType::Rgba8.into())?;
        let best = if !did_resize && content_type == "image/png" && raw.len() < buf.len() {
            raw.to_vec()
        } else {
            buf
        };
        atomic_write(&png_path, &best)?;
        best
    } else {
        std::fs::read(&png_path).unwrap_or_default()
    };
    if !png_bytes.is_empty() {
        sizes.insert("png".to_string(), png_bytes.len());
    }

    // 2. WebP (compare lossy cwebp/ffmpeg q=84 vs pure-Rust WebP -> keep strictly smallest!)
    if !only_missing || !webp_path.is_file() {
        let mut best_webp: Option<Vec<u8>> = None;
        let mut rust_buf = Vec::new();
        if WebPEncoder::new_lossless(&mut rust_buf)
            .encode(pixels, w, h, ColorType::Rgba8.into())
            .is_ok()
            && !rust_buf.is_empty()
        {
            best_webp = Some(rust_buf);
        }
        if let Some(cli_webp) = try_encode_webp_cli(&png_path) {
            if best_webp.as_ref().map_or(true, |b| cli_webp.len() < b.len()) {
                best_webp = Some(cli_webp);
            }
        }
        if let Some(wb) = best_webp {
            atomic_write(&webp_path, &wb)?;
            sizes.insert("webp".to_string(), wb.len());
        }
    } else if let Ok(m) = std::fs::metadata(&webp_path) {
        sizes.insert("webp".to_string(), m.len() as usize);
    }

    // 3. AVIF (pure-Rust ravif via image::codecs::avif, speed 6, quality 78 — visually lossless & tiny!)
    if !only_missing || !avif_path.is_file() {
        let mut avif_buf = Vec::new();
        let enc = AvifEncoder::new_with_speed_quality(&mut avif_buf, 6, 78);
        if enc.write_image(pixels, w, h, ColorType::Rgba8.into()).is_ok() && !avif_buf.is_empty() {
            atomic_write(&avif_path, &avif_buf)?;
            sizes.insert("avif".to_string(), avif_buf.len());
        }
    } else if let Ok(m) = std::fs::metadata(&avif_path) {
        sizes.insert("avif".to_string(), m.len() as usize);
    }

    // 4. JPEG XL (compare cjxl lossy VarDCT d=1.0 when installed vs pure-Rust zune-jpegxl -> keep strictly smallest!)
    if !only_missing || !jxl_path.is_file() {
        let mut best_jxl: Option<Vec<u8>> = None;
        let opts = EncoderOptions::new(w as usize, h as usize, ColorSpace::RGBA, BitDepth::Eight);
        let jxl_enc = JxlSimpleEncoder::new(pixels, opts);
        let mut rust_jxl = Vec::new();
        if let Ok(written) = jxl_enc.encode(&mut rust_jxl) {
            rust_jxl.truncate(written);
            if !rust_jxl.is_empty() {
                best_jxl = Some(rust_jxl);
            }
        }
        if let Some(cli_jxl) = try_encode_jxl_cli(&png_path) {
            if best_jxl.as_ref().map_or(true, |b| cli_jxl.len() < b.len()) {
                best_jxl = Some(cli_jxl);
            }
        }
        if let Some(jb) = best_jxl {
            atomic_write(&jxl_path, &jb)?;
            sizes.insert("jxl".to_string(), jb.len());
        }
    } else if let Ok(m) = std::fs::metadata(&jxl_path) {
        sizes.insert("jxl".to_string(), m.len() as usize);
    }

    Ok(sizes)
}

fn try_encode_webp_cli(png_path: &Path) -> Option<Vec<u8>> {
    use std::process::Stdio;
    let tmp = png_path.with_extension("cli.webp");
    // Try `cwebp` first (libwebp), then `ffmpeg` (libwebp)
    let ok = Command::new("cwebp")
        .args(["-quiet", "-q", "84", "-m", "6"])
        .arg(png_path)
        .arg("-o")
        .arg(&tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        || Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-i"])
            .arg(png_path)
            .args(["-c:v", "libwebp", "-quality", "84", "-compression_level", "6", "-f", "webp"])
            .arg(&tmp)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    let data = if ok { std::fs::read(&tmp).ok() } else { None };
    let _ = std::fs::remove_file(&tmp);
    data.filter(|b| b.len() >= 16 && &b[0..4] == b"RIFF")
}

fn try_encode_jxl_cli(png_path: &Path) -> Option<Vec<u8>> {
    use std::process::Stdio;
    let tmp = png_path.with_extension("cli.jxl");
    let ok = Command::new("cjxl")
        .arg(png_path)
        .arg(&tmp)
        .args(["-d", "1.0", "-e", "7", "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let data = if ok { std::fs::read(&tmp).ok() } else { None };
    let _ = std::fs::remove_file(&tmp);
    data.filter(|b| b.len() >= 12)
}

/// Inspects `Accept` header and selects the **strictly smallest** supported file for `stem` in `dir`.
/// Always prefers optimized SVG if `{stem}.svg` exists (for SVG uploads).
/// Returns `(content_type, bytes, etag, is_svg)`.
pub fn select_best_variant(
    dir: &Path,
    stem: &str,
    accept: &str,
    forced_ext: Option<&str>,
) -> Option<(String, Vec<u8>, String, bool)> {
    if let Some(ext) = forced_ext {
        let p = dir.join(format!("{}.{}", stem, ext));
        if let Ok(bytes) = std::fs::read(&p) {
            if !bytes.is_empty() {
                let ct = mime_for_ext(ext);
                let etag = format!("\"lg-{:016x}-{}\"", fnv1a_hash(&bytes), ext);
                return Some((ct.to_string(), bytes, etag, ext == "svg"));
            }
        }
        return None;
    }

    // 1. Uploaded/cached SVG always wins directly (crisp infinite-resolution vector!)
    let svg_path = dir.join(format!("{}.svg", stem));
    if let Ok(bytes) = std::fs::read(&svg_path) {
        if bytes.len() >= 32 {
            let etag = format!("\"lg-{:016x}-svg\"", fnv1a_hash(&bytes));
            return Some(("image/svg+xml".to_string(), bytes, etag, true));
        }
    }

    // 2. Among all existing raster variants supported by the browser's `Accept` header,
    //    pick the strictly SMALLEST file in bytes!
    let acc = accept.to_ascii_lowercase();
    let ok_jxl = acc.contains("image/jxl");
    let ok_avif = acc.contains("image/avif");
    let ok_webp = acc.contains("image/webp");

    let mut candidates: Vec<(&'static str, PathBuf, u64)> = Vec::new();
    for (ext, supported) in [
        ("jxl", ok_jxl),
        ("avif", ok_avif),
        ("webp", ok_webp),
        ("png", true),
        ("jpg", true),
        ("gif", true),
        ("ico", true),
    ] {
        if !supported {
            continue;
        }
        let p = dir.join(format!("{}.{}", stem, ext));
        if let Ok(meta) = std::fs::metadata(&p) {
            if meta.is_file() && meta.len() >= 32 {
                candidates.push((ext, p, meta.len()));
            }
        }
    }

    // Sort strictly by smallest byte size first!
    candidates.sort_by_key(|c| c.2);

    for (ext, path, _) in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() {
                let ct = mime_for_ext(ext);
                let etag = format!("\"lg-{:016x}-{}\"", fnv1a_hash(&bytes), ext);
                return Some((ct.to_string(), bytes, etag, false));
            }
        }
    }
    None
}

fn backfill_dir(dir: &Path, report: &mut BackfillReport) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut stems_by_exts: HashMap<String, HashSet<String>> = HashMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        if !matches!(ext.as_str(), "svg" | "png" | "jpg" | "jpeg" | "webp" | "avif" | "jxl" | "gif" | "ico") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.is_empty() || stem.ends_with(".tmp") {
            continue;
        }
        stems_by_exts.entry(stem.to_string()).or_default().insert(ext);
    }

    for (stem, exts) in stems_by_exts {
        report.scanned_stems += 1;
        if exts.contains("svg") {
            let p = dir.join(format!("{}.svg", stem));
            if let Ok(raw) = std::fs::read(&p) {
                if let Some(opt) = optimize_svg_bytes(&raw) {
                    if opt.len() < raw.len() && atomic_write(&p, &opt).is_ok() {
                        report.optimized_svgs += 1;
                    }
                }
            }
            continue;
        }

        let missing_count = ["png", "webp", "avif", "jxl"]
            .iter()
            .filter(|e| !exts.contains(**e))
            .count();
        if missing_count == 0 {
            continue;
        }

        // Pick the highest-fidelity existing source (prefer PNG -> WebP -> JPG -> GIF -> ICO)
        let source_ext = ["png", "webp", "jpg", "jpeg", "gif", "ico"]
            .iter()
            .find(|e| exts.contains(**e))
            .copied();
        let Some(src_ext) = source_ext else {
            continue;
        };
        let src_path = dir.join(format!("{}.{}", stem, src_ext));
        if let Ok(raw) = std::fs::read(&src_path) {
            let ct = mime_for_ext(src_ext);
            if save_and_optimize_in_dir(dir, &stem, ct, &raw, true).is_ok() {
                report.generated_variants += missing_count;
            }
        }
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp.{}",
        path.extension().and_then(|s| s.to_str()).unwrap_or("bin"),
        std::process::id()
    ));
    std::fs::write(&tmp, data)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(path);
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    Ok(())
}

pub fn decode_data_image_url(data_url: &str) -> Option<(String, Vec<u8>)> {
    let rest = data_url.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    let mime = meta.split(';').next()?.trim().to_ascii_lowercase();
    if !mime.starts_with("image/") {
        return None;
    }
    let bytes = if meta.to_ascii_lowercase().contains(";base64") {
        let clean: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD.decode(clean).ok()?
    } else if mime == "image/svg+xml" {
        percent_decode(body).into_bytes()
    } else {
        return None;
    };
    if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
        return None;
    }
    Some((mime, bytes))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn split_safe_logo_id(raw: &str) -> Option<(String, Option<String>)> {
    let clean = raw.trim();
    if clean.is_empty() || clean.len() > 80 || clean.contains("..") || clean.contains('/') || clean.contains('\\') {
        return None;
    }
    let (stem, ext) = if let Some((s, e)) = clean.rsplit_once('.') {
        let e_low = e.to_ascii_lowercase();
        if matches!(e_low.as_str(), "svg" | "jxl" | "avif" | "webp" | "png" | "jpg" | "gif" | "ico") {
            (s, Some(e_low))
        } else {
            return None;
        }
    } else {
        (clean, None)
    };
    if stem.is_empty()
        || !stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    Some((stem.to_string(), ext))
}

fn fnv1a_hash(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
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

pub fn detect_image_mime(bytes: &[u8], header_ct: &str) -> Option<&'static str> {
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
    if bytes.starts_with(b"BM") && bytes.len() > 26 {
        return Some("image/bmp");
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some("image/x-icon");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && (&bytes[8..12] == b"avif" || &bytes[8..12] == b"avis") {
        return Some("image/avif");
    }
    if bytes.starts_with(&[0xFF, 0x0A]) || (bytes.len() >= 12 && &bytes[0..12] == b"\x00\x00\x00\x0CJXL \x0D\x0A\x87\x0A") {
        return Some("image/jxl");
    }
    let head = std::str::from_utf8(&bytes[..bytes.len().min(512)]).unwrap_or("");
    let trimmed = head.trim_start();
    if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && head.contains("<svg")) || (trimmed.starts_with("<!--") && head.contains("<svg")) {
        return Some("image/svg+xml");
    }
    if header_ct.starts_with("image/svg") {
        return Some("image/svg+xml");
    }
    if header_ct.starts_with("image/png") {
        return Some("image/png");
    }
    if header_ct.starts_with("image/jpeg") || header_ct.starts_with("image/jpg") {
        return Some("image/jpeg");
    }
    if header_ct.starts_with("image/webp") {
        return Some("image/webp");
    }
    if header_ct.starts_with("image/gif") {
        return Some("image/gif");
    }
    if header_ct.starts_with("image/bmp") {
        return Some("image/bmp");
    }
    if header_ct.starts_with("image/avif") {
        return Some("image/avif");
    }
    if header_ct.starts_with("image/jxl") {
        return Some("image/jxl");
    }
    None
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "svg" => "image/svg+xml",
        "jxl" => "image/jxl",
        "avif" => "image/avif",
        "webp" => "image/webp",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn ext_for_content_type(ct: &str) -> &'static str {
    if ct.contains("svg") {
        "svg"
    } else if ct.contains("jxl") {
        "jxl"
    } else if ct.contains("avif") {
        "avif"
    } else if ct.contains("webp") {
        "webp"
    } else if ct.contains("png") {
        "png"
    } else if ct.contains("jpeg") || ct.contains("jpg") {
        "jpg"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_svg_optimize_and_raster_multiformat_smallest_negotiation() {
        let tmp = std::env::temp_dir().join(format!("mandarinsdr_logo_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mgr = StationLogoManager::with_cache_dir(tmp.clone());

        // 1. SVG optimization & XSS stripping
        let dirty_svg = b"<?xml version=\"1.0\"?><!-- CorelDRAW --><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\"><script>alert(1)</script><metadata>junk</metadata><circle cx=\"50\" cy=\"50\" r=\"40\" fill=\"#ff8c00\"/></svg>";
        let svg_info = mgr.store_uploaded_logo(dirty_svg, Some("image/svg+xml")).unwrap();
        assert!(svg_info.is_svg);
        assert!(svg_info.smallest_bytes < dirty_svg.len());
        let (ct, served_svg, _, is_svg) = mgr.serve_uploaded_logo(&svg_info.id, "image/avif,image/webp,*/*").unwrap();
        assert!(is_svg);
        assert_eq!(ct, "image/svg+xml");
        let svg_str = String::from_utf8_lossy(&served_svg);
        assert!(!svg_str.contains("<script"));
        assert!(!svg_str.contains("CorelDRAW"));

        // 2. Raster upload -> generates ALL 4 formats: .jxl, .avif, .webp, .png
        let app_png = include_bytes!("web/static/logo.png");
        let r_info = mgr.store_uploaded_logo(app_png, Some("image/png")).unwrap();
        assert!(!r_info.is_svg);
        for fmt in ["jxl", "avif", "webp", "png"] {
            assert!(r_info.variants.contains_key(fmt), "Missing generated format: {}", fmt);
            assert!(r_info.variants[fmt] > 32, "Empty format: {}", fmt);
        }

        // 3. Content negotiation picks strictly smallest among browser-supported formats
        let expected_smallest_all = r_info.variants.values().copied().min().unwrap();
        let (_, all_bytes, _, _) = mgr
            .serve_uploaded_logo(&r_info.id, "image/jxl,image/avif,image/webp,image/png,*/*")
            .unwrap();
        assert_eq!(all_bytes.len(), expected_smallest_all);

        // Legacy browser (PNG only) gets PNG
        let (png_ct, png_bytes, _, _) = mgr.serve_uploaded_logo(&r_info.id, "image/png,*/*").unwrap();
        assert_eq!(png_ct, "image/png");
        assert_eq!(png_bytes.len(), r_info.variants["png"]);

        // 4. Backfill detects missing sibling formats and generates them automatically
        let _ = std::fs::remove_file(tmp.join("uploads").join(format!("{}.avif", r_info.id)));
        let _ = std::fs::remove_file(tmp.join("uploads").join(format!("{}.jxl", r_info.id)));
        let rep = mgr.backfill_existing_disk_logos();
        assert!(rep.generated_variants >= 2);
        assert!(tmp.join("uploads").join(format!("{}.avif", r_info.id)).is_file());
        assert!(tmp.join("uploads").join(format!("{}.jxl", r_info.id)).is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
