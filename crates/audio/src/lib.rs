//! Audio capture abstraction, PipeWire/PulseAudio subprocess backend, RMS level
//! calculation, and gentle head/tail silence trimming (never splitting mid-sentence).

use std::fmt;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const TARGET_SAMPLE_RATE_HZ: u32 = 16_000;
pub const TARGET_CHANNELS: u16 = 1;
const READ_CHUNK_BYTES: usize = 1280; // 40ms of 16kHz mono s16le

/// Errors emitted by audio capture backends (never contain audio samples).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AudioError {
    #[error("no supported audio capture backend found (expected `pw-record` or `parecord`)")]
    BackendUnavailable,
    #[error("audio capture backend unavailable or device missing: {device}")]
    DeviceUnavailable { device: String },
    #[error("failed to spawn audio capture process: {reason}")]
    SpawnFailed { reason: String },
    #[error("audio capture failed: {reason}")]
    CaptureFailed { reason: String },
    #[error("audio capture handle already stopped")]
    AlreadyStopped,
}

/// Real-time events emitted during active capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioEvent {
    /// Emitted once when the first non-empty PCM chunk arrives.
    FirstFrame,
    /// Normalized RMS energy level in `[0.0, 1.0]`.
    Level { rms: f32 },
}

/// Supported capture backend kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioBackendKind {
    PipeWireRecord,
    PulseRecord,
    Fake,
}

/// Non-invasive probe status (never equates binary presence with live recording).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioProbeStatus {
    Ready,
    Unavailable,
    Untested,
}

/// Result of probing local audio tools without opening the microphone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCapabilityProbe {
    pub backend: Option<AudioBackendKind>,
    pub pw_record_available: bool,
    pub parecord_available: bool,
    /// Always `Untested` from `probe_audio_capability()` because the mic is never opened.
    pub capture_path_status: AudioProbeStatus,
    pub note: String,
}

/// Probe local audio capture tools without opening a recording stream.
pub fn probe_audio_capability() -> AudioCapabilityProbe {
    let pw_record_available = command_in_path("pw-record");
    let parecord_available = command_in_path("parecord");
    let backend = if pw_record_available {
        Some(AudioBackendKind::PipeWireRecord)
    } else if parecord_available {
        Some(AudioBackendKind::PulseRecord)
    } else {
        None
    };

    let note = match backend {
        Some(AudioBackendKind::PipeWireRecord) => {
            "pw-record found; live microphone capture has not been tested".to_owned()
        }
        Some(AudioBackendKind::PulseRecord) => {
            "parecord found (pw-record missing); live microphone capture has not been tested"
                .to_owned()
        }
        Some(AudioBackendKind::Fake) => "fake audio backend active".to_owned(),
        None => "neither pw-record nor parecord found in PATH".to_owned(),
    };

    AudioCapabilityProbe {
        backend,
        pw_record_available,
        parecord_available,
        capture_path_status: if backend.is_some() {
            AudioProbeStatus::Untested
        } else {
            AudioProbeStatus::Unavailable
        },
        note,
    }
}

fn command_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file() && is_executable(&candidate)
    })
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &std::path::Path) -> bool {
    true
}

type StopCallback = Box<dyn FnOnce(bool) + Send>;

/// RAII handle guarding a single active audio capture stream.
///
/// Dropping this handle guarantees the underlying capture stream is immediately
/// terminated and cleaned up.
pub struct CaptureHandle {
    stopped: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<f32>>>,
    last_rms_bits: Arc<AtomicU32>,
    stop_cb: Option<StopCallback>,
    worker: Option<JoinHandle<Result<(), AudioError>>>,
}

impl fmt::Debug for CaptureHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureHandle")
            .field("active", &self.is_active())
            .field("last_rms", &self.last_rms())
            .finish()
    }
}

impl CaptureHandle {
    fn new(
        stopped: Arc<AtomicBool>,
        samples: Arc<Mutex<Vec<f32>>>,
        last_rms_bits: Arc<AtomicU32>,
        stop_cb: Option<StopCallback>,
        worker: Option<JoinHandle<Result<(), AudioError>>>,
    ) -> Self {
        Self {
            stopped,
            samples,
            last_rms_bits,
            stop_cb,
            worker,
        }
    }

    pub fn is_active(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }

