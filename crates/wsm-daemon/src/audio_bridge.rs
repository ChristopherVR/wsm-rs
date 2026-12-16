//! Host side of Orchard Audio: the microphone and speakers macOS uses.
//!
//! QEMU's emulated sound cards have no macOS driver. Instead the Orchard Audio plug-in inside
//! macOS (`scripts/orchard-audio`) exchanges PCM with orchard-agent, and this bridge keeps one
//! `audio_host` connection to the agent. It opens the host microphone only while a macOS app
//! is recording, and plays macOS output on the host's default speakers while macOS plays.
//!
//! Frames (both directions): `{u8 type, 0, 0, 0, u32 LE length}` then the payload.
//! `OUT_PCM` (1) is float32 stereo at 48 kHz from macOS, `IN_PCM` (2) float32 mono at 48 kHz
//! to macOS, and `STATE` (3) one byte from macOS: bit 0 recording, bit 1 playing.
//!
//! Everything runs on dedicated threads, never on the Tokio runtime.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, info, warn};

pub const SAMPLE_RATE: u32 = 48_000;
const MSG_OUT_PCM: u8 = 1;
const MSG_IN_PCM: u8 = 2;
const MSG_STATE: u8 = 3;
const MAX_FRAME: usize = 1 << 20;
/// Close the host microphone or speakers this long after macOS stopped using them.
const LINGER: Duration = Duration::from_millis(1500);

/// What the bridge may use on the host (`[devices] audio_input` / `audio_output`).
#[derive(Debug, Clone, Copy)]
pub struct AudioPolicy {
    pub microphone: bool,
    pub speakers: bool,
}

/// State shared with wsmd (idle detection) and the device threads.
#[derive(Default)]
pub struct AudioShared {
    recording: AtomicBool,
    playing: AtomicBool,
    /// Epoch milliseconds of the last STATE frame with any bit set.
    last_active_ms: AtomicU64,
    connected: AtomicBool,
}

impl AudioShared {
    /// macOS recorded or played audio within the last few seconds (keeps the VM awake).
    pub fn busy(&self) -> bool {
        let last = self.last_active_ms.load(Ordering::Relaxed);
        last != 0 && now_ms().saturating_sub(last) < 10_000
    }

    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Start the bridge thread. It reconnects to the agent for as long as wsmd runs.
pub fn spawn(agent_addr: String, token: String, policy: AudioPolicy) -> Arc<AudioShared> {
    let shared = Arc::new(AudioShared::default());
    let s = Arc::clone(&shared);
    let _ = std::thread::Builder::new()
        .name("wsm-audio".into())
        .spawn(move || run(&agent_addr, &token, policy, &s));
    shared
}

fn encode_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + payload.len());
    v.extend_from_slice(&[kind, 0, 0, 0]);
    v.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    v.extend_from_slice(payload);
    v
}

/// Incremental frame decoder.
#[derive(Default)]
struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    fn feed(&mut self, data: &[u8], mut on_frame: impl FnMut(u8, &[u8])) -> bool {
        self.buf.extend_from_slice(data);
        let mut off = 0;
        while self.buf.len() - off >= 8 {
            let len = u32::from_le_bytes(self.buf[off + 4..off + 8].try_into().unwrap()) as usize;
            if len > MAX_FRAME {
                return false;
            }
            if self.buf.len() - off < 8 + len {
                break;
            }
            on_frame(self.buf[off], &self.buf[off + 8..off + 8 + len]);
            off += 8 + len;
        }
        self.buf.drain(..off);
        true
    }
}

fn resolve(addr: &str) -> Option<SocketAddr> {
    addr.to_socket_addrs().ok()?.next()
}

fn connect(addr: &str, token: &str) -> std::io::Result<TcpStream> {
    let sa = resolve(addr).ok_or_else(|| std::io::Error::other(format!("cannot resolve {addr}")))?;
    let stream = TcpStream::connect_timeout(&sa, Duration::from_secs(3))?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let hello = serde_json::json!({"cmd": "audio_host", "token": token}).to_string() + "\n";
    (&stream).write_all(hello.as_bytes())?;
    // Read the reply line byte by byte so no binary data is buffered away.
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < 4096 {
        (&stream).read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
    }
    let reply: serde_json::Value = serde_json::from_slice(&line).unwrap_or_default();
    if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let err = reply.get("error").and_then(|v| v.as_str()).unwrap_or("no audio relay");
        return Err(std::io::Error::other(err.to_string()));
    }
    stream.set_read_timeout(None)?;
    Ok(stream)
}

