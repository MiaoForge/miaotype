//! Read-only Qwen3-ASR model validation and dynamic `sherpa-onnx` v2.0.x C API
//! runtime loading (zero compile-time native library dependency).

pub mod ffi;
pub mod wav;

use std::ffi::{CStr, CString, c_char};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use libloading::Library;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ffi::{
    AcceptWaveformOfflineFn, CreateOfflineRecognizerFn, CreateOfflineStreamFn,
    DecodeOfflineStreamFn, DestroyOfflineRecognizerFn, DestroyOfflineRecognizerResultFn,
    DestroyOfflineStreamFn, GetOfflineStreamResultFn, GetVersionStrFn, SherpaOnnxOfflineRecognizer,
    SherpaOnnxOfflineRecognizerConfig, SherpaOnnxOfflineRecognizerResult, SherpaOnnxOfflineStream,
};
pub use crate::wav::{WavPcm, parse_wav_pcm16_mono_16k, read_wav_pcm16_mono_16k};

pub const DEFAULT_SHERPA_LIB_NAME: &str = "libsherpa-onnx-c-api.so";
const EXPECTED_SHERPA_VERSION_PREFIX: &str = "2.";
const MODEL_SAMPLE_RATE_HZ: i32 = 16_000;
const MODEL_FEATURE_DIM: i32 = 80;
const QWEN3_MAX_TOTAL_LEN: i32 = 4096;
const QWEN3_MAX_NEW_TOKENS: i32 = 1024;
const QWEN3_TEMPERATURE: f32 = 0.0;
const QWEN3_TOP_P: f32 = 0.8;
const QWEN3_SEED: i32 = 42;

/// Errors returned by ASR validation, loading, or transcription.
/// Never include recognized transcript text or audio samples.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AsrError {
    #[error("ASR model directory is not configured")]
    ModelNotConfigured,
    #[error("ASR model directory missing or invalid: {reason}")]
    ModelInvalid { reason: String },
    #[error("sherpa-onnx runtime library unavailable: {reason}")]
    RuntimeUnavailable { reason: String },
    #[error("ASR inference failed: {reason}")]
    InferenceFailed { reason: String },
    #[error("ASR backend not yet wired for live inference")]
    NotImplemented,
}

/// Honest capability descriptor describing what the bound ASR backend actually exposes.
/// Missing capabilities stay `false` — never fabricate confidence, timestamps, or N-best results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AsrBackendCapabilities {
    pub backend_name: &'static str,
    pub provides_timestamps: bool,
    pub provides_nbest_candidates: bool,
    pub provides_confidence: bool,
    pub hotword_reload_in_place: bool,
    pub supports_hotwords_on_load: bool,
}

/// Exact capability boundary verified against `sherpa-onnx` v2.0.3 bindings in `ffi.rs`.
pub const fn qwen3_asr_capabilities() -> AsrBackendCapabilities {
    AsrBackendCapabilities {
        backend_name: "sherpa-onnx-qwen3-asr",
        provides_timestamps: false,
        provides_nbest_candidates: false,
        provides_confidence: false,
        hotword_reload_in_place: false,
        supports_hotwords_on_load: true,
    }
}

/// Abstract local ASR engine accepting 16kHz mono `f32` PCM.
pub trait AsrEngine: Send + Sync {
    fn transcribe(&self, pcm_16k: &[f32]) -> Result<String, AsrError>;
}

/// Read-only inspection report for a local Qwen3-ASR ONNX model directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDirReport {
    pub path: PathBuf,
    pub exists: bool,
    pub has_conv_frontend: bool,
    pub encoder_file: Option<String>,
    pub decoder_file: Option<String>,
    pub has_tokenizer_dir: bool,
    pub valid: bool,
    pub missing: Vec<String>,
}

