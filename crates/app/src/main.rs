//! Resident `miaotyped` binary supporting `--config`, `--socket`, `--headless`,
//! and `--demo-ui <recording|processing|dispatched|pending|draft-normal|draft-multiline|draft-risk>`.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use miaotype_app::runtime::{
    DaemonRuntime, NoopUiSink, RuntimeDeps, UiSink, default_monotonic_clock,
};
use miaotype_app::ui::{ChannelUiSink, demo_snapshot, run_gtk_loop};
use miaotype_asr::{
    AsrEngine, AsrError, SherpaQwen3AsrEngine, SherpaQwen3Config, inspect_qwen3_asr_model_dir,
};
use miaotype_audio::SystemAudioCapture;
use miaotype_core::{Config, OpenAiCompatibleProvider, PolishProvider, default_stats_path};
use miaotype_delivery::WaylandDeliveryBackend;
use miaotype_ipc::default_socket_path;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::flag;

/// Placeholder ASR engine used when `sherpa-onnx` C API inference symbols are not yet wired.
struct UnwiredAsrEngine {
    reason: String,
}

impl AsrEngine for UnwiredAsrEngine {
    fn transcribe(&self, _pcm_16k: &[f32]) -> Result<String, AsrError> {
        Err(AsrError::RuntimeUnavailable {
            reason: self.reason.clone(),
        })
    }
}

struct CliArgs {
    config: Option<PathBuf>,
    socket: Option<PathBuf>,
    headless: bool,
    demo_ui: Option<String>,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = CliArgs {
        config: None,
        socket: None,
        headless: false,
        demo_ui: None,
    };
    let mut iter = env::args().skip(1);
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--config" => {
                let p = iter.next().ok_or("--config requires a path")?;
                args.config = Some(PathBuf::from(p));
            }
            "--socket" => {
                let p = iter.next().ok_or("--socket requires a path")?;
                args.socket = Some(PathBuf::from(p));
            }
            "--headless" => {
                args.headless = true;
            }
            "--demo-ui" => {
                let m = iter.next().ok_or("--demo-ui requires a mode")?;
                args.demo_ui = Some(m);
            }
            "-h" | "--help" => {
                return Err(
                    "usage: miaotyped [--config <path>] [--socket <path>] [--headless] [--demo-ui <recording|processing|dispatched|pending|draft-normal|draft-multiline|draft-risk>]"
                        .to_owned(),
                );
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(args)
}

fn load_config(path_override: Option<PathBuf>) -> Result<(Config, Option<PathBuf>), String> {
    let explicit = path_override.is_some();
    let path = path_override.or_else(|| {
        env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("miaotype").join("config.toml"))
            .or_else(|| {
                env::var_os("HOME").filter(|v| !v.is_empty()).map(|v| {
                    PathBuf::from(v)
                        .join(".config")
                        .join("miaotype")
                        .join("config.toml")
                })
            })
    });
    match path {
        Some(p) if p.is_file() => Config::from_toml_file(&p)
            .map(|cfg| (cfg, Some(p)))
            .map_err(|e| e.to_string()),
        Some(_) if explicit => Err("specified --config file does not exist".to_owned()),
        other => Ok((Config::default(), other)),
    }
}

fn build_runtime(
    config: Config,
    config_path: Option<PathBuf>,
    ui_sink: Arc<dyn UiSink>,
) -> DaemonRuntime {
    let asr: Arc<dyn AsrEngine> = match config.model_dir.clone() {
        None => Arc::new(UnwiredAsrEngine {
            reason: "ASR model_dir is not configured".to_owned(),
        }),
        Some(dir) => {
            let report = inspect_qwen3_asr_model_dir(&dir);
            if !report.valid {
                Arc::new(UnwiredAsrEngine {
                    reason: format!("ASR model_dir missing: {}", report.missing.join(", ")),
                })
            } else {
                match SherpaQwen3AsrEngine::load(&SherpaQwen3Config {
                    model_dir: dir,
                    runtime_lib: config.asr_runtime_lib.clone(),
                    num_threads: config.asr_num_threads,
                    hotwords: config.glossary.terms.clone(),
                }) {
                    Ok(engine) => Arc::new(engine),
                    Err(err) => Arc::new(UnwiredAsrEngine {
                        reason: err.to_string(),
                    }),
                }
            }
        }
    };
    let polish: Option<Arc<dyn PolishProvider>> = config.polish.as_ref().and_then(|pc| {
        if !pc.enabled {
            return None;
        }
        OpenAiCompatibleProvider::from_config(pc)
            .ok()
            .map(|p| Arc::new(p) as Arc<dyn PolishProvider>)
    });

    DaemonRuntime::new(RuntimeDeps {
        config,
        config_path,
        stats_path: default_stats_path(),
        audio: Arc::new(SystemAudioCapture::new()),
        asr,
        polish,
        delivery: Arc::new(WaylandDeliveryBackend::new()),
        ui_sink,
        clock: default_monotonic_clock(),
    })
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };

    if let Some(demo_mode) = args.demo_ui {
        let Some(snap) = demo_snapshot(&demo_mode) else {
            eprintln!("unknown --demo-ui mode: {demo_mode}");
            return ExitCode::from(2);
        };
        let stop_flag = Arc::new(AtomicBool::new(false));
        let _ = flag::register(SIGINT, Arc::clone(&stop_flag));
        let _ = flag::register(SIGTERM, Arc::clone(&stop_flag));
        let (_sink, rx) = ChannelUiSink::pair();
        let demo_rms = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        run_gtk_loop(rx, Some(snap), stop_flag, demo_rms, |_| {}, || {});
        return ExitCode::SUCCESS;
    }

    let (config, config_path) = match load_config(args.config) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let socket_path = args.socket.unwrap_or_else(default_socket_path);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let _ = flag::register(SIGINT, Arc::clone(&stop_flag));
    let _ = flag::register(SIGTERM, Arc::clone(&stop_flag));

    if args.headless {
        let runtime = build_runtime(config, config_path, Arc::new(NoopUiSink));
        let tick_rt = runtime.clone();
        let tick_stop = Arc::clone(&stop_flag);
        let ticker = thread::spawn(move || {
            while !tick_stop.load(Ordering::Acquire) {
                tick_rt.tick();
                thread::sleep(Duration::from_millis(200));
            }
        });
        let res = runtime.serve_unix_socket(&socket_path, Arc::clone(&stop_flag));
        stop_flag.store(true, Ordering::Release);
        let _ = ticker.join();
        runtime.shutdown();
        return match res {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("ipc server error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let (sink, rx) = ChannelUiSink::pair();
    let runtime = build_runtime(config, config_path, Arc::new(sink));

    let ipc_rt = runtime.clone();
    let ipc_stop = Arc::clone(&stop_flag);
    let ipc_sock = socket_path.clone();
    let ipc_thread = thread::spawn(move || {
        if let Err(err) = ipc_rt.serve_unix_socket(&ipc_sock, ipc_stop) {
            eprintln!("ipc server error: {err}");
        }
    });

    let cmd_rt = runtime.clone();
    let tick_rt = runtime.clone();
    let live_rms = runtime.live_rms_atomic();
    run_gtk_loop(
        rx,
        None,
        Arc::clone(&stop_flag),
        live_rms,
        move |cmd| cmd_rt.handle_ui_command(cmd),
        move || tick_rt.tick(),
    );

    stop_flag.store(true, Ordering::Release);
    let _ = ipc_thread.join();
    runtime.shutdown();
    ExitCode::SUCCESS
}
