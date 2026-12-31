//! Built-in curated model catalog and resumable streaming downloader.
//!
//! Zero new dependencies: reuses `ureq` for HTTP Range downloads, plus system
//! `sha256sum` and `tar` for integrity verification and archive extraction.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CHUNK_BYTES: usize = 64 * 1024;
const PROGRESS_STEP_BYTES: u64 = 256 * 1024;

/// Artifact packaging format for a curated model entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    AsrArchive,
    LlmGguf,
}

impl ModelKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AsrArchive => "ASR",
            Self::LlmGguf => "LLM",
        }
    }
}

/// Metadata describing a built-in downloadable model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub kind: ModelKind,
    pub filename: &'static str,
    pub extracted_dir_name: Option<&'static str>,
    pub size_bytes: u64,
    pub sha256: Option<&'static str>,
    pub urls: &'static [&'static str],
}

/// Streaming progress update emitted during [`download_model`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub stage: String,
}

const MODEL_CATALOG: &[ModelSpec] = &[
    ModelSpec {
        id: "qwen3-asr-0.6b-int8",
        display_name: "Qwen3-ASR 0.6B INT8",
        description: "中英混排本地语音识别（sherpa-onnx）",
        kind: ModelKind::AsrArchive,
        filename: "sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25.tar.bz2",
        extracted_dir_name: Some("sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25"),
        size_bytes: 878_702_423,
        sha256: None,
        urls: &[
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25.tar.bz2",
        ],
    },
    ModelSpec {
        id: "qwen3-4b-instruct-2507-q4_k_m",
        display_name: "Qwen3-4B-Instruct-2507 (Q4_K_M)",
        description: "推荐 · 纯指令无思考延迟，适合独显/高配本地整理",
        kind: ModelKind::LlmGguf,
        filename: "Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        extracted_dir_name: None,
        size_bytes: 2_497_281_120,
        sha256: Some("3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597"),
        urls: &[
            "https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/main/Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
            "https://hf-mirror.com/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/main/Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        ],
    },
    ModelSpec {
        id: "qwen3-1.7b-q4_k_m",
        display_name: "Qwen3-1.7B (Q4_K_M)",
        description: "轻量档 · 仅约 1.0 GiB，适合核显或纯 CPU 笔记本",
        kind: ModelKind::LlmGguf,
        filename: "Qwen3-1.7B-Q4_K_M.gguf",
        extracted_dir_name: None,
        size_bytes: 1_107_409_472,
        sha256: None,
        urls: &[
            "https://huggingface.co/unsloth/Qwen3-1.7B-GGUF/resolve/main/Qwen3-1.7B-Q4_K_M.gguf",
            "https://hf-mirror.com/unsloth/Qwen3-1.7B-GGUF/resolve/main/Qwen3-1.7B-Q4_K_M.gguf",
        ],
    },
];

/// Return the curated built-in model catalog.
pub fn builtin_model_catalog() -> &'static [ModelSpec] {
    MODEL_CATALOG
}

/// Look up a built-in model entry by its stable ID.
pub fn find_model_spec(id: &str) -> Option<&'static ModelSpec> {
    MODEL_CATALOG.iter().find(|spec| spec.id == id)
}

/// Resolve the default local models directory (`$XDG_DATA_HOME/miaotype/models` or
/// `~/.local/share/miaotype/models`).
pub fn default_models_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("miaotype").join("models"));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("miaotype")
                .join("models")
        })
}

/// Return the installed local path (directory for ASR archives, file for GGUF models).
pub fn model_local_path(models_dir: &Path, spec: &ModelSpec) -> PathBuf {
    match spec.kind {
        ModelKind::AsrArchive => models_dir.join(spec.extracted_dir_name.unwrap_or(spec.id)),
        ModelKind::LlmGguf => models_dir.join(spec.filename),
    }
}

/// Check whether a model is already installed and minimally usable under `models_dir`.
pub fn is_model_installed(models_dir: &Path, spec: &ModelSpec) -> bool {
    let target = model_local_path(models_dir, spec);
    match spec.kind {
        ModelKind::LlmGguf => target.is_file() && fs::metadata(&target).is_ok_and(|m| m.len() > 0),
        ModelKind::AsrArchive => is_asr_model_dir_complete(&target),
    }
}