    pub fn last_rms(&self) -> f32 {
        f32::from_bits(self.last_rms_bits.load(Ordering::Acquire)).clamp(0.0, 1.0)
    }

    /// Stop capture, drain buffered PCM from the reader thread, and return 16kHz mono samples.
    pub fn stop(mut self) -> Result<Vec<f32>, AudioError> {
        let worker_res = self.shutdown(true);
        let captured = self
            .samples
            .lock()
            .map(|mut buf| std::mem::take(&mut *buf))
            .unwrap_or_default();
        worker_res?;
        Ok(captured)
    }

    fn shutdown(&mut self, drain: bool) -> Result<(), AudioError> {
        if !drain {
            self.stopped.store(true, Ordering::Release);
        }
        if let Some(cb) = self.stop_cb.take() {
            cb(drain);
        }
        let res = if let Some(worker) = self.worker.take() {
            worker.join().unwrap_or(Err(AudioError::CaptureFailed {
                reason: "capture worker panicked".to_owned(),
            }))
        } else {
            Ok(())
        };
        self.stopped.store(true, Ordering::Release);
        res
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        let _ = self.shutdown(false);
    }
}

/// Callback invoked for first-frame arrival and RMS level updates.
pub type AudioEventCallback = Box<dyn Fn(AudioEvent) + Send + Sync>;

/// Describes an available audio input source (excluding `.monitor` loopback sinks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioInputDevice {
    pub id: String,
    pub description: String,
    pub is_default: bool,
}

/// Parse `pactl list sources` or `pactl list short sources` output into input devices,
/// strictly filtering out `.monitor` loopback sources.
pub fn parse_pactl_sources(output: &str, default_name: Option<&str>) -> Vec<AudioInputDevice> {
    let default_clean = default_name.map(str::trim).filter(|s| !s.is_empty());
    let looks_verbose = output
        .lines()
        .any(|l| l.trim_start().starts_with("Source #"))
        || output.lines().any(|l| l.trim_start().starts_with("Name:"));

    let mut devices = Vec::new();
    if looks_verbose {
        let mut current_name: Option<String> = None;
        let mut current_desc: Option<String> = None;
        let flush = |name: &mut Option<String>,
                     desc: &mut Option<String>,
                     out: &mut Vec<AudioInputDevice>| {
            if let Some(id) = name.take() {
                let d = desc
                    .take()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| id.clone());
                if !id.ends_with(".monitor") {
                    out.push(AudioInputDevice {
                        is_default: default_clean == Some(id.as_str()),
                        id,
                        description: d,
                    });
                }
            } else {
                desc.take();
            }
        };

        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("Source #") {
                flush(&mut current_name, &mut current_desc, &mut devices);
            } else if let Some(rest) = trimmed.strip_prefix("Name:") {
                current_name = Some(rest.trim().to_owned());
            } else if let Some(rest) = trimmed.strip_prefix("Description:") {
                current_desc = Some(rest.trim().to_owned());
            }
        }
        flush(&mut current_name, &mut current_desc, &mut devices);
    } else {
        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut cols = trimmed.split('\t');
            let _idx = cols.next();
            let Some(name) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if name.ends_with(".monitor") {
                continue;
            }
            devices.push(AudioInputDevice {
                id: name.to_owned(),
                description: name.to_owned(),
                is_default: default_clean == Some(name),
            });
        }
    }

    devices
}

/// Enumerate real microphone input sources via `pactl` (returns empty vec if unavailable).
pub fn list_input_devices() -> Vec<AudioInputDevice> {
    if !command_in_path("pactl") {
        return Vec::new();
    }
    let default_name = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["get-default-source"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    let verbose = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "sources"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    if let Some(out) = verbose {
        let parsed = parse_pactl_sources(&out, default_name.as_deref());
        if !parsed.is_empty() {
            return parsed;
        }
    }

    let short = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "short", "sources"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    short
        .map(|out| parse_pactl_sources(&out, default_name.as_deref()))
        .unwrap_or_default()
}

/// Resolve a requested device against the currently enumerated input devices.
///
/// Returns `(target_device_arg, fell_back_to_default)`.
pub fn resolve_capture_device(
    requested: Option<&str>,
    fallback_to_default: bool,
    available: &[AudioInputDevice],
) -> Result<(Option<String>, bool), AudioError> {
    let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, false));
    };
    if available.iter().any(|d| d.id == req) {
        return Ok((Some(req.to_owned()), false));
    }
    if fallback_to_default {
        Ok((None, true))
    } else {
        Err(AudioError::DeviceUnavailable {
            device: req.to_owned(),
        })
    }
}

