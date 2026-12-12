//! Sparse-ChaCha video + ChaCha20 audio decryption.
//! Port of aqara_p2p/decryptor.py. Key = HSalsa20(X25519 shared secret).

fn qr(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(7);
}

fn rounds(w: &mut [u32; 16]) {
    for _ in 0..10 {
        qr(w, 0, 4, 8, 12);
        qr(w, 1, 5, 9, 13);
        qr(w, 2, 6, 10, 14);
        qr(w, 3, 7, 11, 15);
        qr(w, 0, 5, 10, 15);
        qr(w, 1, 6, 11, 12);
        qr(w, 2, 7, 8, 13);
        qr(w, 3, 4, 9, 14);
    }
}

const CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks(4)
        .map(|c| {
            let mut b = [0u8; 4];
            b[..c.len()].copy_from_slice(c);
            u32::from_le_bytes(b)
        })
        .collect()
}

/// ChaCha20 block, djb variant: 8-byte nonce, 64-bit counter.
pub fn chacha20_block(key: &[u8; 32], nonce8: &[u8; 8], counter: u64) -> [u8; 64] {
    let mut st = [0u32; 16];
    st[..4].copy_from_slice(&CONSTANTS);
    st[4..12].copy_from_slice(&words(key));
    st[12] = counter as u32;
    st[13] = (counter >> 32) as u32;
    st[14..16].copy_from_slice(&words(nonce8));
    let mut w = st;
    rounds(&mut w);
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[i * 4..i * 4 + 4].copy_from_slice(&w[i].wrapping_add(st[i]).to_le_bytes());
    }
    out
}

pub fn chacha20_xor(key: &[u8; 32], nonce8: &[u8; 8], data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    for (i, chunk) in out.chunks_mut(64).enumerate() {
        let ks = chacha20_block(key, nonce8, i as u64);
        for (j, b) in chunk.iter_mut().enumerate() {
            *b ^= ks[j];
        }
    }
    out
}

/// HSalsa20(key, nonce16) — NaCl Box.shared_key() equivalent.
pub fn hsalsa20(key: &[u8; 32], nonce16: &[u8; 16]) -> [u8; 32] {
    let mut st = [0u32; 16];
    st[0] = CONSTANTS[0];
    st[1..5].copy_from_slice(&words(&key[..16]));
    st[5] = CONSTANTS[1];
    st[6..10].copy_from_slice(&words(nonce16));
    st[10] = CONSTANTS[2];
    st[11..15].copy_from_slice(&words(&key[16..]));
    st[15] = CONSTANTS[3];
    // Salsa20 core uses its own quarter-round layout; reuse ChaCha rounds is
    // NOT equivalent — implement Salsa20 rounds explicitly.
    fn qr20(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        s[b] ^= s[a].wrapping_add(s[d]).rotate_left(7);
        s[c] ^= s[b].wrapping_add(s[a]).rotate_left(9);
        s[d] ^= s[c].wrapping_add(s[b]).rotate_left(13);
        s[a] ^= s[d].wrapping_add(s[c]).rotate_left(18);
    }
    let mut w = st;
    for _ in 0..10 {
        // column rounds
        qr20(&mut w, 0, 4, 8, 12);
        qr20(&mut w, 5, 9, 13, 1);
        qr20(&mut w, 10, 14, 2, 6);
        qr20(&mut w, 15, 3, 7, 11);
        // row rounds
        qr20(&mut w, 0, 1, 2, 3);
        qr20(&mut w, 5, 6, 7, 4);
        qr20(&mut w, 10, 11, 8, 9);
        qr20(&mut w, 15, 12, 13, 14);
    }
    // HSalsa20 has NO feedforward addition (unlike Salsa20): the output
    // words are taken as-is. Adding st[j] here (M-038 bug) produced a
    // wrong video key: sparse blocks and audio stayed encrypted, so
    // openh264 rejected every IDR (0 frames) and AAC never synced.
    let idx = [0usize, 5, 10, 15, 6, 7, 8, 9];
    let mut out = [0u8; 32];
    for (i, &j) in idx.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w[j].to_le_bytes());
    }
    out
}

/// Decrypt one AVIO video payload -> Annex-B tail bytes.
/// Payload: nonce[8] | nal_count[1] | (offset,length u32le)* | tail.
/// Only 16-byte blocks at 32,192,352,... inside each NAL are XORed.
pub fn decrypt_video_payload(payload: &[u8], key: &[u8; 32]) -> Vec<u8> {
    if payload.len() < 10 {
        return Vec::new();
    }
    let nonce: [u8; 8] = payload[..8].try_into().unwrap();
    let nal_count = payload[8] as usize;
    let table_end = 9 + nal_count * 8;
    if nal_count == 0 || nal_count > 32 || table_end >= payload.len() {
        return payload[9..].to_vec();
    }
    let ks = chacha20_block(key, &nonce, 0);
    let mut tail = payload[table_end..].to_vec();
    for i in 0..nal_count {
        let off = u32::from_le_bytes(payload[9 + i * 8..13 + i * 8].try_into().unwrap()) as usize;
        let nal_len = u32::from_le_bytes(payload[13 + i * 8..17 + i * 8].try_into().unwrap()) as usize;
        let mut pos = 32usize;
        while pos + 16 < nal_len {
            let abs = off + pos;
            if abs + 16 > tail.len() {
                break;
            }
            for k in 0..16 {
                tail[abs + k] ^= ks[k];
            }
            pos += 160;
        }
    }
    tail
}

/// Decrypt one 0x0088 AVIO audio frame -> AAC ADTS bytes (16 kHz mono).
/// 32-byte header, payload_len at 28 (includes 8-byte nonce at 32).
pub fn decrypt_audio_frame(frame: &[u8], key: &[u8; 32]) -> Vec<u8> {
    if frame.len() < 40 {
        return Vec::new();
    }
    let pay = u32::from_le_bytes(frame[28..32].try_into().unwrap()) as usize;
    if pay <= 8 || 32 + pay > frame.len() {
        return Vec::new();
    }
    let nonce: [u8; 8] = frame[32..40].try_into().unwrap();
    chacha20_xor(key, &nonce, &frame[40..32 + pay])
}

#[cfg(test)]
mod tests {
    use super::hsalsa20;

    #[test]
    fn hsalsa20_matches_libsodium() {
        // crypto_core_hsalsa20(key=00..1f, nonce=0) via libsodium.
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let out = hsalsa20(&key, &[0u8; 16]);
        let hex: String = out.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "50088706d3e1cee8a5c0f12504d968443211cf12af4a4b49e5c874b3ef4f85e7"
        );
    }
}
