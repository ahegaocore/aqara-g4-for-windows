//! Persisted settings (JSON in %APPDATA%). Defaults per Council:
//! quality Auto, volume 50%, mute ON at every launch (not persisted),
//! last choices remembered.

use serde::{Deserialize, Serialize};

/// Saved window position/size/state, restored on the next launch
/// (including autostart — Council addition M-054). Position is the
/// outer window corner, size is the inner (content) size, both in
/// egui points as reported by the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, width: 0.0, height: 0.0, maximized: false }
    }
}

impl WindowGeometry {
    /// Reject corrupt/hand-edited values and clamp to sane bounds;
    /// negative positions stay valid (multi-monitor layouts).
    pub fn sanitized(self, min_w: f32, max_w: f32, min_h: f32, max_h: f32) -> Option<Self> {
        if ![self.x, self.y, self.width, self.height].iter().all(|v| v.is_finite())
            || self.width <= 0.0
            || self.height <= 0.0
        {
            return None;
        }
        Some(Self {
            x: self.x.clamp(-16000.0, 16000.0),
            y: self.y.clamp(-16000.0, 16000.0),
            width: self.width.clamp(min_w, max_w),
            height: self.height.clamp(min_h, max_h),
            maximized: self.maximized,
        })
    }

    pub fn approx_eq(self, other: Self) -> bool {
        (self.x - other.x).abs() <= 1.0
            && (self.y - other.y).abs() <= 1.0
            && (self.width - other.width).abs() <= 1.0
            && (self.height - other.height).abs() <= 1.0
            && self.maximized == other.maximized
    }
}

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
    pub motion_recording: bool,
    pub main_window: Option<WindowGeometry>,
    pub pip_window: Option<WindowGeometry>,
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
            motion_recording: true,
            main_window: None,
            pip_window: None,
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

#[cfg(test)]
mod tests {
    use super::{Settings, WindowGeometry};

    #[test]
    fn old_settings_without_geometry_still_load() {
        let s: Settings = serde_json::from_str(r#"{"region":"EU","volume":0.5}"#).unwrap();
        assert!(s.main_window.is_none());
        assert!(s.pip_window.is_none());
    }

    #[test]
    fn geometry_roundtrip_and_sanitize() {
        let g = WindowGeometry { x: -1200.0, y: 80.0, width: 1100.0, height: 656.0, maximized: true };
        let json = serde_json::to_string(&g).unwrap();
        let back: WindowGeometry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, g);
        // Negative multi-monitor position is kept, size is clamped.
        let clamped = WindowGeometry { width: 99999.0, height: 1.0, ..g }
            .sanitized(560.0, 7680.0, 320.0, 4320.0)
            .unwrap();
        assert_eq!(clamped.x, -1200.0);
        assert_eq!(clamped.width, 7680.0);
        assert_eq!(clamped.height, 320.0);
        assert!(WindowGeometry::default().sanitized(560.0, 7680.0, 320.0, 4320.0).is_none());
        assert!(WindowGeometry { x: f32::NAN, ..g }
            .sanitized(560.0, 7680.0, 320.0, 4320.0)
            .is_none());
    }
}
