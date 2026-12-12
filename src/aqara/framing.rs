//! PPPP/CS2 framing. Port of aqara_p2p/framing.py (byte-exact vs captures).
//! Wire = cs2_encrypt(f1 <type> <len:2BE> <payload>), no outer header.
//! DRW: f1 d0 <len:2BE> d1 <channel:1> <seq:2BE> <lumi IOCTL>.

use super::cs2;

pub const MAGIC: u8 = 0xf1;
pub const DRW_INNER_TYPE: u8 = 0xd0;
pub const IOCTL_MARKER: u8 = 0xd1;
pub const LAN_SEARCH_PORT: u16 = 32108;

pub const CTRL_SEARCH: u8 = 0x41;
pub const CTRL_REPLY: u8 = 0x43;
pub const CTRL_CONFIRM: u8 = 0x44;
pub const CTRL_CONFIRM_ALT: u8 = 0x42;
pub const CTRL_READY: u8 = 0xe0;
pub const CTRL_ALIVE_ACK: u8 = 0xe1;
pub const CTRL_KEEPALIVE: u8 = 0x30;
pub const CTRL_LAN_SEARCH: u8 = 0x30;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("not a PPPP packet (missing f1 magic)")]
    NotPppp,
    #[error("truncated payload: declared {0}, got {1}")]
    Truncated(usize, usize),
    #[error("not a DRW inner packet")]
    NotDrw,
    #[error("DRW channel out of range: {0}")]
    Channel(u8),
}

pub fn build_control(key: &str, typ: u8, payload: &[u8]) -> Vec<u8> {
    let mut inner = vec![MAGIC, typ];
    inner.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    inner.extend_from_slice(payload);
    cs2::encrypt(key, &inner)
}

pub fn parse_control(key: &str, wire: &[u8]) -> Result<(u8, Vec<u8>), FrameError> {
    let dec = cs2::decrypt(key, wire);
    if dec.len() < 4 || dec[0] != MAGIC {
        return Err(FrameError::NotPppp);
    }
    let len = u16::from_be_bytes([dec[2], dec[3]]) as usize;
    if dec.len() < 4 + len {
        return Err(FrameError::Truncated(len, dec.len() - 4));
    }
    Ok((dec[1], dec[4..4 + len].to_vec()))
}

pub fn wrap_ioctl(seq: u16, channel: u8, ioctl_bytes: &[u8]) -> Result<Vec<u8>, FrameError> {
    if channel > 7 {
        return Err(FrameError::Channel(channel));
    }
    let mut body = vec![IOCTL_MARKER, channel];
    body.extend_from_slice(&seq.to_be_bytes());
    body.extend_from_slice(ioctl_bytes);
    let mut inner = vec![MAGIC, DRW_INNER_TYPE];
    inner.extend_from_slice(&(body.len() as u16).to_be_bytes());
    inner.extend_from_slice(&body);
    Ok(inner)
}

pub fn unwrap_ioctl(inner: &[u8]) -> Result<(u8, u16, &[u8]), FrameError> {
    if inner.len() < 4 || inner[0] != MAGIC {
        return Err(FrameError::NotPppp);
    }
    if inner[1] != DRW_INNER_TYPE {
        return Err(FrameError::NotDrw);
    }
    let len = u16::from_be_bytes([inner[2], inner[3]]) as usize;
    if inner.len() < 4 + len {
        return Err(FrameError::Truncated(len, inner.len() - 4));
    }
    let body = &inner[4..4 + len];
    if body.len() < 4 || body[0] != IOCTL_MARKER {
        return Err(FrameError::NotDrw);
    }
    Ok((body[1], u16::from_be_bytes([body[2], body[3]]), &body[4..]))
}

pub fn build_ioctl_packet(key: &str, seq: u16, channel: u8, ioctl_bytes: &[u8]) -> Result<Vec<u8>, FrameError> {
    Ok(cs2::encrypt(key, &wrap_ioctl(seq, channel, ioctl_bytes)?))
}

pub fn build_drw_ack(key: &str, channel: u8, seqs: &[u16]) -> Vec<u8> {
    let seqs = &seqs[..seqs.len().min(32)];
    let mut payload = vec![IOCTL_MARKER, channel];
    payload.extend_from_slice(&(seqs.len() as u16).to_be_bytes());
    for s in seqs {
        payload.extend_from_slice(&s.to_be_bytes());
    }
    let mut inner = vec![MAGIC, 0xd1];
    inner.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    inner.extend_from_slice(&payload);
    cs2::encrypt(key, &inner)
}