/// Validate a Qwen3-ASR ONNX model directory strictly read-only.
///
/// Checks:
/// - `conv_frontend.onnx`
/// - `encoder.int8.onnx` or `encoder.onnx`
/// - `decoder.int8.onnx` or `decoder.onnx`
/// - `tokenizer/` directory
///
/// Never creates, modifies, downloads, or deletes any files.
pub fn inspect_qwen3_asr_model_dir(path: &Path) -> ModelDirReport {
    let exists = path.is_dir();
    if !exists {
        return ModelDirReport {
            path: path.to_path_buf(),
            exists: false,
            has_conv_frontend: false,
            encoder_file: None,
            decoder_file: None,
            has_tokenizer_dir: false,
            valid: false,
            missing: vec!["model directory does not exist".to_owned()],
        };
    }

    let mut missing = Vec::new();

    let has_conv_frontend = path.join("conv_frontend.onnx").is_file();
    if !has_conv_frontend {
        missing.push("conv_frontend.onnx".to_owned());
    }

    let encoder_file = pick_existing_file(path, &["encoder.int8.onnx", "encoder.onnx"]);
    if encoder_file.is_none() {
        missing.push("encoder.int8.onnx (or encoder.onnx)".to_owned());
    }

    let decoder_file = pick_existing_file(path, &["decoder.int8.onnx", "decoder.onnx"]);
    if decoder_file.is_none() {
        missing.push("decoder.int8.onnx (or decoder.onnx)".to_owned());
    }

    let has_tokenizer_dir = path.join("tokenizer").is_dir();
    if !has_tokenizer_dir {
        missing.push("tokenizer/".to_owned());
    }

    ModelDirReport {
        path: path.to_path_buf(),
        exists: true,
        has_conv_frontend,
        encoder_file,
        decoder_file,
        has_tokenizer_dir,
        valid: missing.is_empty(),
        missing,
    }
}

fn pick_existing_file(dir: &Path, candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|name| dir.join(name).is_file())
        .map(|name| (*name).to_owned())
}

/// Probe report for dynamically loading `libsherpa-onnx-c-api.so`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProbeReport {
    pub requested_path: Option<PathBuf>,
    pub available: bool,
    pub version: Option<String>,
    pub detail: String,
}

/// Dynamically loaded `sherpa-onnx` v2.x C API handle.
pub struct SherpaRuntime {
    library: Library,
    loaded_from: String,
    version: String,
}

impl fmt::Debug for SherpaRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SherpaRuntime")
            .field("loaded_from", &self.loaded_from)
            .field("version", &self.version)
            .finish()
    }
}

impl SherpaRuntime {
    /// Load `explicit_path` (or auto-discovered managed `libsherpa-onnx-c-api.so`, falling back
    /// to system `libsherpa-onnx-c-api.so`) and enforce the `2.x` ABI guard.
    pub fn load(explicit_path: Option<&Path>) -> Result<Self, AsrError> {
        let target = match explicit_path {
            Some(path) => path.to_string_lossy().into_owned(),
            None => discover_managed_sherpa_lib()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| DEFAULT_SHERPA_LIB_NAME.to_owned()),
        };
        // SAFETY: Loading a shared library runs its init routines; we only load
        // either the user-configured `asr_runtime_lib` path or the standard
        // `libsherpa-onnx-c-api.so` library name.
        let library =
            unsafe { Library::new(&target) }.map_err(|err| AsrError::RuntimeUnavailable {
                reason: format!("could not load `{target}`: {err}"),
            })?;

        let version = read_runtime_version(&library)?;
        if !version.starts_with(EXPECTED_SHERPA_VERSION_PREFIX) {
            return Err(AsrError::RuntimeUnavailable {
                reason: format!(
                    "unsupported sherpa-onnx ABI version `{version}` (expected `{EXPECTED_SHERPA_VERSION_PREFIX}x`)"
                ),
            });
        }

