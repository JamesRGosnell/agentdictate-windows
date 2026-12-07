//! Native Windows recording and one-shot clipboard delivery.
use crate::{CapturedRecording, RecordingController};
use agentdictate_core::{ClientCommand, JobId, Settings};
use agentdictate_runtime::{
    Deliverer, DeliveryDisposition, ExternalError, FocusedWindow, IpcClient, Recorder, RecordingJob,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY, TokenIntegrityLevel,
    },
    System::Threading::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

type Reply<T> = mpsc::SyncSender<Result<T, ExternalError>>;
enum AudioCommand {
    Start(JobId, PathBuf, String, Reply<()>),
    Finish(JobId, Reply<CapturedRecording>),
}
#[path = "clipboard.rs"]
mod clipboard;
#[path = "ducking.rs"]
mod ducking;
use clipboard::Clipboard as _;

const TARGET_SAMPLE_RATE: u32 = 16_000;
/// Power-of-two capacity (~5.46 s at 48 kHz) so OS/disk hiccups never drop audio.
const RING_CAPACITY: usize = 262_144;
const RING_MASK: usize = RING_CAPACITY - 1;
/// Cutoff below the 8 kHz Nyquist limit of 16 kHz output, suppressing high-frequency
/// room noise and sibilants before downsampling.
const ANTI_ALIAS_CUTOFF_HZ: f64 = 7_200.0;
/// ~60 Hz cadence for live waveform bin updates pushed straight to the overlay pipe.
const WAVEFORM_PUSH_INTERVAL: Duration = Duration::from_millis(16);

pub(crate) type WaveformSink =
    Arc<dyn Fn([f32; agentdictate_ui::WAVEFORM_SOURCE_BIN_COUNT]) + Send + Sync>;

