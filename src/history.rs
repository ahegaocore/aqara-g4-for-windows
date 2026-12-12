//! Event history for the info panel (M-046).
//!
//! The unofficial legacy cloud API has no event-history or cloud-
//! recordings endpoint (checked M-011/M-031; resource history exists
//! only in the official Open API with developer credentials). So the
//! history is built from the cloud event polling the app already
//! does: every meaningful change the poller sees is appended here
//! with a timestamp and persisted in %APPDATA%, capped at 200
//! entries. It therefore covers the time the app runs — stated
//! honestly in the panel. Local recordings/snapshots are listed
//! from the user's Videos/Pictures folders.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MAX_ENTRIES: usize = 200;

#[derive(Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub ts_unix: i64,
    pub device: String,
    pub text: String,
}

fn path() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base)
        .join("AqaraG4ForWindows")
        .join("history.json")
}

pub fn load() -> Vec<HistoryEntry> {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn append(device: &str, text: &str) -> Vec<HistoryEntry> {
    let mut entries = load();
    let ts_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // The 10 s poller can report the same change twice around a
    // reconnect; collapse identical entries within 30 s.
    if let Some(last) = entries.last() {
        if last.device == device && last.text == text && ts_unix - last.ts_unix < 30 {
            return entries;
        }
    }
    entries.push(HistoryEntry {
        ts_unix,
        device: device.to_string(),
        text: text.to_string(),
    });
    if entries.len() > MAX_ENTRIES {
        entries.drain(..entries.len() - MAX_ENTRIES);
    }
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(s) = serde_json::to_string_pretty(&entries) {
        let _ = std::fs::write(p, s);
    }
    entries
}

/// Newest first, "12.12 19:38 — Видеозвонок G4: Кто-то у двери".
pub fn format_entries(entries: &[HistoryEntry]) -> Vec<String> {
    entries
        .iter()
        .rev()
        .map(|e| {
            format!(
                "{} — {}: {}",
                crate::platform::format_local_timestamp(e.ts_unix),
                e.device,
                e.text
            )
        })
        .collect()
}

/// Local recordings newest first: "AqaraG4_2026-12-12_19-40-01.mp4 (12,3 МБ)".
pub fn list_recordings() -> Vec<String> {
    let dir = crate::platform::recordings_dir();
    let mut items: Vec<(String, u64)> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let lower = name.to_lowercase();
                    if lower.ends_with(".mp4") || lower.ends_with(".png") {
                        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                        Some((name, size))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items
        .into_iter()
        .take(30)
        .map(|(name, size)| format!("{name} ({:.1} МБ)", size as f64 / 1_000_000.0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_newest_first() {
        let entries = vec![
            HistoryEntry { ts_unix: 1_700_000_000, device: "G4".into(), text: "движение".into() },
            HistoryEntry { ts_unix: 1_700_000_600, device: "G4".into(), text: "звонок".into() },
        ];
        let lines = format_entries(&entries);
        assert!(lines[0].contains("звонок"));
        assert!(lines[1].contains("движение"));
    }
}