        Ok(Self {
            library,
            loaded_from: target,
            version,
        })
    }

    pub fn loaded_from(&self) -> &str {
        &self.loaded_from
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    fn load_symbol<T: Copy>(&self, name: &[u8]) -> Result<T, AsrError> {
        // SAFETY: Caller supplies the exact function-pointer type matching `sherpa-c-api.h` v2.0.3.
        unsafe { self.library.get::<T>(name) }
            .map(|sym| *sym)
            .map_err(|err| AsrError::RuntimeUnavailable {
                reason: format!(
                    "missing symbol `{}`: {err}",
                    String::from_utf8_lossy(name).trim_end_matches('\0')
                ),
            })
    }
}

fn read_runtime_version(library: &Library) -> Result<String, AsrError> {
    // SAFETY: `SherpaOnnxGetVersionStr` takes no args and returns a static NUL-terminated string.
    let get_ver =
        unsafe { library.get::<GetVersionStrFn>(b"SherpaOnnxGetVersionStr\0") }.map_err(|err| {
            AsrError::RuntimeUnavailable {
                reason: format!("missing symbol `SherpaOnnxGetVersionStr`: {err}"),
            }
        })?;
    let ptr = unsafe { get_ver() };
    if ptr.is_null() {
        return Err(AsrError::RuntimeUnavailable {
            reason: "SherpaOnnxGetVersionStr returned null".to_owned(),
        });
    }
    let ver = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    Ok(ver)
}

/// Auto-discover a downloaded `libsherpa-onnx-c-api.so` under
/// `$XDG_DATA_HOME/miaotype/models/runtimes` (or `~/.local/share/miaotype/models/runtimes`).
fn discover_managed_sherpa_lib() -> Option<PathBuf> {
    let base = if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg)
            .join("miaotype")
            .join("models")
            .join("runtimes")
    } else {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("miaotype")
            .join("models")
            .join("runtimes")
    };
    if !base.is_dir() {
        return None;
    }
    let mut stack = vec![base];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path.file_name().and_then(|n| n.to_str()) == Some(DEFAULT_SHERPA_LIB_NAME)
            {
                return Some(path);
            } else if path.is_dir() {
                subdirs.push(path);
            }
        }
        subdirs.sort();
        stack.extend(subdirs);
    }
    None
}

/// Non-invasive runtime library probe (used by `miaotype doctor`).
pub fn probe_sherpa_runtime(explicit_path: Option<&Path>) -> RuntimeProbeReport {
    match SherpaRuntime::load(explicit_path) {
        Ok(rt) => RuntimeProbeReport {
            requested_path: explicit_path.map(Path::to_path_buf),
            available: true,
            version: Some(rt.version().to_owned()),
            detail: format!(
                "loaded `{}` (sherpa-onnx {})",
                rt.loaded_from(),
                rt.version()
            ),
        },
        Err(err) => RuntimeProbeReport {
            requested_path: explicit_path.map(Path::to_path_buf),
            available: false,
            version: None,
            detail: err.to_string(),
        },
    }
}

/// Configuration for [`SherpaQwen3AsrEngine`].
#[derive(Debug, Clone)]
pub struct SherpaQwen3Config {
    pub model_dir: PathBuf,
    pub runtime_lib: Option<PathBuf>,
    pub num_threads: u32,
    pub hotwords: Vec<String>,
}

struct SherpaVtable {
    create_recognizer: CreateOfflineRecognizerFn,
    destroy_recognizer: DestroyOfflineRecognizerFn,
    create_stream: CreateOfflineStreamFn,
    destroy_stream: DestroyOfflineStreamFn,
    accept_waveform: AcceptWaveformOfflineFn,
    decode_stream: DecodeOfflineStreamFn,
    get_result: GetOfflineStreamResultFn,
    destroy_result: DestroyOfflineRecognizerResultFn,
}

