# P2.1 离线真实 WAV 识别基准说明

`miaotype-eval --mode p2-bench` 用于在**严格离线**条件下，使用相同设备、模型版本、线程数和合成/授权 WAV 录音比较四种识别策略，不读取用户配置、不连接守护进程或网络、不改写生产默认行为。

## 已核实的 `sherpa-onnx` v2.0.3 Qwen3-ASR FFI 能力边界

来自 `crates/asr/src/ffi.rs` 与 `crates/asr/src/lib.rs`：

- `supports_hotwords_on_load`: `true`（仅在创建识别器时传入 `qwen3_asr.hotwords`）
- `hotword_reload_in_place`: `false`（切换热词需重建第二个识别器实例，增加加载耗时与内存）
- `provides_timestamps`: `false`（未验证或暴露 Qwen3-ASR 时间戳）
- `provides_nbest_candidates`: `false`（仅返回单一 `greedy_search` 文本）
- `provides_confidence`: `false`（绝不伪造置信度）

## 四种对照模式

- `fast`：无热词单遍识别。
- `balanced`：使用当前保守热词预算（默认 `3` 词）单遍识别，本实验将各行选出的热词按清单顺序合并去重，达到预算即停止。不同词表应分开运行。
- `high_accuracy`：双遍对照（热词遍 + 无热词遍），不参考 `reference` 做保守协调：
  - 两遍一致直接采用；
  - 第二遍为空时绝不覆盖非空第一遍（保留第一遍并标 `needs_review`）；
  - 第一遍疑似热词表回显（且第二遍未回显）或第一遍为空时回退无热词第二遍；
  - 两遍在否定/数字/单位/版本/路径上冲突时，在缺少可靠置信度证据的前提下保留第一遍并标 `needs_review`（`pass_conflict_keep_pass1_review`）；
  - 其他差异保留第一遍并标记 `needs_review`。
- `adaptive`：先跑热词第一遍，仅当命中明确可解释的非置信度信号时才懒加载并运行无热词第二遍：
  - `empty_or_whitespace`（非静音音频返回空文本）
  - `suspected_hotword_echo`（命中热词表整体回显检测）
  - `abnormal_char_rate`（`>= 1.5s` 时字速 `> 12 chars/s` 或非静音 `< 0.5 chars/s`）
  - `excessive_repetition`（单字连续 `>= 8` 次或短词连续 `>= 4` 次退化循环）

## JSONL 清单格式

每行一个 JSON 对象（支持空行与 `#` 注释），相对 `audio_wav` 路径相对于清单所在目录解析：

```json
{"id":"case-01","category":"ai_coding","scene":"ai_coding","audio_wav":"wav/case-01.wav","reference":"在 T3 Code 里这段 code 有三个 tool call","expected_terms":["T3 Code","code","tool call"],"forbidden_terms":[],"hotwords":["T3 Code","code","tool call"]}
```

- 必填字段：`id`、`audio_wav`（16-bit PCM 单声道 WAV，sherpa-onnx 内部重采样）、`reference`（仅用于事后计分，绝不参与选结果）。
- 可选字段：`category`、`scene`（默认 `general`）、`expected_terms`、`forbidden_terms`、`hotwords`（省略时按 `scene` 和 `--hotword-budget` 选用内置保守热词）。
- **隐私要求**：输出表格与 JSON 严禁包含 `reference`、识别文本、`audio_wav`、模型/动态库路径及用户填入的 `id`/`category`（仅使用从 1 开始的 `case_index`）。
- `--output` 使用 `create_new` 创建新文件，拒绝覆盖已有清单/WAV/报告文件。
- 任意加载/音频/推理失败均不计入有效样本分母，且 CLI 返回非零退出码；中止返回 `130`。
- 耗时口径分开：`load_ms` 为识别器创建耗时，`cold_first_ms` 为首轮首条推理耗时，`first_iter_p50_ms` / `first_iter_p95_ms` 为首轮其余样本，`warm_p50_ms` / `warm_p95_ms` 仅统计 `iter >= 1`（`--warm-iters 1` 时为 `null`）。
- 内存字段 `process_peak_rss_kb` 为 Linux `/proc/self/status` `VmHWM` 进程累计峰值，非单模式隔离峰值。
- 术语统计对 ASCII 不区分大小写并按最长优先非重叠掩码计数，避免 `T3 Code` 被重复计入独立 `code`。

## 运行命令

```bash
cargo run --release -p miaotype-eval -- \
  --mode p2-bench \
  --input /path/to/manifest.jsonl \
  --model-dir /path/to/qwen3-asr-0.6b-int8 \
  --runtime-lib /path/to/libsherpa-onnx-c-api.so \
  --threads 6 \
  --warm-iters 2 \
  --hotword-budget 3 \
  --max-secs 300 \
  --modes fast,balanced,high_accuracy,adaptive \
  --format json \
  --output /path/to/report.json
```

- 输出包含每模式的 `load_ms`、`second_pass_load_ms`、`cold_first_ms`、`warm_p50_ms`、`warm_p95_ms`、`rss_before_load_kb`、`rss_after_load_kb`、`process_peak_rss_kb`（Linux `/proc/self/status` `VmHWM`）、错误数、术语命中率（分母为 0 时为 `null`）、禁用词命中、疑似回显数、`second_pass_count` 及 `trigger_reason_counts`。
- 支持 `--max-secs` 超时中止与 `cancel: &AtomicBool` 协作取消；在推理边界检查中止信号，无法抢占正在执行的原生推理。中止时返回非零退出码，成功时返回 0。
- 不要将真实录音、个人文本或含私密路径的清单提交进 Git。
