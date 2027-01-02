//! Simple, zero-dependency User Account & Saved Channels (Bookmarks) store.
//!
//! - Accounts are registered exclusively by Administrators (no public self-signup).
//! - Default admin account on first launch: `admin` / `admin`.
//! - Passwords stored as 10,000-round salted SHA-256 hashes in `rustsdr_users.json`.
//! - Logged-in users can save, rename, and recall personal named channels (frequency,
//!   modulation, filter bandwidth, RDS/DAB station metadata).

use anyhow::{bail, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::DemodMode;

const USERS_FILE: &str = "rustsdr_users.json";
const SESSIONS_FILE: &str = "mandarinsdr_sessions.json";
/// 90 days persistent session lifetime (auto-renewed on use)
pub const SESSION_TTL_SECS: u64 = 90 * 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserRole {
    Admin,
    User,
}

/// Discord-style per-user permission override (`Allow` = ✓, `Deny` = ✕; absent key = `/` Default from role).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermOverride {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct PermDef {
    pub key: &'static str,
    pub group: &'static str, // "settings" | "features"
    pub label: &'static str,
    pub description: &'static str,
    pub default_user: bool,
    pub default_admin: bool,
}

/// Canonical catalog of every per-tab and per-feature permission in RadioServer.
pub const PERMISSION_CATALOG: &[PermDef] = &[
    // ---- Zakładki Ustawień (każda osobno) ----
    PermDef { key: "tab_my_channels", group: "settings", label: "Moje grupy i kanały", description: "Zakładka zapisanych grup, kanałów i list skanowania", default_user: true, default_admin: true },
    PermDef { key: "tab_display", group: "settings", label: "Spektrogram i Widok", description: "Zakładka kolorów wodospadu, zakresu dB i wyglądu", default_user: true, default_admin: true },
    PermDef { key: "tab_recording", group: "settings", label: "Nagrywanie (zakładka)", description: "Zakładka nagrywania pasma i harmonogramu nagrań", default_user: true, default_admin: true },
    PermDef { key: "tab_account", group: "settings", label: "Konto", description: "Zakładka zmiany loginu, hasła i sesji", default_user: true, default_admin: true },
    PermDef { key: "tab_presets", group: "settings", label: "Admin: Predefiniowane kanały", description: "Zarządzanie wspólnym katalogiem kanałów serwera", default_user: false, default_admin: true },
    PermDef { key: "tab_iptv_admin", group: "settings", label: "Admin: Kanały IPTV", description: "Edycja listy kanałów IPTV, źródeł M3U8 i skaner 30 s", default_user: false, default_admin: true },
    PermDef { key: "tab_dmr_hotspot", group: "settings", label: "Admin: DMR Virtual Hotspot", description: "Konfiguracja połączenia DMR Hotspot / BrandMeister", default_user: false, default_admin: true },
    PermDef { key: "tab_users", group: "settings", label: "Admin: Użytkownicy i permisje", description: "Tworzenie/usuwanie kont, role i edycja uprawnień", default_user: false, default_admin: true },
    PermDef { key: "tab_feedback", group: "settings", label: "Admin: Zgłoszenia i pomysły", description: "Przeglądanie i usuwanie zgłoszeń użytkowników", default_user: false, default_admin: true },
    PermDef { key: "tab_receiver", group: "settings", label: "Admin: Konfiguracja odbiornika", description: "Ustawienia USB RTL-SDR, próbkowania, wzmocnienia i PPM", default_user: false, default_admin: true },
    PermDef { key: "tab_fft", group: "settings", label: "Admin: Silnik FFT i Waterfall", description: "Rozmiar FFT, FPS wodospadu i parametry DSP", default_user: false, default_admin: true },
    PermDef { key: "tab_opmode", group: "settings", label: "Admin: Tryb pracy odbiornika", description: "Przełączanie trybu WebSDR / serwer rtl_tcp", default_user: false, default_admin: true },
    PermDef { key: "tab_resources", group: "settings", label: "Admin: Zasoby", description: "Podgląd obciążenia CPU, RAM, temperatury i sieci", default_user: false, default_admin: true },
    PermDef { key: "tab_manage", group: "settings", label: "Admin: Zarządzanie i aktualizacje", description: "Aktualizacje systemu, sterowniki i strefa resetu", default_user: false, default_admin: true },
    // ---- Funkcje aplikacji (osobno) ----
    PermDef { key: "feat_tuner", group: "features", label: "Strojenie odbiornika (częstotliwość i tryb)", description: "Zmiana częstotliwości, modulacji i szerokości filtru", default_user: true, default_admin: true },
    PermDef { key: "feat_advanced_mode", group: "features", label: "Tryb Zaawansowany (PC)", description: "Dostęp do panelu Trybu Zaawansowanego i narzędzi RF", default_user: true, default_admin: true },
    PermDef { key: "feat_iptv", group: "features", label: "IPTV i Tryb Dekodera", description: "Oglądanie kanałów IPTV oraz pełnoekranowy Tryb Dekodera", default_user: true, default_admin: true },
    PermDef { key: "feat_map", group: "features", label: "Mapa RF (APRS / FT8 / RTTY / AIS)", description: "Dostęp do widoku mapy odebranych stacji i linii RF", default_user: true, default_admin: true },
    PermDef { key: "feat_map_admin", group: "features", label: "Zarządzanie mapą (QTH / Weryfikuj / Usuń)", description: "Ustawianie QTH serwera, ręczna weryfikacja i usuwanie stacji", default_user: false, default_admin: true },
    PermDef { key: "feat_recording", group: "features", label: "Nagrywanie i Odtwarzacz (Replay)", description: "Dostęp do zakładki Nagrania i pobierania plików MP3", default_user: true, default_admin: true },
    PermDef { key: "feat_scanner", group: "features", label: "Skaner kanałów (listy skanowania)", description: "Uruchamianie pętli skanowania wybranych list kanałów", default_user: true, default_admin: true },
    PermDef { key: "feat_fm_dab_scan", group: "features", label: "Skanowanie pasm FM i DAB+", description: "Wyszukiwanie stacji FM oraz multipleksów DAB/DAB+", default_user: true, default_admin: true },
    PermDef { key: "feat_sstv_clear", group: "features", label: "Czyszczenie galerii SSTV i czujników 433", description: "Resetowanie odebranych obrazów SSTV/NOAA i listy czujników", default_user: true, default_admin: true },
    PermDef { key: "feat_feedback", group: "features", label: "Zgłaszanie błędów i propozycji", description: "Przycisk zgłaszania błędów i pomysłów na górnym pasku", default_user: true, default_admin: true },
];