fn is_asr_model_dir_complete(dir: &Path) -> bool {
    dir.is_dir()
        && dir.join("conv_frontend.onnx").is_file()
        && (dir.join("encoder.int8.onnx").is_file() || dir.join("encoder.onnx").is_file())
        && (dir.join("decoder.int8.onnx").is_file() || dir.join("decoder.onnx").is_file())
        && dir.join("tokenizer").join("vocab.json").is_file()
        && dir.join("tokenizer").join("merges.txt").is_file()
        && dir
            .join("tokenizer")
            .join("tokenizer_config.json")
            .is_file()
}

/// Format a byte count into a compact binary-unit string (e.g. `838 MiB`, `2.33 GiB`).
pub fn format_bytes_human(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.0} MiB", (b / MIB).round())
    } else if b >= KIB {
        format!("{:.0} KiB", (b / KIB).round())
    } else {
        format!("{bytes} B")
    }
}

/// Download a built-in model with HTTP Range resume, mirror fallback, optional SHA-256
/// verification, and automatic extraction for ASR `.tar.bz2` archives.
pub fn download_model(
    spec: &ModelSpec,
    models_dir: &Path,
    mirror_first: bool,
    on_progress: impl Fn(DownloadProgress),
) -> Result<PathBuf, String> {
    let mut urls: Vec<&str> = spec.urls.to_vec();
    if mirror_first && urls.len() > 1 {
        urls.reverse();
    }
    download_model_from_urls(spec, &urls, models_dir, on_progress)
}

fn download_model_from_urls(
    spec: &ModelSpec,
    urls: &[&str],
    models_dir: &Path,
    on_progress: impl Fn(DownloadProgress),
) -> Result<PathBuf, String> {
    if urls.is_empty() {
        return Err(format!("模型 `{}` 未配置下载链接", spec.id));
    }
    fs::create_dir_all(models_dir).map_err(|err| format!("创建模型目录失败：{err}"))?;

    let final_path = model_local_path(models_dir, spec);
    if is_model_installed(models_dir, spec) {
        on_progress(DownloadProgress {
            downloaded_bytes: spec.size_bytes,
            total_bytes: spec.size_bytes,
            stage: "已安装".to_owned(),
        });
        return Ok(final_path);
    }

    let part_path = models_dir.join(format!("{}.part", spec.filename));
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .build();

    let mut last_err = String::new();
    let mut fetched = false;

    for &url in urls {
        match fetch_url_with_resume(&agent, url, &part_path, spec.size_bytes, &on_progress) {
            Ok(()) => {
                fetched = true;
                break;
            }
            Err(err) => {
                last_err = err;
            }
        }
    }

    if !fetched {
        return Err(format!("下载失败：{last_err}"));
    }

    if let Some(expected_sha) = spec.sha256 {
        on_progress(DownloadProgress {
            downloaded_bytes: spec.size_bytes,
            total_bytes: spec.size_bytes,
            stage: "校验 SHA-256".to_owned(),
        });
        verify_sha256(&part_path, expected_sha)?;
    }

    match spec.kind {
        ModelKind::LlmGguf => {
            fs::rename(&part_path, &final_path)
                .map_err(|err| format!("保存模型文件失败：{err}"))?;
        }
        ModelKind::AsrArchive => {
            on_progress(DownloadProgress {
                downloaded_bytes: spec.size_bytes,
                total_bytes: spec.size_bytes,
                stage: "解压中".to_owned(),
            });
            extract_tar_bz2_safely(&part_path, models_dir, spec)?;
            if !is_model_installed(models_dir, spec) {
                return Err(format!(
                    "解压完成但未在 {} 找到有效的完整 ASR 模型文件",
                    final_path.display()
                ));
            }
            let _ = fs::remove_file(&part_path);
        }
    }

    let final_size = fs::metadata(&final_path)
        .map(|m| m.len())
        .unwrap_or(spec.size_bytes);
    on_progress(DownloadProgress {
        downloaded_bytes: final_size.max(spec.size_bytes),
        total_bytes: final_size.max(spec.size_bytes),
        stage: "完成".to_owned(),
    });
    Ok(final_path)
}

