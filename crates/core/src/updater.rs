//! Explicit, SHA-256 verified in-app updater for GitHub Release archives.
//!
//! Zero new dependencies: reuses `ureq`, `serde_json`, `sha256sum`, and `tar`.
//! Updates are strictly user-initiated (never polled silently in the background),
//! require a matching checksum file, validate tar listings against path traversal
//! and links, check ELF headers, and atomically rename binaries into place.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

pub const GITHUB_REPO_URL: &str = "https://github.com/MiaoForge/miaotype";
pub const DEFAULT_RELEASES_API_URL: &str =
    "https://api.github.com/repos/MiaoForge/miaotype/releases/latest";

const MAX_CHECKSUM_BYTES: u64 = 64 * 1024;
const CHUNK_BYTES: usize = 64 * 1024;
const PROGRESS_STEP_BYTES: u64 = 128 * 1024;
const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const TARGET_BINARIES: &[&str] = &["miaotype", "miaotyped"];
const DESKTOP_CLIENTS: [&str; 2] = ["miaotype-desktop", "miaotype-overlay"];

/// Return the expected release tarball name for the current CPU architecture.
pub fn target_archive_name() -> String {
    format!("miaotype-linux-{}.tar.gz", std::env::consts::ARCH)
}

/// Resolve the default binary installation directory (`$HOME/.local/bin`).
pub fn default_install_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(home).join(".local").join("bin");
    }
    PathBuf::from(".local").join("bin")
}

/// Resolve the default temporary staging root for downloaded update archives.
pub fn default_update_staging_root() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("miaotype").join("updates");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("miaotype")
            .join("updates");
    }
    std::env::temp_dir().join("miaotype-updates")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAssetInfo {
    pub archive_name: String,
    pub download_url: String,
    pub checksum_url: Option<String>,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub html_url: String,
    pub asset: Option<ReleaseAssetInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate {
        current: String,
        latest: String,
    },
    UpdateAvailable {
        current: String,
        release: ReleaseInfo,
    },
    NoReleasePublished {
        current: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub stage: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedUpdate {
    pub version: String,
    pub install_dir: PathBuf,
}

/// Parse a strict `major.minor.patch` SemVer string (leading `v`/`V` allowed;
/// prerelease tags containing `-` and build metadata are rejected).
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if stripped.contains('-') || stripped.contains('+') {
        return None;
    }
    let mut parts = stripped.split('.');
    let major = parse_numeric_part(parts.next()?)?;
    let minor = parse_numeric_part(parts.next()?)?;
    let patch = parse_numeric_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_numeric_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// Return `true` when both versions parse as strict SemVer and `candidate > current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Extract the lowercase 64-char SHA-256 hex digest for `asset_name` from either
/// a multi-line `SHA256SUMS` file or a single-line `.sha256` file.
pub fn parse_sha256_for_asset(checksums_text: &str, asset_name: &str) -> Option<String> {
    let non_empty_lines: Vec<&str> = checksums_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();

    if non_empty_lines.len() == 1 && is_hex_sha256(non_empty_lines[0]) {
        return Some(non_empty_lines[0].to_ascii_lowercase());
    }

    for line in non_empty_lines {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        if !is_hex_sha256(hash) {
            continue;
        }
        let normalized_name = raw_name
            .strip_prefix('*')
            .unwrap_or(raw_name)
            .strip_prefix("./")
            .unwrap_or(raw_name.strip_prefix('*').unwrap_or(raw_name));
        if normalized_name == asset_name {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Enforce HTTPS URLs (allowing loopback HTTP only for offline unit tests).
pub fn validate_download_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let host =
            extract_authority_host(rest).ok_or_else(|| "更新地址缺少有效主机名".to_owned())?;
        if host.is_empty() {
            return Err("更新地址缺少有效主机名".to_owned());
        }
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host =
            extract_authority_host(rest).ok_or_else(|| "更新地址缺少有效主机名".to_owned())?;
        if matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
            return Ok(());
        }
        return Err("出于安全考虑，更新仅允许 HTTPS（测试仅放行本地回环 HTTP）".to_owned());
    }
    Err("更新地址协议不受支持，仅允许 HTTPS".to_owned())
}

fn extract_authority_host(after_scheme: &str) -> Option<&str> {
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']')?;
        let host = &after_open[..close];
        return Some(host).filter(|h| !h.is_empty());
    }
    let host = authority.split(':').next().unwrap_or(authority);
    Some(host).filter(|h| !h.is_empty())
}

