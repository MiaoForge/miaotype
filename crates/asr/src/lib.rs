//! Read-only Qwen3-ASR model validation and optional dynamic `sherpa-onnx`
//! runtime loading (zero compile-time native library dependency).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use libloading::Library;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_SHERPA_LIB_NAME: &str = "libsherpa-onnx-c-api.so";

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
    pub detail: String,
}

/// Dynamically loaded `sherpa-onnx` C API handle (safe to construct without FFI headers).
pub struct SherpaRuntime {
    _library: Library,
    loaded_from: String,
}

impl fmt::Debug for SherpaRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SherpaRuntime")
            .field("loaded_from", &self.loaded_from)
            .finish()
    }
}

impl SherpaRuntime {
    /// Attempt to load `explicit_path` if provided, otherwise `libsherpa-onnx-c-api.so`.
    pub fn load(explicit_path: Option<&Path>) -> Result<Self, AsrError> {
        let target = match explicit_path {
            Some(path) => path.to_string_lossy().into_owned(),
            None => DEFAULT_SHERPA_LIB_NAME.to_owned(),
        };
        // SAFETY: Loading a shared library executes its init routines; we only load
        // either the user-configured `asr_runtime_lib` path or the standard
        // `libsherpa-onnx-c-api.so` library name.
        let lib = unsafe { Library::new(&target) }.map_err(|err| AsrError::RuntimeUnavailable {
            reason: format!("could not load `{target}`: {err}"),
        })?;
        Ok(Self {
            _library: lib,
            loaded_from: target,
        })
    }

    pub fn loaded_from(&self) -> &str {
        &self.loaded_from
    }
}

/// Non-invasive runtime library probe (used by `miaotype doctor`).
pub fn probe_sherpa_runtime(explicit_path: Option<&Path>) -> RuntimeProbeReport {
    match SherpaRuntime::load(explicit_path) {
        Ok(rt) => RuntimeProbeReport {
            requested_path: explicit_path.map(Path::to_path_buf),
            available: true,
            detail: format!("loaded `{}`", rt.loaded_from()),
        },
        Err(err) => RuntimeProbeReport {
            requested_path: explicit_path.map(Path::to_path_buf),
            available: false,
            detail: err.to_string(),
        },
    }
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
    use std::time::{SystemTime, UNIX_EPOCH};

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
}