fn run(addr: &str, token: &str, policy: AudioPolicy, shared: &Arc<AudioShared>) {
    let mut logged_unsupported = false;
    loop {
        match connect(addr, token) {
            Ok(stream) => {
                logged_unsupported = false;
                shared.connected.store(true, Ordering::Relaxed);
                debug!("audio bridge connected to orchard-agent");
                session(stream, policy, shared);
                shared.connected.store(false, Ordering::Relaxed);
                shared.recording.store(false, Ordering::Relaxed);
                shared.playing.store(false, Ordering::Relaxed);
            }
            Err(e) => {
                // Older agents answer `unknown command`: say so once, keep retrying quietly.
                if !logged_unsupported && e.kind() == std::io::ErrorKind::Other {
                    debug!(error = %e, "orchard-agent has no audio relay yet (run `wsm agent install`)");
                    logged_unsupported = true;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn session(stream: TcpStream, policy: AudioPolicy, shared: &Arc<AudioShared>) {
    let Ok(writer) = stream.try_clone() else { return };
    let writer = Arc::new(Mutex::new(writer));
    let alive = Arc::new(AtomicBool::new(true));
    let speaker = Arc::new(backend::SpeakerQueue::default());

    let mic_thread = policy.microphone.then(|| {
        let (writer, alive, shared) = (Arc::clone(&writer), Arc::clone(&alive), Arc::clone(shared));
        std::thread::Builder::new()
            .name("wsm-audio-mic".into())
            .spawn(move || device_loop(&alive, || shared.recording.load(Ordering::Relaxed), "microphone", || {
                let w = Arc::clone(&writer);
                let alive = Arc::clone(&alive);
                backend::Microphone::open(Box::new(move |mono48k: &[f32]| {
                    let bytes: Vec<u8> = mono48k.iter().flat_map(|s| s.to_le_bytes()).collect();
                    if w.lock().write_all(&encode_frame(MSG_IN_PCM, &bytes)).is_err() {
                        alive.store(false, Ordering::Relaxed);
                    }
                }))
            }))
            .ok()
    }).flatten();

    let spk_thread = policy.speakers.then(|| {
        let (alive, shared, queue) = (Arc::clone(&alive), Arc::clone(shared), Arc::clone(&speaker));
        std::thread::Builder::new()
            .name("wsm-audio-out".into())
            .spawn(move || device_loop(&alive, || shared.playing.load(Ordering::Relaxed), "speakers", || {
                queue.clear();
                backend::Speakers::open(Arc::clone(&queue))
            }))
            .ok()
    }).flatten();

    let mut reader = BufReader::with_capacity(65536, stream);
    let mut decoder = Decoder::default();
    while alive.load(Ordering::Relaxed) {
        let chunk = match reader.fill_buf() {
            Ok([]) | Err(_) => break,
            Ok(c) => c.to_vec(),
        };
        reader.consume(chunk.len());
        let ok = decoder.feed(&chunk, |kind, payload| match kind {
            MSG_STATE if !payload.is_empty() => {
                let bits = payload[0];
                shared.recording.store(bits & 1 != 0, Ordering::Relaxed);
                shared.playing.store(bits & 2 != 0, Ordering::Relaxed);
                if bits & 3 != 0 {
                    shared.last_active_ms.store(now_ms(), Ordering::Relaxed);
                }
            }
            MSG_OUT_PCM if policy.speakers => {
                let samples: Vec<f32> = payload
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect();
                speaker.push_stereo48k(&samples);
            }
            _ => {}
        });
        if !ok {
            warn!("audio bridge received a malformed frame; reconnecting");
            break;
        }
    }
    alive.store(false, Ordering::Relaxed);
    let _ = writer.lock().shutdown(std::net::Shutdown::Both);
    if let Some(t) = mic_thread {
        let _ = t.join();
    }
    if let Some(t) = spk_thread {
        let _ = t.join();
    }
}

/// Open a host device while `wanted()` holds (closing it `LINGER` after it stops), on this
/// thread, so platform stream objects never cross threads.
fn device_loop<D>(
    alive: &AtomicBool,
    wanted: impl Fn() -> bool,
    what: &str,
    open: impl Fn() -> anyhow::Result<D>,
) {
    let mut device: Option<D> = None;
    let mut last_wanted = Instant::now();
    let mut failed_at: Option<Instant> = None;
    while alive.load(Ordering::Relaxed) {
        if wanted() {
            last_wanted = Instant::now();
            if device.is_none() && failed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                match open() {
                    Ok(d) => {
                        info!("macOS is using the host {what}");
                        device = Some(d);
                        failed_at = None;
                    }
                    Err(e) => {
                        warn!(error = %e, "could not open the host {what}");
                        failed_at = Some(Instant::now());
                    }
                }
            }
        } else if device.is_some() && last_wanted.elapsed() > LINGER {
            device = None;
            info!("macOS stopped using the host {what}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Streaming linear resampler for interleaved audio.
pub struct Resampler {
    channels: usize,
    /// Input frames advanced per output frame.
    step: f64,
    pos: f64,
    prev: Vec<f32>,
}

impl Resampler {
    pub fn new(from_rate: u32, to_rate: u32, channels: usize) -> Self {
        Self { channels, step: from_rate as f64 / to_rate as f64, pos: 0.0, prev: vec![0.0; channels] }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        let n = (input.len() / ch) as isize;
        if n == 0 {
            return;
        }
        if (self.step - 1.0).abs() < f64::EPSILON {
            out.extend_from_slice(&input[..n as usize * ch]);
            return;
        }
        let frame = |k: isize, c: usize, prev: &[f32]| if k < 0 { prev[c] } else { input[k as usize * ch + c] };
        while (self.pos.floor() as isize) + 1 < n {
            let i = self.pos.floor() as isize;
            let f = (self.pos - i as f64) as f32;
            for c in 0..ch {
                let a = frame(i, c, &self.prev);
                let b = frame(i + 1, c, &self.prev);
                out.push(a + (b - a) * f);
            }
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev.copy_from_slice(&input[(n as usize - 1) * ch..n as usize * ch]);
    }
}

#[cfg(windows)]
mod backend {
    //! WASAPI through cpal, at the device's own format; Orchard resamples.
    use super::{Resampler, SAMPLE_RATE};
    use anyhow::{Context, Result, anyhow};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{SampleFormat, Stream};
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::Arc;

    pub type MicSink = Box<dyn FnMut(&[f32]) + Send>;

    pub struct Microphone(#[allow(dead_code)] Stream);

    impl Microphone {
        pub fn open(mut sink: MicSink) -> Result<Self> {
            let host = cpal::default_host();
            let dev = host.default_input_device().ok_or_else(|| anyhow!("no microphone on this PC"))?;
            let supported = dev.default_input_config().context("microphone format")?;
            let channels = supported.channels() as usize;
            let rate = supported.sample_rate().0;
            let format = supported.sample_format();
            let config = supported.config();
            let mut resampler = Resampler::new(rate, SAMPLE_RATE, 1);
            let mut mono = Vec::new();
            let mut out = Vec::new();
            let mut pending: Vec<f32> = Vec::new();
            let mut handle = move |samples: &mut dyn Iterator<Item = f32>| {
                mono.clear();
                let mut acc = 0.0f32;
                for (i, s) in samples.enumerate() {
                    acc += s;
                    if (i + 1) % channels == 0 {
                        mono.push(acc / channels as f32);
                        acc = 0.0;
                    }
                }
                out.clear();
                resampler.process(&mono, &mut out);
                pending.extend_from_slice(&out);
                // 10 ms chunks.
                while pending.len() >= 480 {
                    sink(&pending[..480]);
                    pending.drain(..480);
                }
            };
            let err = |e| tracing::warn!(error = %e, "microphone stream error");
            let stream = match format {
                SampleFormat::F32 => dev.build_input_stream(&config, move |d: &[f32], _| handle(&mut d.iter().copied()), err, None),
                SampleFormat::I16 => dev.build_input_stream(
                    &config,
                    move |d: &[i16], _| handle(&mut d.iter().map(|&s| s as f32 / 32768.0)),
                    err,
                    None,
                ),
                SampleFormat::I32 => dev.build_input_stream(
                    &config,
                    move |d: &[i32], _| handle(&mut d.iter().map(|&s| s as f32 / 2_147_483_648.0)),
                    err,
                    None,
                ),
                other => return Err(anyhow!("unsupported microphone sample format {other:?}")),
            }
            .context("open microphone")?;
            stream.play().context("start microphone")?;
            Ok(Self(stream))
        }
    }

    /// macOS output, already converted to the speaker's rate and channel count.
    #[derive(Default)]
    pub struct SpeakerQueue {
        inner: Mutex<QueueState>,
    }

    #[derive(Default)]
    struct QueueState {
        samples: VecDeque<f32>,
        rate: u32,
        channels: usize,
        resampler: Option<Resampler>,
        primed: bool,
    }

    impl SpeakerQueue {
        pub fn clear(&self) {
            let mut q = self.inner.lock();
            q.samples.clear();
            q.primed = false;
        }

        fn configure(&self, rate: u32, channels: usize) {
            let mut q = self.inner.lock();
            q.rate = rate;
            q.channels = channels;
            q.resampler = Some(Resampler::new(SAMPLE_RATE, rate, 2));
            q.samples.clear();
            q.primed = false;
        }

        pub fn push_stereo48k(&self, stereo: &[f32]) {
            let mut q = self.inner.lock();
            let QueueState { samples, rate, channels, resampler, .. } = &mut *q;
            let Some(r) = resampler.as_mut() else { return };
            let mut out = Vec::with_capacity(stereo.len() * (*rate as usize) / SAMPLE_RATE as usize + 8);
            r.process(stereo, &mut out);
            for f in out.chunks_exact(2) {
                for c in 0..*channels {
                    samples.push_back(if c < 2 { f[c] } else { 0.0 });
                }
            }
            // Keep at most 200 ms queued.
            let max = *rate as usize * *channels / 5;
            if samples.len() > max {
                let drop = samples.len() - max;
                samples.drain(..drop);
            }
        }

        fn pull(&self, out: &mut [f32]) {
            let mut q = self.inner.lock();
            // Start after 40 ms so network jitter does not crackle.
            let prime = q.rate as usize * q.channels / 25;
            if !q.primed && q.samples.len() >= prime {
                q.primed = true;
            }
            for s in out.iter_mut() {
                *s = if q.primed { q.samples.pop_front().unwrap_or(0.0) } else { 0.0 };
            }
            if q.samples.is_empty() {
                q.primed = false;
            }
        }
    }

    pub struct Speakers(#[allow(dead_code)] Stream);

    impl Speakers {
        pub fn open(queue: Arc<SpeakerQueue>) -> Result<Self> {
            let host = cpal::default_host();
            let dev = host.default_output_device().ok_or_else(|| anyhow!("no speakers on this PC"))?;
            let supported = dev.default_output_config().context("speaker format")?;
            let format = supported.sample_format();
            let config = supported.config();
            queue.configure(config.sample_rate.0, config.channels as usize);
            let err = |e| tracing::warn!(error = %e, "speaker stream error");
            let q = Arc::clone(&queue);
            let stream = match format {
                SampleFormat::F32 => dev.build_output_stream(&config, move |d: &mut [f32], _| q.pull(d), err, None),
                SampleFormat::I16 => {
                    let mut tmp = Vec::new();
                    dev.build_output_stream(
                        &config,
                        move |d: &mut [i16], _| {
                            tmp.resize(d.len(), 0.0);
                            q.pull(&mut tmp);
                            for (o, s) in d.iter_mut().zip(&tmp) {
                                *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                            }
                        },
                        err,
                        None,
                    )
                }
                other => return Err(anyhow!("unsupported speaker sample format {other:?}")),
            }
            .context("open speakers")?;
            stream.play().context("start speakers")?;
            Ok(Self(stream))
        }
    }
}

#[cfg(not(windows))]
mod backend {
    //! PulseAudio / PipeWire command-line clients (`parec`/`pacat`, else `pw-record`/`pw-play`),
    //! so wsmd needs no audio library at build or run time.
    use anyhow::{Result, anyhow};
    use parking_lot::Mutex;
    use std::io::{Read, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::Arc;

    pub type MicSink = Box<dyn FnMut(&[f32]) + Send>;

    fn spawn_first(candidates: &[(&str, &[&str])], stdin: bool) -> Result<Child> {
        let mut last = None;
        for (prog, args) in candidates {
            let mut cmd = Command::new(prog);
            cmd.args(*args).stderr(Stdio::null());
            if stdin {
                cmd.stdin(Stdio::piped()).stdout(Stdio::null());
            } else {
                cmd.stdin(Stdio::null()).stdout(Stdio::piped());
            }
            match cmd.spawn() {
                Ok(c) => return Ok(c),
                Err(e) => last = Some(format!("{prog}: {e}")),
            }
        }
        Err(anyhow!("no PulseAudio or PipeWire client found ({})", last.unwrap_or_default()))
    }

    pub struct Microphone(Child);

    impl Microphone {
        pub fn open(mut sink: MicSink) -> Result<Self> {
            let mut child = spawn_first(
                &[
                    ("parec", &["--raw", "--format=float32le", "--rate=48000", "--channels=1", "--latency-msec=20"]),
                    ("pw-record", &["--format", "f32", "--rate", "48000", "--channels", "1", "-"]),
                ],
                false,
            )?;
            let mut out = child.stdout.take().ok_or_else(|| anyhow!("no microphone pipe"))?;
            std::thread::spawn(move || {
                let mut buf = [0u8; 1920];
                let mut samples = Vec::with_capacity(480);
                while out.read_exact(&mut buf).is_ok() {
                    samples.clear();
                    samples.extend(buf.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                    sink(&samples);
                }
            });
            Ok(Self(child))
        }
    }

    impl Drop for Microphone {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[derive(Default)]
    pub struct SpeakerQueue {
        stdin: Mutex<Option<ChildStdin>>,
    }

    impl SpeakerQueue {
        pub fn clear(&self) {}

        pub fn push_stereo48k(&self, stereo: &[f32]) {
            let mut guard = self.stdin.lock();
            if let Some(pipe) = guard.as_mut() {
                let bytes: Vec<u8> = stereo.iter().flat_map(|s| s.to_le_bytes()).collect();
                if pipe.write_all(&bytes).is_err() {
                    *guard = None;
                }
            }
        }
    }

    pub struct Speakers(Child, Arc<SpeakerQueue>);

    impl Speakers {
        pub fn open(queue: Arc<SpeakerQueue>) -> Result<Self> {
            let mut child = spawn_first(
                &[
                    ("pacat", &["--playback", "--raw", "--format=float32le", "--rate=48000", "--channels=2", "--latency-msec=60"]),
                    ("pw-play", &["--format", "f32", "--rate", "48000", "--channels", "2", "-"]),
                ],
                true,
            )?;
            *queue.stdin.lock() = child.stdin.take();
            Ok(Self(child, queue))
        }
    }

    impl Drop for Speakers {
        fn drop(&mut self) {
            *self.1.stdin.lock() = None;
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_split_frames() {
        let mut d = Decoder::default();
        let a = encode_frame(MSG_STATE, &[1]);
        let b = encode_frame(MSG_OUT_PCM, &[0u8; 16]);
        let all: Vec<u8> = a.iter().chain(b.iter()).copied().collect();
        let mut seen = Vec::new();
        for chunk in all.chunks(3) {
            assert!(d.feed(chunk, |k, p| seen.push((k, p.len()))));
        }
        assert_eq!(seen, vec![(MSG_STATE, 1), (MSG_OUT_PCM, 16)]);
    }

    #[test]
    fn decoder_rejects_oversized_frames() {
        let mut d = Decoder::default();
        let mut bad = vec![MSG_OUT_PCM, 0, 0, 0];
        bad.extend_from_slice(&(MAX_FRAME as u32 + 1).to_le_bytes());
        assert!(!d.feed(&bad, |_, _| {}));
    }

    #[test]
    fn resampler_keeps_length_ratio_across_chunks() {
        let mut r = Resampler::new(44_100, 48_000, 1);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&[0.5; 441], &mut out);
        }
        let expected = 44_100.0 * 48_000.0 / 44_100.0;
        assert!((out.len() as f64 - expected).abs() < 4.0, "{}", out.len());
        assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-6 || *s < 0.5));
    }

    #[test]
    fn resampler_interpolates_stereo() {
        let mut r = Resampler::new(24_000, 48_000, 2);
        let mut out = Vec::new();
        r.process(&[0.0, 1.0, 1.0, 0.0, 2.0, -1.0], &mut out);
        assert_eq!(&out[..6], &[0.0, 1.0, 0.5, 0.5, 1.0, 0.0]);
    }

    #[test]
    fn busy_follows_recent_activity() {
        let s = AudioShared::default();
        assert!(!s.busy());
        s.last_active_ms.store(now_ms(), Ordering::Relaxed);
        assert!(s.busy());
    }
}
