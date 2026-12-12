pub mod audio_out;
pub mod avio;
pub mod decode;

pub use audio_out::{AudioOutput, AudioSink};
pub use decode::{OpenH264VideoDecoder, SymphoniaAacDecoder};

/// Decoded RGBA frame for egui texture upload.
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    /// Arc so the UI can retain the latest frame for snapshots
    /// without copying 8 MB per frame (M-046).
    pub rgba: std::sync::Arc<Vec<u8>>,
}

pub trait VideoDecoder {
    fn decode(&mut self, annex_b: &[u8]) -> Vec<RgbaFrame>;
    fn reset(&mut self);
}

/// AAC decoder seam (ADTS 16 kHz mono -> PCM f32 mono 16 kHz).
pub trait AudioDecoder {
    fn decode(&mut self, adts: &[u8]) -> Vec<f32>;
}
