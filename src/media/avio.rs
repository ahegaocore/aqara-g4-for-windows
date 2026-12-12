//! ReorderBuffer + AvioSplitter. Port of app.py (M-017/M-020 logic).
//! Media datagrams are MTU chunks of one byte stream; AVIO frames have a
//! 32-byte header, codec 0x004e video / 0x0088 audio, payload_len at 28.

use crate::aqara::decryptor;
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const VIDEO_MAGIC: u16 = 0x004e;
pub const AUDIO_MAGIC: u16 = 0x0088;
const REORDER_GAP_TIMEOUT: Duration = Duration::from_millis(500);
const REORDER_MAX_BUFFER: usize = 256;

fn seq_diff(a: u16, b: u16) -> i32 {
    let d = a.wrapping_sub(b) as i32;
    if d > 32767 { d - 65536 } else { d }
}

#[derive(Default)]
pub struct ReorderBuffer {
    expected: Option<u16>,
    buffer: HashMap<u16, Vec<u8>>,
    pub duplicates: u64,
    pub gaps: u64,
    gap_since: Option<Instant>,
}

impl ReorderBuffer {
    pub fn push(&mut self, seq: u16, payload: Vec<u8>) -> Vec<Vec<u8>> {
        let expected = *self.expected.get_or_insert(seq);
        if seq_diff(seq, expected) < 0 || self.buffer.contains_key(&seq) {
            self.duplicates += 1;
            return Vec::new();
        }
        self.buffer.insert(seq, payload);
        self.drain()
    }

    fn drain(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(p) = self.buffer.remove(&self.expected.unwrap()) {
            out.push(p);
            self.expected = Some(self.expected.unwrap().wrapping_add(1));
        }
        // M-044: start the gap timer when the gap first appears and
        // do NOT refresh it on later drains — refreshing meant the
        // 500 ms stale flush never fired while traffic flowed, so a
        // lost datagram stalled the byte stream until 256 buffered.
        if self.buffer.is_empty() {
            self.gap_since = None;
        } else if self.gap_since.is_none() {
            self.gap_since = Some(Instant::now());
        }
        out
    }

    pub fn flush_stale(&mut self) -> Vec<Vec<u8>> {
        if self.buffer.is_empty() {
            return Vec::new();
        }
        let stale = self.gap_since.map(|t| t.elapsed() > REORDER_GAP_TIMEOUT).unwrap_or(false);
        if !stale && self.buffer.len() <= REORDER_MAX_BUFFER {
            return Vec::new();
        }
        self.gaps += 1;
        let expected = self.expected.unwrap();
        self.expected = self.buffer.keys().copied().min_by_key(|s| seq_diff(*s, expected));
        self.drain()
    }
}

pub struct AvioSplitter {
    buf: Vec<u8>,
    key: [u8; 32],
    pub audio_frames: u64,
    pub video_frames: u64,
    pub resyncs: u64,
    pending_audio: Vec<u8>,
    pending_audio_expected: usize,
    audio_probe: Vec<u8>,
}

