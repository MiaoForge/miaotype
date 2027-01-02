import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AudioDevicesResultDto,
  AutostartStatusDto,
  FillerAdaptLevel,
  LearningActionResultDto,
  LearningCenterDto,
  LocalLlmServiceDto,
  MicTestLevelPayload,
  MicTestResultDto,
  ModelDownloadProgressPayload,
  ModelDownloadResultDto,
  PlatformCapabilityReportDto,
  SaveSettingsResultDto,
  SettingsDto,
  SettingsOverviewDto,
  SettingsPatchDto,
  StyleDto,
  StylePreviewResponse,
  TryDictateSnapshot,
  UpdateCheckDto,
  UpdateInstallResultDto,
  UpdateProgressPayload,
  UsageStatsDto,
} from "../types/settings";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function makeMockSettings(): SettingsDto {
  return {
    config_path: "<preview>/config.toml",
    config_dir: "<preview>",
    config_exists: false,
    recording_max_secs: 60,
    draft_ttl_secs: 60,
    quick_paste_enabled: false,
    window_level_paste: false,
    auto_expand_draft: true,
    audio_input_device: null,
    audio_fallback_to_default: true,
    model_dir: null,
    asr_num_threads: 6,
    style: {
      conciseness: "light",
      tone: "balanced",
      semantic_formatting: true,
      preset: "default",
      clean_fillers: true,
      dedupe_repetition: true,
      allow_reorder: true,
      merge_self_corrections: true,
      auto_lists: true,
      auto_paragraphs: true,
      custom_prompt: null,
      remove_fillers: [],
      keep_words: [],
      examples: [],
    },
    features: {
      selection_command_enabled: true,
      clipboard_learn_enabled: true,
      atspi_inplace_learn_enabled: true,
      offline_quick_ask_enabled: false,
      mpris_pause_enabled: false,
      global_shortcuts_portal_enabled: false,
    },
    glossary: {
      terms: ["Qwen3", "SystemVerilog", "Typeless"],
      aliases: {
        昆山: "Qwen3",
        Typelise: "Typeless",
      },
    },
    polish: {
      configured: true,
      enabled: true,
      model: "Qwen3-4B-Instruct-2507",
      is_remote: false,
      has_api_key: false,
      has_api_key_env: false,
      timeout_ms: 8000,
      allow_remote: false,
    },
    is_fully_offline: true,
    unknown_keys_preserved: false,
  };
}

function makeMockStats(): UsageStatsDto {
  const days = [
    { date: "2026-12-26", chars: 320 },
    { date: "2026-12-27", chars: 180 },
    { date: "2026-12-28", chars: 540 },
    { date: "2026-12-29", chars: 410 },
    { date: "2026-12-30", chars: 620 },
    { date: "2026-12-31", chars: 290 },
    { date: "2027-01-01", chars: 480 },
  ];
  return {
    today_chars: 480,
    estimated_saved_secs: 420,
    last_7_days: days,
  };
}