impl SherpaVtable {
    fn from_runtime(rt: &SherpaRuntime) -> Result<Self, AsrError> {
        Ok(Self {
            create_recognizer: rt.load_symbol(b"SherpaOnnxCreateOfflineRecognizer\0")?,
            destroy_recognizer: rt.load_symbol(b"SherpaOnnxDestroyOfflineRecognizer\0")?,
            create_stream: rt.load_symbol(b"SherpaOnnxCreateOfflineStream\0")?,
            destroy_stream: rt.load_symbol(b"SherpaOnnxDestroyOfflineStream\0")?,
            accept_waveform: rt.load_symbol(b"SherpaOnnxAcceptWaveformOffline\0")?,
            decode_stream: rt.load_symbol(b"SherpaOnnxDecodeOfflineStream\0")?,
            get_result: rt.load_symbol(b"SherpaOnnxGetOfflineStreamResult\0")?,
            destroy_result: rt.load_symbol(b"SherpaOnnxDestroyOfflineRecognizerResult\0")?,
        })
    }
}

/// Wrapper ensuring the opaque recognizer pointer is destroyed before `_runtime` unloads.
struct RecognizerHandle {
    ptr: *const SherpaOnnxOfflineRecognizer,
}

// SAFETY: Access to the recognizer pointer is serialized by `Mutex<RecognizerHandle>` inside
// `SherpaQwen3AsrEngine`.
unsafe impl Send for RecognizerHandle {}

struct StreamGuard {
    ptr: *const SherpaOnnxOfflineStream,
    destroy: DestroyOfflineStreamFn,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `SherpaOnnxCreateOfflineStream` and is destroyed once.
            unsafe { (self.destroy)(self.ptr) };
        }
    }
}

struct ResultGuard {
    ptr: *const SherpaOnnxOfflineRecognizerResult,
    destroy: DestroyOfflineRecognizerResultFn,
}

impl Drop for ResultGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `SherpaOnnxGetOfflineStreamResult` and is destroyed once.
            unsafe { (self.destroy)(self.ptr) };
        }
    }
}

/// Local Qwen3-ASR 0.6B inference engine backed by dynamically loaded `sherpa-onnx` 2.0.x.
///
/// Field ordering guarantees `recognizer` is destroyed BEFORE `_runtime` is dropped/unloaded.
pub struct SherpaQwen3AsrEngine {
    recognizer: Mutex<RecognizerHandle>,
    vtable: SherpaVtable,
    runtime_version: String,
    _runtime: SherpaRuntime,
}

impl fmt::Debug for SherpaQwen3AsrEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SherpaQwen3AsrEngine")
            .field("runtime_version", &self.runtime_version)
            .finish()
    }
}