/// Returns sorted, deduplicated Windows audio input device names for Settings.
#[must_use]
pub fn available_input_devices() -> Vec<String> {
    let Ok(devices) = cpal::default_host().input_devices() else {
        return Vec::new();
    };
    let mut names: Vec<String> = devices
        .filter_map(|device| device.name().ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_unstable_by_key(|name| name.to_ascii_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// Lock-free, allocation-free, zero-`unsafe` single-producer single-consumer
/// audio ring buffer separating the real-time WASAPI callback from disk I/O.
struct SampleRing {
    slots: Box<[AtomicU32]>,
    write: AtomicUsize,
    read: AtomicUsize,
    dropped: AtomicU64,
    closed: AtomicBool,
}

impl SampleRing {
    fn new() -> Self {
        let slots = (0..RING_CAPACITY)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            slots,
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    fn push(&self, sample: f32) {
        self.push_batch(std::iter::once(sample));
    }

    /// Commits an entire callback batch with a single `Release` store on `write`.
    fn push_batch(&self, samples: impl IntoIterator<Item = f32>) -> usize {
        let mut write = self.write.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        let mut written = 0usize;
        let mut overflow = 0u64;
        for sample in samples {
            if write.wrapping_sub(read) >= RING_CAPACITY {
                overflow += 1;
                continue;
            }
            self.slots[write & RING_MASK].store(sample.to_bits(), Ordering::Relaxed);
            write = write.wrapping_add(1);
            written += 1;
        }
        if written > 0 {
            self.write.store(write, Ordering::Release);
        }
        if overflow > 0 {
            self.dropped.fetch_add(overflow, Ordering::Relaxed);
        }
        written
    }

    fn pop_into(&self, out: &mut Vec<f32>) -> usize {
        let mut read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        let available = write.wrapping_sub(read);
        if available == 0 {
            return 0;
        }
        out.clear();
        out.reserve(available);
        for _ in 0..available {
            let bits = self.slots[read & RING_MASK].load(Ordering::Relaxed);
            out.push(f32::from_bits(bits));
            read = read.wrapping_add(1);
        }
        self.read.store(read, Ordering::Release);
        available
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// 2nd-order Butterworth low-pass biquad (Direct Form II Transposed).
#[derive(Clone, Copy, Debug)]
struct BiquadLowPass {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl BiquadLowPass {
    fn new(sample_rate: u32, cutoff_hz: f64, q: f64) -> Self {
        let omega = std::f64::consts::TAU * cutoff_hz / f64::from(sample_rate);
        let (sin_w, cos_w) = omega.sin_cos();
        let alpha = sin_w / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w) * 0.5) / a0,
            b1: (1.0 - cos_w) / a0,
            b2: ((1.0 - cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        // Non-finite samples from a glitchy audio driver would otherwise latch
        // the recursive biquad state into NaN for the rest of the recording.
        let x = if input.is_finite() {
            f64::from(input)
        } else {
            0.0
        };
        let y = self.b0 * x + self.z1;
        let mut z1 = self.b1 * x - self.a1 * y + self.z2;
        let mut z2 = self.b2 * x - self.a2 * y;
        // Flush near-zero values to avoid subnormal slowdown on quiet passages.
        if z1.abs() < 1e-18 {
            z1 = 0.0;
        }
        if z2.abs() < 1e-18 {
            z2 = 0.0;
        }
        self.z1 = z1;
        self.z2 = z2;
        y as f32
    }
}

/// 4th-order Butterworth anti-aliasing low-pass filter (two cascaded biquads,
/// -24 dB/oct rolloff) active whenever downsampling from above 16 kHz.
struct AntiAliasFilter {
    stages: Option<[BiquadLowPass; 2]>,
}

impl AntiAliasFilter {
    fn for_input_rate(input_rate: u32) -> Self {
        if input_rate <= TARGET_SAMPLE_RATE {
            return Self { stages: None };
        }
        // Standard 4th-order Butterworth Q values: 1/(2 cos(pi/8)) and 1/(2 cos(3 pi/8)).
        let cutoff = ANTI_ALIAS_CUTOFF_HZ.min(f64::from(input_rate) * 0.45);
        Self {
            stages: Some([
                BiquadLowPass::new(input_rate, cutoff, 0.541_196_100_146_197),
                BiquadLowPass::new(input_rate, cutoff, 1.306_562_964_876_376_6),
            ]),
        }
    }

    #[inline]
    fn process(&mut self, sample: f32) -> f32 {
        let Some([first, second]) = self.stages.as_mut() else {
            return sample;
        };
        second.process(first.process(sample))
    }
}

pub struct SystemRecordingController {
    commands: mpsc::Sender<AudioCommand>,
    settings: Settings,
    ducker: ducking::PlaybackDucker,
    waveform_sink: Arc<Mutex<Option<WaveformSink>>>,
}
struct Capture {
    stream: cpal::Stream,
    ring: Arc<SampleRing>,
    stream_error: Arc<Mutex<Option<String>>>,
    writer_thread: Option<std::thread::JoinHandle<Result<u64, ExternalError>>>,
    id: JobId,
}
/// Fixed rolling window of the most recent 16 kHz output samples (~176 ms)
/// used to compute 44 waveform bins in-memory without re-reading the WAV file.
struct WaveformWindow {
    samples: Box<[f32]>,
    cursor: usize,
    filled: usize,
}
impl WaveformWindow {
    fn new() -> Self {
        Self {
            samples: vec![0.0; agentdictate_ui::WAVEFORM_WINDOW_SAMPLES].into_boxed_slice(),
            cursor: 0,
            filled: 0,
        }
    }

    #[inline]
    fn push(&mut self, sample: f32) {
        self.samples[self.cursor] = sample;
        self.cursor = (self.cursor + 1) % self.samples.len();
        if self.filled < self.samples.len() {
            self.filled += 1;
        }
    }

    fn copy_chronological(&self, out: &mut Vec<f32>) {
        out.clear();
        if self.filled == 0 {
            return;
        }
        if self.filled < self.samples.len() {
            out.extend_from_slice(&self.samples[..self.filled]);
        } else {
            out.extend_from_slice(&self.samples[self.cursor..]);
            out.extend_from_slice(&self.samples[..self.cursor]);
        }
    }
}
struct AudioWriter {
    writer: Option<hound::WavWriter<BufWriter<File>>>,
    samples: u64,
    rate: u32,
    filter: AntiAliasFilter,
    source_index: u64,
    next_output: f64,
    previous: f32,
    ready: Option<Reply<()>>,
    waveform: WaveformWindow,
}
impl AudioWriter {
    fn new(writer: hound::WavWriter<BufWriter<File>>, rate: u32, ready: Option<Reply<()>>) -> Self {
        Self {
            writer: Some(writer),
            samples: 0,
            rate,
            filter: AntiAliasFilter::for_input_rate(rate),
            source_index: 0,
            next_output: 0.,
            previous: 0.,
            ready,
            waveform: WaveformWindow::new(),
        }
    }

    fn frame(&mut self, sample: f32) -> Result<(), hound::Error> {
        let filtered = self.filter.process(sample);
        let index = self.source_index as f64;
        while self.next_output <= index {
            let fraction = (self.next_output - (index - 1.)).clamp(0., 1.) as f32;
            let interpolated =
                (self.previous + (filtered - self.previous) * fraction).clamp(-1., 1.);
            self.waveform.push(interpolated);
            self.writer
                .as_mut()
                .expect("active WAV writer")
                .write_sample((interpolated * 32767.).round() as i16)?;
            self.samples += 1;
            self.next_output += f64::from(self.rate) / f64::from(TARGET_SAMPLE_RATE);
        }
        self.previous = filtered;
        self.source_index += 1;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), hound::Error> {
        self.writer.as_mut().expect("active WAV writer").flush()?;
        if self.samples > 0
            && let Some(ready) = self.ready.take()
        {
            let _ = ready.try_send(Ok(()));
        }
        Ok(())
    }

    fn finalize(mut self) -> Result<u64, hound::Error> {
        if let Some(writer) = self.writer.take() {
            writer.finalize()?;
        }
        Ok(self.samples)
    }
}
fn audio_error(runtime: &Path, id: JobId, message: &str) {
    tracing::error!(%id,%message,"Windows audio capture failed");
    if let Ok((mut client, _)) = IpcClient::connect(runtime) {
        let _ = client.send(ClientCommand::recorder_exited(1_000_001, id));
    }
}
struct BuildStreamArgs {
    ring: Arc<SampleRing>,
    stream_error: Arc<Mutex<Option<String>>>,
    startup_aborted: Arc<AtomicBool>,
    writer_thread: std::thread::Thread,
    runtime: PathBuf,
    id: JobId,
}

fn build_stream<T: cpal::SizedSample + cpal::Sample + Send + 'static>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    args: BuildStreamArgs,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    f32: cpal::FromSample<T>,
{
    let BuildStreamArgs {
        ring,
        stream_error,
        startup_aborted,
        writer_thread,
        runtime,
        id,
    } = args;
    let channels = config.channels as usize;
    let error_ring = Arc::clone(&ring);
    let error_writer = writer_thread.clone();
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            if ring.is_closed() {
                return;
            }
            // Real-time audio callback: strictly lock-free, no allocations, no disk I/O.
            let written = ring.push_batch(data.chunks_exact(channels).map(|frame| {
                frame
                    .iter()
                    .map(|sample| sample.to_sample::<f32>())
                    .sum::<f32>()
                    / channels as f32
            }));
            if written > 0 {
                writer_thread.unpark();
            }
        },
        move |error| {
            let message = error.to_string();
            let first_error = stream_error
                .lock()
                .map(|mut slot| {
                    if slot.is_none() {
                        *slot = Some(message.clone());
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            error_ring.close();
            error_writer.unpark();
            if first_error && !startup_aborted.load(Ordering::Acquire) {
                let runtime = runtime.clone();
                std::thread::spawn(move || audio_error(&runtime, id, &message));
            }
        },
        None,
    )
}
fn select_input_device(preferred: &str) -> Result<cpal::Device, ExternalError> {
    let host = cpal::default_host();
    let preferred = preferred.trim();
    if !preferred.is_empty()
        && let Ok(devices) = host.input_devices()
    {
        for device in devices {
            if device
                .name()
                .ok()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case(preferred))
            {
                return Ok(device);
            }
        }
        tracing::warn!(
            input_device = %preferred,
            "configured microphone was not found; falling back to Windows default microphone"
        );
    }
    host.default_input_device().ok_or_else(|| {
        ExternalError::new("No default microphone is available. Check Windows microphone settings.")
    })
}

struct WavWriterConfig {
    writer: hound::WavWriter<BufWriter<File>>,
    sample_rate: u32,
    ready: Option<Reply<()>>,
    ring: Arc<SampleRing>,
    stream_error: Arc<Mutex<Option<String>>>,
    startup_aborted: Arc<AtomicBool>,
    waveform_sink: Option<WaveformSink>,
    runtime: PathBuf,
    id: JobId,
}

fn spawn_wav_writer_thread(
    config: WavWriterConfig,
) -> Result<std::thread::JoinHandle<Result<u64, ExternalError>>, ExternalError> {
    let WavWriterConfig {
        writer,
        sample_rate,
        ready,
        ring,
        stream_error,
        startup_aborted,
        waveform_sink,
        runtime,
        id,
    } = config;
    std::thread::Builder::new()
        .name("agentdictate-wav-writer".into())
        .spawn(move || {
            let mut audio_writer = AudioWriter::new(writer, sample_rate, ready);
            let mut batch = Vec::with_capacity(4096);
            let mut waveform_scratch = Vec::with_capacity(agentdictate_ui::WAVEFORM_WINDOW_SAMPLES);
            let mut last_waveform_push: Option<Instant> = None;
            let mut logged_drops = false;
            loop {
                let popped = ring.pop_into(&mut batch);
                if popped > 0 {
                    if !logged_drops {
                        let dropped = ring.dropped();
                        if dropped > 0 {
                            logged_drops = true;
                            tracing::warn!(
                                %id,
                                dropped,
                                "audio ring buffer overflowed while writer caught up"
                            );
                        }
                    }
                    for &sample in &batch {
                        if let Err(error) = audio_writer.frame(sample) {
                            let message = error.to_string();
                            if let Some(ready) = audio_writer.ready.take() {
                                let _ = ready.try_send(Err(ExternalError::new(message.clone())));
                            }
                            ring.close();
                            // Notify the daemon on a separate thread so its recorder.finish()
                            // does not deadlock waiting to join this writer thread.
                            let notify_runtime = runtime.clone();
                            let notify_message = message.clone();
                            std::thread::spawn(move || {
                                audio_error(&notify_runtime, id, &notify_message)
                            });
                            return Err(ExternalError::new(message));
                        }
                    }
                    if let Some(sink) = &waveform_sink
                        && last_waveform_push
                            .is_none_or(|sent| sent.elapsed() >= WAVEFORM_PUSH_INTERVAL)
                    {
                        audio_writer
                            .waveform
                            .copy_chronological(&mut waveform_scratch);
                        sink(agentdictate_ui::waveform_bins_from_f32(&waveform_scratch));
                        last_waveform_push = Some(Instant::now());
                    }
                    // Flush every drained WASAPI batch (~10 ms) off the real-time
                    // callback so live transcription stays real-time and crash-safe.
                    if let Err(error) = audio_writer.flush() {
                        let message = error.to_string();
                        if let Some(ready) = audio_writer.ready.take() {
                            let _ = ready.try_send(Err(ExternalError::new(message.clone())));
                        }
                        ring.close();
                        let notify_runtime = runtime.clone();
                        let notify_message = message.clone();
                        std::thread::spawn(move || {
                            audio_error(&notify_runtime, id, &notify_message)
                        });
                        return Err(ExternalError::new(message));
                    }
                    continue;
                }
                if ring.is_closed() {
                    // Drain any final batch pushed right before `close()` so the
                    // last ~10 ms of speech is never dropped at stop.
                    if ring.pop_into(&mut batch) > 0 {
                        for &sample in &batch {
                            if let Err(error) = audio_writer.frame(sample) {
                                let message = error.to_string();
                                if !startup_aborted.load(Ordering::Acquire) {
                                    if let Some(ready) = audio_writer.ready.take() {
                                        let _ = ready
                                            .try_send(Err(ExternalError::new(message.clone())));
                                    }
                                    let notify_runtime = runtime.clone();
                                    let notify_message = message.clone();
                                    std::thread::spawn(move || {
                                        audio_error(&notify_runtime, id, &notify_message)
                                    });
                                }
                                return Err(ExternalError::new(message));
                            }
                        }
                    }
                    break;
                }
                std::thread::park_timeout(Duration::from_millis(5));
            }
            if let Some(message) = stream_error.lock().ok().and_then(|slot| slot.clone()) {
                if !startup_aborted.load(Ordering::Acquire)
                    && let Some(ready) = audio_writer.ready.take()
                {
                    let _ = ready.try_send(Err(ExternalError::new(message.clone())));
                }
                return Err(ExternalError::new(message));
            }
            if !startup_aborted.load(Ordering::Acquire)
                && let Some(ready) = audio_writer.ready.take()
            {
                let _ = ready.try_send(Err(ExternalError::new(
                    "The microphone did not capture any audio.",
                )));
            }
            let dropped = ring.dropped();
            if dropped > 0 {
                tracing::warn!(%id, dropped, "dropped audio samples while writer caught up");
            }
            audio_writer
                .finalize()
                .map_err(|e| ExternalError::new(e.to_string()))
        })
        .map_err(|e| ExternalError::new(e.to_string()))
}

fn start_capture_on_device(
    device: &cpal::Device,
    id: JobId,
    path: &Path,
    ready: Reply<()>,
    waveform_sink: Option<WaveformSink>,
    runtime: PathBuf,
) -> Result<Capture, ExternalError> {
    let supported = device
        .default_input_config()
        .map_err(|e| ExternalError::new(e.to_string()))?;
    let format = supported.sample_format();
    if !matches!(
        format,
        cpal::SampleFormat::F32
            | cpal::SampleFormat::I16
            | cpal::SampleFormat::U16
            | cpal::SampleFormat::I32
    ) {
        return Err(ExternalError::new(format!(
            "Unsupported microphone sample format: {format}"
        )));
    }
    let config: cpal::StreamConfig = supported.into();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ExternalError::new(e.to_string()))?;
    }
    let writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate: TARGET_SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .map_err(|e| ExternalError::new(e.to_string()))?;
    let ring = Arc::new(SampleRing::new());
    let stream_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let startup_aborted = Arc::new(AtomicBool::new(false));
    let sample_rate = config.sample_rate.0;
    let writer_thread = spawn_wav_writer_thread(WavWriterConfig {
        writer,
        sample_rate,
        ready: Some(ready),
        ring: Arc::clone(&ring),
        stream_error: Arc::clone(&stream_error),
        startup_aborted: Arc::clone(&startup_aborted),
        waveform_sink,
        runtime: runtime.clone(),
        id,
    })?;
    let build_args = BuildStreamArgs {
        ring: Arc::clone(&ring),
        stream_error: Arc::clone(&stream_error),
        startup_aborted: Arc::clone(&startup_aborted),
        writer_thread: writer_thread.thread().clone(),
        runtime,
        id,
    };
    let stream_result = match format {
        cpal::SampleFormat::F32 => build_stream::<f32>(device, &config, build_args),
        cpal::SampleFormat::I16 => build_stream::<i16>(device, &config, build_args),
        cpal::SampleFormat::U16 => build_stream::<u16>(device, &config, build_args),
        cpal::SampleFormat::I32 => build_stream::<i32>(device, &config, build_args),
        _ => unreachable!("checked above"),
    };
    let stream = match stream_result {
        Ok(stream) => stream,
        Err(error) => {
            startup_aborted.store(true, Ordering::Release);
            ring.close();
            writer_thread.thread().unpark();
            let _ = writer_thread.join();
            return Err(ExternalError::new(error.to_string()));
        }
    };
    if let Err(error) = stream.play() {
        startup_aborted.store(true, Ordering::Release);
        drop(stream);
        ring.close();
        writer_thread.thread().unpark();
        let _ = writer_thread.join();
        return Err(ExternalError::new(error.to_string()));
    }
    Ok(Capture {
        stream,
        ring,
        stream_error,
        writer_thread: Some(writer_thread),
        id,
    })
}

fn start_capture(
    id: JobId,
    path: PathBuf,
    input_device: String,
    ready: Reply<()>,
    waveform_sink: Option<WaveformSink>,
    runtime: PathBuf,
    cached_device: &mut Option<(String, cpal::Device)>,
) -> Result<Capture, ExternalError> {
    let preferred = input_device.trim();
    if preferred.is_empty() {
        *cached_device = None;
        let device = select_input_device("")?;
        return start_capture_on_device(&device, id, &path, ready, waveform_sink, runtime);
    }
    if let Some((cached_name, device)) = cached_device.as_ref()
        && cached_name.eq_ignore_ascii_case(preferred)
    {
        // Isolate the cached-device attempt on its own ready channel so a
        // stale stream failure cannot fill `ready` before the fallback retry.
        let (attempt_reply, attempt_ready) = mpsc::sync_channel(1);
        match start_capture_on_device(
            device,
            id,
            &path,
            attempt_reply,
            waveform_sink.clone(),
            runtime.clone(),
        ) {
            Ok(capture) => {
                let ready_slot = Arc::new(Mutex::new(Some(attempt_ready)));
                let worker_slot = Arc::clone(&ready_slot);
                let forward_ready = ready.clone();
                if let Err(error) = std::thread::Builder::new()
                    .name("agentdictate-ready-forward".into())
                    .spawn(move || {
                        if let Some(rx) = worker_slot.lock().ok().and_then(|mut s| s.take())
                            && let Ok(outcome) = rx.recv()
                        {
                            let _ = forward_ready.try_send(outcome);
                        }
                    })
                {
                    tracing::warn!(%error, "could not spawn ready forwarder; forwarding inline");
                    if let Some(rx) = ready_slot.lock().ok().and_then(|mut s| s.take()) {
                        let _ = ready.try_send(
                            rx.recv_timeout(Duration::from_secs(2))
                                .unwrap_or_else(|e| Err(ExternalError::new(e.to_string()))),
                        );
                    }
                }
                return Ok(capture);
            }
            Err(error) => {
                tracing::debug!(
                    input_device = %preferred,
                    %error,
                    "cached microphone handle failed; re-enumerating input devices"
                );
                *cached_device = None;
            }
        }
    }
    let device = select_input_device(preferred)?;
    let capture = start_capture_on_device(&device, id, &path, ready, waveform_sink, runtime)?;
    if device
        .name()
        .ok()
        .is_some_and(|name| name.trim().eq_ignore_ascii_case(preferred))
    {
        *cached_device = Some((preferred.to_owned(), device));
    }
    Ok(capture)
}
fn finish_capture(
    mut capture: Capture,
    stream_reaper: &mpsc::Sender<cpal::Stream>,
) -> Result<CapturedRecording, ExternalError> {
    // Close the ring first so the WASAPI callback immediately stops pushing,
    // then drain and finalize the WAV (< 1 ms) before handing `cpal::Stream`
    // teardown (`IAudioClient::Release`, 140-296 ms) to the background reaper.
    capture.ring.close();
    let handle = capture
        .writer_thread
        .take()
        .ok_or_else(|| ExternalError::new("audio writer thread missing"))?;
    handle.thread().unpark();
    let samples_result = handle
        .join()
        .map_err(|_| ExternalError::new("audio writer thread panicked"))?;
    let _ = capture.stream.pause();
    if stream_reaper.send(capture.stream).is_err() {
        // Reaper exited during shutdown; stream drops inline here.
    }
    let samples = samples_result?;
    if let Some(failure) = capture
        .stream_error
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
    {
        return Err(ExternalError::new(failure));
    }
    if samples == 0 {
        return Err(ExternalError::new(
            "The microphone did not capture any audio.",
        ));
    }
    Ok(CapturedRecording {
        duration_seconds: samples as f64 / f64::from(TARGET_SAMPLE_RATE),
    })
}
impl SystemRecordingController {
    pub fn for_system(settings: &Settings, runtime: &Path) -> Self {
        let (commands, incoming) = mpsc::channel();
        let (reaper_tx, reaper_rx) = mpsc::channel::<cpal::Stream>();
        let ducker = ducking::PlaybackDucker::new(runtime.join("ducking.json"));
        let waveform_sink: Arc<Mutex<Option<WaveformSink>>> = Arc::new(Mutex::new(None));
        let worker_waveform_sink = Arc::clone(&waveform_sink);
        let runtime = runtime.to_owned();
        std::thread::Builder::new()
            .name("agentdictate-stream-reaper".into())
            .spawn(move || {
                while let Ok(stream) = reaper_rx.recv() {
                    drop(stream);
                }
            })
            .expect("Windows audio stream reaper thread should start");
        std::thread::Builder::new()
            .name("agentdictate-wasapi".into())
            .spawn(move || {
                let mut active: Option<Capture> = None;
                let mut cached_device: Option<(String, cpal::Device)> = None;
                while let Ok(command) = incoming.recv() {
                    match command {
                        AudioCommand::Start(id, path, input_device, reply) => {
                            if active.is_some() {
                                let _ = reply
                                    .try_send(Err(ExternalError::new("recording already active")));
                                continue;
                            }
                            let sink = worker_waveform_sink
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clone();
                            match start_capture(
                                id,
                                path,
                                input_device,
                                reply.clone(),
                                sink,
                                runtime.clone(),
                                &mut cached_device,
                            ) {
                                Ok(capture) => active = Some(capture),
                                Err(error) => {
                                    let _ = reply.try_send(Err(error));
                                }
                            }
                        }
                        AudioCommand::Finish(id, reply) => {
                            let result = if active.as_ref().is_some_and(|capture| capture.id == id)
                            {
                                finish_capture(active.take().unwrap(), &reaper_tx)
                            } else {
                                Err(ExternalError::new("recording is not active"))
                            };
                            let _ = reply.try_send(result);
                        }
                    }
                }
                if let Some(capture) = active {
                    let _ = finish_capture(capture, &reaper_tx);
                }
            })
            .expect("Windows audio owner thread should start");
        Self {
            commands,
            settings: settings.clone(),
            ducker,
            waveform_sink,
        }
    }

    pub(crate) fn set_waveform_sink(&self, sink: WaveformSink) {
        *self
            .waveform_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sink);
    }
    pub fn update_settings(&mut self, settings: &Settings) {
        self.settings = settings.clone();
        if !settings.audio_ducking_enabled {
            self.ducker.restore();
        }
    }
}
impl Recorder for SystemRecordingController {
    fn start(&mut self, job: &RecordingJob) -> Result<(), ExternalError> {
        self.ducker.duck(&self.settings);
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send(AudioCommand::Start(
                job.id,
                job.audio_path.clone(),
                self.settings.input_device.clone(),
                reply,
            ))
            .map_err(|e| ExternalError::new(e.to_string()))?;
        let outcome = result.recv_timeout(Duration::from_secs(10));
        drop(result);
        match outcome {
            Ok(Ok(())) => Ok(()),
            outcome => {
                let error = match outcome {
                    Ok(Err(e)) => e,
                    Err(e) => ExternalError::new(e.to_string()),
                    Ok(Ok(())) => unreachable!(),
                };
                let _ = self.finish(job);
                Err(error)
            }
        }
    }
    fn abort_start(&mut self, job: &RecordingJob) -> Result<(), ExternalError> {
        self.finish(job).map(|_| ())
    }
}
impl RecordingController for SystemRecordingController {
    fn finish(&mut self, job: &RecordingJob) -> Result<CapturedRecording, ExternalError> {
        self.ducker.restore();
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send(AudioCommand::Finish(job.id, reply))
            .map_err(|e| ExternalError::new(e.to_string()))?;
        result
            .recv_timeout(Duration::from_secs(10))
            .map_err(|e| ExternalError::new(e.to_string()))?
    }
}

pub struct SystemDeliverer {
    shortcut: String,
}

/// Runs in the Settings action worker before a recovery request reaches the daemon.
pub(crate) fn prepare_recovery_delivery() -> Result<(), ExternalError> {
    // SAFETY: only query the foreground HWND and its owning process. Minimize only
    // this UI process's window, never another application's destination window.
    let window = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    if window.is_null() || pid != std::process::id() {
        return Ok(());
    }
    if unsafe { ShowWindowAsync(window, SW_MINIMIZE) } == 0 {
        return Err(ExternalError::new(
            "Could not minimize AgentDictate. Use Copy and paste manually.",
        ));
    }
    wait_for_recovery_focus(
        || {
            let foreground = unsafe { GetForegroundWindow() };
            !foreground.is_null() && foreground != window
        },
        || std::thread::sleep(Duration::from_millis(10)),
    )
}

fn wait_for_recovery_focus(
    mut destination_ready: impl FnMut() -> bool,
    mut wait: impl FnMut(),
) -> Result<(), ExternalError> {
    // ShowWindowAsync posts to the UI thread; do not race it with the IPC request.
    for _ in 0..200 {
        if destination_ready() {
            return Ok(());
        }
        wait();
    }
    Err(ExternalError::new(
        "Focus the destination application, or use Copy and paste manually.",
    ))
}
impl SystemDeliverer {
    pub fn for_environment(shortcut: &str) -> Self {
        Self {
            shortcut: shortcut.into(),
        }
    }
    pub fn update_shortcut(&mut self, shortcut: &str) {
        self.shortcut = shortcut.into();
    }
    /// Leaves `text` on the clipboard for the user to paste.
    pub fn copy_text(&mut self, text: &str) -> Result<(), ExternalError> {
        clipboard::Win32Clipboard.write_text(text, false)
    }
}
fn paste_keys(shortcut: &str, class: &str) -> Vec<u16> {
    let shortcut = shortcut.to_ascii_lowercase();
    if shortcut.starts_with("terminal") || shortcut == "ctrl+shift+v" {
        return vec![VK_CONTROL, VK_SHIFT, 0x56];
    }
    if shortcut == "shift+insert"
        || (shortcut == "automatic" && class.eq_ignore_ascii_case("putty"))
    {
        return vec![VK_SHIFT, VK_INSERT];
    }
    if shortcut == "automatic" && class.eq_ignore_ascii_case("CASCADIA_HOSTING_WINDOW_CLASS") {
        return vec![VK_CONTROL, VK_SHIFT, 0x56];
    }
    vec![VK_CONTROL, 0x56]
}
fn key(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: agentdictate_linux::native_hotkey::SELF_INJECTION,
            },
        },
    }
}
/// Mandatory integrity level of a process, as far as we are allowed to see it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessIntegrity {
    Level(u32),
    /// The token could not be opened for query, which from a normal process
    /// means the target runs elevated.
    AccessDenied,
    Unknown,
}
const ELEVATED_PASTE_REASON: &str = "Can't paste into an administrator window; press Ctrl+V";
/// UIPI silently drops input sent to a higher-integrity window while
/// SendInput still reports success, so such a paste must not be attempted.
fn paste_blocked_by_integrity(target: ProcessIntegrity, ours: ProcessIntegrity) -> bool {
    match (target, ours) {
        (ProcessIntegrity::AccessDenied, _) => true,
        (ProcessIntegrity::Level(target), ProcessIntegrity::Level(ours)) => target > ours,
        _ => false,
    }
}
fn process_integrity(pid: Option<u32>) -> ProcessIntegrity {
    // SAFETY: every handle opened here is closed before returning, and the
    // token buffer is u32-aligned and sized by the first GetTokenInformation.
    unsafe {
        let process = match pid {
            None => GetCurrentProcess(),
            Some(pid) => OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid),
        };
        if process.is_null() {
            return if GetLastError() == ERROR_ACCESS_DENIED {
                ProcessIntegrity::AccessDenied
            } else {
                ProcessIntegrity::Unknown
            };
        }
        let mut token = std::ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0;
        let open_error = GetLastError();
        if pid.is_some() {
            CloseHandle(process);
        }
        if !opened {
            return if open_error == ERROR_ACCESS_DENIED {
                ProcessIntegrity::AccessDenied
            } else {
                ProcessIntegrity::Unknown
            };
        }
        let mut size = 0;
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            std::ptr::null_mut(),
            0,
            &mut size,
        );
        let mut buffer = vec![0u32; (size as usize).div_ceil(4).max(1)];
        let read = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 4) as u32,
            &mut size,
        ) != 0;
        let integrity = if read {
            let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
            let count = *GetSidSubAuthorityCount(label.Label.Sid);
            if count == 0 {
                ProcessIntegrity::Unknown
            } else {
                ProcessIntegrity::Level(*GetSidSubAuthority(label.Label.Sid, u32::from(count) - 1))
            }
        } else {
            ProcessIntegrity::Unknown
        };
        CloseHandle(token);
        integrity
    }
}
/// Whether a finished dictation may be pasted, or only copied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PasteDecision {
    Paste,
    CopyOnly,
}
/// A dictation is pasted only into the window it was stopped in. A delivery
/// without a stop window (a Recovery retry, or a focus that could not be
/// read at stop) pastes into the current window, as before.
fn paste_decision(stopped_in: Option<FocusedWindow>, now: Option<FocusedWindow>) -> PasteDecision {
    match stopped_in {
        None => PasteDecision::Paste,
        Some(stopped_in) if now == Some(stopped_in) => PasteDecision::Paste,
        Some(_) => PasteDecision::CopyOnly,
    }
}
/// Whether `pid` is this daemon or another AgentDictate executable.
fn process_is_ours(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    // SAFETY: the handle is checked for null, used only to read the image
    // path into a buffer of the length passed, and closed before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut name = vec![0u16; 32768];
        let mut len = name.len() as u32;
        let ours = QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut len) != 0
            && PathBuf::from(String::from_utf16_lossy(&name[..len as usize]))
                .file_name()
                .is_some_and(|name| {
                    name.eq_ignore_ascii_case("agentdictate.exe")
                        || name.eq_ignore_ascii_case("agentdictated.exe")
                });
        CloseHandle(process);
        ours
    }
}

