//! Persistent User Feedback Store (Bug Reports & Feature Suggestions) (`radioserver_feedback.json`).
//!
//! - Any authenticated user can submit a bug report (`bug`) or change suggestion (`suggestion`).
//! - Stores who sent it (`username`), when (`created_at` Unix timestamp), type, optional title,
//!   message body, device hint, and server version.
//! - Administrators can view all submissions and delete them.

use anyhow::{bail, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const FEEDBACK_FILE: &str = "radioserver_feedback.json";
static ID_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    Bug,
    Suggestion,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackItem {
    pub id: String,
    pub kind: FeedbackKind,
    #[serde(default)]
    pub title: String,
    pub message: String,
    pub username: String,
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub app_version: String,
    pub created_at: u64,
}

pub struct FeedbackStore {
    items: RwLock<Vec<FeedbackItem>>,
}

impl FeedbackStore {
    pub fn load_or_new() -> Self {
        let items: Vec<FeedbackItem> = if Path::new(FEEDBACK_FILE).is_file() {
            std::fs::read_to_string(FEEDBACK_FILE)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            items: RwLock::new(items),
        }
    }

    pub fn list(&self) -> Vec<FeedbackItem> {
        let mut items = self.items.read().clone();
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        items
    }

    pub fn submit(
        &self,
        username: &str,
        kind: FeedbackKind,
        title: String,
        message: String,
        device: String,
    ) -> Result<FeedbackItem> {
        let clean_title = title.trim().chars().take(120).collect::<String>();
        let clean_msg = message.trim().to_string();
        let msg_chars = clean_msg.chars().count();
        if msg_chars < 3 {
            bail!("Opis musi mieć co najmniej 3 znaki.");
        }
        if msg_chars > 2000 {
            bail!("Opis może mieć maksymalnie 2000 znaków.");
        }
        let clean_device = device.trim().chars().take(64).collect::<String>();

        let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let item = FeedbackItem {
            id: format!("fb_{}_{}", now_millis(), seq),
            kind,
            title: clean_title,
            message: clean_msg,
            username: username.to_string(),
            device: clean_device,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            created_at: now_secs(),
        };

        let mut list = self.items.write();
        list.push(item.clone());
        save_feedback(&list)?;
        Ok(item)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut list = self.items.write();
        let before = list.len();
        list.retain(|x| x.id != id);
        if list.len() == before {
            bail!("Nie znaleziono zgłoszenia.");
        }
        save_feedback(&list)?;
        Ok(())
    }

    pub fn clear_all(&self) {
        self.items.write().clear();
        let _ = std::fs::remove_file(FEEDBACK_FILE);
    }
}

fn save_feedback(list: &[FeedbackItem]) -> Result<()> {
    let json = serde_json::to_string_pretty(list)?;
    std::fs::write(FEEDBACK_FILE, json)?;
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