impl SherpaQwen3AsrEngine {
    /// Validate model files read-only, verify `sherpa-onnx` 2.x ABI, and create the recognizer.
    pub fn load(config: &SherpaQwen3Config) -> Result<Self, AsrError> {
        if !(1..=64).contains(&config.num_threads) {
            return Err(AsrError::ModelInvalid {
                reason: "asr_num_threads must be between 1 and 64".to_owned(),
            });
        }

        let report = inspect_qwen3_asr_model_dir(&config.model_dir);
        if !report.valid {
            return Err(AsrError::ModelInvalid {
                reason: format!("missing: {}", report.missing.join(", ")),
            });
        }

        let runtime = SherpaRuntime::load(config.runtime_lib.as_deref())?;
        let vtable = SherpaVtable::from_runtime(&runtime)?;
        let runtime_version = runtime.version().to_owned();

        let conv_frontend = path_to_cstring(&config.model_dir.join("conv_frontend.onnx"))?;
        let encoder = path_to_cstring(
            &config.model_dir.join(
                report
                    .encoder_file
                    .as_deref()
                    .unwrap_or("encoder.int8.onnx"),
            ),
        )?;
        let decoder = path_to_cstring(
            &config.model_dir.join(
                report
                    .decoder_file
                    .as_deref()
                    .unwrap_or("decoder.int8.onnx"),
            ),
        )?;
        let tokenizer = path_to_cstring(&config.model_dir.join("tokenizer"))?;
        let provider = CString::new("cpu").expect("static cstr");
        let decoding_method = CString::new("greedy_search").expect("static cstr");

        let joined_hotwords = config
            .hotwords
            .iter()
            .map(|h| h.trim())
            .filter(|h| !h.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        let hotwords_cstr = if joined_hotwords.is_empty() {
            None
        } else {
            Some(
                CString::new(joined_hotwords).map_err(|_| AsrError::ModelInvalid {
                    reason: "hotwords contain interior NUL byte".to_owned(),
                })?,
            )
        };

        // SAFETY: Zero-initializing all C config structs is the documented sherpa-onnx pattern.
        let mut cfg: SherpaOnnxOfflineRecognizerConfig = unsafe { std::mem::zeroed() };
        cfg.feat_config.sample_rate = MODEL_SAMPLE_RATE_HZ;
        cfg.feat_config.feature_dim = MODEL_FEATURE_DIM;

        cfg.model_config.num_threads = config.num_threads as i32;
        cfg.model_config.debug = 0;
        cfg.model_config.provider = provider.as_ptr();

        cfg.model_config.qwen3_asr.conv_frontend = conv_frontend.as_ptr();
        cfg.model_config.qwen3_asr.encoder = encoder.as_ptr();
        cfg.model_config.qwen3_asr.decoder = decoder.as_ptr();
        cfg.model_config.qwen3_asr.tokenizer = tokenizer.as_ptr();
        cfg.model_config.qwen3_asr.max_total_len = QWEN3_MAX_TOTAL_LEN;
        cfg.model_config.qwen3_asr.max_new_tokens = QWEN3_MAX_NEW_TOKENS;
        cfg.model_config.qwen3_asr.temperature = QWEN3_TEMPERATURE;
        cfg.model_config.qwen3_asr.top_p = QWEN3_TOP_P;
        cfg.model_config.qwen3_asr.seed = QWEN3_SEED;
        cfg.model_config.qwen3_asr.hotwords = hotwords_cstr
            .as_ref()
            .map_or(std::ptr::null::<c_char>(), |c| c.as_ptr());

        cfg.decoding_method = decoding_method.as_ptr();

        // SAFETY: All pointers in `cfg` remain alive for the entire duration of this call.
        let ptr = unsafe { (vtable.create_recognizer)(&cfg) };
        if ptr.is_null() {
            return Err(AsrError::ModelInvalid {
                reason: "SherpaOnnxCreateOfflineRecognizer returned null".to_owned(),
            });
        }

        Ok(Self {
            recognizer: Mutex::new(RecognizerHandle { ptr }),
            vtable,
            runtime_version,
            _runtime: runtime,
        })
    }

    pub fn runtime_version(&self) -> &str {
        &self.runtime_version
    }

    /// Honest capabilities of this loaded Qwen3-ASR engine.
    pub const fn capabilities(&self) -> AsrBackendCapabilities {
        qwen3_asr_capabilities()
    }

    /// Transcribe mono `f32` PCM at an arbitrary sample rate (`sherpa-onnx` resamples internally).
    pub fn transcribe_with_sample_rate(
        &self,
        sample_rate: u32,
        pcm: &[f32],
    ) -> Result<String, AsrError> {
        if pcm.is_empty() {
            return Ok(String::new());
        }
        let sr = i32::try_from(sample_rate).map_err(|_| AsrError::InferenceFailed {
            reason: "sample rate exceeds i32 limit".to_owned(),
        })?;
        let n_samples = i32::try_from(pcm.len()).map_err(|_| AsrError::InferenceFailed {
            reason: "audio buffer exceeds i32 sample limit".to_owned(),
        })?;

        let guard = self
            .recognizer
            .lock()
            .map_err(|_| AsrError::InferenceFailed {
                reason: "ASR recognizer mutex poisoned".to_owned(),
            })?;
        if guard.ptr.is_null() {
            return Err(AsrError::InferenceFailed {
                reason: "ASR recognizer already destroyed".to_owned(),
            });
        }

        // SAFETY: `guard.ptr` is valid and serialized by the mutex.
        let stream_ptr = unsafe { (self.vtable.create_stream)(guard.ptr) };
        if stream_ptr.is_null() {
            return Err(AsrError::InferenceFailed {
                reason: "SherpaOnnxCreateOfflineStream returned null".to_owned(),
            });
        }
        let stream = StreamGuard {
            ptr: stream_ptr,
            destroy: self.vtable.destroy_stream,
        };

        // SAFETY: `stream.ptr` is valid and `pcm` has `n_samples` valid f32 items.
        unsafe {
            (self.vtable.accept_waveform)(stream.ptr, sr, pcm.as_ptr(), n_samples);
            (self.vtable.decode_stream)(guard.ptr, stream.ptr);
        }

        // SAFETY: `stream.ptr` has been decoded.
        let result_ptr = unsafe { (self.vtable.get_result)(stream.ptr) };
        if result_ptr.is_null() {
            return Err(AsrError::InferenceFailed {
                reason: "SherpaOnnxGetOfflineStreamResult returned null".to_owned(),
            });
        }
        let result = ResultGuard {
            ptr: result_ptr,
            destroy: self.vtable.destroy_result,
        };

        // SAFETY: `result.ptr` is non-null and alive until `result` drops at scope exit.
        let text_ptr = unsafe { (*result.ptr).text };
        if text_ptr.is_null() {
            return Ok(String::new());
        }
        let text = unsafe { CStr::from_ptr(text_ptr) }
            .to_string_lossy()
            .trim()
            .to_owned();
        Ok(text)
    }
}

impl Drop for SherpaQwen3AsrEngine {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.recognizer.lock()
            && !guard.ptr.is_null()
        {
            // SAFETY: Destroy the recognizer while `_runtime` is still loaded.
            unsafe { (self.vtable.destroy_recognizer)(guard.ptr) };
            guard.ptr = std::ptr::null();
        }
    }
}

