//! IOCTL type constants. Port of aqara_p2p/commands.py + app.py values.

pub const AUTH_REQ: u32 = 4096;
pub const AUTH_RESP: u32 = 4097;
pub const SESSION_START_REQ: u32 = 4098; // DRW channel 0, empty body
pub const SESSION_START_RESP: u32 = 4099;
pub const SESSION_STOP_REQ: u32 = 4100;
pub const SET_QUALITY_REQ: u32 = 4110; // {"channel": N} on DRW channel 0
pub const SET_QUALITY_RESP: u32 = 4111;
pub const KEYFRAME_REQ: u32 = 4120;
pub const STREAM_START_REQ: u32 = 4124; // DRW channel 3, empty body
pub const STREAM_START_RESP: u32 = 4125;

/// SET_QUALITY channels validated/planned for G4: 0=1080p (live), 1=720p, 2=360p.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quality {
    P1080,
    P720,
    Auto,
}

impl Quality {
    pub fn from_settings(s: &str) -> Self {
        match s {
            "1080" => Quality::P1080,
            "720" => Quality::P720,
            _ => Quality::Auto,
        }
    }
    pub fn channel(self) -> u32 {
        match self {
            Quality::P1080 | Quality::Auto => 0,
            Quality::P720 => 1,
        }
    }
}