#[derive(Debug, Deserialize)]
struct GithubReleaseResponse {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAssetResponse>,
}

#[derive(Debug, Deserialize)]
struct GithubAssetResponse {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

fn build_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
}

fn build_download_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(30))
        .build()
}

/// Check the latest published stable release against `current_version`.
pub fn check_latest_release(
    current_version: &str,
    api_url: &str,
) -> Result<UpdateCheckResult, String> {
    validate_download_url(api_url)?;
    let agent = build_http_agent();
    let user_agent = format!("miaotype-updater/{current_version}");
    let resp = match agent
        .get(api_url)
        .set("Accept", "application/vnd.github+json")
        .set("User-Agent", &user_agent)
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => {
            return Ok(UpdateCheckResult::NoReleasePublished {
                current: current_version.to_owned(),
            });
        }
        Err(ureq::Error::Status(code, _)) => {
            return Err(format!("检查更新失败：HTTP {code}"));
        }
        Err(ureq::Error::Transport(err)) => {
            return Err(format!("网络请求失败：{err}"));
        }
    };

    let release: GithubReleaseResponse = resp
        .into_json()
        .map_err(|err| format!("解析发布信息失败：{err}"))?;

    if release.draft || release.prerelease || release.tag_name.contains('-') {
        return Ok(UpdateCheckResult::NoReleasePublished {
            current: current_version.to_owned(),
        });
    }

    let Some((major, minor, patch)) = parse_semver(&release.tag_name) else {
        return Err(format!("无法解析发布版本号：{}", release.tag_name));
    };
    let latest_version = format!("{major}.{minor}.{patch}");

    if !is_newer_version(current_version, &latest_version) {
        return Ok(UpdateCheckResult::UpToDate {
            current: current_version.to_owned(),
            latest: latest_version,
        });
    }

    let archive_name = target_archive_name();
    let checksum_single_name = format!("{archive_name}.sha256");
    let checksum_url = release
        .assets
        .iter()
        .find(|a| a.name == checksum_single_name)
        .or_else(|| release.assets.iter().find(|a| a.name == "SHA256SUMS"))
        .map(|a| a.browser_download_url.clone());

    let asset = release
        .assets
        .iter()
        .find(|a| a.name == archive_name)
        .map(|a| ReleaseAssetInfo {
            archive_name: a.name.clone(),
            download_url: a.browser_download_url.clone(),
            checksum_url,
            size_bytes: a.size,
        });

    let html_url = if release.html_url.trim().is_empty() {
        format!("{GITHUB_REPO_URL}/releases")
    } else {
        release.html_url
    };

    Ok(UpdateCheckResult::UpdateAvailable {
        current: current_version.to_owned(),
        release: ReleaseInfo {
            tag_name: release.tag_name,
            version: latest_version,
            html_url,
            asset,
        },
    })
}

/// Validate `tar -tvzf` output to block symlinks, hardlinks, device nodes,
/// absolute paths, and parent-directory traversal (`..`).
pub fn validate_tar_listing(listing: &str) -> Result<(), String> {
    for raw_line in listing.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            continue;
        }
        let Some(entry_type) = line.chars().next() else {
            continue;
        };
        if !matches!(entry_type, '-' | 'd') {
            return Err(format!("拒绝包含非普通文件或链接的压缩包条目：{line}"));
        }
        let Some(entry_path) = extract_tar_entry_path(line) else {
            return Err(format!("无法解析压缩包条目路径：{line}"));
        };
        if entry_path.starts_with('/') {
            return Err(format!("拒绝包含绝对路径的压缩包条目：{entry_path}"));
        }
        if Path::new(entry_path)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(format!("拒绝包含路径穿越的压缩包条目：{entry_path}"));
        }
    }
    Ok(())
}

