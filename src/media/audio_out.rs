//! Audio output via cpal (WASAPI on Windows).
//! Producer pushes mono f32 PCM at 16 kHz; samples are linearly
//! resampled to the device rate and queued. Volume/mute are shared
//! atomics so the UI (and PiP) can change them live. Mute is ON at
//! every launch (Council); volume persists in settings.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

const MAX_QUEUED: usize = 48_000 * 2; // ~2 s at 48 kHz, drop beyond

#[derive(Clone)]
pub struct AudioSink {
    queue: Arc<Mutex<VecDeque<f32>>>,
    volume_bits: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    device_rate: u32,
}

impl AudioSink {
    pub fn set_volume(&self, v: f32) {
        self.volume_bits.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }
    pub fn push_pcm_16k(&self, pcm: &[f32]) {
        if pcm.is_empty() {
            return;
        }
        let ratio = self.device_rate as f64 / 16_000.0;
        let out_len = (pcm.len() as f64 * ratio) as usize;
        let mut q = self.queue.lock().unwrap();
        if q.len() > MAX_QUEUED {
            q.clear(); // fell behind: drop stale audio, stay live
        }
        for i in 0..out_len {
            let pos = i as f64 / ratio;
            let idx = pos as usize;
            let frac = (pos - idx as f64) as f32;
            let a = pcm[idx.min(pcm.len() - 1)];
            let b = pcm[(idx + 1).min(pcm.len() - 1)];
            q.push_back(a + (b - a) * frac);
        }
    }
}

pub struct AudioOutput {
    sink: AudioSink,
    _stream: Option<cpal::Stream>,
}

impl AudioOutput {
    /// Never fails hard: without an output device the sink just drops.
    pub fn new(volume: f32) -> Self {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let volume_bits = Arc::new(AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()));
        let muted = Arc::new(AtomicBool::new(true)); // mute ON at launch
        let mut device_rate = 48_000u32;
        let mut stream = None;

        if let Some(device) = cpal::default_host().default_output_device() {
            if let Ok(config) = device.default_output_config() {
                device_rate = config.sample_rate().0;
                let channels = config.channels() as usize;
                let (q, vb, mu) = (queue.clone(), volume_bits.clone(), muted.clone());
                let built = device.build_output_stream(
                    &config.into(),
                    move |data: &mut [f32], _| {
                        let gain = if mu.load(Ordering::Relaxed) {
                            0.0
                        } else {
                            f32::from_bits(vb.load(Ordering::Relaxed))
                        };
                        let mut q = q.lock().unwrap();
                        for frame in data.chunks_mut(channels.max(1)) {
                            let s = q.pop_front().unwrap_or(0.0) * gain;
                            for ch in frame.iter_mut() {
                                *ch = s;
                            }
                        }
                    },
                    |_| {},
                    None,
                );
                if let Ok(s) = built {
                    let _ = s.play();
                    stream = Some(s);
                }
            }
        }

        Self {
            sink: AudioSink { queue, volume_bits, muted, device_rate },
            _stream: stream,
        }
    }

    pub fn sink(&self) -> AudioSink {
        self.sink.clone()
    }
}
