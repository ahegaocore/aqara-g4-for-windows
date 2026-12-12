//! Persisted settings (JSON in %APPDATA%). Defaults per Council:
//! quality Auto, volume 50%, mute ON at every launch (not persisted),
//! last choices remembered.

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub region: String,
    pub email: String,
    pub remember: bool,
    pub autologin: bool,
    pub quality: String, // "auto" | "1080" | "720"
    pub volume: f32,     // 0.0..=1.0, default 0.5
    pub last_camera_did: String,
    pub hub_ip: String, // manual fallback; empty = auto (cloud/mDNS)
    pub autostart_enabled: bool,
    pub autostart_mode: String,
    pub info_open: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            region: "EU".into(),
            email: String::new(),
            remember: false,
            autologin: false,
            quality: "auto".into(),
            volume: 0.5,
            last_camera_did: String::new(),
            hub_ip: String::new(),
            autostart_enabled: false,
            autostart_mode: "window".into(),
            info_open: false,
        }
    }
}

impl Settings {
    fn path() -> std::path::PathBuf {
        let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
        std::path::PathBuf::from(base).join("AqaraG4ForWindows").join("settings.json")
    }
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, s);
        }
    }
}
