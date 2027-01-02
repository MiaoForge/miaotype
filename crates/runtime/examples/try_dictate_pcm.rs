//! Helper CLI to feed a synthetic 16kHz mono 16-bit PCM WAV through the exact
//! shared `TryDictateController::run_with_pcm` code path (no microphone opened,
//! no stats/learning/config writes, no LLM polish calls).
//!
//! By default outputs privacy-safe redacted stats JSON (no transcript text).
//! Pass `--show-text` explicitly when inspecting local synthetic test output.
//!
//! Usage:
//!   cargo run -p miaotype-runtime --example try_dictate_pcm -- \
//!     --model-dir <path> [--runtime-lib <path>] --wav <path> [--config <path>] [--show-text]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use miaotype_asr::read_wav_pcm16_mono_16k;
use miaotype_core::{Config, LearningStore};
use miaotype_runtime::TryDictateController;

fn main() -> ExitCode {
    let mut model_dir: Option<PathBuf> = None;
    let mut runtime_lib: Option<PathBuf> = None;
    let mut wav_path: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut learning_path: Option<PathBuf> = None;
    let mut show_text = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model-dir" => model_dir = args.next().map(PathBuf::from),
            "--runtime-lib" => runtime_lib = args.next().map(PathBuf::from),
            "--wav" => wav_path = args.next().map(PathBuf::from),
            "--config" => config_path = args.next().map(PathBuf::from),
            "--learning" => learning_path = args.next().map(PathBuf::from),
            "--show-text" => show_text = true,
            "-h" | "--help" => {
                eprintln!(
                    "usage: try_dictate_pcm --model-dir <dir> [--runtime-lib <so>] --wav <file> [--config <toml>] [--learning <json>] [--show-text]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let Some(wav_path) = wav_path else {
        eprintln!("--wav is required");
        return ExitCode::from(2);
    };
    let mut cfg = match config_path {
        Some(ref p) => match Config::from_toml_file(p) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("failed to load config: {e}");
                return ExitCode::from(1);
            }
        },
        None => Config::default(),
    };
    if let Some(dir) = model_dir {
        cfg.model_dir = Some(dir);
    }
    if runtime_lib.is_some() {
        cfg.asr_runtime_lib = runtime_lib;
    }
    let learning = learning_path.and_then(|p| LearningStore::load_or_error(&p).ok());

    let wav = match read_wav_pcm16_mono_16k(&wav_path) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("failed to read wav: {e}");
            return ExitCode::from(1);
        }
    };

    let ctrl = Arc::new(TryDictateController::system_default());
    match ctrl.run_with_pcm(wav.samples, cfg, learning) {
        Ok(snap) => {
            let output = if show_text {
                serde_json::to_string_pretty(&snap)
            } else {
                let redacted = serde_json::json!({
                    "phase": snap.phase,
                    "asr_elapsed_ms": snap.asr_elapsed_ms,
                    "scene": snap.scene,
                    "hotword_count": snap.hotword_count,
                    "hotword_echo_warning": snap.hotword_echo_warning,
                    "original_chars": snap.original_text.as_ref().map(|s| s.chars().count()).unwrap_or(0),
                    "layer1_chars": snap.layer1_text.as_ref().map(|s| s.chars().count()).unwrap_or(0),
                    "changed_by_layer1": snap.original_text != snap.layer1_text,
                });
                serde_json::to_string_pretty(&redacted)
            };
            match output {
                Ok(json) => println!("{json}"),
                Err(e) => {
                    eprintln!("failed to serialize result: {e}");
                    return ExitCode::from(1);
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("try_dictate failed: {err}");
            ExitCode::from(1)
        }
    }
}
