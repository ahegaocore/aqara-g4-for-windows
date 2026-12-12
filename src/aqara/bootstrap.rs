//! Cloud-assisted P2P bootstrap. Port of aqara_p2p/bootstrap.py.

use super::cloud::{CloudClient, CloudError};
use super::{decryptor, ioctl};
use serde_json::json;
use x25519_dalek::{PublicKey, StaticSecret};

pub struct Creds {
    pub cipher_key: String,
    pub p2p_id: String,
    pub did_blob: [u8; 20],
    pub app_pub_hex: String,
    pub sign: String,
    pub time: String,
    pub video_key: [u8; 32],
}

/// "AQARADE-359455-ZUXDL" -> prefix[8] + serial u32be + suffix[8].
pub fn encode_did(p2p_id: &str) -> [u8; 20] {
    let mut parts = p2p_id.splitn(3, '-');
    let prefix = parts.next().unwrap_or("");
    let serial: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let suffix = parts.next().unwrap_or("");
    let mut blob = [0u8; 20];
    blob[..prefix.len().min(8)].copy_from_slice(&prefix.as_bytes()[..prefix.len().min(8)]);
    blob[8..12].copy_from_slice(&serial.to_be_bytes());
    blob[12..12 + suffix.len().min(8)].copy_from_slice(&suffix.as_bytes()[..suffix.len().min(8)]);
    blob
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).filter_map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn bootstrap(client: &CloudClient, token: &str, did: &str) -> Result<Creds, CloudError> {
    let info = client.camera_p2p_info(token, did)?;
    let init = info["initStringApp"].as_str().unwrap_or_default();
    let cipher_key = init.rsplit(':').next().unwrap_or_default().to_string();
    let p2p_id = info["p2pId"].as_str().unwrap_or_default().to_string();

    let secret = StaticSecret::random_from_rng(rand::thread_rng());
    let app_pub = PublicKey::from(&secret);
    let app_pub_hex = hex(app_pub.as_bytes());

    let sgn = client.camera_p2p_sign(token, did, &app_pub_hex)?;
    let dev_pub_hex = sgn["p2pDevPublicKey"].as_str().filter(|s| !s.is_empty())
        .or_else(|| info["devP2pPublicKey"].as_str()).unwrap_or_default();
    let mut video_key = [0u8; 32];
    let dev_pub = unhex(dev_pub_hex);
    if dev_pub.len() == 32 {
        let shared = secret.diffie_hellman(&PublicKey::from(<[u8; 32]>::try_from(&dev_pub[..]).unwrap()));
        // NaCl Box.shared_key() = HSalsa20(shared, zero nonce).
        video_key = decryptor::hsalsa20(shared.as_bytes(), &[0u8; 16]);
    }

    Ok(Creds {
        cipher_key,
        did_blob: encode_did(&p2p_id),
        p2p_id,
        app_pub_hex,
        sign: sgn["sign"].as_str().unwrap_or_default().to_string(),
        time: sgn["time"].as_str().unwrap_or_default().to_string(),
        video_key,
    })
}

pub fn build_auth_ioctl(creds: &Creds, did: &str, id: u32) -> Vec<u8> {
    ioctl::build(
        super::commands::AUTH_REQ,
        Some(&json!({
            "app_public_key": creds.app_pub_hex,
            "app_sign": creds.sign,
            "device_id": did,
            "timestamp": creds.time,
        })),
        id,
    )
}