impl AvioSplitter {
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            buf: Vec::new(),
            key,
            audio_frames: 0,
            video_frames: 0,
            resyncs: 0,
            pending_audio: Vec::new(),
            pending_audio_expected: 0,
            audio_probe: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.pending_audio.clear();
        self.pending_audio_expected = 0;
        self.audio_probe.clear();
    }

    fn is_audio_header(buf: &[u8], pos: usize) -> bool {
        if pos + 32 > buf.len() {
            return false;
        }
        u16::from_le_bytes([buf[pos], buf[pos + 1]]) == AUDIO_MAGIC
            && u16::from_le_bytes([buf[pos + 2], buf[pos + 3]]) == 0x000e
            && (9..=4096).contains(&u32::from_le_bytes(buf[pos + 28..pos + 32].try_into().unwrap()))
    }

    fn is_video_header(buf: &[u8], pos: usize) -> bool {
        if pos + 32 > buf.len() {
            return false;
        }
        let codec = u16::from_le_bytes([buf[pos], buf[pos + 1]]);
        matches!(codec, VIDEO_MAGIC | 0x4f | 0x50)
            && (16..=2_000_000).contains(&u32::from_le_bytes(buf[pos + 28..pos + 32].try_into().unwrap()))
    }

    fn is_header(buf: &[u8], pos: usize) -> bool {
        Self::is_audio_header(buf, pos) || Self::is_video_header(buf, pos)
    }

    fn emit_audio(&mut self, frame: &[u8], audio: &mut Vec<Vec<u8>>) {
        self.audio_frames += 1;
        let adts = decryptor::decrypt_audio_frame(frame, &self.key);
        if adts.len() >= 2 && adts[0] == 0xff && (adts[1] & 0xf0) == 0xf0 {
            audio.push(adts);
        }
    }

    fn feed_payload(&mut self, payload: &[u8], audio: &mut Vec<Vec<u8>>) {
        let mut data: Vec<u8> = std::mem::take(&mut self.audio_probe);
        data.extend_from_slice(payload);
        if !self.pending_audio.is_empty() {
            let need = self.pending_audio_expected - self.pending_audio.len();
            let take = need.min(data.len());
            self.pending_audio.extend_from_slice(&data[..take]);
            data.drain(..take);
            if self.pending_audio.len() < self.pending_audio_expected {
                return;
            }
            let frame = std::mem::take(&mut self.pending_audio);
            self.pending_audio_expected = 0;
            self.emit_audio(&frame, audio);
        }
        loop {
            if data.is_empty() {
                return;
            }
            let offset = (0..data.len().saturating_sub(31)).find(|&i| Self::is_audio_header(&data, i));
            match offset {
                None => {
                    // Keep a possible split audio header prefix for the
                    // next packet (port of app.py _feed_payload).
                    let prefix: &[u8] = &[0x88, 0x00, 0x0e, 0x00];
                    let mut keep = 0usize;
                    for i in data.len().saturating_sub(31)..data.len() {
                        let tail = &data[i..];
                        if tail.len() < 32 && prefix.starts_with(&tail[..tail.len().min(4)]) {
                            keep = data.len() - i;
                            break;
                        }
                    }
                    if keep > 0 {
                        self.buf.extend_from_slice(&data[..data.len() - keep]);
                        self.audio_probe.extend_from_slice(&data[data.len() - keep..]);
                    } else {
                        self.buf.extend_from_slice(&data);
                    }
                    return;
                }
                Some(offset) => {
                    self.buf.extend_from_slice(&data[..offset]);
                    data.drain(..offset);
                    let frame_len = 32 + u32::from_le_bytes(data[28..32].try_into().unwrap()) as usize;
                    if frame_len > data.len() {
                        self.pending_audio = data;
                        self.pending_audio_expected = frame_len;
                        return;
                    }
                    let frame: Vec<u8> = data.drain(..frame_len).collect();
                    self.emit_audio(&frame, audio);
                }
            }
        }
    }

    /// Returns (video Annex-B tails, decrypted AAC ADTS frames).
    pub fn feed(&mut self, payloads: &[Vec<u8>]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let mut out = Vec::new();
        let mut audio = Vec::new();
        for p in payloads {
            self.feed_payload(p, &mut audio);
        }
        while self.buf.len() >= 32 {
            if !Self::is_header(&self.buf, 0) {
                let limit = (self.buf.len() - 31).min(4096);
                match (1..limit).find(|&i| Self::is_header(&self.buf, i)) {
                    None => {
                        if self.buf.len() > 8192 {
                            self.buf.drain(..self.buf.len() - 31);
                        }
                        break;
                    }
                    Some(nxt) => {
                        self.resyncs += 1;
                        self.buf.drain(..nxt);
                        continue;
                    }
                }
            }
            let codec = u16::from_le_bytes([self.buf[0], self.buf[1]]);
            let pay = u32::from_le_bytes(self.buf[28..32].try_into().unwrap()) as usize;
            let frame_len = 32 + pay;
            if self.buf.len() < frame_len {
                break;
            }
            let frame: Vec<u8> = self.buf.drain(..frame_len).collect();
            if codec == AUDIO_MAGIC {
                self.emit_audio(&frame, &mut audio);
                continue;
            }
            self.video_frames += 1;
            let tail = decryptor::decrypt_video_payload(&frame[32..], &self.key);
            if !tail.is_empty() {
                out.push(tail);
            }
        }
        (out, audio)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_timer_not_refreshed_by_later_pushes() {
        let mut r = ReorderBuffer::default();
        r.push(0, vec![0]);
        r.push(2, vec![2]); // gap at 1
        let first = r.gap_since.expect("gap timer started");
        std::thread::sleep(Duration::from_millis(5));
        r.push(3, vec![3]); // still gapped; timer must keep first stamp
        assert_eq!(r.gap_since, Some(first));
        // Simulate timeout expiry: flush skips seq 1, drains 2,3.
        r.gap_since = Some(Instant::now() - Duration::from_millis(600));
        let out = r.flush_stale();
        assert_eq!(out, vec![vec![2], vec![3]]);
        assert_eq!(r.gaps, 1);
    }
}