function makeMockOverview(): SettingsOverviewDto {
  return {
    version: "0.1.6",
    repo_url: "https://github.com/MiaoForge/miaotype",
    daemon: {
      online: false,
      phase: null,
      detail: "浏览器预览模式（未连接本地守护进程）",
    },
    asr: {
      state: "unconfigured",
      label: "未配置语音模型",
      detail: "请在模型库下载或配置本地模型目录",
      model_name: null,
    },
    portal: {
      state: "disabled",
      label: "未启用（使用外部快捷键）",
      version: null,
    },
    autostart: {
      available: false,
      enabled: false,
      detail: "浏览器预览模式",
    },
    local_llm: {
      available: false,
      binary_ready: false,
      model_ready: false,
      active: false,
      endpoint: "http://127.0.0.1:18080/v1",
      model_name: null,
      detail: "浏览器预览模式",
    },
    learning: {
      alias_candidates: [],
      filler_observations: [],
    },
    models_dir: "<preview>/models",
    models: [
      {
        id: "qwen3-asr-0.6b-int8",
        display_name: "Qwen3-ASR 0.6B INT8",
        description: "中英混排本地语音识别（sherpa-onnx）",
        kind: "asr_archive",
        size_bytes: 878_702_423,
        size_human: "838 MiB",
        installed: false,
        has_sha256: false,
      },
      {
        id: "qwen3-4b-instruct-2507-q4_k_m",
        display_name: "Qwen3-4B-Instruct-2507 (Q4_K_M)",
        description: "推荐 · 纯指令无思考延迟，适合独显/高配本地整理",
        kind: "llm_gguf",
        size_bytes: 2_497_281_120,
        size_human: "2.33 GiB",
        installed: false,
        has_sha256: true,
      },
      {
        id: "qwen3-1.7b-q4_k_m",
        display_name: "Qwen3-1.7B (Q4_K_M)",
        description: "轻量 · 低显存/核显本地整理模型",
        kind: "llm_gguf",
        size_bytes: 1_107_409_472,
        size_human: "1.03 GiB",
        installed: false,
        has_sha256: true,
      },
    ],
    capabilities: {
      platform: "preview",
      auto_paste_safe: false,
      degraded_reasons: ["浏览器预览模式，未探测真实桌面能力"],
      mic_opened: false,
      clipboard_touched: false,
      capabilities: [
        {
          id: "non_activating_overlay",
          label: "非激活浮窗",
          status: "unknown",
          verified: false,
          reason: "浏览器预览模式未连接宿主",
          recovery_hint: "在 Tauri 桌面客户端中执行只读自检",
        },
        {
          id: "audio_capture",
          label: "麦克风采集",
          status: "unknown",
          verified: false,
          reason: "未开麦实测首帧与尾帧",
          recovery_hint: "点击试音执行 5 秒非转写检测",
        },
        {
          id: "quick_paste_trigger",
          label: "单次粘贴触发",
          status: "unsupported",
          verified: false,
          reason: "预览模式已禁用自动粘贴",
          recovery_hint: "在桌面环境中实测且默认保留手动复制",
        },
      ],
    },
  };
}

let mockSettingsState: SettingsDto | null = null;

