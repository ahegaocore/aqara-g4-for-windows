//! lumi IOCTL codec. Port of aqara_p2p/ioctl.py.

use serde_json::Value;

pub const TAG: &[u8; 4] = b"lumi";

#[derive(Debug, thiserror::Error)]
pub enum IoctlError {
    #[error("not a lumi IOCTL")]
    NotIoctl,
    #[error("truncated IOCTL body: declared {0}, got {1}")]
    Truncated(usize, usize),
    #[error("invalid IOCTL body: {0}")]
    InvalidBody(#[from] serde_json::Error),
}

/// body: None = zero-length body (official start/stop form), Some = JSON.
pub fn build(iotype: u32, body: Option<&Value>, id: u32) -> Vec<u8> {
    let body_json = match body {
        None => Vec::new(),
        Some(v) => serde_json::to_vec(v).unwrap_or_default(),
    };
    let mut out = Vec::with_capacity(16 + body_json.len());
    out.extend_from_slice(TAG);
    out.extend_from_slice(&iotype.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&(body_json.len() as u32).to_le_bytes());
    out.extend_from_slice(&body_json);
    out
}

pub fn parse(buf: &[u8]) -> Result<(u32, u32, Value), IoctlError> {
    if buf.len() < 16 || &buf[..4] != TAG {
        return Err(IoctlError::NotIoctl);
    }
    let iotype = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    let id = u32::from_le_bytes(buf[8..12].try_into().unwrap());
    let blen = u32::from_le_bytes(buf[12..16].try_into().unwrap()) as usize;
    if buf.len() < 16 + blen {
        return Err(IoctlError::Truncated(blen, buf.len() - 16));
    }
    if blen == 0 {
        return Ok((iotype, id, Value::Object(Default::default())));
    }
    Ok((iotype, id, serde_json::from_slice(&buf[16..16 + blen])?))
}
