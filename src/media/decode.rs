//! H.264 + AAC decoding.
//!
//! Choice (M-039): openh264 over Media Foundation.
//! - Size: Cisco OpenH264 static-linked adds roughly 1-2 MB stripped;
//!   Media Foundation adds 0 (system DLLs, hardware decode).
//! - License: OpenH264 core and wrapper are BSD-2-Clause. Note Cisco's
//!   patent-royalty coverage applies to Cisco's own binary distribution,
//!   not to self-built binaries; for a private/non-commercial build this
//!   is the same posture as the Python prototype (FFmpeg). Media
//!   Foundation would be fully licensed by Windows.
//! - Why openh264 anyway: one cross-platform code path that can be
//!   `cargo check`-verified off Windows, no COM/unsafe MFT plumbing,
//!   deterministic Annex-B input. MF remains the fallback if exe size
//!   or licensing becomes the priority.
//!
//! AAC: symphonia AAC-LC (pure Rust, MPL-2.0, feature `aac` only).
//! G4 audio is ADTS 16 kHz mono; the ADTS header is stripped here and
//! the raw_data_block is fed to the decoder configured for 16 kHz mono.

use super::{AudioDecoder, RgbaFrame, VideoDecoder};
use openh264::decoder::{Decoder as H264Decoder, DecoderConfig, Flush};
use openh264::OpenH264API;
use openh264::formats::YUVSource;
use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::audio::{
    well_known::CODEC_ID_AAC, AudioCodecParameters, AudioDecoder as SymphoniaAudioDecoder,
    AudioDecoderOptions,
};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, Timestamp};
use symphonia::default::codecs::AacDecoder;

pub struct OpenH264VideoDecoder {
    inner: Option<H264Decoder>,
    pub errors: u64,
    pub decoded: u64,
}

fn new_h264_decoder() -> Option<H264Decoder> {
    // M-045 root cause of the live frame loss (36 decoded / 836 errors,
    // ~3 fps, keyframes only): the openh264 crate default is
    // Flush::Flush — after every decode call whose picture is still
    // pending in the DPB (B-frames / POC reorder, as the G4 1080p
    // stream has), the wrapper calls FlushFrame, which drains and
    // clears the reference pictures. Every following P-frame then
    // fails with dsRefLost/dsNoParamSets until the next IDR.
    // FFmpeg in the Python build never flushes mid-stream, which is
    // why it showed a clean 20 fps. Proven offline on a synthetic
    // Main-profile B-frame stream: Flush = 7 frames / 32 errors,
    // NoFlush = 37 frames / 0 errors (tests/data/bframes_160x90.h264).
    let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
    H264Decoder::with_api_config(OpenH264API::from_source(), config).ok()
}

impl OpenH264VideoDecoder {
    pub fn new() -> Self {
        Self { inner: new_h264_decoder(), errors: 0, decoded: 0 }
    }
}

impl VideoDecoder for OpenH264VideoDecoder {
    fn decode(&mut self, annex_b: &[u8]) -> Vec<RgbaFrame> {
        let mut out = Vec::new();
        if self.inner.is_none() {
            self.inner = new_h264_decoder();
        }
        let Some(dec) = self.inner.as_mut() else { return out };
        // One AVIO frame = one picture: feed the whole Annex-B tail in
        // a single call (SPS/PPS/SEI/slice together), like FFmpeg
        // parse+decode in the Python build.
        // M-044: NEVER reset the decoder on a decode error. The old
        // code recreated it, so after one lost datagram every
        // following P-frame hit a fresh decoder without SPS/reference
        // and errored too — live stats showed 102 decoded (keyframes
        // only) vs 2418 errors. OpenH264 docs: ignore isolated
        // decoding errors and keep feeding; concealment recovers.
        match dec.decode(annex_b) {
            Ok(Some(yuv)) => {
                let (w, h) = yuv.dimensions();
                if w == 0 || h == 0 {
                    return out;
                }
                let mut rgba = vec![0u8; w * h * 4];
                yuv.write_rgba8(&mut rgba);
                self.decoded += 1;
                out.push(RgbaFrame { width: w as u32, height: h as u32, rgba: std::sync::Arc::new(rgba) });
            }
            Ok(None) => {}
            Err(_) => {
                self.errors += 1;
            }
        }
        out
    }

