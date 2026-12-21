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
    created_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicUser {
    pub username: String,
    pub role: UserRole,
    pub bookmarks_count: usize,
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
        Ok((
            token,
            SessionUser {
                username: user.username.clone(),
                role: user.role,
                bookmarks: user.bookmarks.clone(),
                groups: user.groups.clone(),
                favorite_bands: user.favorite_bands.clone(),
                scan_lists: user.scan_lists.clone(),
            },
        ))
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
        db.users.iter().find(|u| u.username == uname).map(|u| SessionUser {
            username: u.username.clone(),
            role: u.role,
            bookmarks: u.bookmarks.clone(),
            groups: u.groups.clone(),
            favorite_bands: u.favorite_bands.clone(),
            scan_lists: u.scan_lists.clone(),
        })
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

    pub fn list_users(&self) -> Vec<PublicUser> {
        self.db
            .read()
            .users
            .iter()
            .map(|u| PublicUser {
                username: u.username.clone(),
                role: u.role,
                bookmarks_count: u.bookmarks.len(),
                created_at: u.created_at,
            })
            .collect()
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
        db.users.push(StoredUser {
            username: uname.clone(),
            role,
            salt,
            password_hash,
            bookmarks: vec![],
            groups: vec![],
            favorite_bands: vec![],
            scan_lists: vec![],
            created_at,
        });
        save_db(&db)?;
        Ok(PublicUser {
            username: uname,
            role,
            bookmarks_count: 0,
            created_at,
        })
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
}

fn save_db(db: &UsersDb) -> Result<()> {
    let json = serde_json::to_string_pretty(db)?;
    std::fs::write(USERS_FILE, json)?;
    Ok(())
}

fn save_sessions(sessions: &HashMap<String, StoredSession>) -> Result<()> {
    let json = serde_json::to_string_pretty(sessions)?;
    std::fs::write(SESSIONS_FILE, json)?;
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