fn fetch_url_with_resume(
    agent: &ureq::Agent,
    url: &str,
    part_path: &Path,
    expected_total: u64,
    on_progress: &impl Fn(DownloadProgress),
) -> Result<(), String> {
    let existing = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    let mut req = agent.get(url);
    if existing > 0 {
        req = req.set("Range", &format!("bytes={existing}-"));
    }

    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(416, _)) if expected_total > 0 && existing >= expected_total => {
            return Ok(());
        }
        Err(ureq::Error::Status(code, _)) => {
            return Err(format!("HTTP {code} ({url})"));
        }
        Err(ureq::Error::Transport(err)) => {
            return Err(format!("网络错误：{err}"));
        }
    };

    let status = resp.status();
    let (mut file, mut downloaded, expected_bytes) = if status == 206 && existing > 0 {
        let range_hdr = resp.header("Content-Range");
        let expected_prefix = format!("bytes {existing}-");
        if !range_hdr.is_some_and(|h| h.trim().starts_with(&expected_prefix)) {
            let _ = fs::remove_file(part_path);
            return Err("服务端返回了不匹配的 Content-Range，已重置临时文件".to_owned());
        }
        let total = parse_content_range_total(range_hdr).or_else(|| {
            resp.header("Content-Length")
                .and_then(|v| v.parse::<u64>().ok())
                .map(|len| existing.saturating_add(len))
        });
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(part_path)
            .map_err(|err| format!("打开续传文件失败：{err}"))?;
        (f, existing, total)
    } else if status == 200 {
        let total = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok());
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(part_path)
            .map_err(|err| format!("创建临时下载文件失败：{err}"))?;
        (f, 0u64, total)
    } else {
        return Err(format!("意外 HTTP 状态码 {status} ({url})"));
    };
    let total_display = expected_bytes.unwrap_or(expected_total);

    on_progress(DownloadProgress {
        downloaded_bytes: downloaded,
        total_bytes: total_display.max(downloaded),
        stage: if status == 206 && existing > 0 {
            "续传中".to_owned()
        } else {
            "下载中".to_owned()
        },
    });

    let mut reader = resp.into_reader();
    let mut buf = [0u8; CHUNK_BYTES];
    let mut last_report = downloaded;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| format!("读取下载流失败：{err}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|err| format!("写入模型文件失败：{err}"))?;
        downloaded = downloaded.saturating_add(n as u64);
        if downloaded.saturating_sub(last_report) >= PROGRESS_STEP_BYTES {
            last_report = downloaded;
            on_progress(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes: total_display.max(downloaded),
                stage: "下载中".to_owned(),
            });
        }
    }
    file.flush()
        .map_err(|err| format!("刷新临时文件失败：{err}"))?;

    if let Some(exact) = expected_bytes
        && downloaded != exact
    {
        return Err(format!(
            "下载不完整：已收 {downloaded} 字节，预期 {exact} 字节"
        ));
    }

    on_progress(DownloadProgress {
        downloaded_bytes: downloaded,
        total_bytes: total_display.max(downloaded),
        stage: "下载完成".to_owned(),
    });
    Ok(())
}

fn parse_content_range_total(header: Option<&str>) -> Option<u64> {
    let value = header?;
    let total_str = value.rsplit('/').next()?.trim();
    if total_str == "*" {
        None
    } else {
        total_str.parse::<u64>().ok()
    }
}

fn verify_sha256(path: &Path, expected_hex: &str) -> Result<(), String> {
    let out = Command::new("sha256sum")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("执行 sha256sum 失败：{err}"))?;
    if !out.status.success() {
        return Err("sha256sum 校验执行失败".to_owned());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let actual = stdout.split_whitespace().next().unwrap_or("");
    if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
        let _ = fs::remove_file(path);
        return Err("SHA-256 校验不匹配，已删除损坏的临时文件".to_owned());
    }
    Ok(())
}

fn validate_tar_entry_path(entry: &str) -> Result<(), String> {
    if entry.starts_with('/') {
        return Err(format!("归档包含不安全的绝对路径：{entry}"));
    }
    let p = Path::new(entry);
    for comp in p.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(format!("归档包含不安全的路径穿越条目：{entry}"));
        }
    }
    Ok(())
}