    fn reset(&mut self) {
        self.inner = new_h264_decoder();
    }
}

pub struct SymphoniaAacDecoder {
    inner: Option<AacDecoder>,
    pts: i64,
    pub errors: u64,
    pub decoded: u64,
}

impl SymphoniaAacDecoder {
    pub fn new() -> Self {
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_AAC)
            .with_sample_rate(16_000)
            .with_channels(Channels::Positioned(Position::FRONT_CENTER));
        let inner = AacDecoder::try_new(&params, &AudioDecoderOptions::default()).ok();
        Self { inner, pts: 0, errors: 0, decoded: 0 }
    }
}

/// ADTS header length: 7 bytes, +2 when CRC present (protection_absent=0).
fn adts_header_len(adts: &[u8]) -> Option<usize> {
    if adts.len() < 7 || adts[0] != 0xff || (adts[1] & 0xf0) != 0xf0 {
        return None;
    }
    Some(if adts[1] & 0x01 == 0 { 9 } else { 7 })
}

impl AudioDecoder for SymphoniaAacDecoder {
    fn decode(&mut self, adts: &[u8]) -> Vec<f32> {
        let Some(hdr) = adts_header_len(adts) else { return Vec::new() };
        if adts.len() <= hdr {
            return Vec::new();
        }
        if self.inner.is_none() {
            let (e, d) = (self.errors, self.decoded);
            *self = Self::new();
            self.errors = e;
            self.decoded = d;
        }
        let Some(dec) = self.inner.as_mut() else { return Vec::new() };
        let packet = Packet::new(
            0,
            Timestamp::new(self.pts),
            Duration::new(1024),
            adts[hdr..].to_vec().into_boxed_slice(),
        );
        self.pts += 1024;
        match dec.decode(&packet) {
            Ok(buf) => {
                self.decoded += 1;
                let mut pcm = Vec::with_capacity(buf.frames());
                buf.copy_to_vec_interleaved::<f32>(&mut pcm);
                pcm
            }
            Err(_) => {
                self.errors += 1;
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Split Annex-B into access units (SPS/PPS merged into the IDR AU),
    /// mirroring how the AVIO splitter hands one picture per call.
    fn access_units(data: &[u8]) -> Vec<&[u8]> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 4 <= data.len() {
            if data[i..i + 4] == [0, 0, 0, 1] {
                starts.push(i);
                i += 4;
            } else {
                i += 1;
            }
        }
        let mut bounds = vec![0usize];
        for &st in &starts[1..] {
            if matches!(data[st + 4] & 31, 7 | 1 | 5) {
                bounds.push(st);
            }
        }
        bounds.push(data.len());
        let mut out = Vec::new();
        let mut pending: Option<usize> = None;
        for w in bounds.windows(2) {
            let has_slice = starts
                .iter()
                .any(|&st| st >= w[0] && st < w[1] && matches!(data[st + 4] & 31, 1 | 5));
            if !has_slice {
                if pending.is_none() {
                    pending = Some(w[0]);
                }
                continue;
            }
            out.push(&data[pending.take().unwrap_or(w[0])..w[1]]);
        }
        out
    }

    #[test]
    fn bframe_stream_decodes_without_flush() {
        // Synthetic Main-profile stream with B-frames (DPB reorder),
        // like the G4 1080p stream. With the crate-default Flush this
        // yielded 7 frames / 32 errors; NoFlush must decode ~all.
        let data = include_bytes!("../../tests/data/bframes_160x90.h264");
        let aus = access_units(data);
        assert_eq!(aus.len(), 39);
        let mut dec = OpenH264VideoDecoder::new();
        let mut frames = 0usize;
        for au in aus {
            frames += dec.decode(au).len();
        }
        assert_eq!(dec.errors, 0, "decoder errors on B-frame stream");
        assert!(frames >= 35, "only {frames} frames decoded");
    }
}