impl AsrEngine for SherpaQwen3AsrEngine {
    fn transcribe(&self, pcm_16k: &[f32]) -> Result<String, AsrError> {
        self.transcribe_with_sample_rate(MODEL_SAMPLE_RATE_HZ as u32, pcm_16k)
    }
}

fn path_to_cstring(path: &Path) -> Result<CString, AsrError> {
    CString::new(path.to_string_lossy().as_bytes()).map_err(|_| AsrError::ModelInvalid {
        reason: "model path contains interior NUL byte".to_owned(),
    })
}

type FakeAsrFn = dyn Fn(&[f32]) -> Result<String, AsrError> + Send + Sync;

/// Offline stub/fake ASR engine for deterministic tests.
#[derive(Clone)]
pub struct FakeAsrEngine {
    handler: Arc<FakeAsrFn>,
}

impl FakeAsrEngine {
    pub fn returning(text: impl Into<String>) -> Self {
        let output = text.into();
        Self::from_fn(move |_| Ok(output.clone()))
    }

    pub fn failing(error: AsrError) -> Self {
        Self::from_fn(move |_| Err(error.clone()))
    }

    pub fn from_fn<F>(handler: F) -> Self
    where
        F: Fn(&[f32]) -> Result<String, AsrError> + Send + Sync + 'static,
    {
        Self {
            handler: Arc::new(handler),
        }
    }
}