/// Result returned when starting audio capture (carries fallback info for UX notice).
#[derive(Debug)]
pub struct CaptureStartResult {
    pub handle: CaptureHandle,
    pub fell_back_to_default: bool,
    pub used_device: Option<String>,
}

/// Abstract audio capture source (16kHz mono `f32` PCM).
pub trait AudioCapture: Send + Sync {
    fn backend_kind(&self) -> AudioBackendKind;
    fn start(&self, on_event: AudioEventCallback) -> Result<CaptureHandle, AudioError>;
    fn start_with_device(
        &self,
        device: Option<&str>,
        fallback_to_default: bool,
        on_event: AudioEventCallback,
    ) -> Result<CaptureStartResult, AudioError> {
        let _ = (device, fallback_to_default);
        let handle = self.start(on_event)?;
        Ok(CaptureStartResult {
            handle,
            fell_back_to_default: false,
            used_device: None,
        })
    }
}

/// System backend preferring `pw-record`, falling back to `parecord`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAudioCapture;

impl SystemAudioCapture {
    pub fn new() -> Self {
        Self
    }

    fn spawn_backend(
        &self,
        target_device: Option<&str>,
    ) -> Result<(AudioBackendKind, Child), AudioError> {
        if command_in_path("pw-record") {
            let mut cmd = Command::new("pw-record");
            cmd.args([
                "--raw",
                "--latency",
                "20ms",
                "--rate",
                "16000",
                "--channels",
                "1",
                "--format",
                "s16",
            ]);
            if let Some(dev) = target_device {
                cmd.args(["--target", dev]);
            }
            let child = cmd
                .arg("-")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| AudioError::SpawnFailed {
                    reason: e.to_string(),
                })?;
            return Ok((AudioBackendKind::PipeWireRecord, child));
        }