pub fn is_valid_permission_key(key: &str) -> bool {
    PERMISSION_CATALOG.iter().any(|p| p.key == key)
}

pub fn resolve_permission(role: UserRole, overrides: &HashMap<String, PermOverride>, key: &str) -> bool {
    if let Some(ov) = overrides.get(key) {
        return *ov == PermOverride::Allow;
    }
    if let Some(def) = PERMISSION_CATALOG.iter().find(|p| p.key == key) {
        match role {
            UserRole::Admin => def.default_admin,
            UserRole::User => def.default_user,
        }
    } else {
        role == UserRole::Admin
    }
}

pub fn compute_effective_permissions(role: UserRole, overrides: &HashMap<String, PermOverride>) -> HashMap<String, bool> {
    PERMISSION_CATALOG
        .iter()
        .map(|p| (p.key.to_string(), resolve_permission(role, overrides, p.key)))
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedChannel {
    pub id: String,
    pub name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    pub low_cut_hz: f32,
    pub high_cut_hz: f32,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub station_tag: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserChannel {
    pub id: String,
    pub name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    #[serde(default)]
    pub logo_url: String,
    #[serde(default)]
    pub favorite: bool,
    /// Digital / DMR traffic type: "auto" | "voice" | "data"
    #[serde(default = "default_dmr_traffic_auth")]
    pub dmr_traffic: String,
    /// Tone squelch: "off" | "ctcss" | "dcs"
    #[serde(default = "default_tone_mode_auth")]
    pub tone_mode: String,
    #[serde(default = "default_ctcss_auth")]
    pub ctcss_hz: f32,
    #[serde(default = "default_dcs_auth")]
    pub dcs_code: u16,
    #[serde(default)]
    pub dcs_inverted: bool,
    #[serde(default)]
    pub dab_channel: Option<String>,
    #[serde(default)]
    pub dab_sid: Option<String>,
    #[serde(default)]
    pub preset_id: Option<String>,
    /// Saved filter bandwidth (auto-captured when saving from tuner or configured manually)
    #[serde(default)]
    pub low_cut_hz: Option<f32>,
    #[serde(default)]
    pub high_cut_hz: Option<f32>,
    /// Predefined per-channel audio, squelch & DSP processing settings
    #[serde(default)]
    pub volume: Option<f32>,
    #[serde(default)]
    pub audio_gain_db: Option<f32>,
    #[serde(default)]
    pub squelch_db: Option<f32>,
    #[serde(default)]
    pub voice_enhance: Option<bool>,
    #[serde(default)]
    pub audio_comp: Option<bool>,
    #[serde(default)]
    pub agc_enabled: Option<bool>,
    #[serde(default)]
    pub nr_enabled: Option<bool>,
    /// Optional per-channel codec settings (NXDN Scrambler key & P25 Trunking)
    #[serde(default)]
    pub nxdn_scrambler_key: Option<u16>,
    #[serde(default)]
    pub p25_trunking: Option<bool>,
    #[serde(default)]
    pub p25_tg_filter: Option<u16>,
    /// Expected output actions for this channel: any subset of ["voice", "data", "image"]
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub created_at: u64,
}

fn default_dmr_traffic_auth() -> String { "auto".to_string() }
fn default_tone_mode_auth() -> String { "off".to_string() }
fn default_ctcss_auth() -> f32 { 88.5 }
fn default_dcs_auth() -> u16 { 23 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub channels: Vec<UserChannel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanListChannel {
    pub name: String,
    pub freq_hz: u64,
    pub mode: DemodMode,
    #[serde(default)]
    pub low_cut_hz: Option<f32>,
    #[serde(default)]
    pub high_cut_hz: Option<f32>,
    #[serde(default)]
    pub squelch_db: Option<f32>,
    #[serde(default)]
    pub tone_mode: Option<String>,
    #[serde(default)]
    pub ctcss_hz: Option<f32>,
    #[serde(default)]
    pub dcs_code: Option<u16>,
    #[serde(default)]
    pub dcs_inverted: Option<bool>,
}

fn default_scan_snr_db() -> f32 { 8.0 }
fn default_scan_hold_sec() -> f32 { 2.5 }
fn default_scan_dwell_ms() -> u32 { 260 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanList {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub channels: Vec<ScanListChannel>,
    #[serde(default = "default_scan_snr_db")]
    pub snr_threshold_db: f32,
    #[serde(default = "default_scan_hold_sec")]
    pub hold_sec: f32,
    #[serde(default = "default_scan_dwell_ms")]
    pub dwell_ms: u32,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredUser {
    username: String,
    role: UserRole,
    salt: String,
    password_hash: String,
    #[serde(default)]
    bookmarks: Vec<SavedChannel>,
    #[serde(default)]
    groups: Vec<ChannelGroup>,
    #[serde(default)]
    favorite_bands: Vec<String>,
    #[serde(default)]
    scan_lists: Vec<ScanList>,
    #[serde(default)]
    permissions: HashMap<String, PermOverride>,
    #[serde(default)]
    last_seen_version: Option<String>,
    created_at: u64,
}

impl StoredUser {
    fn total_saved_channels(&self) -> usize {
        let grouped: usize = self.groups.iter().map(|g| g.channels.len()).sum();
        self.bookmarks.len() + grouped
    }

    fn to_public(&self) -> PublicUser {
        PublicUser {
            username: self.username.clone(),
            role: self.role,
            bookmarks_count: self.total_saved_channels(),
            groups_count: self.groups.len(),
            permissions: self.permissions.clone(),
            effective_permissions: compute_effective_permissions(self.role, &self.permissions),
            created_at: self.created_at,
        }
    }

    fn to_session(&self) -> SessionUser {
        SessionUser {
            username: self.username.clone(),
            role: self.role,
            bookmarks: self.bookmarks.clone(),
            groups: self.groups.clone(),
            favorite_bands: self.favorite_bands.clone(),
            scan_lists: self.scan_lists.clone(),
            permissions: self.permissions.clone(),
            effective_permissions: compute_effective_permissions(self.role, &self.permissions),
            last_seen_version: self.last_seen_version.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicUser {
    pub username: String,
    pub role: UserRole,
    pub bookmarks_count: usize,
    pub groups_count: usize,
    pub permissions: HashMap<String, PermOverride>,
    pub effective_permissions: HashMap<String, bool>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionUser {
    pub username: String,
    pub role: UserRole,
    pub bookmarks: Vec<SavedChannel>,
    pub groups: Vec<ChannelGroup>,
    pub favorite_bands: Vec<String>,
    pub scan_lists: Vec<ScanList>,
    pub permissions: HashMap<String, PermOverride>,
    pub effective_permissions: HashMap<String, bool>,
    pub last_seen_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
    username: String,
    created_at: u64,
    expires_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UsersDb {
    users: Vec<StoredUser>,
}

pub struct AuthManager {
    db: RwLock<UsersDb>,
    sessions: RwLock<HashMap<String, StoredSession>>, // token -> persistent session
}

impl AuthManager {
    pub fn load_or_init() -> Self {
        let mut db = if Path::new(USERS_FILE).is_file() {
            std::fs::read_to_string(USERS_FILE)
                .ok()
                .and_then(|s| serde_json::from_str::<UsersDb>(&s).ok())
                .unwrap_or_default()
        } else {
            UsersDb::default()
        };

        // Ensure at least one administrator exists on first start
        if !db.users.iter().any(|u| u.role == UserRole::Admin) {
            let salt = gen_random_hex(16);
            let hash = hash_password("admin", &salt);
            db.users.push(StoredUser {
                username: "admin".to_string(),
                role: UserRole::Admin,
                salt,
                password_hash: hash,
                bookmarks: vec![],
                groups: vec![],
                favorite_bands: vec![],
                scan_lists: vec![],
                permissions: HashMap::new(),
                last_seen_version: None,
                created_at: now_secs(),
            });
            let _ = save_db(&db);
        }

        let now = now_secs();
        let mut sessions: HashMap<String, StoredSession> = if Path::new(SESSIONS_FILE).is_file() {
            std::fs::read_to_string(SESSIONS_FILE)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            HashMap::new()
        };
        sessions.retain(|_, s| s.expires_at > now && db.users.iter().any(|u| u.username == s.username));

        Self {
            db: RwLock::new(db),
            sessions: RwLock::new(sessions),
        }
    }

    pub fn login(&self, username: &str, password: &str) -> Result<(String, SessionUser)> {
        let uname = username.trim().to_ascii_lowercase();
        let db = self.db.read();
        let user = db
            .users
            .iter()
            .find(|u| u.username.eq_ignore_ascii_case(&uname))
            .ok_or_else(|| anyhow::anyhow!("Nieprawidłowy login lub hasło."))?;

        let check = hash_password(password, &user.salt);
        if !constant_time_eq(check.as_bytes(), user.password_hash.as_bytes()) {
            bail!("Nieprawidłowy login lub hasło.");
        }

        let token = gen_random_hex(32);
        let now = now_secs();
        {
            let mut sess = self.sessions.write();
            sess.retain(|_, s| s.expires_at > now);
            sess.insert(
                token.clone(),
                StoredSession {
                    username: user.username.clone(),
                    created_at: now,
                    expires_at: now + SESSION_TTL_SECS,
                },
            );
            let _ = save_sessions(&sess);
        }
        Ok((token, user.to_session()))
    }

    pub fn logout(&self, token: &str) {
        let mut sess = self.sessions.write();
        if sess.remove(token).is_some() {
            let _ = save_sessions(&sess);
        }
    }

    /// Creates the initial administrator account during First-Boot Setup (OOBE),
    /// replacing any default/stale accounts and issuing a fresh 90-day session token.
    pub fn setup_initial_admin(&self, username: &str, password: &str) -> Result<(String, SessionUser)> {
        let uname = username.trim().to_ascii_lowercase();
        if uname.len() < 2
            || uname.len() > 32
            || !uname
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            bail!("Login musi mieć 2–32 znaki (litery, cyfry, _ lub -).");
        }
        if password.len() < 4 {
            bail!("Hasło musi mieć co najmniej 4 znaki.");
        }

        let salt = gen_random_hex(16);
        let password_hash = hash_password(password, &salt);
        let now = now_secs();
        {
            let mut db = self.db.write();
            db.users.clear();
            db.users.push(StoredUser {
                username: uname.clone(),
                role: UserRole::Admin,
                salt,
                password_hash,
                bookmarks: vec![],
                groups: vec![],
                favorite_bands: vec![],
                scan_lists: vec![],
                permissions: HashMap::new(),
                last_seen_version: None,
                created_at: now,
            });
            save_db(&db)?;
        }

        let token = gen_random_hex(32);
        {
            let mut sess = self.sessions.write();
            sess.clear();
            sess.insert(
                token.clone(),
                StoredSession {
                    username: uname.clone(),
                    created_at: now,
                    expires_at: now + SESSION_TTL_SECS,
                },
            );
            let _ = save_sessions(&sess);
        }

        Ok((
            token,
            SessionUser {
                username: uname,
                role: UserRole::Admin,
                bookmarks: vec![],
                groups: vec![],
                favorite_bands: vec![],
                scan_lists: vec![],
                permissions: HashMap::new(),
                effective_permissions: compute_effective_permissions(UserRole::Admin, &HashMap::new()),
                last_seen_version: None,
            },
        ))
    }

    /// Permanently erases all user accounts, bookmarks, and sessions (Admin Danger Zone Reconfigure).
    pub fn wipe_all(&self) {
        {
            let mut db = self.db.write();
            db.users.clear();
        }
        {
            let mut sess = self.sessions.write();
            sess.clear();
        }
        let _ = std::fs::remove_file(USERS_FILE);
        let _ = std::fs::remove_file(SESSIONS_FILE);
    }

    pub fn session_user(&self, token: &str) -> Option<SessionUser> {
        let now = now_secs();
        let (uname, needs_renew) = {
            let sess = self.sessions.read();
            let entry = sess.get(token)?;
            if entry.expires_at <= now {
                return None;
            }
            // Sliding renewal: refresh TTL if > 1 day elapsed since last renewal
            let renew = entry.expires_at < now + SESSION_TTL_SECS - 86_400;
            (entry.username.clone(), renew)
        };
        if needs_renew {
            let mut sess = self.sessions.write();
            if let Some(entry) = sess.get_mut(token) {
                entry.expires_at = now + SESSION_TTL_SECS;
                let _ = save_sessions(&sess);
            }
        }
        let db = self.db.read();
        db.users.iter().find(|u| u.username == uname).map(|u| u.to_session())
    }

    pub fn require_admin(&self, token: &str) -> Result<String> {
        let u = self
            .session_user(token)
            .ok_or_else(|| anyhow::anyhow!("Wymagane logowanie."))?;
        if u.role != UserRole::Admin {
            bail!("Brak uprawnień administratora.");
        }
        Ok(u.username)
    }

    /// Checks a granular permission (respecting Allow/Deny overrides or inheriting from UserRole).
    pub fn require_permission(&self, token: &str, perm_key: &str) -> Result<String> {
        let u = self
            .session_user(token)
            .ok_or_else(|| anyhow::anyhow!("Wymagane logowanie."))?;
        if !resolve_permission(u.role, &u.permissions, perm_key) {
            bail!("Brak wymaganych uprawnień ({}).", perm_key);
        }
        Ok(u.username)
    }

    pub fn list_users(&self) -> Vec<PublicUser> {
        self.db.read().users.iter().map(|u| u.to_public()).collect()
    }

    pub fn create_user(&self, username: &str, password: &str, role: UserRole) -> Result<PublicUser> {
        let uname = username.trim().to_ascii_lowercase();
        if uname.len() < 2 || uname.len() > 32 || !uname.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            bail!("Login musi mieć 2–32 znaki (litery, cyfry, _ lub -).");
        }
        if password.len() < 4 {
            bail!("Hasło musi mieć co najmniej 4 znaki.");
        }

        let mut db = self.db.write();
        if db.users.iter().any(|u| u.username.eq_ignore_ascii_case(&uname)) {
            bail!("Użytkownik '{}' już istnieje.", uname);
        }

        let salt = gen_random_hex(16);
        let password_hash = hash_password(password, &salt);
        let created_at = now_secs();
        let new_user = StoredUser {
            username: uname.clone(),
            role,
            salt,
            password_hash,
            bookmarks: vec![],
            groups: vec![],
            favorite_bands: vec![],
            scan_lists: vec![],
            permissions: HashMap::new(),
            last_seen_version: None,
            created_at,
        };
        let pub_u = new_user.to_public();
        db.users.push(new_user);
        save_db(&db)?;
        Ok(pub_u)
    }

    /// Persist the latest RadioServer version whose "What's New" modal this user has dismissed.
    pub fn set_last_seen_version(&self, username: &str, version: &str) -> Result<String> {
        let ver = version.trim().trim_start_matches('v').trim_start_matches('V').to_string();
        if ver.is_empty() || ver.len() > 48 {
            bail!("Nieprawidłowy numer wersji.");
        }
        let mut db = self.db.write();
        let u = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Użytkownik nie istnieje."))?;
        u.last_seen_version = Some(ver.clone());
        save_db(&db)?;
        Ok(ver)
    }

    pub fn delete_user(&self, target_username: &str) -> Result<()> {
        let mut db = self.db.write();
        let target_idx = db
            .users
            .iter()
            .position(|u| u.username.eq_ignore_ascii_case(target_username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;

        if db.users[target_idx].role == UserRole::Admin {
            let admin_cnt = db.users.iter().filter(|u| u.role == UserRole::Admin).count();
            if admin_cnt <= 1 {
                bail!("Nie można usunąć jedynego konta administratora.");
            }
        }
        let removed_name = db.users.remove(target_idx).username;
        save_db(&db)?;

        let mut sess = self.sessions.write();
        sess.retain(|_, s| s.username != removed_name);
        let _ = save_sessions(&sess);
        Ok(())
    }

    /// Promote an existing user to Admin or demote an Admin back to User.
    /// Multiple administrators are supported; blocks demoting the last remaining Admin.
    pub fn set_user_role(&self, target_username: &str, new_role: UserRole) -> Result<PublicUser> {
        let mut db = self.db.write();
        let target_idx = db
            .users
            .iter()
            .position(|u| u.username.eq_ignore_ascii_case(target_username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;

        if db.users[target_idx].role == UserRole::Admin && new_role != UserRole::Admin {
            let admin_cnt = db.users.iter().filter(|u| u.role == UserRole::Admin).count();
            if admin_cnt <= 1 {
                bail!("Nie można odebrać uprawnień jedynemu administratorowi.");
            }
        }

        db.users[target_idx].role = new_role;
        let pub_user = db.users[target_idx].to_public();
        save_db(&db)?;
        Ok(pub_user)
    }

    /// Replace or update per-user Discord-style permission overrides (`Some(Allow)` / `Some(Deny)` / `None` = Default).
    /// Prevents removing `tab_users` from the last account that can manage users/permissions.
    pub fn set_user_permissions(
        &self,
        target_username: &str,
        updates: HashMap<String, Option<PermOverride>>,
    ) -> Result<PublicUser> {
        let mut db = self.db.write();
        let target_idx = db
            .users
            .iter()
            .position(|u| u.username.eq_ignore_ascii_case(target_username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;

        let mut next_perms = db.users[target_idx].permissions.clone();
        for (k, val) in updates {
            if !is_valid_permission_key(&k) {
                continue;
            }
            match val {
                Some(ov) => {
                    next_perms.insert(k, ov);
                }
                None => {
                    next_perms.remove(&k);
                }
            }
        }

        // Guard against locking everyone out of user management
        let would_have_users_tab = resolve_permission(db.users[target_idx].role, &next_perms, "tab_users");
        if !would_have_users_tab {
            let others_with_users = db
                .users
                .iter()
                .enumerate()
                .filter(|(i, u)| *i != target_idx && resolve_permission(u.role, &u.permissions, "tab_users"))
                .count();
            if others_with_users == 0 {
                bail!("Nie można zablokować dostępu do zakładki Użytkownicy jedynemu kontu z tym uprawnieniem.");
            }
        }

        db.users[target_idx].permissions = next_perms;
        let pub_user = db.users[target_idx].to_public();
        save_db(&db)?;
        Ok(pub_user)
    }

    pub fn change_username(&self, old_username: &str, new_username: &str) -> Result<String> {
        let new_u = new_username.trim().to_ascii_lowercase();
        if new_u.len() < 2
            || new_u.len() > 32
            || !new_u
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            bail!("Login musi mieć 2–32 znaki (litery, cyfry, _ lub -).");
        }
        let mut db = self.db.write();
        if db
            .users
            .iter()
            .any(|u| u.username.eq_ignore_ascii_case(&new_u) && !u.username.eq_ignore_ascii_case(old_username))
        {
            bail!("Login '{}' jest już zajęty.", new_u);
        }
        let user = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(old_username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono konta."))?;
        let prev = user.username.clone();
        user.username = new_u.clone();
        save_db(&db)?;

        let mut sess = self.sessions.write();
        for s in sess.values_mut() {
            if s.username.eq_ignore_ascii_case(&prev) {
                s.username = new_u.clone();
            }
        }
        let _ = save_sessions(&sess);
        Ok(new_u)
    }

    pub fn list_groups(&self, username: &str) -> Vec<ChannelGroup> {
        self.db
            .read()
            .users
            .iter()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .map(|u| u.groups.clone())
            .unwrap_or_default()
    }

    pub fn create_group(&self, username: &str, name: &str) -> Result<ChannelGroup> {
        let clean = name.trim().to_string();
        if clean.is_empty() || clean.len() > 48 {
            bail!("Nazwa grupy musi mieć 1–48 znaków.");
        }
        let mut db = self.db.write();
        let user = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono konta."))?;
        if user.groups.iter().any(|g| g.name.eq_ignore_ascii_case(&clean)) {
            bail!("Grupa '{}' już istnieje.", clean);
        }
        let grp = ChannelGroup {
            id: format!("grp_{}", now_millis_auth()),
            name: clean,
            channels: vec![],
        };
        user.groups.push(grp.clone());
        save_db(&db)?;
        Ok(grp)
    }

    pub fn delete_group(&self, username: &str, group_id: &str) -> Result<()> {
        let mut db = self.db.write();
        let user = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono konta."))?;
        let before = user.groups.len();
        user.groups.retain(|g| g.id != group_id);
        if user.groups.len() == before {
            bail!("Nie znaleziono grupy.");
        }
        save_db(&db)?;
        Ok(())
    }

    pub fn add_channel_to_group(
        &self,
        username: &str,
        group_id: &str,
        mut ch: UserChannel,
    ) -> Result<UserChannel> {
        ch.name = ch.name.trim().to_string();
        if ch.name.is_empty() {
            bail!("Podaj nazwę kanału.");
        }
        if ch.freq_hz < crate::config::MIN_FREQ_HZ || ch.freq_hz > crate::config::MAX_FREQ_HZ {
            bail!("Częstotliwość poza zakresem odbiornika (50 Hz – 6 GHz).");
        }
        if ch.id.trim().is_empty() {
            ch.id = format!("ch_{}", now_millis_auth());
        }
        if ch.created_at == 0 {
            ch.created_at = now_secs();
        }
        let mut db = self.db.write();
        let user = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono konta."))?;
        let grp = user
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono wybranej grupy."))?;
        grp.channels.push(ch.clone());
        save_db(&db)?;
        Ok(ch)
    }

    pub fn delete_channel_from_group(
        &self,
        username: &str,
        group_id: &str,
        channel_id: &str,
    ) -> Result<()> {
        let mut db = self.db.write();
        let user = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono konta."))?;
        let grp = user
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono grupy."))?;
        let before = grp.channels.len();
        grp.channels.retain(|c| c.id != channel_id);
        if grp.channels.len() == before {
            bail!("Nie znaleziono kanału.");
        }
        save_db(&db)?;
        Ok(())
    }

    pub fn toggle_channel_favorite(&self, username: &str, channel_id: &str) -> Result<bool> {
        let mut db = self.db.write();
        let user = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono konta."))?;
        for g in &mut user.groups {
            if let Some(ch) = g.channels.iter_mut().find(|c| c.id == channel_id) {
                ch.favorite = !ch.favorite;
                let fav = ch.favorite;
                save_db(&db)?;
                return Ok(fav);
            }
        }
        bail!("Nie znaleziono kanału.");
    }

    pub fn reorder_group_channels(
        &self,
        username: &str,
        group_id: &str,
        ordered_ids: &[String],
    ) -> Result<()> {
        let mut db = self.db.write();
        let user = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono konta."))?;
        let grp = user
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono grupy."))?;

        let mut reordered = Vec::with_capacity(grp.channels.len());
        let mut remaining = std::mem::take(&mut grp.channels);
        for id in ordered_ids {
            if let Some(pos) = remaining.iter().position(|c| &c.id == id) {
                reordered.push(remaining.remove(pos));
            }
        }
        reordered.extend(remaining);
        grp.channels = reordered;
        save_db(&db)?;
        Ok(())
    }

    pub fn change_password(&self, username: &str, new_password: &str) -> Result<()> {
        if new_password.len() < 4 {
            bail!("Nowe hasło musi mieć co najmniej 4 znaki.");
        }
        let mut db = self.db.write();
        let u = db
            .users
            .iter_mut()
            .find(|u| u.username.eq_ignore_ascii_case(username))
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;
        let salt = gen_random_hex(16);
        u.salt = salt.clone();
        u.password_hash = hash_password(new_password, &salt);
        save_db(&db)?;
        Ok(())
    }

    pub fn add_bookmark(
        &self,
        username: &str,
        name: String,
        freq_hz: u64,
        mode: DemodMode,
        low_cut_hz: f32,
        high_cut_hz: f32,
        notes: String,
        station_tag: Option<String>,
    ) -> Result<SavedChannel> {
        let clean_name = name.trim().to_string();
        if clean_name.is_empty() {
            bail!("Podaj nazwę kanału.");
        }
        let mut db = self.db.write();
        let u = db
            .users
            .iter_mut()
            .find(|u| u.username == username)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;
        let item = SavedChannel {
            id: gen_random_hex(8),
            name: clean_name,
            freq_hz,
            mode,
            low_cut_hz,
            high_cut_hz,
            notes,
            station_tag,
            created_at: now_secs(),
        };
        u.bookmarks.push(item.clone());
        save_db(&db)?;
        Ok(item)
    }

    pub fn delete_bookmark(&self, username: &str, bookmark_id: &str) -> Result<()> {
        let mut db = self.db.write();
        let u = db
            .users
            .iter_mut()
            .find(|u| u.username == username)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;
        let before = u.bookmarks.len();
        u.bookmarks.retain(|b| b.id != bookmark_id);
        if u.bookmarks.len() == before {
            bail!("Nie znaleziono zapisanego kanału.");
        }
        save_db(&db)?;
        Ok(())
    }

    pub fn list_favorite_bands(&self, username: &str) -> Vec<String> {
        let db = self.db.read();
        db.users
            .iter()
            .find(|u| u.username == username)
            .map(|u| u.favorite_bands.clone())
            .unwrap_or_default()
    }

    pub fn toggle_favorite_band(&self, username: &str, band_id: &str) -> Result<Vec<String>> {
        let clean = band_id.trim();
        if clean.is_empty() || clean.len() > 64 {
            bail!("Nieprawidłowy identyfikator pasma.");
        }
        let mut db = self.db.write();
        let u = db
            .users
            .iter_mut()
            .find(|u| u.username == username)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;
        if let Some(pos) = u.favorite_bands.iter().position(|id| id == clean) {
            u.favorite_bands.remove(pos);
        } else {
            u.favorite_bands.push(clean.to_string());
        }
        let out = u.favorite_bands.clone();
        save_db(&db)?;
        Ok(out)
    }

    pub fn list_scan_lists(&self, username: &str) -> Vec<ScanList> {
        let db = self.db.read();
        db.users
            .iter()
            .find(|u| u.username == username)
            .map(|u| u.scan_lists.clone())
            .unwrap_or_default()
    }

    pub fn upsert_scan_list(&self, username: &str, mut list: ScanList) -> Result<ScanList> {
        let clean_name = list.name.trim().to_string();
        if clean_name.is_empty() || clean_name.len() > 64 {
            bail!("Nazwa listy skanowania musi mieć 1–64 znaki.");
        }
        if list.channels.is_empty() {
            bail!("Lista skanowania musi zawierać co najmniej 1 kanał.");
        }
        list.name = clean_name;
        list.snr_threshold_db = list.snr_threshold_db.clamp(3.0, 30.0);
        list.hold_sec = list.hold_sec.clamp(0.5, 30.0);
        list.dwell_ms = list.dwell_ms.clamp(120, 2000);
        if list.channels.len() > 128 {
            list.channels.truncate(128);
        }
        for ch in &mut list.channels {
            ch.freq_hz = ch
                .freq_hz
                .clamp(crate::config::MIN_FREQ_HZ, crate::config::MAX_FREQ_HZ);
            if ch.name.trim().is_empty() {
                ch.name = format!("{:.4} MHz", ch.freq_hz as f64 / 1e6);
            }
        }
        if list.id.trim().is_empty() {
            list.id = format!("scan-{}", gen_random_hex(6));
            list.created_at = now_secs();
        } else if list.created_at == 0 {
            list.created_at = now_secs();
        }

        let mut db = self.db.write();
        let u = db
            .users
            .iter_mut()
            .find(|u| u.username == username)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;
        if let Some(existing) = u.scan_lists.iter_mut().find(|s| s.id == list.id) {
            *existing = list.clone();
        } else {
            u.scan_lists.push(list.clone());
        }
        save_db(&db)?;
        Ok(list)
    }

    pub fn delete_scan_list(&self, username: &str, list_id: &str) -> Result<()> {
        let mut db = self.db.write();
        let u = db
            .users
            .iter_mut()
            .find(|u| u.username == username)
            .ok_or_else(|| anyhow::anyhow!("Nie znaleziono użytkownika."))?;
        let before = u.scan_lists.len();
        u.scan_lists.retain(|s| s.id != list_id);
        if u.scan_lists.len() == before {
            bail!("Nie znaleziono listy skanowania.");
        }
        save_db(&db)?;
        Ok(())
    }

    /// Backfill: converts any legacy inline `data:image/...` logos in user channel groups
    /// into deduplicated, optimized `/api/logos/<id>` URLs and persists `mandarinsdr_users.json`.
    pub fn migrate_inline_logos(&self, logos: &crate::logos::StationLogoManager) -> usize {
        let mut db = self.db.write();
        let mut migrated = 0usize;
        for u in db.users.iter_mut() {
            for g in u.groups.iter_mut() {
                for ch in g.channels.iter_mut() {
                    if let Some(new_url) = logos.ingest_data_url(&ch.logo_url) {
                        ch.logo_url = new_url;
                        migrated += 1;
                    }
                }
            }
        }
        if migrated > 0 {
            let _ = save_db(&db);
        }
        migrated
    }
}

fn save_db(db: &UsersDb) -> Result<()> {
    #[cfg(not(test))]
    {
        let json = serde_json::to_string_pretty(db)?;
        std::fs::write(USERS_FILE, json)?;
    }
    #[cfg(test)]
    {
        let _ = db;
    }
    Ok(())
}

fn save_sessions(sessions: &HashMap<String, StoredSession>) -> Result<()> {
    #[cfg(not(test))]
    {
        let json = serde_json::to_string_pretty(sessions)?;
        std::fs::write(SESSIONS_FILE, json)?;
    }
    #[cfg(test)]
    {
        let _ = sessions;
    }
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn gen_random_hex(bytes_len: usize) -> String {
    let mut out = String::with_capacity(bytes_len * 2);
    let mut seed = now_secs()
        ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (&out as *const String as u64);
    for i in 0..bytes_len {
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(t ^ (i as u64).wrapping_mul(0x517cc1b727220a95));
        let h = sha256(&seed.to_le_bytes());
        out.push_str(&format!("{:02x}", h[i % 32]));
    }
    out
}

fn hash_password(password: &str, salt: &str) -> String {
    let mut buf = format!("rustsdr:{}:{}", salt, password).into_bytes();
    let mut digest = sha256(&buf);
    for _ in 0..10_000 {
        buf.clear();
        buf.extend_from_slice(&digest);
        buf.extend_from_slice(salt.as_bytes());
        digest = sha256(&buf);
    }
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{:02x}", b));
    }
    hex
}

/// Pure-Rust RFC-6234 SHA-256 (zero external crate dependencies)
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}


fn now_millis_auth() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_promote_multiple_admins_and_protect_last_admin() {
        let auth = AuthManager {
            db: RwLock::new(UsersDb::default()),
            sessions: RwLock::new(HashMap::new()),
        };
        let _ = auth.create_user("boss1", "pass1234", UserRole::Admin).unwrap();
        let _ = auth.create_user("alice", "pass1234", UserRole::User).unwrap();

        // Cannot demote sole admin
        assert!(auth.set_user_role("boss1", UserRole::User).is_err());

        // Promote existing user 'alice' -> now 2 admins exist!
        let promoted = auth.set_user_role("alice", UserRole::Admin).unwrap();
        assert_eq!(promoted.role, UserRole::Admin);

        // Now boss1 CAN be demoted because alice is still Admin
        let demoted = auth.set_user_role("boss1", UserRole::User).unwrap();
        assert_eq!(demoted.role, UserRole::User);

        // Now alice is the sole admin -> cannot be demoted
        assert!(auth.set_user_role("alice", UserRole::User).is_err());

        // Test channel count includes grouped channels + Discord-style 3-state permissions!
        let grp = auth.create_group("boss1", "Moje").unwrap();
        let ch = UserChannel {
            id: String::new(),
            name: "RMF FM".into(),
            freq_hz: 96_000_000,
            mode: DemodMode::Wfm,
            logo_url: String::new(),
            favorite: false,
            dmr_traffic: "auto".into(),
            tone_mode: "off".into(),
            ctcss_hz: 88.5,
            dcs_code: 23,
            dcs_inverted: false,
            dab_channel: None,
            dab_sid: None,
            preset_id: None,
            low_cut_hz: None,
            high_cut_hz: None,
            volume: None,
            audio_gain_db: None,
            squelch_db: None,
            voice_enhance: None,
            audio_comp: None,
            agc_enabled: None,
            nr_enabled: None,
            nxdn_scrambler_key: None,
            p25_trunking: None,
            p25_tg_filter: None,
            outputs: vec![],
            notes: String::new(),
            created_at: 0,
        };
        let _ = auth.add_channel_to_group("boss1", &grp.id, ch).unwrap();
        let list = auth.list_users();
        let boss1_pub = list.iter().find(|u| u.username == "boss1").unwrap();
        assert_eq!(boss1_pub.bookmarks_count, 1, "Grouped channels must be counted!");

        // Grant normal user 'boss1' explicit access to tab_feedback and deny feat_iptv
        let mut patch = HashMap::new();
        patch.insert("tab_feedback".to_string(), Some(PermOverride::Allow));
        patch.insert("feat_iptv".to_string(), Some(PermOverride::Deny));
        let updated = auth.set_user_permissions("boss1", patch).unwrap();
        assert_eq!(updated.effective_permissions.get("tab_feedback"), Some(&true));
        assert_eq!(updated.effective_permissions.get("feat_iptv"), Some(&false));
        // Unspecified keys inherit from UserRole::User
        assert_eq!(updated.effective_permissions.get("tab_receiver"), Some(&false));
        assert_eq!(updated.effective_permissions.get("feat_map"), Some(&true));

        // Cannot lock out sole account (alice) from tab_users
        let mut lock_self = HashMap::new();
        lock_self.insert("tab_users".to_string(), Some(PermOverride::Deny));
        assert!(auth.set_user_permissions("alice", lock_self).is_err());

        // Reset tab_feedback back to Default (None) -> reverts to User default (false)
        let mut reset_fb = HashMap::new();
        reset_fb.insert("tab_feedback".to_string(), None);
        let reverted = auth.set_user_permissions("boss1", reset_fb).unwrap();
        assert_eq!(reverted.effective_permissions.get("tab_feedback"), Some(&false));
    }
}
