use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Lock-free hot-path counters + bounded ring latency recorder for WSM subsystems.
#[derive(Debug)]
pub struct WsmTelemetry {
    pub frames_received: AtomicU64,
    pub tiles_decoded: AtomicU64,
    pub bytes_transferred: AtomicU64,
    pub bytes_saved_by_compression: AtomicU64,
    pub input_events_sent: AtomicU64,
    pub gpu_commands_submitted: AtomicU64,
    pub shader_cache_hits: AtomicU64,
    pub shader_cache_misses: AtomicU64,
    pub audio_frames_played: AtomicU64,
    pub audio_underruns: AtomicU64,
    pub clipboard_syncs: AtomicU64,
    frame_latencies_us: Mutex<Vec<u64>>,
    input_latencies_us: Mutex<Vec<u64>>,
}

const MAX_LATENCY_SAMPLES: usize = 2048;

impl Default for WsmTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl WsmTelemetry {
    pub fn new() -> Self {
        Self {
            frames_received: AtomicU64::new(0),
            tiles_decoded: AtomicU64::new(0),
            bytes_transferred: AtomicU64::new(0),
            bytes_saved_by_compression: AtomicU64::new(0),
            input_events_sent: AtomicU64::new(0),
            gpu_commands_submitted: AtomicU64::new(0),
            shader_cache_hits: AtomicU64::new(0),
            shader_cache_misses: AtomicU64::new(0),
            audio_frames_played: AtomicU64::new(0),
            audio_underruns: AtomicU64::new(0),
            clipboard_syncs: AtomicU64::new(0),
            frame_latencies_us: Mutex::new(Vec::with_capacity(MAX_LATENCY_SAMPLES)),
            input_latencies_us: Mutex::new(Vec::with_capacity(MAX_LATENCY_SAMPLES)),
        }
    }

    pub fn record_frame_latency_us(&self, us: u64) {
        self.frames_received.fetch_add(1, Ordering::Relaxed);
        let mut samples = self.frame_latencies_us.lock();
        if samples.len() >= MAX_LATENCY_SAMPLES {
            samples.remove(0);
        }
        samples.push(us);
    }

    pub fn record_input_latency_us(&self, us: u64) {
        self.input_events_sent.fetch_add(1, Ordering::Relaxed);
        let mut samples = self.input_latencies_us.lock();
        if samples.len() >= MAX_LATENCY_SAMPLES {
            samples.remove(0);
        }
        samples.push(us);
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let frame_latency = summarize(&self.frame_latencies_us.lock());
        let input_latency = summarize(&self.input_latencies_us.lock());

        TelemetrySnapshot {
            frames_received: self.frames_received.load(Ordering::Relaxed),
            tiles_decoded: self.tiles_decoded.load(Ordering::Relaxed),
            bytes_transferred: self.bytes_transferred.load(Ordering::Relaxed),
            bytes_saved_by_compression: self.bytes_saved_by_compression.load(Ordering::Relaxed),
            input_events_sent: self.input_events_sent.load(Ordering::Relaxed),
            gpu_commands_submitted: self.gpu_commands_submitted.load(Ordering::Relaxed),
            shader_cache_hits: self.shader_cache_hits.load(Ordering::Relaxed),
            shader_cache_misses: self.shader_cache_misses.load(Ordering::Relaxed),
            audio_frames_played: self.audio_frames_played.load(Ordering::Relaxed),
            audio_underruns: self.audio_underruns.load(Ordering::Relaxed),
            clipboard_syncs: self.clipboard_syncs.load(Ordering::Relaxed),
            frame_latency,
            input_latency,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LatencySummary {
    pub samples: usize,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub frames_received: u64,
    pub tiles_decoded: u64,
    pub bytes_transferred: u64,
    pub bytes_saved_by_compression: u64,
    pub input_events_sent: u64,
    pub gpu_commands_submitted: u64,
    pub shader_cache_hits: u64,
    pub shader_cache_misses: u64,
    pub audio_frames_played: u64,
    pub audio_underruns: u64,
    pub clipboard_syncs: u64,
    pub frame_latency: LatencySummary,
    pub input_latency: LatencySummary,
}

fn summarize(raw: &[u64]) -> LatencySummary {
    if raw.is_empty() {
        return LatencySummary::default();
    }
    let mut sorted = raw.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let pct = |p: f64| -> u64 {
        let idx = ((n as f64 - 1.0) * p).round() as usize;
        sorted[idx.min(n - 1)]
    };
    LatencySummary {
        samples: n,
        p50_us: pct(0.50),
        p95_us: pct(0.95),
        p99_us: pct(0.99),
        max_us: sorted[n - 1],
    }
}