        if command_in_path("parecord") {
            let mut cmd = Command::new("parecord");
            cmd.args([
                "--latency-msec=20",
                "--rate=16000",
                "--channels=1",
                "--format=s16le",
                "--raw",
            ]);
            if let Some(dev) = target_device {
                cmd.args(["--device", dev]);
            }
            let child = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| AudioError::SpawnFailed {
                    reason: e.to_string(),
                })?;
            return Ok((AudioBackendKind::PulseRecord, child));
        }

        Err(AudioError::BackendUnavailable)
    }

    fn start_resolved(
        &self,
        target_device: Option<&str>,
        on_event: AudioEventCallback,
    ) -> Result<CaptureHandle, AudioError> {
        let (_kind, child) = self.spawn_backend(target_device)?;
        self.wrap_child_handle(child, on_event)
    }

    fn wrap_child_handle(
        &self,
        mut child: Child,
        on_event: AudioEventCallback,
    ) -> Result<CaptureHandle, AudioError> {
        let mut stdout = child.stdout.take().ok_or_else(|| AudioError::SpawnFailed {
            reason: "missing stdout pipe on capture child".to_owned(),
        })?;

        let graceful_stop = Arc::new(AtomicBool::new(false));
        let cb_graceful = Arc::clone(&graceful_stop);
        let stop_cb: StopCallback = Box::new(move |drain| {
            cb_graceful.store(true, Ordering::Release);
            #[cfg(not(unix))]
            let _ = drain;

            // Interrupt immediately so the recorder can flush its last PCM block.
            // Cancellation bypasses the grace period and discards queued data.
            #[cfg(unix)]
            if drain {
                use rustix::process::{Pid, Signal, kill_process};
                use std::time::{Duration, Instant};
                if kill_process(Pid::from_child(&child), Signal::INT).is_ok() {
                    let deadline = Instant::now() + Duration::from_millis(150);
                    while Instant::now() < deadline {
                        match child.try_wait() {
                            Ok(Some(_)) => return,
                            Ok(None) => thread::sleep(Duration::from_millis(3)),
                            Err(_) => break,
                        }
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        });

        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let worker_graceful = Arc::clone(&graceful_stop);
        let samples = Arc::new(Mutex::new(Vec::<f32>::new()));
        let worker_samples = Arc::clone(&samples);
        let last_rms_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let worker_rms = Arc::clone(&last_rms_bits);

        let worker = thread::spawn(move || {
            let mut buf = [0u8; READ_CHUNK_BYTES];
            let mut leftover: Option<u8> = None;
            let mut saw_first_frame = false;

            loop {
                // Normal stop must read until EOF, including bytes queued before SIGINT.
                if worker_stopped.load(Ordering::Acquire) {
                    break;
                }
                match stdout.read(&mut buf) {
                    Ok(0) => {
                        if !worker_graceful.load(Ordering::Acquire)
                            && !worker_stopped.load(Ordering::Acquire)
                        {
                            return Err(AudioError::CaptureFailed {
                                reason: "audio capture stream ended unexpectedly".to_owned(),
                            });
                        }
                        break;
                    }
                    Ok(n) => {
                        let mut frame_bytes =
                            Vec::with_capacity(n + usize::from(leftover.is_some()));
                        if let Some(prev) = leftover.take() {
                            frame_bytes.push(prev);
                        }
                        frame_bytes.extend_from_slice(&buf[..n]);
                        if frame_bytes.len() % 2 == 1 {
                            leftover = frame_bytes.pop();
                        }
                        if frame_bytes.is_empty() {
                            continue;
                        }
                        let pcm = s16le_bytes_to_f32(&frame_bytes);
                        let rms = compute_rms(&pcm);
                        worker_rms.store(rms.to_bits(), Ordering::Release);
                        if !saw_first_frame {
                            saw_first_frame = true;
                            on_event(AudioEvent::FirstFrame);
                        }
                        on_event(AudioEvent::Level { rms });
                        if let Ok(mut out) = worker_samples.lock() {
                            out.extend_from_slice(&pcm);
                        }
                    }
                    Err(e) => {
                        if worker_stopped.load(Ordering::Acquire)
                            || worker_graceful.load(Ordering::Acquire)
                        {
                            break;
                        }
                        return Err(AudioError::CaptureFailed {
                            reason: e.to_string(),
                        });
                    }
                }
            }
            Ok(())
        });

        Ok(CaptureHandle::new(
            stopped,
            samples,
            last_rms_bits,
            Some(stop_cb),
            Some(worker),
        ))
    }
}

impl AudioCapture for SystemAudioCapture {
    fn backend_kind(&self) -> AudioBackendKind {
        if command_in_path("pw-record") {
            AudioBackendKind::PipeWireRecord
        } else {
            AudioBackendKind::PulseRecord
        }
    }

    fn start(&self, on_event: AudioEventCallback) -> Result<CaptureHandle, AudioError> {
        self.start_resolved(None, on_event)
    }

    fn start_with_device(
        &self,
        device: Option<&str>,
        fallback_to_default: bool,
        on_event: AudioEventCallback,
    ) -> Result<CaptureStartResult, AudioError> {
        let cleaned = device.map(str::trim).filter(|s| !s.is_empty());
        if let Some(req) = cleaned {
            if command_in_path("pactl") {
                let devices = list_input_devices();
                let (target_device, fell_back_to_default) =
                    resolve_capture_device(Some(req), fallback_to_default, &devices)?;
                let handle = self.start_resolved(target_device.as_deref(), on_event)?;
                return Ok(CaptureStartResult {
                    handle,
                    fell_back_to_default,
                    used_device: target_device,
                });
            }
            // Without `pactl`, attempt the requested target directly; if spawning fails
            // and fallback is enabled, retry on the system default source.
            match self.spawn_backend(Some(req)) {
                Ok((_kind, mut child)) => {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    if let Ok(Some(_)) = child.try_wait() {
                        if fallback_to_default {
                            let handle = self.start_resolved(None, on_event)?;
                            return Ok(CaptureStartResult {
                                handle,
                                fell_back_to_default: true,
                                used_device: None,
                            });
                        }
                        return Err(AudioError::DeviceUnavailable {
                            device: req.to_owned(),
                        });
                    }
                    let handle = self.wrap_child_handle(child, on_event)?;
                    return Ok(CaptureStartResult {
                        handle,
                        fell_back_to_default: false,
                        used_device: Some(req.to_owned()),
                    });
                }
                Err(_) if fallback_to_default => {
                    let handle = self.start_resolved(None, on_event)?;
                    return Ok(CaptureStartResult {
                        handle,
                        fell_back_to_default: true,
                        used_device: None,
                    });
                }
                Err(_) => {
                    return Err(AudioError::DeviceUnavailable {
                        device: req.to_owned(),
                    });
                }
            }
        }
        let handle = self.start_resolved(None, on_event)?;
        Ok(CaptureStartResult {
            handle,
            fell_back_to_default: false,
            used_device: None,
        })
    }
}

/// Convert little-endian signed 16-bit PCM bytes into normalized `f32` samples in `[-1.0, 1.0]`.
pub fn s16le_bytes_to_f32(bytes: &[u8]) -> Vec<f32> {
    let sample_count = bytes.len() / 2;
    let mut out = Vec::with_capacity(sample_count);
    for &[lo, hi] in bytes.as_chunks::<2>().0 {
        let val = i16::from_le_bytes([lo, hi]);
        out.push((val as f32 / 32_768.0).clamp(-1.0, 1.0));
    }
    out
}

/// Compute normalized RMS energy level in `[0.0, 1.0]`.
pub fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64;
            v * v
        })
        .sum();
    ((sum_sq / samples.len() as f64).sqrt() as f32).clamp(0.0, 1.0)
}