impl AsrEngine for FakeAsrEngine {
    fn transcribe(&self, pcm_16k: &[f32]) -> Result<String, AsrError> {
        (self.handler)(pcm_16k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn validates_complete_and_incomplete_model_dirs_read_only() {
        let dir = unique_temp_dir("miaotype-asr-test");
        fs::create_dir_all(dir.join("tokenizer")).unwrap();
        fs::write(dir.join("conv_frontend.onnx"), b"stub").unwrap();
        fs::write(dir.join("encoder.int8.onnx"), b"stub").unwrap();
        fs::write(dir.join("decoder.onnx"), b"stub").unwrap();

        let report = inspect_qwen3_asr_model_dir(&dir);
        assert!(report.valid);
        assert_eq!(report.encoder_file.as_deref(), Some("encoder.int8.onnx"));
        assert_eq!(report.decoder_file.as_deref(), Some("decoder.onnx"));
        assert!(report.has_conv_frontend);
        assert!(report.has_tokenizer_dir);

        // Remove decoder and ensure missing list reports it.
        fs::remove_file(dir.join("decoder.onnx")).unwrap();
        let incomplete = inspect_qwen3_asr_model_dir(&dir);
        assert!(!incomplete.valid);
        assert!(incomplete.missing.iter().any(|m| m.contains("decoder")));

        // Clean up test dir.
        fs::remove_dir_all(&dir).unwrap();

        // Missing directory must not be created.
        assert!(!dir.exists());
        let missing = inspect_qwen3_asr_model_dir(&dir);
        assert!(!missing.exists);
        assert!(!missing.valid);
        assert!(
            !dir.exists(),
            "inspection must never create files or directories"
        );
    }

    #[test]
    fn missing_runtime_library_returns_runtime_unavailable() {
        let missing = Path::new("/nonexistent/miaotype/libsherpa-onnx-c-api.so");
        let err = SherpaRuntime::load(Some(missing)).unwrap_err();
        assert!(matches!(err, AsrError::RuntimeUnavailable { .. }));
    }

    #[test]
    fn fake_asr_engine_returns_configured_result() {
        let engine = FakeAsrEngine::returning("测试转写");
        assert_eq!(engine.transcribe(&[0.0; 160]).unwrap(), "测试转写");

        let failing = FakeAsrEngine::failing(AsrError::InferenceFailed {
            reason: "boom".to_owned(),
        });
        assert!(matches!(
            failing.transcribe(&[]),
            Err(AsrError::InferenceFailed { .. })
        ));
    }

    #[test]
    #[ignore = "requires local Qwen3-ASR model, sherpa-onnx 2.x library, and test WAV via env vars"]
    fn live_qwen3_asr_transcribes_wav() {
        let model_dir = PathBuf::from(
            std::env::var("MIAOTYPE_LIVE_MODEL_DIR").expect("MIAOTYPE_LIVE_MODEL_DIR must be set"),
        );
        let runtime_lib = PathBuf::from(
            std::env::var("MIAOTYPE_LIVE_SHERPA_LIB")
                .expect("MIAOTYPE_LIVE_SHERPA_LIB must be set"),
        );
        let wav_path = PathBuf::from(
            std::env::var("MIAOTYPE_LIVE_WAV").expect("MIAOTYPE_LIVE_WAV must be set"),
        );

        let load_start = Instant::now();
        let engine = SherpaQwen3AsrEngine::load(&SherpaQwen3Config {
            model_dir,
            runtime_lib: Some(runtime_lib),
            num_threads: 6,
            hotwords: Vec::new(),
        })
        .expect("load SherpaQwen3AsrEngine");
        let load_ms = load_start.elapsed().as_millis();

        let wav = read_wav_pcm16_mono_16k(&wav_path).expect("read WAV");
        let audio_secs = wav.samples.len() as f64 / wav.sample_rate as f64;

        let infer_start = Instant::now();
        let text = engine
            .transcribe_with_sample_rate(wav.sample_rate, &wav.samples)
            .expect("transcribe WAV");
        let infer_ms = infer_start.elapsed().as_millis();

        println!(
            "sherpa_version={} load_ms={} sample_rate={} audio_secs={:.2} infer_ms={} text_chars={}",
            engine.runtime_version(),
            load_ms,
            wav.sample_rate,
            audio_secs,
            infer_ms,
            text.chars().count()
        );
        println!("transcript={text}");
        assert!(!text.is_empty(), "expected non-empty live ASR transcript");
    }
}