export const settingsApi = {
  async getSettings(): Promise<SettingsDto> {
    if (!isTauriRuntime()) {
      mockSettingsState ??= makeMockSettings();
      return structuredClone(mockSettingsState);
    }
    return invoke<SettingsDto>("get_settings");
  },

  async saveSettings(
    patch: SettingsPatchDto,
    glossaryOnly: boolean,
    base: SettingsPatchDto,
  ): Promise<SaveSettingsResultDto> {
    if (!isTauriRuntime()) {
      const prev = mockSettingsState ?? makeMockSettings();
      const next: SettingsDto = {
        ...prev,
        recording_max_secs: patch.recording_max_secs,
        draft_ttl_secs: patch.draft_ttl_secs,
        quick_paste_enabled: patch.quick_paste_enabled,
        window_level_paste: patch.window_level_paste,
        auto_expand_draft: patch.auto_expand_draft,
        audio_input_device: patch.audio_input_device,
        audio_fallback_to_default: patch.audio_fallback_to_default,
        model_dir: patch.model_dir,
        style: { ...patch.style },
        features: { ...patch.features },
        glossary: {
          terms: [...patch.glossary.terms],
          aliases: { ...patch.glossary.aliases },
        },
        polish: prev.polish.configured
          ? {
              ...prev.polish,
              enabled: patch.polish_enabled ?? prev.polish.enabled,
            }
          : prev.polish,
      };
      next.is_fully_offline = !(next.polish.configured && next.polish.enabled && next.polish.is_remote);
      mockSettingsState = next;
      return {
        settings: structuredClone(next),
        reload_status: "daemon_offline",
        reload_message: "浏览器预览模式：仅内存更新，未写盘",
      };
    }
    return invoke<SaveSettingsResultDto>("save_settings", { patch, glossaryOnly, base });
  },

  async getUsageStats(): Promise<UsageStatsDto> {
    if (!isTauriRuntime()) return makeMockStats();
    return invoke<UsageStatsDto>("get_usage_stats");
  },

  async getOverview(): Promise<SettingsOverviewDto> {
    if (!isTauriRuntime()) return makeMockOverview();
    return invoke<SettingsOverviewDto>("get_overview");
  },

  async listAudioDevices(): Promise<AudioDevicesResultDto> {
    if (!isTauriRuntime()) {
      return { devices: [], error: null };
    }
    return invoke<AudioDevicesResultDto>("list_audio_devices");
  },

  async setAutostart(enabled: boolean): Promise<AutostartStatusDto> {
    if (!isTauriRuntime()) {
      return {
        available: false,
        enabled,
        detail: "浏览器预览模式不支持修改自启",
      };
    }
    return invoke<AutostartStatusDto>("set_autostart", { enabled });
  },

  async checkForUpdates(): Promise<UpdateCheckDto> {
    if (!isTauriRuntime()) {
      return {
        current_version: "0.1.6",
        status: "up_to_date",
        latest_version: null,
        release_url: null,
        can_self_update: false,
        message: "预览模式跳过联网检查",
      };
    }
    return invoke<UpdateCheckDto>("check_for_updates");
  },

  async installUpdate(): Promise<UpdateInstallResultDto> {
    if (!isTauriRuntime()) {
      throw new Error("预览模式不支持自动安装更新");
    }
    return invoke<UpdateInstallResultDto>("install_update");
  },

  async listenUpdateProgress(
    cb: (payload: UpdateProgressPayload) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) {
      return () => {};
    }
    return listen<UpdateProgressPayload>("app-update-progress", (ev) => {
      cb(ev.payload);
    });
  },

  async runDiagnostics(): Promise<PlatformCapabilityReportDto> {
    if (!isTauriRuntime()) return makeMockOverview().capabilities;
    return invoke<PlatformCapabilityReportDto>("run_diagnostics");
  },

  async runMicTest(deviceId: string | null): Promise<MicTestResultDto> {
    if (!isTauriRuntime()) {
      return {
        status: "blocked",
        peak_rms: "0.000",
        duration_ms: 0,
        saved_audio: false,
        message: "浏览器预览模式不会打开麦克风",
      };
    }
    return invoke<MicTestResultDto>("run_mic_test", { deviceId });
  },

  async stopMicTest(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>("stop_mic_test");
  },

  async listenMicTestLevel(
    cb: (payload: MicTestLevelPayload) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) {
      return () => {};
    }
    return listen<MicTestLevelPayload>("mic-test-level", (ev) => {
      cb(ev.payload);
    });
  },

  async startModelDownload(
    id: string,
    mirrorFirst: boolean,
  ): Promise<ModelDownloadResultDto> {
    if (!isTauriRuntime()) {
      throw new Error("浏览器预览模式不支持下载模型");
    }
    return invoke<ModelDownloadResultDto>("start_model_download", { id, mirrorFirst });
  },

  async startLocalLlmService(): Promise<LocalLlmServiceDto> {
    if (!isTauriRuntime()) {
      throw new Error("浏览器预览模式不支持启动本地整理服务");
    }
    return invoke<LocalLlmServiceDto>("start_local_llm_service");
  },

  async stopLocalLlmService(): Promise<LocalLlmServiceDto> {
    if (!isTauriRuntime()) {
      throw new Error("浏览器预览模式不支持停止本地整理服务");
    }
    return invoke<LocalLlmServiceDto>("stop_local_llm_service");
  },

  async listenDownloadProgress(
    cb: (payload: ModelDownloadProgressPayload) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) {
      return () => {};
    }
    return listen<ModelDownloadProgressPayload>("model-download-progress", (ev) => {
      cb(ev.payload);
    });
  },

  async previewStyleTiers(
    inputText: string,
    style: StyleDto,
    uiIsRemote: boolean,
  ): Promise<StylePreviewResponse> {
    if (!isTauriRuntime()) {
      return {
        input_text: inputText,
        is_remote: false,
        remote_notice: null,
        items: [
          {
            conciseness: style.conciseness,
            is_current: true,
            text: inputText,
            diff_summary: "浏览器预览模式未连接整理模型",
            elapsed_ms: 0,
            polish_status: "disabled",
            degrade_reason: null,
            risk_flagged: false,
          },
        ],
      };
    }
    return invoke<StylePreviewResponse>("preview_style_tiers", {
      inputText,
      style,
      uiIsRemote,
    });
  },

  async getLearningCenter(): Promise<LearningCenterDto> {
    if (!isTauriRuntime()) {
      return {
        paused: false,
        corrupted: false,
        error: null,
        learning_path: "<preview>/learning.json",
        rules: [],
        filler_observations: [],
        layout_preferences: [],
        style_suggestions: [],
        adapted_filler_count: 0,
        adapted_layout_count: 0,
      };
    }
    return invoke<LearningCenterDto>("get_learning_center");
  },

  async learningSetPaused(paused: boolean): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: {
          paused,
          corrupted: false,
          error: null,
          learning_path: "<preview>/learning.json",
          rules: [],
          filler_observations: [],
          layout_preferences: [],
          style_suggestions: [],
          adapted_filler_count: 0,
          adapted_layout_count: 0,
        },
        settings: null,
        reload_status: "daemon_offline",
        message: paused ? "已暂停自动学习（预览模式）" : "已恢复自动学习（预览模式）",
      };
    }
    return invoke<LearningActionResultDto>("learning_set_paused", { paused });
  },

  async learningRevokeRule(from: string, to?: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_revoke_rule", {
      from,
      to: to ?? null,
    });
  },

  async learningIgnoreRule(from: string, to: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_ignore_rule", { from, to });
  },

  async learningUnignoreRule(from: string, to: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_unignore_rule", { from, to });
  },

  async learningClearAuto(): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_clear_auto");
  },

  async learningAsTerm(from: string, to: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_as_term", { from, to });
  },

  async learningAlwaysReplace(from: string, to: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_always_replace", { from, to });
  },

  async learningAdoptFiller(
    word: string,
    level: FillerAdaptLevel,
  ): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_adopt_filler", { word, level });
  },

  async learningRevokeFiller(word: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_revoke_filler", { word });
  },

  async learningAdoptLayout(key: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_adopt_layout", { key });
  },

  async learningRevokeLayout(key: string): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_revoke_layout", { key });
  },

  async learningResetAdaptations(): Promise<LearningActionResultDto> {
    if (!isTauriRuntime()) {
      return {
        center: await settingsApi.getLearningCenter(),
        settings: null,
        reload_status: "daemon_offline",
        message: "预览模式未连接后端",
      };
    }
    return invoke<LearningActionResultDto>("learning_reset_adaptations");
  },

  async cancelStylePreview(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>("cancel_style_preview");
  },

  async startTryDictate(): Promise<TryDictateSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error("浏览器预览模式不支持本地麦克风试说");
    }
    return invoke<TryDictateSnapshot>("start_try_dictate");
  },

  async stopTryDictate(): Promise<TryDictateSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error("浏览器预览模式不支持本地麦克风试说");
    }
    return invoke<TryDictateSnapshot>("stop_try_dictate");
  },

  async cancelTryDictate(expectedGeneration?: number): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>("cancel_try_dictate", {
      expectedGeneration: expectedGeneration ?? null,
    });
  },

  async clearTryDictate(): Promise<TryDictateSnapshot> {
    if (!isTauriRuntime()) {
      return {
        phase: "idle",
        generation: 0,
        elapsed_ms: 0,
        max_duration_ms: 15000,
        level_rms: 0,
        asr_elapsed_ms: null,
        original_text: null,
        layer1_text: null,
        hotword_echo_warning: false,
        scene: "general",
        hotword_count: 0,
        fell_back_to_default_mic: false,
        error_message: null,
      };
    }
    return invoke<TryDictateSnapshot>("clear_try_dictate");
  },

  async getTryDictateStatus(): Promise<TryDictateSnapshot> {
    if (!isTauriRuntime()) {
      return {
        phase: "idle",
        generation: 0,
        elapsed_ms: 0,
        max_duration_ms: 15000,
        level_rms: 0,
        asr_elapsed_ms: null,
        original_text: null,
        layer1_text: null,
        hotword_echo_warning: false,
        scene: "general",
        hotword_count: 0,
        fell_back_to_default_mic: false,
        error_message: null,
      };
    }
    return invoke<TryDictateSnapshot>("get_try_dictate_status");
  },

  async openConfigDir(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>("open_config_dir");
  },

  async openExternalUrl(url: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>("open_external_url", { url });
  },
};