/// Parameters for gentle head/tail silence trimming (never splits mid-sentence).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilenceConfig {
    /// Analysis frame size in samples (default 320 = 20ms at 16kHz).
    pub frame_samples: usize,
    /// Minimum RMS energy for a frame to count as speech.
    pub rms_threshold: f32,
    /// Padding frames retained before the first and after the last active frame.
    pub pad_frames: usize,
}

impl Default for SilenceConfig {
    fn default() -> Self {
        Self {
            frame_samples: 320,
            rms_threshold: 0.002,
            pad_frames: 8,
        }
    }
}

/// Result of head/tail silence analysis and trimming.
#[derive(Clone, PartialEq)]
pub struct TrimmedAudio {
    pub samples: Vec<f32>,
    pub is_silence: bool,
    pub trimmed_leading_samples: usize,
    pub trimmed_trailing_samples: usize,
    pub peak_rms: f32,
}

impl fmt::Debug for TrimmedAudio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrimmedAudio")
            .field("samples_len", &self.samples.len())
            .field("is_silence", &self.is_silence)
            .field("trimmed_leading_samples", &self.trimmed_leading_samples)
            .field("trimmed_trailing_samples", &self.trimmed_trailing_samples)
            .field("peak_rms", &self.peak_rms)
            .finish()
    }
}

/// Detect pure silence and lightly trim leading/trailing silence while keeping
/// ALL internal pauses (e.g., mid-sentence thinking pauses) intact.
pub fn analyze_and_trim_audio(samples: &[f32], config: SilenceConfig) -> TrimmedAudio {
    if samples.is_empty() || config.frame_samples == 0 {
        return TrimmedAudio {
            samples: Vec::new(),
            is_silence: true,
            trimmed_leading_samples: 0,
            trimmed_trailing_samples: 0,
            peak_rms: 0.0,
        };
    }

    let frame_size = config.frame_samples;
    let total_frames = samples.len().div_ceil(frame_size);
    let mut first_active: Option<usize> = None;
    let mut last_active: Option<usize> = None;
    let mut peak_rms = 0.0f32;

    for frame_idx in 0..total_frames {
        let start = frame_idx * frame_size;
        let end = (start + frame_size).min(samples.len());
        let rms = compute_rms(&samples[start..end]);
        if rms > peak_rms {
            peak_rms = rms;
        }
        if rms >= config.rms_threshold {
            if first_active.is_none() {
                first_active = Some(frame_idx);
            }
            last_active = Some(frame_idx);
        }
    }

    let (Some(first), Some(last)) = (first_active, last_active) else {
        return TrimmedAudio {
            samples: Vec::new(),
            is_silence: true,
            trimmed_leading_samples: samples.len(),
            trimmed_trailing_samples: 0,
            peak_rms,
        };
    };

    let keep_start = first.saturating_sub(config.pad_frames) * frame_size;
    let keep_end = last
        .saturating_add(1)
        .saturating_add(config.pad_frames)
        .saturating_mul(frame_size)
        .min(samples.len());

    let mut trimmed = samples[keep_start..keep_end].to_vec();
    normalize_quiet_audio(&mut trimmed);

    TrimmedAudio {
        samples: trimmed,
        is_silence: false,
        trimmed_leading_samples: keep_start,
        trimmed_trailing_samples: samples.len().saturating_sub(keep_end),
        peak_rms,
    }
}