fn extract_tar_bz2_safely(archive: &Path, dest_dir: &Path, spec: &ModelSpec) -> Result<(), String> {
    let list_out = Command::new("tar")
        .args(["-tjf"])
        .arg(archive)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("扫描归档条目失败：{err}"))?;
    if !list_out.status.success() {
        let stderr = String::from_utf8_lossy(&list_out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("归档校验失败（退出码：{}）", list_out.status)
        } else {
            format!("归档校验失败：{stderr}")
        });
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    for line in listing.lines() {
        let entry = line.trim();
        if !entry.is_empty() {
            validate_tar_entry_path(entry)?;
        }
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging = dest_dir.join(format!(".extract-tmp-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&staging).map_err(|err| format!("创建临时解压目录失败：{err}"))?;

    let out = Command::new("tar")
        .args(["-xjf"])
        .arg(archive)
        .arg("-C")
        .arg(&staging)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            let _ = fs::remove_dir_all(&staging);
            format!("执行 tar 解压失败：{err}")
        })?;
    if !out.status.success() {
        let _ = fs::remove_dir_all(&staging);
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("tar 解压失败（退出码：{}）", out.status)
        } else {
            format!("tar 解压失败：{stderr}")
        });
    }

    let extracted_name = spec.extracted_dir_name.unwrap_or(spec.id);
    let staged_model = staging.join(extracted_name);
    if !is_asr_model_dir_complete(&staged_model) {
        let _ = fs::remove_dir_all(&staging);
        return Err("归档解压后缺少必需的 ASR 模型或 tokenizer 文件".to_owned());
    }

    let final_dir = model_local_path(dest_dir, spec);
    if final_dir.exists() {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("目标目录已存在：{}", final_dir.display()));
    }
    fs::rename(&staged_model, &final_dir).map_err(|err| {
        let _ = fs::remove_dir_all(&staging);
        format!("移动解压模型目录失败：{err}")
    })?;
    let _ = fs::remove_dir_all(&staging);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "miaotype-models-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    type RangeLog = Arc<Mutex<Vec<Option<String>>>>;

    fn spawn_range_server(body: Vec<u8>) -> (String, RangeLog, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://127.0.0.1:{}/model.gguf", addr.port());
        let seen_ranges = Arc::new(Mutex::new(Vec::new()));
        let ranges_ref = Arc::clone(&seen_ranges);

        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut range_header = None;
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                if n == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.eq_ignore_ascii_case("Range")
                {
                    range_header = Some(v.trim().to_owned());
                }
            }
            ranges_ref.lock().unwrap().push(range_header.clone());

            if let Some(range) = range_header
                && let Some(start_str) = range
                    .strip_prefix("bytes=")
                    .and_then(|s| s.strip_suffix('-'))
                && let Ok(start) = start_str.parse::<usize>()
                && start <= body.len()
            {
                let slice = &body[start..];
                let header = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    body.len().saturating_sub(1),
                    body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(slice).unwrap();
                return;
            }

            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        });

        (url, seen_ranges, handle)
    }

    #[test]
    fn catalog_formats_sizes_and_detects_installed_models() {
        let catalog = builtin_model_catalog();
        assert_eq!(catalog.len(), 3);
        assert_eq!(format_bytes_human(catalog[0].size_bytes), "838 MiB");
        assert_eq!(format_bytes_human(catalog[1].size_bytes), "2.33 GiB");
        assert_eq!(format_bytes_human(catalog[2].size_bytes), "1.03 GiB");

        let dir = unique_temp_dir("installed");
        fs::create_dir_all(&dir).unwrap();
        assert!(!is_model_installed(&dir, &catalog[0]));
        assert!(!is_model_installed(&dir, &catalog[1]));

        let asr_dir = model_local_path(&dir, &catalog[0]);
        fs::create_dir_all(asr_dir.join("tokenizer")).unwrap();
        fs::write(asr_dir.join("conv_frontend.onnx"), b"ok").unwrap();
        fs::write(asr_dir.join("encoder.int8.onnx"), b"ok").unwrap();
        // Incomplete until decoder + tokenizer files are all present.
        assert!(!is_model_installed(&dir, &catalog[0]));
        fs::write(asr_dir.join("decoder.int8.onnx"), b"ok").unwrap();
        fs::write(asr_dir.join("tokenizer/vocab.json"), b"{}").unwrap();
        fs::write(asr_dir.join("tokenizer/merges.txt"), b"").unwrap();
        fs::write(asr_dir.join("tokenizer/tokenizer_config.json"), b"{}").unwrap();
        assert!(is_model_installed(&dir, &catalog[0]));

        // TarSlip guard rejects absolute paths and `..` traversal.
        assert!(validate_tar_entry_path("/etc/passwd").is_err());
        assert!(validate_tar_entry_path("model/../../evil").is_err());
        assert!(validate_tar_entry_path("model/tokenizer/vocab.json").is_ok());

        fs::write(model_local_path(&dir, &catalog[1]), b"gguf").unwrap();
        assert!(is_model_installed(&dir, &catalog[1]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn downloads_full_200_and_verifies_sha256() {
        let payload = b"miaotype-model-payload-1234567890".to_vec();
        // SHA-256 of payload via sha256sum in test dir
        let dir = unique_temp_dir("dl200");
        fs::create_dir_all(&dir).unwrap();
        let ref_file = dir.join("ref.bin");
        fs::write(&ref_file, &payload).unwrap();
        let sha_out = Command::new("sha256sum").arg(&ref_file).output().unwrap();
        let sha_hex = String::from_utf8_lossy(&sha_out.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        let sha_static: &'static str = Box::leak(sha_hex.into_boxed_str());

        let (url, ranges, srv) = spawn_range_server(payload.clone());
        let spec = ModelSpec {
            id: "test-model",
            display_name: "Test",
            description: "Test",
            kind: ModelKind::LlmGguf,
            filename: "test.gguf",
            extracted_dir_name: None,
            size_bytes: payload.len() as u64,
            sha256: Some(sha_static),
            urls: &[],
        };

        let events = Arc::new(Mutex::new(Vec::new()));
        let ev_cb = Arc::clone(&events);
        let out = download_model_from_urls(&spec, &[url.as_str()], &dir, move |p| {
            ev_cb.lock().unwrap().push(p);
        })
        .expect("200 download succeeds");
        srv.join().unwrap();

        assert_eq!(fs::read(&out).unwrap(), payload);
        assert_eq!(*ranges.lock().unwrap(), vec![None]);
        assert!(!events.lock().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resumes_partial_download_with_206_and_rejects_bad_sha256() {
        let payload = b"0123456789abcdef-resumed-tail".to_vec();
        let split = 10usize;
        let dir = unique_temp_dir("dl206");
        fs::create_dir_all(&dir).unwrap();
        let part = dir.join("resume.gguf.part");
        fs::write(&part, &payload[..split]).unwrap();

        let (url, ranges, srv) = spawn_range_server(payload.clone());
        let spec = ModelSpec {
            id: "resume-model",
            display_name: "Resume",
            description: "Resume",
            kind: ModelKind::LlmGguf,
            filename: "resume.gguf",
            extracted_dir_name: None,
            size_bytes: payload.len() as u64,
            sha256: None,
            urls: &[],
        };

        let out = download_model_from_urls(&spec, &[url.as_str()], &dir, |_| {})
            .expect("206 resume succeeds");
        srv.join().unwrap();
        assert_eq!(
            *ranges.lock().unwrap(),
            vec![Some(format!("bytes={split}-"))]
        );
        assert_eq!(fs::read(&out).unwrap(), payload);

        // Tampered SHA-256 must fail and remove `.part`.
        let dir_bad = unique_temp_dir("badsha");
        fs::create_dir_all(&dir_bad).unwrap();
        let (bad_url, _, bad_srv) = spawn_range_server(payload);
        let bad_spec = ModelSpec {
            id: "bad-sha",
            display_name: "Bad",
            description: "Bad",
            kind: ModelKind::LlmGguf,
            filename: "bad.gguf",
            extracted_dir_name: None,
            size_bytes: 29,
            sha256: Some("0000000000000000000000000000000000000000000000000000000000000000"),
            urls: &[],
        };
        let err = download_model_from_urls(&bad_spec, &[bad_url.as_str()], &dir_bad, |_| {})
            .expect_err("bad sha256 must fail");
        bad_srv.join().unwrap();
        assert!(err.contains("SHA-256"));
        assert!(!dir_bad.join("bad.gguf.part").exists());

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir_bad);
    }

    #[test]
    fn rejects_mismatched_content_range_on_206_resume() {
        let dir = unique_temp_dir("badrange");
        fs::create_dir_all(&dir).unwrap();
        let part = dir.join("bad.gguf.part");
        fs::write(&part, b"0123456789").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/bad.gguf");
        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            let body = b"wrong-offset";
            let resp = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-11/20\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });

        let spec = ModelSpec {
            id: "bad-range",
            display_name: "BadRange",
            description: "BadRange",
            kind: ModelKind::LlmGguf,
            filename: "bad.gguf",
            extracted_dir_name: None,
            size_bytes: 20,
            sha256: None,
            urls: &[],
        };
        let err = download_model_from_urls(&spec, &[url.as_str()], &dir, |_| {})
            .expect_err("mismatched Content-Range must fail");
        srv.join().unwrap();
        assert!(err.contains("Content-Range"));
        assert!(!part.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
