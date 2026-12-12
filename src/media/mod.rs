pub mod audio_out;
pub mod avio;
pub mod decode;

pub use audio_out::{AudioOutput, AudioSink};
pub use decode::{OpenH264VideoDecoder, SymphoniaAacDecoder};

/// Decoded RGBA frame for egui texture upload.
#[derive(Clone)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    /// Arc so the UI can retain the latest frame for snapshots
    /// without copying 8 MB per frame (M-046).
    pub rgba: std::sync::Arc<Vec<u8>>,
}

/// Latest decoded frame published directly by the stream thread.
///
/// PiP is a deferred viewport: while the main window is hidden in
/// the tray its update loop does not run, so frames routed only
/// through the main window's event polling never reach PiP and it
/// freezes on the last texture (M-055). The stream thread therefore
/// also publishes every frame here; PiP reads it on its own repaint
/// cycle, independent of the hidden root window. The sequence
/// number lets PiP upload each frame to its texture exactly once.
#[derive(Default)]
pub struct LatestFrame {
    seq: u64,
    frame: Option<RgbaFrame>,
}

pub type SharedLatestFrame = std::sync::Arc<std::sync::Mutex<LatestFrame>>;

impl LatestFrame {
    pub fn publish(&mut self, frame: RgbaFrame) {
        self.seq = self.seq.wrapping_add(1);
        self.frame = Some(frame);
    }

    /// Drop the retained frame (stream restart) without resetting
    /// the sequence, so a texture uploaded from the old stream is
    /// never mistaken for a frame of the new one.
    pub fn clear(&mut self) {
        self.frame = None;
    }

    pub fn snapshot(&self) -> Option<(u64, RgbaFrame)> {
        self.frame.clone().map(|f| (self.seq, f))
    }
}

pub trait VideoDecoder {
    fn decode(&mut self, annex_b: &[u8]) -> Vec<RgbaFrame>;
    fn reset(&mut self);
}

/// AAC decoder seam (ADTS 16 kHz mono -> PCM f32 mono 16 kHz).
pub trait AudioDecoder {
    fn decode(&mut self, adts: &[u8]) -> Vec<f32>;
}

#[cfg(test)]
mod latest_frame_tests {
    use super::*;

    fn frame(v: u8) -> RgbaFrame {
        RgbaFrame { width: 1, height: 1, rgba: std::sync::Arc::new(vec![v, v, v, 255]) }
    }

    #[test]
    fn retains_only_the_latest_frame() {
        // M-055 leak regression: publishing at video rate must
        // retain exactly one frame, never queue them.
        let mut latest = LatestFrame::default();
        assert!(latest.snapshot().is_none());
        for v in 0..10_000u32 {
            latest.publish(frame((v % 256) as u8));
        }
        let (seq, f) = latest.snapshot().expect("latest frame");
        assert_eq!(seq, 10_000);
        assert_eq!(f.rgba[0], (9_999 % 256) as u8);
        latest.clear();
        assert!(latest.snapshot().is_none());
        // Sequence keeps increasing across a clear (stream restart),
        // so stale textures are never mistaken for new frames.
        latest.publish(frame(7));
        assert_eq!(latest.snapshot().map(|(s, _)| s), Some(10_001));
    }
}