/// Gently boost quiet USB microphone recordings (peak < 0.25) up toward 0.5 peak
/// with a bounded 20x gain cap, without distorting already-loud speech.
fn normalize_quiet_audio(samples: &mut [f32]) {
    let peak = samples.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
    if peak > 0.002 && peak < 0.25 {
        let gain = (0.5 / peak).min(20.0);
        for s in samples.iter_mut() {
            *s = (*s * gain).clamp(-1.0, 1.0);
        }
    }
}

/// Offline fake capture backend tracking active stream count for RAII tests.
#[derive(Clone)]
pub struct FakeAudioCapture {
    chunks: Arc<Vec<Vec<f32>>>,
    fail_with: Option<AudioError>,
    fail_on_stop: Option<AudioError>,
    available_devices: Option<Arc<Vec<AudioInputDevice>>>,
    active_streams: Arc<AtomicUsize>,
}

impl FakeAudioCapture {
    pub fn with_chunks(chunks: Vec<Vec<f32>>) -> Self {
        Self {
            chunks: Arc::new(chunks),
            fail_with: None,
            fail_on_stop: None,
            available_devices: None,
            active_streams: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn with_devices(chunks: Vec<Vec<f32>>, devices: Vec<AudioInputDevice>) -> Self {
        Self {
            chunks: Arc::new(chunks),
            fail_with: None,
            fail_on_stop: None,
            available_devices: Some(Arc::new(devices)),
            active_streams: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn failing(error: AudioError) -> Self {
        Self {
            chunks: Arc::new(Vec::new()),
            fail_with: Some(error),
            fail_on_stop: None,
            available_devices: None,
            active_streams: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Emit `chunks` (triggering `FirstFrame`/`Level`), then return `error` when stopped
    /// (simulates USB microphone hot-unplug / unexpected capture EOF mid-session).
    pub fn failing_after_start(chunks: Vec<Vec<f32>>, error: AudioError) -> Self {
        Self {
            chunks: Arc::new(chunks),
            fail_with: None,
            fail_on_stop: Some(error),
            available_devices: None,
            active_streams: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn active_streams(&self) -> usize {
        self.active_streams.load(Ordering::Acquire)
    }
}

impl AudioCapture for FakeAudioCapture {
    fn backend_kind(&self) -> AudioBackendKind {
        AudioBackendKind::Fake
    }

    fn start(&self, on_event: AudioEventCallback) -> Result<CaptureHandle, AudioError> {
        if let Some(err) = &self.fail_with {
            return Err(err.clone());
        }

        self.active_streams.fetch_add(1, Ordering::AcqRel);
        let active_counter = Arc::clone(&self.active_streams);
        let stop_cb: StopCallback = Box::new(move |_| {
            active_counter.fetch_sub(1, Ordering::AcqRel);
        });

        let stopped = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        let last_rms_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));

        let mut saw_first = false;
        if let Ok(mut buf) = samples.lock() {
            for chunk in self.chunks.iter() {
                if chunk.is_empty() {
                    continue;
                }
                let rms = compute_rms(chunk);
                last_rms_bits.store(rms.to_bits(), Ordering::Release);
                if !saw_first {
                    saw_first = true;
                    on_event(AudioEvent::FirstFrame);
                }
                on_event(AudioEvent::Level { rms });
                buf.extend_from_slice(chunk);
            }
        }

        let worker = self
            .fail_on_stop
            .clone()
            .map(|err| thread::spawn(move || Err(err)));

        Ok(CaptureHandle::new(
            stopped,
            samples,
            last_rms_bits,
            Some(stop_cb),
            worker,
        ))
    }

    fn start_with_device(
        &self,
        device: Option<&str>,
        fallback_to_default: bool,
        on_event: AudioEventCallback,
    ) -> Result<CaptureStartResult, AudioError> {
        let (used_device, fell_back_to_default) = match &self.available_devices {
            Some(list) => resolve_capture_device(device, fallback_to_default, list)?,
            None => (device.map(str::to_owned), false),
        };
        let handle = self.start(on_event)?;
        Ok(CaptureStartResult {
            handle,
            fell_back_to_default,
            used_device,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn normal_stop_keeps_final_buffer_flushed_by_recorder() {
        // Simulate a recorder with more than one read chunk buffered at shutdown.
        let child = Command::new("sh")
            .args([
                "-c",
                r#"trap 'printf "%04096d" 0; exit 0' INT
                printf "AB"
                read -r line"#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = SystemAudioCapture
            .wrap_child_handle(
                child,
                Box::new(move |event| {
                    if event == AudioEvent::FirstFrame {
                        tx.send(()).unwrap();
                    }
                }),
            )
            .unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let captured = handle.stop().unwrap();
        assert_eq!(captured.len(), 1 + 4096 / 2);
        assert_eq!(captured[1..], s16le_bytes_to_f32(&[b'0'; 4096]));
    }

    #[test]
    fn fake_capture_emits_first_frame_rms_and_releases_on_drop() {
        let capture =
            FakeAudioCapture::with_chunks(vec![vec![0.0; 320], vec![0.5; 320], vec![-0.25; 320]]);
        let first_frames = Arc::new(AtomicUsize::new(0));
        let levels = Arc::new(Mutex::new(Vec::new()));

        let ff = Arc::clone(&first_frames);
        let lv = Arc::clone(&levels);
        let handle = capture
            .start(Box::new(move |ev| match ev {
                AudioEvent::FirstFrame => {
                    ff.fetch_add(1, Ordering::AcqRel);
                }
                AudioEvent::Level { rms } => {
                    lv.lock().unwrap().push(rms);
                }
            }))
            .expect("start fake capture");

        assert_eq!(capture.active_streams(), 1);
        assert_eq!(first_frames.load(Ordering::Acquire), 1);
        let recorded_levels = levels.lock().unwrap().clone();
        assert_eq!(recorded_levels.len(), 3);
        assert!(recorded_levels.iter().all(|&r| (0.0..=1.0).contains(&r)));
        assert!((handle.last_rms() - 0.25).abs() < 1e-5);

        drop(handle);
        assert_eq!(
            capture.active_streams(),
            0,
            "Drop must immediately release stream"
        );
    }

    #[test]
    fn s16le_conversion_and_rms_are_normalized() {
        let bytes = [
            0x00, 0x00, // 0
            0x00, 0x40, // +16384 -> +0.5
            0x00, 0xC0, // -16384 -> -0.5
        ];
        let pcm = s16le_bytes_to_f32(&bytes);
        assert_eq!(pcm.len(), 3);
        assert!((pcm[0] - 0.0).abs() < 1e-6);
        assert!((pcm[1] - 0.5).abs() < 1e-6);
        assert!((pcm[2] + 0.5).abs() < 1e-6);
        assert!(compute_rms(&pcm) > 0.4 && compute_rms(&pcm) < 0.42);
        assert_eq!(compute_rms(&[]), 0.0);
        assert_eq!(compute_rms(&[2.5, -2.5]), 1.0);
    }

    #[test]
    fn pure_silence_is_detected_and_emptied() {
        let silence = vec![0.0005f32; 16_000];
        let trimmed = analyze_and_trim_audio(&silence, SilenceConfig::default());
        assert!(trimmed.is_silence);
        assert!(trimmed.samples.is_empty());
    }

    #[test]
    fn mid_sentence_pause_of_1_5s_is_preserved_intact() {
        let sr = TARGET_SAMPLE_RATE_HZ as usize;
        let mut samples = Vec::new();
        // 1.0s leading silence
        samples.extend(std::iter::repeat_n(0.0f32, sr));
        // 0.4s speech
        samples.extend(std::iter::repeat_n(0.2f32, sr * 4 / 10));
        // 1.5s internal thinking pause (MUST NOT be cut!)
        samples.extend(std::iter::repeat_n(0.0f32, sr * 15 / 10));
        // 0.4s speech
        samples.extend(std::iter::repeat_n(0.2f32, sr * 4 / 10));
        // 1.0s trailing silence
        samples.extend(std::iter::repeat_n(0.0f32, sr));

        let trimmed = analyze_and_trim_audio(&samples, SilenceConfig::default());
        assert!(!trimmed.is_silence);
        // Should keep 0.4s + 1.5s + 0.4s = 2.3s plus 160ms padding at head and tail.
        let min_expected = sr * 23 / 10;
        assert!(
            trimmed.samples.len() >= min_expected,
            "mid-sentence pause must not be split: got {} samples",
            trimmed.samples.len()
        );
        assert!(trimmed.trimmed_leading_samples > 0);
        assert!(trimmed.trimmed_trailing_samples > 0);
    }

    #[test]
    fn quiet_usb_mic_speech_is_not_dropped_and_gets_normalized() {
        // Quiet USB mic speech around 0.004 RMS must be accepted and gently boosted.
        let quiet_speech = vec![0.004f32; 8_000];
        let trimmed = analyze_and_trim_audio(&quiet_speech, SilenceConfig::default());
        assert!(!trimmed.is_silence);
        assert_eq!(trimmed.samples.len(), 8_000);
        let boosted_peak = trimmed
            .samples
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            boosted_peak > 0.05 && boosted_peak <= 0.51,
            "expected gentle boost, got peak={boosted_peak}"
        );
    }

    #[test]
    fn probe_never_reports_capture_path_as_tested() {
        let probe = probe_audio_capability();
        assert_ne!(probe.capture_path_status, AudioProbeStatus::Ready);
    }

    #[test]
    fn parse_pactl_sources_filters_monitors_for_verbose_and_short_formats() {
        let verbose = "\
Source #1
\tState: RUNNING
\tName: alsa_output.pci-0000_00_1f.3.analog-stereo.monitor
\tDescription: Monitor of Built-in Audio Analog Stereo

Source #2
\tState: RUNNING
\tName: alsa_input.usb-mic.mono-fallback
\tDescription: USB Condenser Microphone

Source #3
\tState: SUSPENDED
\tName: alsa_input.pci-0000_00_1f.3.analog-stereo
\tDescription: Built-in Audio Analog Stereo
";
        let devs = parse_pactl_sources(verbose, Some("alsa_input.usb-mic.mono-fallback"));
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].id, "alsa_input.usb-mic.mono-fallback");
        assert_eq!(devs[0].description, "USB Condenser Microphone");
        assert!(devs[0].is_default);
        assert_eq!(devs[1].id, "alsa_input.pci-0000_00_1f.3.analog-stereo");
        assert!(!devs[1].is_default);

        let short = "\
1\talsa_output.sink.monitor\tPipeWire\ts32le\tIDLE
2\talsa_input.headset\tPipeWire\ts16le\tRUNNING
";
        let short_devs = parse_pactl_sources(short, Some("alsa_input.headset"));
        assert_eq!(short_devs.len(), 1);
        assert_eq!(short_devs[0].id, "alsa_input.headset");
        assert!(short_devs[0].is_default);
    }

    #[test]
    fn missing_device_falls_back_or_errors_according_to_flag() {
        let capture = FakeAudioCapture::with_devices(
            vec![vec![0.2; 320]],
            vec![AudioInputDevice {
                id: "alsa_input.builtin".to_owned(),
                description: "Built-in Mic".to_owned(),
                is_default: true,
            }],
        );

        let found = capture
            .start_with_device(Some("alsa_input.builtin"), false, Box::new(|_| {}))
            .expect("existing device should start");
        assert!(!found.fell_back_to_default);
        assert_eq!(found.used_device.as_deref(), Some("alsa_input.builtin"));
        drop(found.handle);

        let fallback = capture
            .start_with_device(Some("alsa_input.unplugged-usb"), true, Box::new(|_| {}))
            .expect("missing device with fallback should succeed");
        assert!(fallback.fell_back_to_default);
        assert_eq!(fallback.used_device, None);
        drop(fallback.handle);

        let rejected = capture
            .start_with_device(Some("alsa_input.unplugged-usb"), false, Box::new(|_| {}))
            .expect_err("missing device without fallback must error");
        assert_eq!(
            rejected,
            AudioError::DeviceUnavailable {
                device: "alsa_input.unplugged-usb".to_owned()
            }
        );
        assert_eq!(capture.active_streams(), 0);
    }
}