fn foreground_window() -> Option<FocusedWindow> {
    // SAFETY: only queries the foreground HWND and its owning process id.
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let mut process_id = 0;
    unsafe { GetWindowThreadProcessId(window, &mut process_id) };
    Some(FocusedWindow {
        window: window as usize as u64,
        process_id,
    })
}
/// The text stays on the clipboard for the user to paste; the job counts
/// as delivered.
const COPIED_ONLY: DeliveryDisposition = DeliveryDisposition::Submitted {
    copied_to_clipboard: true,
    paste_triggered: false,
};
fn not_sent(copied_to_clipboard: bool, reason: impl Into<String>) -> DeliveryDisposition {
    DeliveryDisposition::NotSent {
        copied_to_clipboard,
        reason: reason.into(),
    }
}
impl SystemDeliverer {
    /// Copies the transcript without pasting because the focus left the
    /// window the dictation was stopped in.
    fn copy_after_focus_moved(&mut self, text: &str) -> DeliveryDisposition {
        tracing::info!("the focus moved since the stop; copied without pasting");
        match self.copy_text(text) {
            Ok(()) => COPIED_ONLY,
            Err(error) => not_sent(
                false,
                format!("Could not copy the text, so nothing was pasted: {error}"),
            ),
        }
    }
}
impl Deliverer for SystemDeliverer {
    fn deliver(&mut self, job: &RecordingJob) -> Result<DeliveryDisposition, ExternalError> {
        self.deliver_to(job, None)
    }
    fn focused_window(&mut self) -> Option<FocusedWindow> {
        // A stop from the tray menu or Settings focuses AgentDictate itself;
        // that is no paste target, so delivery uses the window focused then.
        foreground_window().filter(|focused| !process_is_ours(focused.process_id))
    }
    /// Pastes with one injected shortcut. Every failure before any key is
    /// injected is `NotSent`, so the text can be pasted again safely.
    fn deliver_to(
        &mut self,
        job: &RecordingJob,
        stopped_in: Option<FocusedWindow>,
    ) -> Result<DeliveryDisposition, ExternalError> {
        // Copying needs no released modifiers, so a moved focus is
        // honored before waiting for them.
        if paste_decision(stopped_in, foreground_window()) == PasteDecision::CopyOnly {
            return Ok(self.copy_after_focus_moved(&job.final_text));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        // Wait for physical modifiers to be released; never release the user's held keys.
        while [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
            .iter()
            .any(|vk| unsafe { GetAsyncKeyState(*vk as i32) } < 0)
        {
            if Instant::now() >= deadline {
                return Ok(not_sent(
                    false,
                    "Release shortcut modifiers before pasting; the transcript remains in Recovery",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let Some(focused) = foreground_window() else {
            return Ok(if stopped_in.is_some() {
                self.copy_after_focus_moved(&job.final_text)
            } else {
                not_sent(false, "No focused destination window")
            });
        };
        if paste_decision(stopped_in, Some(focused)) == PasteDecision::CopyOnly {
            return Ok(self.copy_after_focus_moved(&job.final_text));
        }
        let target = focused.window as usize as HWND;
        let pid = focused.process_id;
        if process_is_ours(pid) {
            return Ok(not_sent(
                false,
                "Focus the destination application before stopping dictation",
            ));
        }
        let elevated_target =
            paste_blocked_by_integrity(process_integrity(Some(pid)), process_integrity(None));
        if elevated_target {
            if let Err(error) = self.copy_text(&job.final_text) {
                return Ok(not_sent(
                    false,
                    format!("Could not copy the text, so nothing was pasted: {error}"),
                ));
            }
            tracing::info!(pid, "focused window is elevated; copied without pasting");
            return Ok(not_sent(true, ELEVATED_PASTE_REASON));
        }
        let shortcut = self.shortcut.clone();
        let staged =
            clipboard::paste_staged(&mut clipboard::Win32Clipboard, &job.final_text, || {
                send_paste_keys(target, &shortcut)
            });
        match staged {
            Ok((disposition, restore)) => {
                if let Some(staged) = restore {
                    clipboard::restore_later(staged);
                }
                Ok(disposition)
            }
            Err(error) => Ok(not_sent(
                false,
                format!("Could not copy the text, so nothing was pasted: {error}"),
            )),
        }
    }
}
/// Sends the paste shortcut to `target`, whose transcript is already on the
/// clipboard, unless the focus or held keys changed since it was chosen.
fn send_paste_keys(target: HWND, shortcut: &str) -> DeliveryDisposition {
    if unsafe { GetForegroundWindow() } != target
        || [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
            .iter()
            .any(|vk| unsafe { GetAsyncKeyState(*vk as i32) } < 0)
    {
        return not_sent(
            true,
            "Focus or held keys changed before pasting; the text is on the clipboard",
        );
    }
    let mut class = [0u16; 256];
    let size = unsafe { GetClassNameW(target, class.as_mut_ptr(), class.len() as i32) };
    let class = String::from_utf16_lossy(&class[..size.max(0) as usize]);
    let keys = paste_keys(shortcut, &class);
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|vk| key(*vk, false))
        .chain(keys.iter().rev().map(|vk| key(*vk, true)))
        .collect();
    let count = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if count == 0 {
        return not_sent(
            true,
            format!(
                "Windows refused the paste keys; the text is on the clipboard: {}",
                std::io::Error::last_os_error()
            ),
        );
    }
    if count != inputs.len() as u32 {
        // Balance our own partial injection, without retrying the paste itself.
        let release: Vec<INPUT> = keys.iter().rev().map(|vk| key(*vk, true)).collect();
        unsafe {
            SendInput(
                release.len() as u32,
                release.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
        return DeliveryDisposition::Ambiguous {
            copied_to_clipboard: true,
        };
    }
    DeliveryDisposition::Submitted {
        copied_to_clipboard: true,
        paste_triggered: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_waits_for_focus_handoff_and_bounds_a_failed_minimize() {
        let mut observations = 0;
        let mut waits = 0;
        wait_for_recovery_focus(
            || {
                observations += 1;
                observations == 4
            },
            || waits += 1,
        )
        .unwrap();
        assert_eq!(waits, 3);
        waits = 0;
        assert!(wait_for_recovery_focus(|| false, || waits += 1).is_err());
        assert_eq!(waits, 200);
        wait_for_recovery_focus(
            || true,
            || panic!("already focused destination must not wait"),
        )
        .unwrap();
    }
    #[test]
    fn a_dictation_is_pasted_only_into_the_window_it_was_stopped_in() {
        use PasteDecision::{CopyOnly, Paste};
        let editor = FocusedWindow {
            window: 0x1234,
            process_id: 40,
        };
        let browser = FocusedWindow {
            window: 0x5678,
            process_id: 41,
        };
        // The handle was freed and reused by another process's window.
        let reused = FocusedWindow {
            window: 0x1234,
            process_id: 42,
        };
        for (stopped_in, now, expected) in [
            (Some(editor), Some(editor), Paste),
            (Some(editor), Some(browser), CopyOnly),
            (Some(editor), Some(reused), CopyOnly),
            // Nothing has the focus, so it surely left the stop window.
            (Some(editor), None, CopyOnly),
            // Recovery retries have no stop window and paste where focused.
            (None, Some(browser), Paste),
            (None, None, Paste),
        ] {
            assert_eq!(
                paste_decision(stopped_in, now),
                expected,
                "{stopped_in:?} -> {now:?}"
            );
        }
    }
    #[test]
    fn paste_is_skipped_only_for_a_higher_integrity_or_unreadable_target() {
        use ProcessIntegrity::{AccessDenied, Level, Unknown};
        const MEDIUM: u32 = 0x2000;
        const HIGH: u32 = 0x3000;
        assert!(paste_blocked_by_integrity(Level(HIGH), Level(MEDIUM)));
        assert!(paste_blocked_by_integrity(AccessDenied, Level(MEDIUM)));
        assert!(paste_blocked_by_integrity(AccessDenied, Unknown));
        assert!(!paste_blocked_by_integrity(Level(MEDIUM), Level(MEDIUM)));
        assert!(!paste_blocked_by_integrity(Level(MEDIUM), Level(HIGH)));
        assert!(!paste_blocked_by_integrity(Unknown, Level(MEDIUM)));
        assert!(!paste_blocked_by_integrity(Level(HIGH), Unknown));
    }
    #[test]
    fn agentdictate_itself_is_never_a_paste_target() {
        assert!(process_is_ours(std::process::id()));
        // Process id 4 is the System process: never ours, and unreadable.
        assert!(!process_is_ours(4));
    }
    #[test]
    fn own_process_integrity_is_readable_and_never_blocks_itself() {
        let ours = process_integrity(None);
        assert!(matches!(ours, ProcessIntegrity::Level(_)), "{ours:?}");
        assert_eq!(process_integrity(Some(std::process::id())), ours);
        assert!(!paste_blocked_by_integrity(ours, ours));
    }
    #[test]
    fn terminal_paste_uses_windows_application_conventions() {
        assert_eq!(
            paste_keys("Terminal (Ctrl+Shift+V)", "EDIT"),
            vec![VK_CONTROL, VK_SHIFT, 0x56]
        );
        assert_eq!(paste_keys("Automatic", "PuTTY"), vec![VK_SHIFT, VK_INSERT]);
        assert_eq!(
            paste_keys("Automatic", "CASCADIA_HOSTING_WINDOW_CLASS"),
            vec![VK_CONTROL, VK_SHIFT, 0x56]
        );
        assert_eq!(paste_keys("Standard", "PuTTY"), vec![VK_CONTROL, 0x56]);
    }
    #[test]
    fn resampling_emits_exactly_one_second_of_pcm_and_a_readable_wav() {
        for rate in [16000, 44100, 48000] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("resampled.wav");
            let writer = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: 16000,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            let mut state = AudioWriter::new(writer, rate, None);
            for i in 0..rate {
                state
                    .frame((i as f32 * 440. * std::f32::consts::TAU / rate as f32).sin() * 0.5)
                    .unwrap();
            }
            state.flush().unwrap();
            assert_eq!(state.samples, 16000);
            state.finalize().unwrap();
            let reader = hound::WavReader::open(path).unwrap();
            assert_eq!(reader.duration(), 16000);
            assert_eq!(reader.spec().sample_rate, 16000);
        }
    }

    #[test]
    fn anti_alias_filter_preserves_speech_and_attenuates_high_frequencies() {
        let rate = 48_000_u32;
        let rms = |freq_hz: f32| -> f32 {
            let mut filter = AntiAliasFilter::for_input_rate(rate);
            let mut energy = 0.0_f64;
            let total = 9_600_usize;
            let warmup = 1_600_usize;
            for i in 0..total {
                let x = (i as f32 * freq_hz * std::f32::consts::TAU / rate as f32).sin();
                let y = filter.process(x);
                if i >= warmup {
                    energy += f64::from(y) * f64::from(y);
                }
            }
            (energy / (total - warmup) as f64).sqrt() as f32
        };
        let speech_rms = rms(1_000.0);
        let alias_rms = rms(14_000.0);
        assert!(
            speech_rms > 0.65,
            "1 kHz speech attenuated too much: {speech_rms}"
        );
        assert!(
            alias_rms < 0.04,
            "14 kHz aliasing tone leaked through: {alias_rms}"
        );
    }

    #[test]
    fn sample_ring_preserves_order_and_counts_overflows_without_blocking() {
        let ring = SampleRing::new();
        for i in 0..100 {
            ring.push(i as f32);
        }
        let mut out = Vec::new();
        assert_eq!(ring.pop_into(&mut out), 100);
        assert_eq!(out[0], 0.0);
        assert_eq!(out[99], 99.0);
        assert_eq!(ring.dropped(), 0);

        for i in 0..(RING_CAPACITY + 7) {
            ring.push(i as f32);
        }
        assert_eq!(ring.dropped(), 7);
        assert_eq!(ring.pop_into(&mut out), RING_CAPACITY);
    }

    #[test]
    fn anti_alias_filter_recovers_from_non_finite_samples() {
        let mut filter = AntiAliasFilter::for_input_rate(48_000);
        let _ = filter.process(f32::NAN);
        let _ = filter.process(f32::INFINITY);
        let _ = filter.process(f32::NEG_INFINITY);
        let mut last = 0.0_f32;
        for _ in 0..64 {
            last = filter.process(0.5);
            assert!(last.is_finite(), "filter latched non-finite output: {last}");
        }
        assert!(last > 0.25, "filter latched to silence after NaN: {last}");
    }

    #[test]
    fn writer_thread_flushes_new_audio_to_disk_immediately() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("realtime.wav");
        let writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: TARGET_SAMPLE_RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        let ring = Arc::new(SampleRing::new());
        let stream_error = Arc::new(Mutex::new(None));
        let startup_aborted = Arc::new(AtomicBool::new(false));
        let (reply, ready) = mpsc::sync_channel(1);
        let pushed_bins: Arc<Mutex<Vec<[f32; agentdictate_ui::WAVEFORM_SOURCE_BIN_COUNT]>>> =
            Arc::new(Mutex::new(Vec::new()));
        let pushed_capture = Arc::clone(&pushed_bins);
        let handle = spawn_wav_writer_thread(WavWriterConfig {
            writer,
            sample_rate: TARGET_SAMPLE_RATE,
            ready: Some(reply),
            ring: Arc::clone(&ring),
            stream_error,
            startup_aborted,
            waveform_sink: Some(Arc::new(move |bins| {
                pushed_capture.lock().unwrap().push(bins);
            })),
            runtime: directory.path().to_path_buf(),
            id: JobId::new(),
        })
        .unwrap();

        // First batch marks readiness, pushes live waveform bins, and flushes to disk.
        ring.push_batch(std::iter::repeat_n(0.25_f32, 160));
        handle.thread().unpark();
        ready.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        let first_len = std::fs::metadata(&path).unwrap().len();
        assert!(
            first_len >= 44 + 320,
            "first batch not flushed: {first_len}"
        );
        let bins = pushed_bins.lock().unwrap();
        assert!(
            !bins.is_empty(),
            "expected live waveform bins on first batch"
        );
        assert!(
            bins[0].iter().any(|&level| level > 0.2),
            "expected non-silent waveform bin: {:?}",
            bins[0]
        );
        drop(bins);

        // Second batch (after readiness) must also hit disk immediately, never
        // waiting for a 100 ms flush timer.
        let started = std::time::Instant::now();
        ring.push_batch(std::iter::repeat_n(0.5_f32, 160));
        handle.thread().unpark();
        while std::fs::metadata(&path).unwrap().len() <= first_len {
            assert!(
                started.elapsed() < Duration::from_millis(250),
                "subsequent audio batch did not flush to WAV promptly"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        ring.close();
        handle.thread().unpark();
        let samples = handle.join().unwrap().unwrap();
        assert_eq!(samples, 320);
    }

    #[test]
    fn startup_abort_does_not_overwrite_ready_channel_with_no_audio() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("aborted.wav");
        let writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: TARGET_SAMPLE_RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        let ring = Arc::new(SampleRing::new());
        let stream_error = Arc::new(Mutex::new(None));
        let startup_aborted = Arc::new(AtomicBool::new(false));
        let (reply, ready) = mpsc::sync_channel(1);
        let handle = spawn_wav_writer_thread(WavWriterConfig {
            writer,
            sample_rate: TARGET_SAMPLE_RATE,
            ready: Some(reply),
            ring: Arc::clone(&ring),
            stream_error,
            startup_aborted: Arc::clone(&startup_aborted),
            waveform_sink: None,
            runtime: directory.path().to_path_buf(),
            id: JobId::new(),
        })
        .unwrap();

        startup_aborted.store(true, Ordering::Release);
        ring.close();
        handle.thread().unpark();
        let _ = handle.join().unwrap();
        assert!(matches!(
            ready.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
}
