//! Resident `miaotyped` binary supporting `--config`, `--socket`, `--headless`,
//! and `--demo-ui <recording|processing|dispatched|pending|draft-normal|draft-multiline|draft-risk>`.

use std::cell::RefCell;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use miaotype_app::lock_screen::spawn_lock_screen_watcher;
use miaotype_app::mpris::DbusMprisController;
use miaotype_app::portal::{
    PortalShortcutsStatus, PortalStatusHandle, spawn_global_shortcuts_watcher,
};
use miaotype_app::runtime::{
    AsrEngineStatus, DaemonRuntime, NoopUiSink, RuntimeDeps, UiCommand, UiSink,
    default_monotonic_clock, serve_unix_socket,
};
use miaotype_app::settings_ui::{LearningBackend, SettingsBackend};
use miaotype_app::tray::spawn_tray;
use miaotype_app::ui::{ChannelUiSink, demo_snapshot, run_gtk_loop, run_settings_demo};
use miaotype_asr::{
    AsrEngine, AsrError, SherpaQwen3AsrEngine, SherpaQwen3Config, inspect_qwen3_asr_model_dir,
};
use miaotype_audio::SystemAudioCapture;
use miaotype_core::{
    Config, OpenAiCompatibleProvider, PolishProvider, SessionPhase, UsageStats, default_stats_path,
    today_local_date_string,
};
use miaotype_delivery::WaylandDeliveryBackend;
use miaotype_ipc::{IpcRequest, default_socket_path};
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
                    "usage: miaotyped [--config <path>] [--socket <path>] [--headless] [--demo-ui <recording|recording-voice-edit|processing|dispatched|pending|learn-suggestion|notice-error|draft-normal|draft-pending-hint|draft-multiline|draft-risk|draft-risk-long|settings|settings-style|settings-shortcuts|settings-glossary|settings-models|settings-general>]"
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

fn load_sherpa_asr_engine(
    config: &Config,
    hotwords: &[String],
) -> (Arc<dyn AsrEngine>, AsrEngineStatus) {
    match config.model_dir.clone() {
        None => (
            Arc::new(UnwiredAsrEngine {
                reason: "ASR model_dir is not configured".to_owned(),
            }),
            AsrEngineStatus::Unconfigured,
        ),
        Some(dir) => {
            let report = inspect_qwen3_asr_model_dir(&dir);
            if !report.valid {
                (
                    Arc::new(UnwiredAsrEngine {
                        reason: format!("ASR model_dir missing: {}", report.missing.join(", ")),
                    }),
                    AsrEngineStatus::MissingFiles(report.missing),
                )
            } else {
                match SherpaQwen3AsrEngine::load(&SherpaQwen3Config {
                    model_dir: dir.clone(),
                    runtime_lib: config.asr_runtime_lib.clone(),
                    num_threads: config.asr_num_threads,
                    hotwords: hotwords.to_vec(),
                }) {
                    Ok(engine) => (
                        Arc::new(engine),
                        AsrEngineStatus::Ready {
                            model_dir: Some(dir),
                        },
                    ),
                    Err(err) => (
                        Arc::new(UnwiredAsrEngine {
                            reason: err.to_string(),
                        }),
                        AsrEngineStatus::LoadFailed(err.to_string()),
                    ),
                }
            }
        }
    }
}