fn extract_tar_entry_path(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        let trimmed = rest.trim_start();
        let ws = trimmed.find(char::is_whitespace)?;
        rest = &trimmed[ws..];
    }
    let path = rest.trim_start();
    if path.is_empty() { None } else { Some(path) }
}

struct StagingDir {
    path: PathBuf,
}

impl StagingDir {
    fn create(root: &Path) -> Result<Self, String> {
        fs::create_dir_all(root).map_err(|err| format!("创建临时更新目录失败：{err}"))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = root.join(format!("stage-{}-{nanos}", std::process::id()));
        fs::create_dir(&path).map_err(|err| format!("创建更新暂存目录失败：{err}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
        }
        Ok(Self { path })
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Download, SHA-256 verify, safely extract, validate ELF headers, and atomically
/// replace the CLI, daemon and any bundled desktop clients inside `install_dir`.
pub fn download_and_install_update(
    release: &ReleaseInfo,
    install_dir: &Path,
    staging_root: &Path,
    mut on_progress: impl FnMut(UpdateProgress),
) -> Result<AppliedUpdate, String> {
    let Some(asset) = release.asset.as_ref() else {
        return Err(format!(
            "当前架构安装包缺失，请前往发布页手动更新：{}",
            release.html_url
        ));
    };
    let Some(checksum_url) = asset.checksum_url.as_ref() else {
        return Err(format!(
            "发布包缺少 SHA-256 校验文件，已拒绝自动覆盖，请前往发布页手动更新：{}",
            release.html_url
        ));
    };

    validate_download_url(&asset.download_url)?;
    validate_download_url(checksum_url)?;

    let agent = build_download_agent();
    let checksum_text = fetch_limited_text(&agent, checksum_url, MAX_CHECKSUM_BYTES)?;
    let expected_sha256 =
        parse_sha256_for_asset(&checksum_text, &asset.archive_name).ok_or_else(|| {
            format!(
                "校验文件中未找到 `{}` 的有效 SHA-256 摘要",
                asset.archive_name
            )
        })?;

    let staging = StagingDir::create(staging_root)?;
    let archive_path = staging.path.join(&asset.archive_name);

    stream_download_archive(
        &agent,
        &asset.download_url,
        &archive_path,
        asset.size_bytes,
        &mut on_progress,
    )?;

    on_progress(UpdateProgress {
        downloaded_bytes: asset.size_bytes.unwrap_or(0),
        total_bytes: asset.size_bytes,
        stage: "校验中",
    });
    if let Err(err) = verify_sha256(&archive_path, &expected_sha256) {
        let _ = fs::remove_file(&archive_path);
        return Err(err);
    }

    let list_out = Command::new("tar")
        .args(["-tvzf"])
        .arg(&archive_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("调用 tar 预检失败：{err}"))?;
    if !list_out.status.success() {
        return Err(format!(
            "压缩包预检失败：{}",
            String::from_utf8_lossy(&list_out.stderr).trim()
        ));
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    validate_tar_listing(&listing)?;

    on_progress(UpdateProgress {
        downloaded_bytes: asset.size_bytes.unwrap_or(0),
        total_bytes: asset.size_bytes,
        stage: "解压中",
    });
    let extract_dir = staging.path.join("extract");
    fs::create_dir(&extract_dir).map_err(|err| format!("创建解压目录失败：{err}"))?;
    let extract_out = Command::new("tar")
        .args(["-xzf"])
        .arg(&archive_path)
        .args(["-C"])
        .arg(&extract_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("调用 tar 解压失败：{err}"))?;
    if !extract_out.status.success() {
        return Err(format!(
            "解压更新包失败：{}",
            String::from_utf8_lossy(&extract_out.stderr).trim()
        ));
    }

    let mut found_bins: Vec<(&'static str, PathBuf)> = Vec::new();
    // Legacy GTK archives have neither client. Never mix half of a new UI
    // with a stale companion binary. Validate the whole set before installing.
    let has_clients = DESKTOP_CLIENTS
        .iter()
        .any(|name| find_regular_file_recursive(&extract_dir, name).is_some());
    let clients = if has_clients {
        &DESKTOP_CLIENTS[..]
    } else {
        &[]
    };
    for &bin_name in TARGET_BINARIES.iter().chain(clients) {
        let Some(bin_path) = find_regular_file_recursive(&extract_dir, bin_name) else {
            return Err(format!("更新包中缺少可执行文件 `{bin_name}`"));
        };
        verify_elf_magic(&bin_path, bin_name)?;
        found_bins.push((bin_name, bin_path));
    }

    on_progress(UpdateProgress {
        downloaded_bytes: asset.size_bytes.unwrap_or(0),
        total_bytes: asset.size_bytes,
        stage: "安装中",
    });
    fs::create_dir_all(install_dir).map_err(|err| format!("创建安装目录失败：{err}"))?;
    let pid = std::process::id();
    for (bin_name, src_path) in found_bins {
        atomic_install_binary(&src_path, install_dir, bin_name, pid)?;
    }

    Ok(AppliedUpdate {
        version: release.version.clone(),
        install_dir: install_dir.to_path_buf(),
    })
}

fn fetch_limited_text(agent: &ureq::Agent, url: &str, max_bytes: u64) -> Result<String, String> {
    let resp = agent
        .get(url)
        .set("User-Agent", "miaotype-updater")
        .call()
        .map_err(|err| format!("下载校验文件失败：{err}"))?;
    let mut reader = resp.into_reader().take(max_bytes + 1);
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .map_err(|err| format!("读取校验文件失败：{err}"))?;
    if buf.len() as u64 > max_bytes {
        return Err("校验文件超出大小限制（64 KiB）".to_owned());
    }
    String::from_utf8(buf).map_err(|_| "校验文件不是有效的 UTF-8 文本".to_owned())
}

fn stream_download_archive(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    expected_size: Option<u64>,
    on_progress: &mut impl FnMut(UpdateProgress),
) -> Result<(), String> {
    let resp = agent
        .get(url)
        .set("User-Agent", "miaotype-updater")
        .call()
        .map_err(|err| format!("下载更新包失败：{err}"))?;

    let total_bytes = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or(expected_size);

    let mut reader = resp.into_reader();
    let mut file = File::create(dest).map_err(|err| format!("创建临时压缩包失败：{err}"))?;
    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut downloaded = 0u64;
    let mut last_reported = 0u64;

    on_progress(UpdateProgress {
        downloaded_bytes: 0,
        total_bytes,
        stage: "下载中",
    });

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| format!("读取更新流失败：{err}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|err| format!("写入更新包失败：{err}"))?;
        downloaded += n as u64;
        if downloaded - last_reported >= PROGRESS_STEP_BYTES {
            last_reported = downloaded;
            on_progress(UpdateProgress {
                downloaded_bytes: downloaded,
                total_bytes,
                stage: "下载中",
            });
        }
    }
    file.flush()
        .map_err(|err| format!("刷新更新包失败：{err}"))?;
    on_progress(UpdateProgress {
        downloaded_bytes: downloaded,
        total_bytes: total_bytes.or(Some(downloaded)),
        stage: "下载中",
    });
    Ok(())
}

fn verify_sha256(path: &Path, expected_lower_hex: &str) -> Result<(), String> {
    let out = Command::new("sha256sum")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("调用 sha256sum 失败：{err}"))?;
    if !out.status.success() {
        return Err("计算更新包 SHA-256 失败".to_owned());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let actual = stdout
        .split_whitespace()
        .next()
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "无法解析 sha256sum 输出".to_owned())?;
    if actual != expected_lower_hex {
        return Err("SHA-256 校验失败，已拒绝安装".to_owned());
    }
    Ok(())
}

fn find_regular_file_recursive(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).ok()?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() && entry.file_name() == target_name {
            return Some(path);
        }
        if ft.is_dir()
            && let Some(found) = find_regular_file_recursive(&path, target_name)
        {
            return Some(found);
        }
    }
    None
}

fn verify_elf_magic(path: &Path, bin_name: &str) -> Result<(), String> {
    let mut f = File::open(path).map_err(|err| format!("读取 `{bin_name}` 失败：{err}"))?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)
        .map_err(|_| format!("`{bin_name}` 文件过小，不是有效的 ELF 可执行文件"))?;
    if &magic != ELF_MAGIC {
        return Err(format!("`{bin_name}` 不是有效的 ELF 可执行文件"));
    }
    Ok(())
}

fn atomic_install_binary(
    src_path: &Path,
    install_dir: &Path,
    bin_name: &str,
    pid: u32,
) -> Result<(), String> {
    let tmp_path = install_dir.join(format!(".{bin_name}.update.{pid}"));
    let final_path = install_dir.join(bin_name);

    let copy_result = (|| -> Result<(), String> {
        let mut src =
            File::open(src_path).map_err(|err| format!("打开更新文件 `{bin_name}` 失败：{err}"))?;
        let mut dst = File::create(&tmp_path)
            .map_err(|err| format!("创建临时安装文件 `{}` 失败：{err}", tmp_path.display()))?;
        std::io::copy(&mut src, &mut dst)
            .map_err(|err| format!("写入更新文件 `{bin_name}` 失败：{err}"))?;
        dst.sync_all()
            .map_err(|err| format!("同步更新文件 `{bin_name}` 失败：{err}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755))
                .map_err(|err| format!("设置 `{bin_name}` 可执行权限失败：{err}"))?;
        }
        Ok(())
    })();

    if let Err(err) = copy_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("替换 `{}` 失败：{err}", final_path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    fn temp_test_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "miaotype-updater-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spawn_http_server(
        routes: Vec<(String, &'static str, &'static str, Vec<u8>)>,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let handle = thread::spawn(move || {
            for stream in listener.incoming().take(routes.len()) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap() == 0 {
                    continue;
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                // Drain headers
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap() == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                if let Some((_, status, ctype, body)) = routes.iter().find(|(p, _, _, _)| p == path)
                {
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let body = b"not found";
                    let head = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                }
                let _ = stream.flush();
            }
        });
        (base_url, handle)
    }

    fn build_fake_release_tarball(dir: &Path, archive_name: &str) -> (Vec<u8>, String) {
        let payload = dir.join("payload");
        let inner = payload.join("miaotype-linux-test");
        fs::create_dir_all(&inner).unwrap();
        let mut fake_cli = ELF_MAGIC.to_vec();
        fake_cli.extend_from_slice(b"miaotype-new-cli");
        let mut fake_daemon = ELF_MAGIC.to_vec();
        fake_daemon.extend_from_slice(b"miaotyped-new-daemon");
        fs::write(inner.join("miaotype"), &fake_cli).unwrap();
        fs::write(inner.join("miaotyped"), &fake_daemon).unwrap();
        for name in DESKTOP_CLIENTS {
            fs::write(
                inner.join(name),
                [ELF_MAGIC.as_slice(), name.as_bytes()].concat(),
            )
            .unwrap();
        }

        let archive_path = dir.join(archive_name);
        let status = Command::new("tar")
            .args(["-czf"])
            .arg(&archive_path)
            .args(["-C"])
            .arg(&payload)
            .arg("miaotype-linux-test")
            .status()
            .unwrap();
        assert!(status.success());

        let bytes = fs::read(&archive_path).unwrap();
        let sha_out = Command::new("sha256sum")
            .arg(&archive_path)
            .output()
            .unwrap();
        let sha = String::from_utf8(sha_out.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        (bytes, sha)
    }

    #[test]
    fn parses_semver_and_rejects_prereleases() {
        assert_eq!(parse_semver("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("V2.10.4"), Some((2, 10, 4)));
        assert_eq!(parse_semver("0.2.0-rc.1"), None);
        assert_eq!(parse_semver("1.0.0+build.1"), None);
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("v1.a.3"), None);

        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.9", "0.2.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.2.0-alpha.1"));
    }

    #[test]
    fn parses_sha256_from_sums_and_single_line_files() {
        let h1 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let h2 = "FEDCBA9876543210FEDCBA9876543210FEDCBA9876543210FEDCBA9876543210";
        let sums = format!("# comment\n{h1}  other.tar.gz\n{h2} *./miaotype-linux-x86_64.tar.gz\n");
        assert_eq!(
            parse_sha256_for_asset(&sums, "miaotype-linux-x86_64.tar.gz"),
            Some(h2.to_ascii_lowercase())
        );
        assert_eq!(
            parse_sha256_for_asset(&format!("{h1}\n"), "anything.tar.gz"),
            Some(h1.to_owned())
        );
        assert_eq!(parse_sha256_for_asset("not-a-hash", "a.tar.gz"), None);
        assert_eq!(parse_sha256_for_asset(&sums, "missing.tar.gz"), None);
    }

    #[test]
    fn validates_urls_and_tar_listings_strictly() {
        assert!(validate_download_url("https://github.com/MiaoForge/miaotype").is_ok());
        assert!(validate_download_url("http://127.0.0.1:8080/release").is_ok());
        assert!(validate_download_url("http://localhost:9000/a").is_ok());
        assert!(validate_download_url("http://[::1]:9000/a").is_ok());
        assert!(validate_download_url("http://example.com/a.tar.gz").is_err());
        assert!(validate_download_url("file:///etc/passwd").is_err());

        let safe = "\
drwxr-xr-x 0/0 0 2026-12-31 12:00 pkg/
-rwxr-xr-x 0/0 12 2026-12-31 12:00 pkg/miaotype
-rwxr-xr-x 0/0 12 2026-12-31 12:00 pkg/miaotyped
";
        assert!(validate_tar_listing(safe).is_ok());
        assert!(validate_tar_listing("-rw-r--r-- 0/0 1 2026-12-31 12:00 /etc/passwd").is_err());
        assert!(validate_tar_listing("-rw-r--r-- 0/0 1 2026-12-31 12:00 pkg/../evil").is_err());
        assert!(
            validate_tar_listing("lrwxrwxrwx 0/0 0 2026-12-31 12:00 pkg/bin -> /bin/sh").is_err()
        );
        assert!(
            validate_tar_listing("hrw-r--r-- 0/0 0 2026-12-31 12:00 pkg/h link to pkg/miaotype")
                .is_err()
        );
    }

    #[test]
    fn check_latest_release_handles_404_prerelease_and_up_to_date() {
        let (base, handle) = spawn_http_server(vec![
            ("/404".to_owned(), "404 Not Found", "application/json", b"{}".to_vec()),
            (
                "/pre".to_owned(),
                "200 OK",
                "application/json",
                br#"{"tag_name":"v0.9.0-beta.1","html_url":"https://example.com","draft":false,"prerelease":true,"assets":[]}"#.to_vec(),
            ),
            (
                "/same".to_owned(),
                "200 OK",
                "application/json",
                br#"{"tag_name":"v0.1.0","html_url":"https://example.com","draft":false,"prerelease":false,"assets":[]}"#.to_vec(),
            ),
        ]);

        assert_eq!(
            check_latest_release("0.1.0", &format!("{base}/404")).unwrap(),
            UpdateCheckResult::NoReleasePublished {
                current: "0.1.0".to_owned()
            }
        );
        assert_eq!(
            check_latest_release("0.1.0", &format!("{base}/pre")).unwrap(),
            UpdateCheckResult::NoReleasePublished {
                current: "0.1.0".to_owned()
            }
        );
        assert_eq!(
            check_latest_release("0.1.0", &format!("{base}/same")).unwrap(),
            UpdateCheckResult::UpToDate {
                current: "0.1.0".to_owned(),
                latest: "0.1.0".to_owned(),
            }
        );
        handle.join().unwrap();
    }

    #[test]
    fn download_and_install_verifies_sha256_and_atomically_replaces_elf_binaries() {
        let root = temp_test_dir("install");
        let install_dir = root.join("bin");
        let staging_root = root.join("stage");
        fs::create_dir_all(&install_dir).unwrap();
        fs::write(install_dir.join("miaotype"), b"old-cli").unwrap();
        fs::write(install_dir.join("miaotyped"), b"old-daemon").unwrap();

        let archive_name = target_archive_name();
        let (archive_bytes, valid_sha) = build_fake_release_tarball(&root, &archive_name);
        let sums = format!("{valid_sha}  {archive_name}\n").into_bytes();

        let (base, handle) = spawn_http_server(vec![
            ("/SHA256SUMS".to_owned(), "200 OK", "text/plain", sums),
            (
                format!("/{archive_name}"),
                "200 OK",
                "application/gzip",
                archive_bytes,
            ),
        ]);

        let release = ReleaseInfo {
            tag_name: "v0.2.0".to_owned(),
            version: "0.2.0".to_owned(),
            html_url: "https://github.com/MiaoForge/miaotype/releases/tag/v0.2.0".to_owned(),
            asset: Some(ReleaseAssetInfo {
                archive_name: archive_name.clone(),
                download_url: format!("{base}/{archive_name}"),
                checksum_url: Some(format!("{base}/SHA256SUMS")),
                size_bytes: None,
            }),
        };

        let mut stages = Vec::new();
        let applied = download_and_install_update(&release, &install_dir, &staging_root, |p| {
            stages.push(p.stage);
        })
        .unwrap();
        handle.join().unwrap();

        assert_eq!(applied.version, "0.2.0");
        assert!(stages.contains(&"下载中"));
        assert!(stages.contains(&"校验中"));
        assert!(stages.contains(&"解压中"));
        assert!(stages.contains(&"安装中"));

        let new_cli = fs::read(install_dir.join("miaotype")).unwrap();
        let new_daemon = fs::read(install_dir.join("miaotyped")).unwrap();
        for name in DESKTOP_CLIENTS {
            assert!(
                fs::read(install_dir.join(name))
                    .unwrap()
                    .ends_with(name.as_bytes())
            );
        }
        assert!(new_cli.starts_with(ELF_MAGIC));
        assert!(new_daemon.starts_with(ELF_MAGIC));
        assert!(new_cli.ends_with(b"miaotype-new-cli"));
        assert!(new_daemon.ends_with(b"miaotyped-new-daemon"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let cli_mode = fs::metadata(install_dir.join("miaotype"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let daemon_mode = fs::metadata(install_dir.join("miaotyped"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(cli_mode, 0o755);
            assert_eq!(daemon_mode, 0o755);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_tampered_sha256_and_missing_checksum_preserving_existing_binaries() {
        let root = temp_test_dir("reject");
        let install_dir = root.join("bin");
        let staging_root = root.join("stage");
        fs::create_dir_all(&install_dir).unwrap();
        fs::write(install_dir.join("miaotype"), b"keep-cli").unwrap();
        fs::write(install_dir.join("miaotyped"), b"keep-daemon").unwrap();

        let archive_name = target_archive_name();
        let (archive_bytes, _) = build_fake_release_tarball(&root, &archive_name);
        let bad_sha = "0".repeat(64);
        let sums = format!("{bad_sha}  {archive_name}\n").into_bytes();

        // Missing checksum file must fail immediately without touching disk.
        let missing_ck = ReleaseInfo {
            tag_name: "v0.2.0".to_owned(),
            version: "0.2.0".to_owned(),
            html_url: "https://example.com/release".to_owned(),
            asset: Some(ReleaseAssetInfo {
                archive_name: archive_name.clone(),
                download_url: "https://example.com/a.tar.gz".to_owned(),
                checksum_url: None,
                size_bytes: None,
            }),
        };
        assert!(
            download_and_install_update(&missing_ck, &install_dir, &staging_root, |_| {}).is_err()
        );

        // Tampered SHA-256 must fail and keep original binaries intact.
        let (base, handle) = spawn_http_server(vec![
            ("/SHA256SUMS".to_owned(), "200 OK", "text/plain", sums),
            (
                format!("/{archive_name}"),
                "200 OK",
                "application/gzip",
                archive_bytes,
            ),
        ]);
        let tampered = ReleaseInfo {
            tag_name: "v0.2.0".to_owned(),
            version: "0.2.0".to_owned(),
            html_url: "https://example.com/release".to_owned(),
            asset: Some(ReleaseAssetInfo {
                archive_name: archive_name.clone(),
                download_url: format!("{base}/{archive_name}"),
                checksum_url: Some(format!("{base}/SHA256SUMS")),
                size_bytes: None,
            }),
        };
        let err = download_and_install_update(&tampered, &install_dir, &staging_root, |_| {})
            .unwrap_err();
        handle.join().unwrap();
        assert!(err.contains("SHA-256"));
        assert_eq!(fs::read(install_dir.join("miaotype")).unwrap(), b"keep-cli");
        assert_eq!(
            fs::read(install_dir.join("miaotyped")).unwrap(),
            b"keep-daemon"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
