use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioBridgeStats {
    pub sample_rate: u32,
    pub channels: u16,
    pub buffered_bytes: usize,
    pub frames_pushed: u64,
    pub frames_popped: u64,
    pub underruns: u64,
    pub overruns: u64,
}

/// Low-latency bounded PCM ring buffer bridging macOS CoreAudio <-> Windows WASAPI / Linux PipeWire.
pub struct AudioRingBridge {
    sample_rate: u32,
    channels: u16,
    max_bytes: usize,
    buffer: Mutex<VecDeque<u8>>,
    frames_pushed: AtomicU64,
    frames_popped: AtomicU64,
    underruns: AtomicU64,
    overruns: AtomicU64,
}

impl AudioRingBridge {
    pub fn new(sample_rate: u32, channels: u16, target_latency_ms: u32) -> Self {
        // Store up to 4x target latency in f32 interleaved stereo samples
        let bytes_per_ms = (sample_rate as usize * channels as usize * 4) / 1000;
        let max_bytes = (bytes_per_ms * (target_latency_ms.max(5) as usize) * 4).max(16384);
        Self {
            sample_rate,
            channels,
            max_bytes,
            buffer: Mutex::new(VecDeque::with_capacity(max_bytes)),
            frames_pushed: AtomicU64::new(0),
            frames_popped: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            overruns: AtomicU64::new(0),
        }
    }

    pub fn push_pcm(&self, bytes: &[u8]) {
        let mut guard = self.buffer.lock();
        if guard.len() + bytes.len() > self.max_bytes {
            let drop_count = (guard.len() + bytes.len()) - self.max_bytes;
            for _ in 0..drop_count.min(guard.len()) {
                guard.pop_front();
            }
            self.overruns.fetch_add(1, Ordering::Relaxed);
        }
        guard.extend(bytes.iter().copied());
        self.frames_pushed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn pop_pcm(&self, out: &mut [u8]) -> usize {
        let mut guard = self.buffer.lock();
        let avail = guard.len().min(out.len());
        for slot in out.iter_mut().take(avail) {
            *slot = guard.pop_front().unwrap_or(0);
        }
        if avail < out.len() {
            out[avail..].fill(0);
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
        self.frames_popped.fetch_add(1, Ordering::Relaxed);
        avail
    }

    pub fn stats(&self) -> AudioBridgeStats {
        AudioBridgeStats {
            sample_rate: self.sample_rate,
            channels: self.channels,
            buffered_bytes: self.buffer.lock().len(),
            frames_pushed: self.frames_pushed.load(Ordering::Relaxed),
            frames_popped: self.frames_popped.load(Ordering::Relaxed),
            underruns: self.underruns.load(Ordering::Relaxed),
            overruns: self.overruns.load(Ordering::Relaxed),
        }
    }
}