fn build_runtime(
    config: Config,
    config_path: Option<PathBuf>,
    ui_sink: Arc<dyn UiSink>,
) -> DaemonRuntime {
    let stats_path = default_stats_path();
    let startup_learning = stats_path
        .as_deref()
        .and_then(|p| p.parent())
        .map(|d| d.join("learning.json"))
        .and_then(|p| miaotype_core::LearningStore::load_or_error(&p).ok());
    let startup_hotwords = miaotype_core::select_hotwords(
        &config.glossary,
        startup_learning.as_ref(),
        config.glossary.scene,
        None,
        config.glossary.hotword_budget,
    );
    let (asr, asr_status) = load_sherpa_asr_engine(&config, &startup_hotwords);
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
        stats_path,
        audio: Arc::new(SystemAudioCapture::new()),
        asr,
        polish,
        delivery: Arc::new(WaylandDeliveryBackend::new()),
        ui_sink,
        clock: default_monotonic_clock(),
    })
    .with_asr_status(asr_status)
    .with_asr_loader(Arc::new(load_sherpa_asr_engine))
    .with_mpris(Arc::new(DbusMprisController::new()))
    .with_focused_text_observer(Arc::new(miaotype_linux::AtspiFocusedTextObserver))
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
        let stop_flag = Arc::new(AtomicBool::new(false));
        let _ = flag::register(SIGINT, Arc::clone(&stop_flag));
        let _ = flag::register(SIGTERM, Arc::clone(&stop_flag));

        let settings_page = match demo_mode.as_str() {
            "settings" => Some("overview"),
            "settings-style" => Some("style"),
            "settings-shortcuts" => Some("shortcuts"),
            "settings-glossary" => Some("glossary"),
            "settings-models" => Some("models"),
            "settings-general" => Some("general"),
            _ => None,
        };
        if let Some(initial_page) = settings_page {
            let demo_cfg = load_config(args.config).map(|(c, _)| c).unwrap_or_default();
            let cfg_cell = Rc::new(RefCell::new(demo_cfg));
            let today = today_local_date_string();
            let mut stats = UsageStats::default();
            let sample_days = stats.last_7_days(&today);
            for (idx, (date, _)) in sample_days.iter().enumerate() {
                let chars = match idx {
                    0 => 320,
                    1 => 180,
                    2 => 540,
                    3 => 410,
                    4 => 620,
                    5 => 290,
                    _ => 480,
                };
                stats.record_dictation(date, chars, chars * 250);
            }
            let load_cfg = Rc::clone(&cfg_cell);
            let save_cfg = Rc::clone(&cfg_cell);
            let stats_rc = Rc::new(stats);
            let demo_asr_cfg = Rc::clone(&cfg_cell);
            let backend = SettingsBackend {
                load_config: Rc::new(move || load_cfg.borrow().clone()),
                save_config: Rc::new(move |next| {
                    // Demo mode validates in memory without modifying real config files.
                    next.validate().map_err(|e| e.to_string())?;
                    *save_cfg.borrow_mut() = next;
                    Ok(())
                }),
                load_stats: Rc::new(move || (*stats_rc).clone()),
                asr_status: Rc::new(move || match demo_asr_cfg.borrow().model_dir.clone() {
                    Some(dir) if inspect_qwen3_asr_model_dir(&dir).valid => {
                        AsrEngineStatus::Ready {
                            model_dir: Some(dir),
                        }
                    }
                    Some(dir) => {
                        let rep = inspect_qwen3_asr_model_dir(&dir);
                        AsrEngineStatus::MissingFiles(rep.missing)
                    }
                    None => AsrEngineStatus::Unconfigured,
                }),
                portal_status: Rc::new(|| PortalShortcutsStatus::Disabled),
                learning: LearningBackend {
                    learning_path: None,
                    config_path: None,
                    reload_learning: Rc::new(|| Ok(())),
                    reload_config: Rc::new(|| Ok(())),
                    is_demo: true,
                },
                lock_check: None,
                is_demo: true,
            };
            run_settings_demo(backend, initial_page, stop_flag);
            return ExitCode::SUCCESS;
        }

        let Some(snap) = demo_snapshot(&demo_mode) else {
            eprintln!("unknown --demo-ui mode: {demo_mode}");
            return ExitCode::from(2);
        };
        let (_sink, rx) = ChannelUiSink::pair();
        let demo_rms = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let demo_settings_flag = Arc::new(AtomicBool::new(false));
        run_gtk_loop(
            rx,
            Some(snap),
            stop_flag,
            demo_rms,
            demo_settings_flag,
            None,
            None,
            |_| {},
            || {},
        );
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
        let lock_rt = runtime.clone();
        let _lock_watcher = spawn_lock_screen_watcher(
            runtime.lock_state_flag(),
            move || lock_rt.handle_ui_command(UiCommand::SensitiveOrLock),
            Arc::clone(&stop_flag),
        );
        let tick_rt = runtime.clone();
        let tick_stop = Arc::clone(&stop_flag);
        let ticker = thread::spawn(move || {
            while !tick_stop.load(Ordering::Acquire) {
                tick_rt.tick();
                thread::sleep(Duration::from_millis(200));
            }
        });
        let res = serve_unix_socket(&runtime, &socket_path, Arc::clone(&stop_flag));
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

    let client = miaotype_app::settings_client::SettingsClient::configured(
        config_path.clone(),
        socket_path.clone(),
    );
    let portal_enabled = config.features.global_shortcuts_portal_enabled;
    let (sink, rx) = ChannelUiSink::pair();
    let runtime = build_runtime(config, config_path, Arc::new(sink));

    let lock_rt = runtime.clone();
    let _lock_watcher = spawn_lock_screen_watcher(
        runtime.lock_state_flag(),
        move || lock_rt.handle_ui_command(UiCommand::SensitiveOrLock),
        Arc::clone(&stop_flag),
    );

    let portal_status = PortalStatusHandle::new(PortalShortcutsStatus::Disabled);
    let _portal_watcher = if portal_enabled {
        let toggle_rt = runtime.clone();
        let cmd_rt = runtime.clone();
        spawn_global_shortcuts_watcher(
            portal_status.clone(),
            Arc::clone(&stop_flag),
            move || {
                let _ = toggle_rt.handle_ipc(IpcRequest::Toggle);
            },
            move || {
                let _ = cmd_rt.handle_ipc(IpcRequest::CommandToggle);
            },
        )
    } else {
        None
    };

    let tray_toggle_rt = runtime.clone();
    let tray_show_rt = runtime.clone();
    let tray_handle = spawn_tray(
        runtime.open_settings_flag(),
        Arc::clone(&stop_flag),
        move || {
            let _ = tray_toggle_rt.handle_ipc(IpcRequest::Toggle);
        },
        move || {
            let _ = tray_show_rt.handle_ipc(IpcRequest::Show);
        },
    )
    .map(Arc::new);

    let ipc_rt = runtime.clone();
    let ipc_stop = Arc::clone(&stop_flag);
    let ipc_sock = socket_path.clone();
    let ipc_thread = thread::spawn(move || {
        if let Err(err) = serve_unix_socket(&ipc_rt, &ipc_sock, ipc_stop) {
            eprintln!("ipc server error: {err}");
        }
    });

    let cmd_rt = runtime.clone();
    let (ui_cmd_tx, ui_cmd_rx) = std::sync::mpsc::channel::<UiCommand>();
    let ui_stop = stop_flag.clone();
    let ui_cmd_thread = thread::Builder::new()
        .name("miaotype-ui-cmd".to_owned())
        .spawn(move || {
            // GTK may retain a sender in a widget after app.quit().
            while !ui_stop.load(Ordering::Acquire) {
                match ui_cmd_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(cmd) => cmd_rt.handle_ui_command(cmd),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    let tick_rt = runtime.clone();
    let tick_stop = Arc::clone(&stop_flag);
    let tray_tick_handle = tray_handle.clone();
    let tick_thread = thread::Builder::new()
        .name("miaotype-ticker".to_owned())
        .spawn(move || {
            let mut last_tray_state = (SessionPhase::Idle, false);
            while !tick_stop.load(Ordering::Acquire) {
                tick_rt.tick();
                if let Some(ref tray) = tray_tick_handle
                    && let Some(status) = tick_rt.handle_ipc(IpcRequest::Ping).status
                {
                    let next = (status.phase, status.draft_risk_flagged);
                    if next != last_tray_state {
                        last_tray_state = next;
                        tray.update_status(next.0, next.1);
                    }
                }
                thread::sleep(Duration::from_millis(200));
            }
        })
        .ok();

    let cfg_rt = runtime.clone();
    let save_rt = runtime.clone();
    let stats_rt = runtime.clone();
    let asr_status_rt = runtime.clone();
    let learn_reload_rt = runtime.clone();
    let cfg_reload_rt = runtime.clone();
    let lock_flag = runtime.lock_state_flag();
    let learning_path = runtime.learning_path();
    let config_path = runtime.config_path();
    let live_rms = runtime.live_rms_atomic();
    let open_settings_flag = runtime.open_settings_flag();
    let settings_backend = SettingsBackend {
        load_config: Rc::new(move || cfg_rt.current_config()),
        save_config: Rc::new(move |next| save_rt.save_and_apply_config(next)),
        load_stats: Rc::new(move || stats_rt.current_stats()),
        asr_status: Rc::new(move || asr_status_rt.asr_engine_status()),
        portal_status: Rc::new(move || portal_status.get()),
        learning: LearningBackend {
            learning_path,
            config_path,
            reload_learning: Rc::new(move || learn_reload_rt.reload_learning_from_disk()),
            reload_config: Rc::new(move || cfg_reload_rt.reload_config_from_disk()),
            is_demo: false,
        },
        lock_check: Some(Arc::new(move || lock_flag.is_blocking())),
        is_demo: false,
    };
    run_gtk_loop(
        rx,
        None,
        Arc::clone(&stop_flag),
        live_rms,
        open_settings_flag,
        Some(settings_backend),
        client,
        move |cmd| {
            let _ = ui_cmd_tx.send(cmd);
        },
        || {},
    );

    if let Some(tray) = tray_handle
        && let Ok(owned) = Arc::try_unwrap(tray)
    {
        owned.shutdown();
    }
    stop_flag.store(true, Ordering::Release);
    if let Some(handle) = tick_thread {
        let _ = handle.join();
    }
    if let Some(handle) = ui_cmd_thread {
        let _ = handle.join();
    }
    let _ = ipc_thread.join();
    runtime.shutdown();
    ExitCode::SUCCESS
}
